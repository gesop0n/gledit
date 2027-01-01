//! Vim command execution on one document seen through one view.

mod shortcuts;

use std::ops::Range;

use crate::file_io::LineEnding;
use crate::history::TextEdit;
use crate::indent::{IndentStyle, leading_whitespace};
use crate::pair::{self, Syntax};
use crate::position::{ByteOffset, Point};
use crate::register::{Register, Registers};
use crate::selection::{Selection, SelectionGranularity};
use crate::vim::{
    Bracket, EditorCommand, InsertPosition, InsertStep, LastEdit, Motion, Operator, OperatorTarget,
    Quote, RegisterName, RepeatableAction, TextObject, VimMode, VimState, VisualExtent,
};
use crate::{Document, EditorView, TextBuffer, paragraph, word};

/// Text an operator acts on.
#[derive(Debug, Clone)]
enum OperatorRange {
    Chars(Range<ByteOffset>),
    /// Whole lines, `first..=last`.
    Lines {
        first: usize,
        last: usize,
    },
}

/// Clamps a cursor to a valid Normal-mode position (never past the last grapheme on a line).
pub(crate) fn clamp_normal_cursor(buf: &TextBuffer, offset: ByteOffset) -> ByteOffset {
    let clamped = buf.clamp_to_grapheme_boundary(offset);
    let Point { line, .. } = buf.byte_to_point(clamped);
    let line_start = buf.line_start_byte(line).unwrap_or(ByteOffset::ZERO);
    let line_end = buf.line_end_byte(line).unwrap_or(line_start);
    if line_start == line_end {
        return line_start;
    }
    if clamped >= line_end {
        buf.prev_grapheme_boundary(line_end)
    } else {
        clamped
    }
}

/// アクティブな文書とビュー、およびVimの共有状態を一時的に借用して編集する。
pub(crate) struct Editor<'a> {
    pub(crate) document: &'a mut Document,
    pub(crate) view: &'a mut EditorView,
    pub(crate) vim: &'a mut VimState,
    pub(crate) registers: &'a mut Registers,
    pub(crate) status_message: &'a mut Option<String>,
    /// 文書の改行コード。改行を入力する場合と、改行を含まない文書へ行を貼り付ける場合に使う。
    pub(crate) line_ending: LineEnding,
    pub(crate) indent: IndentStyle,
    /// 括弧やクォートの対応で使う、文字列とコメントの書き方。
    pub(crate) syntax: Syntax,
    /// `gc` で使う行コメントの記号。言語に定義がなければ `None`。
    pub(crate) comment_prefix: Option<&'a str>,
}

impl Editor<'_> {
    /// Executes a command that only concerns this document. The workspace handles the others.
    pub(crate) fn execute(&mut self, cmd: EditorCommand) {
        match cmd {
            EditorCommand::Move { motion, count } => self.execute_move(motion, count),
            EditorCommand::ApplyOperator {
                operator,
                target,
                count,
                register,
            } => {
                if !self.execute_operator(operator, target, count, register)
                    && operator != Operator::Yank
                {
                    self.vim.abort_edit();
                }
            }
            EditorCommand::ApplyVisualOperator { operator, register } => {
                self.execute_visual_operator(operator, register)
            }
            EditorCommand::VisualPaste {
                register,
                keep_register,
                count,
            } => self.execute_visual_paste(register, keep_register, count),
            EditorCommand::DeleteChar { count, register } => {
                if !self.execute_delete_char(count, register) {
                    self.vim.abort_edit();
                }
            }
            EditorCommand::Paste {
                before,
                count,
                register,
            } => {
                if !self.execute_paste(before, count, register) {
                    self.vim.abort_edit();
                }
            }
            EditorCommand::ReplaceChar { ch, count } => {
                if !self.replace_chars(ch, count) {
                    self.vim.abort_edit();
                }
            }
            EditorCommand::JoinLines { count } => {
                if !self.join_lines(count) {
                    self.vim.abort_edit();
                }
            }
            EditorCommand::SwapCase { count } => {
                if !self.swap_case_at_cursor(count) {
                    self.vim.abort_edit();
                }
            }
            EditorCommand::Undo { count } => {
                for _ in 0..count {
                    if let Some(res) = self.document.undo() {
                        let clamped = self.clamp_normal_cursor(res.selection.head);
                        self.view.set_selection(Selection::cursor(clamped));
                        self.view.set_goal_column(None);
                    } else {
                        *self.status_message = Some("Already at oldest change".to_string());
                        break;
                    }
                }
            }
            EditorCommand::Redo { count } => {
                for _ in 0..count {
                    if let Some(res) = self.document.redo() {
                        let clamped = self.clamp_normal_cursor(res.selection.head);
                        self.view.set_selection(Selection::cursor(clamped));
                        self.view.set_goal_column(None);
                    } else {
                        *self.status_message = Some("Already at newest change".to_string());
                        break;
                    }
                }
            }
            EditorCommand::RepeatLastEdit(last_edit) => self.execute_repeat_last_edit(last_edit),
            EditorCommand::EnterInsert(pos) => self.execute_enter_insert(pos),
            EditorCommand::ExitInsert => self.exit_insert(),
            EditorCommand::EnterVisual(granularity) => {
                self.view.set_granularity(granularity);
                let head = self.view.selection().head;
                if matches!(self.vim.mode(), VimMode::Visual { .. })
                    && self.view.selection().is_empty()
                {
                    self.view.set_selection(Selection::new(head, head));
                }
            }
            EditorCommand::ExitVisual => self.exit_visual(),
            EditorCommand::InsertBackspace => self.execute_insert_backspace(),
            EditorCommand::InsertNewline => self.insert_newline(),
            EditorCommand::InsertTab => self.insert_tab(),
            EditorCommand::SelectTextObject { object, count } => {
                self.select_text_object(object, count)
            }
            EditorCommand::EnterCommand
            | EditorCommand::ExitCommand
            | EditorCommand::ExecuteExCommand(_)
            | EditorCommand::NextTab { .. }
            | EditorCommand::PreviousTab { .. }
            | EditorCommand::AlternateTab
            | EditorCommand::OpenFilePicker
            | EditorCommand::OpenBufferPicker
            | EditorCommand::OpenGitView
            | EditorCommand::OpenFileTree
            | EditorCommand::ConfirmFileTreeInput(_)
            | EditorCommand::OpenGrepPicker
            | EditorCommand::ConfirmProjectReplacement(_)
            | EditorCommand::OpenDiagnosticsPicker
            | EditorCommand::OpenSymbolPicker
            | EditorCommand::OpenWorkspaceSymbolPicker
            | EditorCommand::RenameSymbol
            | EditorCommand::ConfirmRenameSymbol(_)
            | EditorCommand::CodeAction
            | EditorCommand::JumpBack
            | EditorCommand::JumpForward
            | EditorCommand::MoveToPane(_)
            | EditorCommand::NextPane
            | EditorCommand::GoToDefinition
            | EditorCommand::GoToReferences
            | EditorCommand::GoToTypeDefinition
            | EditorCommand::GoToImplementation
            | EditorCommand::Hover
            | EditorCommand::TriggerCompletion
            | EditorCommand::GoToDiagnostic { .. }
            | EditorCommand::GoToHunk { .. }
            | EditorCommand::PreviewHunk
            | EditorCommand::RevertHunk
            | EditorCommand::ScrollHalfPage { .. }
            | EditorCommand::AlignCursorLine(_)
            | EditorCommand::EnterSearch { .. }
            | EditorCommand::ConfirmSearch { .. }
            | EditorCommand::SearchNext { .. }
            | EditorCommand::SearchWord { .. } => {
                unreachable!("handled by the workspace")
            }
        }
    }

    pub(crate) fn exit_insert(&mut self) {
        self.view.clear_composition();
        let cursor = self.cursor_after_leaving_insert(self.view.selection().head);
        let final_sel = Selection::cursor(cursor);
        self.document.commit_transaction(final_sel);
        self.view.set_selection(final_sel);
        self.view.set_goal_column(None);
    }

    pub(crate) fn exit_visual(&mut self) {
        let head = self.clamp_normal_cursor(self.view.selection().head);
        self.view.set_granularity(SelectionGranularity::Char);
        self.view.set_selection(Selection::cursor(head));
    }

    fn execute_enter_insert(&mut self, pos: InsertPosition) {
        let sel_before = self.view.selection();
        let head = sel_before.head;
        let line = self.document.buffer().byte_to_point(head).line;
        self.document.begin_transaction(sel_before);

        match pos {
            InsertPosition::BeforeCursor => {
                self.view.set_selection(Selection::cursor(head));
            }
            InsertPosition::AfterCursor => {
                let line_end = self
                    .document
                    .buffer()
                    .line_end_byte(line)
                    .unwrap_or(ByteOffset::ZERO);
                let next = if head < line_end {
                    self.document.buffer().next_grapheme_boundary(head)
                } else {
                    line_end
                };
                self.view.set_selection(Selection::cursor(next));
            }
            InsertPosition::LineStart => {
                let target = self.first_non_blank_on_line(line);
                self.view.set_selection(Selection::cursor(target));
            }
            InsertPosition::LineEnd => {
                let line_end = self
                    .document
                    .buffer()
                    .line_end_byte(line)
                    .unwrap_or(ByteOffset::ZERO);
                self.view.set_selection(Selection::cursor(line_end));
            }
            InsertPosition::NewLineBelow => {
                let line_end = self.line_end(line);
                let text = self.line_text(line);
                let indent = self.indent_after(&text, &text);
                let eol = self.line_ending.as_str();
                let sel_after =
                    Selection::cursor(ByteOffset(line_end.0 + eol.len() + indent.len()));
                self.document.apply_edit(
                    TextEdit::insert(line_end, format!("{eol}{indent}")),
                    sel_before,
                    sel_after,
                );
                self.view.set_selection(sel_after);
            }
            InsertPosition::NewLineAbove => {
                let line_start = self.line_start(line);
                let text = self.line_text(line);
                let indent = leading_whitespace(&text);
                let sel_after = Selection::cursor(ByteOffset(line_start.0 + indent.len()));
                let eol = self.line_ending.as_str();
                self.document.apply_edit(
                    TextEdit::insert(line_start, format!("{indent}{eol}")),
                    sel_before,
                    sel_after,
                );
                self.view.set_selection(sel_after);
            }
        }
        self.view.set_goal_column(None);
    }

    /// Replaces `range` with `text` as Insert-mode input, leaving the cursor `cursor` bytes into
    /// `text`.
    pub(crate) fn replace_in_insert(
        &mut self,
        range: Range<ByteOffset>,
        text: &str,
        cursor: usize,
    ) {
        let range = self.boundary_range(range);
        self.record_replaced(&range);
        self.vim.record_inserted_text(text);
        self.edit_in_insert(range, text, cursor);
    }

    /// 補完の候補を確定する。`main` を適用して `main` の挿入文字列の `cursor` バイト目に
    /// カーソルを置き、`additional` を同じUndo単位で適用する（ADR-0057）。`additional` の範囲は、
    /// 互いにも `main` とも重ならないこと。
    pub(crate) fn accept_completion(
        &mut self,
        main: TextEdit,
        cursor: usize,
        additional: Vec<TextEdit>,
    ) {
        // ドットリピートは、候補を打って入力したものとして繰り返す。
        let head = self.view.selection().head;
        if main.range.start < head {
            let erased = self
                .document
                .buffer()
                .slice_to_string(main.range.start..head);
            self.vim.record_completion_backward_deletion(&erased);
        }
        if head < main.range.end {
            let erased = self.document.buffer().slice_to_string(head..main.range.end);
            self.vim.record_completion_forward_deletion(&erased);
        }
        self.vim.record_inserted_text(&main.new_text);
        if cursor < main.new_text.len() {
            self.vim
                .record_insert_step(InsertStep::CursorBack(main.new_text.len() - cursor));
        }

        let order = |edit: &TextEdit| (edit.range.start, edit.range.end);
        let mut edits = additional;
        edits.sort_by_key(order);
        // `main` の開始位置への挿入は、`main` より前に入れる。
        let main_index = edits.partition_point(|edit| order(edit) <= order(&main));
        let cursor = edits[..main_index]
            .iter()
            .fold(main.range.start.0 + cursor, |cursor, edit| {
                cursor + edit.new_text.len() - (edit.range.end.0 - edit.range.start.0)
            });
        edits.insert(main_index, main);
        // 後ろから適用し、前の置き換えの位置をずらさない。
        edits.reverse();
        self.edits_and_place_cursor(edits, |_| ByteOffset(cursor));
    }

    /// `}` `)` `]` を入力して `range` を置き換える。行にインデントしかなければ、1段浅くする。
    pub(crate) fn type_closing_bracket(&mut self, range: Range<ByteOffset>, bracket: char) {
        let range = self.boundary_range(range);
        self.record_replaced(&range);
        self.vim
            .record_insert_step(InsertStep::ClosingBracket(bracket));
        let buf = self.document.buffer();
        let line_start = self.line_start(buf.byte_to_point(range.start).line);
        let before = buf.slice_to_string(line_start..range.start);
        let end_line = buf.byte_to_point(range.end).line;
        let after = buf.slice_to_string(range.end..self.line_end(end_line));
        let blank = |text: &str| leading_whitespace(text) == text;
        let (start, indent) = if blank(&before) && blank(&after) {
            (line_start, self.indent.shift(&before, -1))
        } else {
            (range.start, String::new())
        };
        let text = format!("{indent}{bracket}");
        self.edit_in_insert(start..range.end, &text, text.len());
    }

    /// Enter。現在の行のインデントを引き継ぐ。
    fn insert_newline(&mut self) {
        let range = self.view.selection().byte_range();
        let buf = self.document.buffer();
        let line = buf.byte_to_point(range.start).line;
        let before = buf.slice_to_string(self.line_start(line)..range.start);
        let indent = self.indent_after(&self.line_text(line), &before);
        // Vimの `autoindent` と同じく、次の行へ送る部分の行頭の空白は新しいインデントに
        // 置き換える。
        let end_line = buf.byte_to_point(range.end).line;
        let after = buf.slice_to_string(range.end..self.line_end(end_line));
        let end = ByteOffset(range.end.0 + leading_whitespace(&after).len());
        self.vim.record_insert_step(InsertStep::Newline);
        let text = format!("{}{indent}", self.line_ending.as_str());
        self.edit_in_insert(range.start..end, &text, text.len());
    }

    /// Tab。
    fn insert_tab(&mut self) {
        let range = self.view.selection().byte_range();
        let column = self
            .document
            .buffer()
            .byte_to_display_column(range.start, self.indent.width());
        let text = self.indent.tab_at(column.0);
        self.vim.record_insert_step(InsertStep::Tab);
        self.edit_in_insert(range, &text, text.len());
    }

    /// `line` のインデントを引き継ぐ。`before`（改行する位置より前の部分）が開き括弧で終わる
    /// 場合は1段深くする。
    fn indent_after(&self, line: &str, before: &str) -> String {
        let mut indent = leading_whitespace(line).to_string();
        if before.trim_end().ends_with(['{', '(', '[']) {
            indent.push_str(&self.indent.unit());
        }
        indent
    }

    fn boundary_range(&self, range: Range<ByteOffset>) -> Range<ByteOffset> {
        let buf = self.document.buffer();
        let start = buf.floor_char_boundary(range.start);
        start..buf.floor_char_boundary(range.end).max(start)
    }

    /// カーソルの手前を置き換える入力は、置き換えた分を消した操作として記録する。
    fn record_replaced(&mut self, range: &Range<ByteOffset>) {
        if range.start < range.end && range.end == self.view.selection().head {
            let erased = self.document.buffer().slice_to_string(range.clone());
            self.vim.record_insert_deletion(&erased);
        }
    }

    fn edit_in_insert(&mut self, range: Range<ByteOffset>, text: &str, cursor: usize) {
        let sel_before = self.view.selection();
        let sel_after = Selection::cursor(ByteOffset(range.start.0 + cursor));
        self.document
            .apply_edit(TextEdit::new(range, text), sel_before, sel_after);
        self.view.set_selection(sel_after);
        self.view.set_goal_column(None);
    }

    fn execute_insert_backspace(&mut self) {
        let sel = self.view.selection();
        let range = if !sel.is_empty() {
            sel.byte_range()
        } else {
            let head = sel.head;
            if head == ByteOffset::ZERO {
                return;
            }
            let prev = self.document.buffer().prev_grapheme_boundary(head);
            prev..head
        };
        let erased = self.document.buffer().slice_to_string(range.clone());
        self.vim.record_insert_deletion(&erased);

        let sel_after = Selection::cursor(range.start);
        self.document
            .apply_edit(TextEdit::delete(range), sel, sel_after);
        self.view.set_selection(sel_after);
        self.view.set_goal_column(None);
    }

    fn execute_move(&mut self, motion: Motion, count: usize) {
        let head = self.view.selection().head;
        let is_vertical = motion.is_linewise();

        if is_vertical && self.view.goal_column().is_none() {
            let col = self
                .document
                .buffer()
                .byte_to_display_column(head, self.indent.width());
            self.view.set_goal_column(Some(col));
        }

        let target = self.resolve_motion(head, motion, count).unwrap_or(head);
        let clamped = self.clamp_normal_cursor(target);

        if !is_vertical {
            self.view.set_goal_column(None);
        }

        match self.vim.mode() {
            VimMode::Visual { .. } => {
                let anchor = self.view.selection().anchor;
                self.view.set_selection(Selection::new(anchor, clamped));
            }
            _ => {
                self.view.set_selection(Selection::cursor(clamped));
            }
        }
    }

    /// Applies `edit` as part of the open transaction (or as its own undo unit) and places the
    /// cursor computed from the edited buffer, so that redo restores exactly the same cursor.
    fn edit_and_place_cursor(&mut self, edit: TextEdit, cursor: impl FnOnce(&Self) -> ByteOffset) {
        self.edits_and_place_cursor([edit], cursor);
    }

    /// [`Self::edit_and_place_cursor`] の、複数の編集を順に適用する版。
    fn edits_and_place_cursor(
        &mut self,
        edits: impl IntoIterator<Item = TextEdit>,
        cursor: impl FnOnce(&Self) -> ByteOffset,
    ) {
        let sel_before = self.view.selection();
        let standalone = !self.document.history().has_open_transaction();
        if standalone {
            self.document.begin_transaction(sel_before);
        }
        self.document.apply_edits(edits, sel_before, sel_before);
        let sel_after = Selection::cursor(cursor(self));
        self.view.set_selection(sel_after);
        if standalone {
            self.document.commit_transaction(sel_after);
        }
        self.view.set_goal_column(None);
    }

    /// `target` の移動やテキストオブジェクトがない場合と、コメントの切り替えが本文を変えない場合は
    /// `false` を返す。
    fn execute_operator(
        &mut self,
        operator: Operator,
        target: OperatorTarget,
        count: usize,
        register: RegisterName,
    ) -> bool {
        let cursor = self.view.selection().head;
        let Some(range) = self.resolve_operator_range(operator, cursor, target, count) else {
            return false;
        };
        let keep_indent = target == OperatorTarget::CurrentLine;
        self.apply_operator(operator, range, register, keep_indent)
    }

    /// `Change` は、続けて入力する文字のためにトランザクションを閉じない。`keep_indent` は、
    /// 行単位の変更で先頭の行のインデントを残す。コメントの切り替えが本文を変えない場合は、
    /// ドットリピートの対象にしないように `false` を返す。
    fn apply_operator(
        &mut self,
        operator: Operator,
        range: OperatorRange,
        register: RegisterName,
        keep_indent: bool,
    ) -> bool {
        match operator {
            Operator::Yank => self.store_register(&range, register, true),
            Operator::Delete => match range {
                OperatorRange::Chars(ref bytes) if !bytes.is_empty() => {
                    self.store_register(&range, register, false);
                    let start = bytes.start;
                    self.edit_and_place_cursor(TextEdit::delete(bytes.clone()), |editor| {
                        editor.clamp_normal_cursor(start)
                    });
                }
                OperatorRange::Chars(_) => {}
                OperatorRange::Lines { first, last } => {
                    let bytes = self.line_delete_range(first, last);
                    if bytes.is_empty() {
                        return true;
                    }
                    self.store_register(&range, register, false);
                    self.edit_and_place_cursor(TextEdit::delete(bytes), |editor| {
                        editor.cursor_on_line(first)
                    });
                }
            },
            Operator::Change => {
                self.store_register(&range, register, false);
                let bytes = match range {
                    OperatorRange::Chars(bytes) => bytes,
                    // Keep the last line break so that typing stays on its own line.
                    OperatorRange::Lines { first, last } => {
                        // `cc` と `S` は、Vimの `autoindent` と同じくインデントを残す。
                        let indent = if keep_indent {
                            leading_whitespace(&self.line_text(first)).len()
                        } else {
                            0
                        };
                        let start = ByteOffset(self.line_start(first).0 + indent);
                        start..self.line_end(last)
                    }
                };
                let sel_before = self.view.selection();
                let sel_after = Selection::cursor(bytes.start);
                self.document.begin_transaction(sel_before);
                self.document
                    .apply_edit(TextEdit::delete(bytes), sel_before, sel_after);
                self.view.set_selection(sel_after);
                self.view.set_goal_column(None);
            }
            Operator::Indent { levels } => self.shift_lines(range, levels as isize),
            Operator::Dedent { levels } => self.shift_lines(range, -(levels as isize)),
            Operator::ToggleComment => return self.toggle_comment(range),
            Operator::SwapCase => self.swap_case_range(range),
        }
        true
    }

    /// `range` の各行のインデントを `levels` 段変更する。インデントの演算子の対象は常に行。
    fn shift_lines(&mut self, range: OperatorRange, levels: isize) {
        let OperatorRange::Lines { first, last } = range else {
            return;
        };
        // 手前の行の位置が変わらないように、後ろの行から編集する。
        let edits: Vec<_> = (first..=last)
            .rev()
            .filter_map(|line| {
                let text = self.line_text(line);
                if text.is_empty() {
                    return None;
                }
                let old = leading_whitespace(&text);
                let new = self.indent.shift(old, levels);
                let start = self.line_start(line);
                (new != old).then(|| TextEdit::new(start..ByteOffset(start.0 + old.len()), new))
            })
            .collect();
        self.edits_and_place_cursor(edits, |editor| editor.cursor_on_line(first));
    }

    fn store_register(&mut self, range: &OperatorRange, name: RegisterName, yank: bool) {
        if let Some(content) = self.register_content(range) {
            self.registers.store(content, name, yank);
        }
    }

    /// `range` をレジスタに入れる場合の内容。空の文字範囲では `None`。
    fn register_content(&self, range: &OperatorRange) -> Option<Register> {
        match range {
            OperatorRange::Chars(bytes) if bytes.is_empty() => None,
            OperatorRange::Chars(bytes) => Some(Register {
                text: self.document.buffer().slice_to_string(bytes.clone()),
                linewise: false,
            }),
            &OperatorRange::Lines { first, last } => {
                let buf = self.document.buffer();
                let lines: Vec<_> = (first..=last).filter_map(|l| buf.line_text(l)).collect();
                Some(Register {
                    text: lines.join("\n"),
                    linewise: true,
                })
            }
        }
    }

    fn read_register(&mut self, name: RegisterName) -> Option<Register> {
        let content = self.registers.read(name);
        if content.is_none() && name == RegisterName::Clipboard {
            *self.status_message = Some("Clipboard is empty".to_string());
        }
        content
    }

    fn execute_visual_operator(&mut self, operator: Operator, register: RegisterName) {
        let selection = self.view.selection();
        // インデントとコメントの切り替えは、文字単位の選択でも行全体が対象になる。
        let granularity = if operator.covers_whole_lines() {
            SelectionGranularity::Line
        } else {
            self.view.granularity()
        };
        let range = self.visual_range(selection, granularity);
        let extent = self.extent_of(selection, granularity);
        self.vim
            .record_visual_edit(RepeatableAction::Visual { operator, extent }, register);
        self.view.set_granularity(SelectionGranularity::Char);

        if operator == Operator::Yank {
            let start = match range {
                OperatorRange::Chars(ref bytes) => bytes.start,
                OperatorRange::Lines { first, .. } => self.line_start(first),
            };
            self.store_register(&range, register, true);
            let cursor = self.clamp_normal_cursor(start);
            self.view.set_selection(Selection::cursor(cursor));
        } else if !self.apply_operator(operator, range, register, false) {
            self.vim.abort_edit();
        }
        self.view.set_goal_column(None);
    }

    fn execute_visual_paste(&mut self, register: RegisterName, keep_register: bool, count: usize) {
        let selection = self.view.selection();
        let range = self.visual_range(selection, self.view.granularity());
        let extent = self.extent_of(selection, self.view.granularity());
        let action = RepeatableAction::VisualPaste {
            extent,
            keep_register,
            count,
        };
        self.vim.record_visual_edit(action, register);
        self.view.set_granularity(SelectionGranularity::Char);

        if !self.replace_with_register(range, register, keep_register, count) {
            let cursor = self.clamp_normal_cursor(selection.start());
            self.view.set_selection(Selection::cursor(cursor));
            self.vim.abort_edit();
        }
    }

    /// `range` をレジスタの内容で置き換える。`keep_register` でなければ、置き換えた内容を
    /// 無名レジスタに入れる。レジスタが空の場合は `false` を返す。
    fn replace_with_register(
        &mut self,
        range: OperatorRange,
        register: RegisterName,
        keep_register: bool,
        count: usize,
    ) -> bool {
        let Some(content) = self.read_register(register) else {
            return false;
        };
        let removed = self.register_content(&range);
        let count = count.max(1);
        let buf = self.document.buffer();
        let first_line = match &range {
            OperatorRange::Chars(bytes) => buf.byte_to_point(bytes.start).line,
            &OperatorRange::Lines { first, .. } => first,
        };
        let eol = self.line_break_near(first_line);
        let body = if content.linewise {
            vec![with_line_breaks(&content.text, eol); count].join(eol)
        } else {
            with_line_breaks(&content.text, eol).repeat(count)
        };

        match range {
            OperatorRange::Lines { first, last } => {
                let bytes = self.line_content_range(first, last);
                self.edit_and_place_cursor(TextEdit::new(bytes, body), |editor| {
                    editor.cursor_on_line(first)
                });
            }
            OperatorRange::Chars(bytes) if content.linewise => {
                let payload = format!("{eol}{body}{eol}");
                self.edit_and_place_cursor(TextEdit::new(bytes, payload), |editor| {
                    editor.cursor_on_line(first_line + 1)
                });
            }
            OperatorRange::Chars(bytes) => {
                let end = ByteOffset(bytes.start.0 + body.len());
                self.edit_and_place_cursor(TextEdit::new(bytes, body), |editor| {
                    let last = editor.document.buffer().prev_grapheme_boundary(end);
                    editor.clamp_normal_cursor(last)
                });
            }
        }
        if !keep_register && let Some(removed) = removed {
            self.registers.store(removed, RegisterName::Unnamed, false);
        }
        true
    }

    /// Returns `false` when there is nothing to delete under the cursor.
    fn execute_delete_char(&mut self, count: usize, register: RegisterName) -> bool {
        let start = self.view.selection().head;
        let line = self.document.buffer().byte_to_point(start).line;
        let line_end = self.line_end(line);
        if start >= line_end {
            return false;
        }
        let end = self.advance_graphemes(start, count, line_end);
        self.store_register(&OperatorRange::Chars(start..end), register, false);
        self.edit_and_place_cursor(TextEdit::delete(start..end), |editor| {
            editor.clamp_normal_cursor(start)
        });
        true
    }

    /// Returns `false` when the register is empty.
    fn execute_paste(&mut self, before: bool, count: usize, name: RegisterName) -> bool {
        let Some(register) = self.read_register(name) else {
            return false;
        };
        let head = self.view.selection().head;
        let line = self.document.buffer().byte_to_point(head).line;

        if register.linewise {
            let eol = self.line_break_near(line);
            let lines = with_line_breaks(&register.text, eol);
            let body = vec![lines.as_str(); count.max(1)].join(eol);
            // Inserting at the end of the current line also works on the last line, which has no
            // line break of its own.
            let (at, payload, first_pasted_line) = if before {
                (self.line_start(line), format!("{body}{eol}"), line)
            } else {
                (self.line_end(line), format!("{eol}{body}"), line + 1)
            };
            self.edit_and_place_cursor(TextEdit::insert(at, payload), |editor| {
                editor.cursor_on_line(first_pasted_line)
            });
        } else {
            let eol = self.line_break_near(line);
            let text = with_line_breaks(&register.text, eol).repeat(count.max(1));
            let at = if before || head >= self.line_end(line) {
                head
            } else {
                self.document.buffer().next_grapheme_boundary(head)
            };
            let end = ByteOffset(at.0 + text.len());
            self.edit_and_place_cursor(TextEdit::insert(at, text), |editor| {
                let last = editor.document.buffer().prev_grapheme_boundary(end);
                editor.clamp_normal_cursor(last)
            });
        }
        true
    }

    fn execute_repeat_last_edit(&mut self, last_edit: LastEdit) {
        let sel_before = self.view.selection();
        self.document.begin_transaction(sel_before);
        let register = last_edit.register;
        match last_edit.action {
            RepeatableAction::DeleteChar { count } => {
                self.execute_delete_char(count, register);
            }
            RepeatableAction::Paste { before, count } => {
                self.execute_paste(before, count, register);
            }
            RepeatableAction::Operator {
                operator,
                target,
                count,
            } => {
                let range = self.resolve_operator_range(operator, sel_before.head, target, count);
                if let Some(range) = range {
                    let keep_indent = target == OperatorTarget::CurrentLine;
                    self.repeat_operator(operator, range, &last_edit, keep_indent);
                }
            }
            RepeatableAction::Visual { operator, extent } => {
                let range = self.range_for_extent(sel_before.head, extent);
                self.repeat_operator(operator, range, &last_edit, false);
            }
            RepeatableAction::ReplaceChar { ch, count } => {
                self.replace_chars(ch, count);
            }
            RepeatableAction::JoinLines { count } => {
                self.join_lines(count);
            }
            RepeatableAction::SwapCase { count } => {
                self.swap_case_at_cursor(count);
            }
            RepeatableAction::VisualPaste {
                extent,
                keep_register,
                count,
            } => {
                let range = self.range_for_extent(sel_before.head, extent);
                self.replace_with_register(range, register, keep_register, count);
            }
            RepeatableAction::Insert { position } => {
                self.execute_enter_insert(position);
                self.replay_insert(&last_edit);
            }
        }
        let final_sel = self.view.selection();
        self.document.commit_transaction(final_sel);
    }

    fn repeat_operator(
        &mut self,
        operator: Operator,
        range: OperatorRange,
        last_edit: &LastEdit,
        keep_indent: bool,
    ) {
        self.apply_operator(operator, range, last_edit.register, keep_indent);
        if operator == Operator::Change {
            self.replay_insert(last_edit);
        }
    }

    /// Replays what was typed during the recorded Insert session, including leaving it.
    fn replay_insert(&mut self, last_edit: &LastEdit) {
        for step in &last_edit.insert_steps {
            let head = self.view.selection().head;
            match step {
                InsertStep::Text(text) => self.replace_in_insert(head..head, text, text.len()),
                &InsertStep::Backspace(count) => {
                    for _ in 0..count {
                        self.execute_insert_backspace();
                    }
                }
                InsertStep::Newline => self.insert_newline(),
                InsertStep::Tab => self.insert_tab(),
                &InsertStep::ClosingBracket(bracket) => {
                    self.type_closing_bracket(head..head, bracket)
                }
                &InsertStep::DeleteBackward(count) => self.delete_backward_in_insert(count),
                &InsertStep::DeleteForward(count) => self.delete_forward_in_insert(count),
                &InsertStep::CursorBack(bytes) => {
                    let cursor = ByteOffset(head.0.saturating_sub(bytes));
                    let cursor = self.document.buffer().floor_char_boundary(cursor);
                    self.view.set_selection(Selection::cursor(cursor));
                }
            }
        }
        let cursor = self.cursor_after_leaving_insert(self.view.selection().head);
        self.view.set_selection(Selection::cursor(cursor));
    }

    /// カーソルより前の書記素を、行頭を越えずに `count` 個まで消す。
    fn delete_backward_in_insert(&mut self, count: usize) {
        let head = self.view.selection().head;
        let buffer = self.document.buffer();
        let line_start = self.line_start(buffer.byte_to_point(head).line);
        let start = (0..count)
            .fold(head, |start, _| buffer.prev_grapheme_boundary(start))
            .max(line_start);
        if start < head {
            self.edit_in_insert(start..head, "", 0);
        }
    }

    /// カーソルより後ろの書記素を、行末を越えずに `count` 個まで消す。
    fn delete_forward_in_insert(&mut self, count: usize) {
        let head = self.view.selection().head;
        let buffer = self.document.buffer();
        let line_end = self.line_end(buffer.byte_to_point(head).line);
        let end = (0..count)
            .fold(head, |end, _| buffer.next_grapheme_boundary(end))
            .min(line_end);
        if head < end {
            self.edit_in_insert(head..end, "", 0);
        }
    }

    /// Where `motion` leads from `from`, or `None` when it cannot move at all.
    fn resolve_motion(&self, from: ByteOffset, motion: Motion, count: usize) -> Option<ByteOffset> {
        let buf = self.document.buffer();
        let point = buf.byte_to_point(from);
        let line_count = buf.line_count();
        let repeat = |step: fn(&crate::TextBuffer, ByteOffset) -> ByteOffset| {
            let mut cur = from;
            for _ in 0..count {
                cur = step(buf, cur);
            }
            cur
        };
        let goal_column = || {
            self.view
                .goal_column()
                .unwrap_or_else(|| buf.byte_to_display_column(from, self.indent.width()))
        };

        Some(match motion {
            Motion::Left => {
                let line_start = self.line_start(point.line);
                if from <= line_start {
                    return None;
                }
                let mut cur = from;
                for _ in 0..count {
                    if cur <= line_start {
                        break;
                    }
                    cur = buf.prev_grapheme_boundary(cur);
                }
                cur
            }
            Motion::Right => {
                let line_end = self.line_end(point.line);
                self.advance_graphemes(from, count, line_end)
            }
            Motion::Down => {
                if point.line + 1 >= line_count {
                    return None;
                }
                let target_line = point.line.saturating_add(count).min(line_count - 1);
                buf.display_column_to_byte(target_line, goal_column(), self.indent.width())
            }
            Motion::Up => {
                if point.line == 0 {
                    return None;
                }
                let target_line = point.line.saturating_sub(count);
                buf.display_column_to_byte(target_line, goal_column(), self.indent.width())
            }
            Motion::LineStart => self.line_start(point.line),
            Motion::FirstNonBlank => self.first_non_blank_on_line(point.line),
            // `{count}$` は count-1 行下の行末。Vimと同じく、最終行からは下へ進めない。
            Motion::LineEnd => {
                if count > 1 && point.line + 1 >= line_count {
                    return None;
                }
                let line = point.line.saturating_add(count.saturating_sub(1));
                self.line_end(line.min(line_count - 1))
            }
            Motion::DocumentStart => {
                let line = count.saturating_sub(1).min(line_count - 1);
                self.first_non_blank_on_line(line)
            }
            Motion::DocumentEnd => self.first_non_blank_on_line(line_count - 1),
            Motion::GotoLine(line) => {
                self.first_non_blank_on_line(line.saturating_sub(1).min(line_count - 1))
            }
            Motion::WordForward => repeat(word::next_word_start),
            Motion::WordBackward => {
                if from == ByteOffset::ZERO {
                    return None;
                }
                repeat(word::prev_word_start)
            }
            Motion::WordEnd => repeat(word::next_word_end),
            Motion::FindCharForward(ch) => self.find_char_on_line(from, ch, count, true, false)?,
            Motion::FindCharBackward(ch) => {
                self.find_char_on_line(from, ch, count, false, false)?
            }
            Motion::TillCharForward(ch) => self.find_char_on_line(from, ch, count, true, true)?,
            Motion::TillCharBackward(ch) => self.find_char_on_line(from, ch, count, false, true)?,
            Motion::MatchingBracket => pair::percent_target(buf, self.syntax, from)?,
            Motion::ParagraphBackward => {
                let to = paragraph::backward(buf, from, count);
                (to != from).then_some(to)?
            }
            Motion::ParagraphForward => {
                let to = paragraph::forward(buf, from, count);
                (to != from).then_some(to)?
            }
        })
    }

    fn resolve_operator_range(
        &self,
        operator: Operator,
        cursor: ByteOffset,
        target: OperatorTarget,
        count: usize,
    ) -> Option<OperatorRange> {
        let buf = self.document.buffer();
        let cursor_line = buf.byte_to_point(cursor).line;
        match target {
            OperatorTarget::CurrentLine => Some(OperatorRange::Lines {
                first: cursor_line,
                last: cursor_line
                    .saturating_add(count.saturating_sub(1))
                    .min(buf.line_count() - 1),
            }),
            OperatorTarget::TextObject(object) => self.text_object_range(cursor, object, count),
            // `dw` and `cw` do not cover the same text as the `w` motion.
            OperatorTarget::Motion(Motion::WordForward) => {
                if operator == Operator::Change
                    && let Some(last) = word::change_word_end(buf, cursor, count)
                {
                    let end = buf.next_grapheme_boundary(last);
                    return Some(OperatorRange::Chars(cursor..end));
                }
                let end = word::operator_word_end(buf, cursor, count);
                Some(self.exclusive_range(cursor, end))
            }
            OperatorTarget::Motion(motion) => {
                let to = self.resolve_motion(cursor, motion, count)?;
                if motion.is_linewise() {
                    let to_line = buf.byte_to_point(to).line;
                    return Some(OperatorRange::Lines {
                        first: cursor_line.min(to_line),
                        last: cursor_line.max(to_line),
                    });
                }
                // `%` は、移動する向きによらず両端の括弧を含む。
                if motion == Motion::MatchingBracket {
                    let end = buf.next_grapheme_boundary(cursor.max(to));
                    return Some(OperatorRange::Chars(cursor.min(to)..end));
                }
                // Vimの `d` と同じく、複数行にわたる `d$` と `D` は、始点の前が空白だけなら
                // 行単位にする。
                if operator == Operator::Delete && motion == Motion::LineEnd {
                    let last = buf.byte_to_point(to).line;
                    if last > cursor_line && self.only_blanks_before(cursor_line, cursor) {
                        return Some(OperatorRange::Lines {
                            first: cursor_line,
                            last,
                        });
                    }
                }
                if operator == Operator::Delete
                    && matches!(motion, Motion::ParagraphBackward | Motion::ParagraphForward)
                    && let Some(lines) = self.blank_remainder_lines(cursor.min(to), cursor.max(to))
                {
                    return Some(lines);
                }
                if to < cursor {
                    return Some(self.exclusive_range(to, cursor));
                }
                if !motion.is_inclusive() {
                    return Some(self.exclusive_range(cursor, to));
                }
                let to_line_end = self.line_end(buf.byte_to_point(to).line);
                let end = if to < to_line_end {
                    buf.next_grapheme_boundary(to)
                } else {
                    to
                };
                Some(OperatorRange::Chars(cursor..end))
            }
        }
    }

    fn text_object_range(
        &self,
        cursor: ByteOffset,
        object: TextObject,
        count: usize,
    ) -> Option<OperatorRange> {
        let buf = self.document.buffer();
        match object {
            TextObject::InnerWord | TextObject::AroundWord => {
                let around = object == TextObject::AroundWord;
                word::word_object(buf, cursor, around, count).map(OperatorRange::Chars)
            }
            TextObject::Bracket { bracket, around } => {
                let delimiters = match bracket {
                    Bracket::Paren => (b'(', b')'),
                    Bracket::Brace => (b'{', b'}'),
                    Bracket::Square => (b'[', b']'),
                };
                let (open, close) =
                    pair::enclosing_brackets(buf, self.syntax, cursor, delimiters, count)?;
                Some(if around {
                    OperatorRange::Chars(open..ByteOffset(close.0 + 1))
                } else {
                    self.inner_block(open, close)
                })
            }
            TextObject::Quote { quote, around } => {
                let (open, close) = self.quote_delimiters(cursor, quote)?;
                Some(OperatorRange::Chars(if around {
                    self.around_quotes(open, close)
                } else {
                    ByteOffset(open.0 + 1)..close
                }))
            }
        }
    }

    /// `cursor` を含むか、同じ行の後ろから始まるクォートの組の位置。
    fn quote_delimiters(
        &self,
        cursor: ByteOffset,
        quote: Quote,
    ) -> Option<(ByteOffset, ByteOffset)> {
        let buf = self.document.buffer();
        if quote == Quote::Backtick && matches!(self.syntax, Syntax::Go | Syntax::Js) {
            return pair::backtick_pair(buf, self.syntax, cursor);
        }
        let quote = match quote {
            Quote::Double => '"',
            Quote::Single => '\'',
            Quote::Backtick => '`',
        };
        let line = buf.byte_to_point(cursor).line;
        let start = self.line_start(line);
        let (open, close) = pair::quote_pair(&self.line_text(line), cursor.0 - start.0, quote)?;
        Some((ByteOffset(start.0 + open), ByteOffset(start.0 + close)))
    }

    /// クォートを含む範囲。Vimと同じく後ろの空白を含め、なければ手前の空白を含める。
    fn around_quotes(&self, open: ByteOffset, close: ByteOffset) -> Range<ByteOffset> {
        let buf = self.document.buffer();
        let end = ByteOffset(close.0 + 1);
        let rest = buf.slice_to_string(end..self.line_end(buf.byte_to_point(close).line));
        let trailing = leading_whitespace(&rest).len();
        if trailing > 0 {
            return open..ByteOffset(end.0 + trailing);
        }
        let head = buf.slice_to_string(self.line_start(buf.byte_to_point(open).line)..open);
        let leading = head.len() - head.trim_end_matches([' ', '\t']).len();
        ByteOffset(open.0 - leading)..end
    }

    /// 括弧の内側。Vimと同じく、開き括弧の直後の改行と、閉じ括弧の行のインデントは含めない。
    /// 内側が行全体になる場合は行単位になる。
    fn inner_block(&self, open: ByteOffset, close: ByteOffset) -> OperatorRange {
        let buf = self.document.buffer();
        let mut start = ByteOffset(open.0 + 1);
        let open_line = buf.byte_to_point(open).line;
        if start == self.line_end(open_line) {
            start = self.line_start(open_line + 1);
        }
        let close_line = buf.byte_to_point(close).line;
        let close_line_start = self.line_start(close_line);
        let before_close = buf.slice_to_string(close_line_start..close);
        let end = if close_line > open_line && leading_whitespace(&before_close) == before_close {
            close_line_start
        } else {
            close
        };
        self.exclusive_range(start, end.max(start))
    }

    fn select_text_object(&mut self, object: TextObject, count: usize) {
        let selection = self.view.selection();
        // Vimと同じく、2文字以上を選択している場合は、括弧の組を選択より外側へ広げる。
        let selected = (matches!(object, TextObject::Bracket { .. }) && !selection.is_empty())
            .then(|| {
                let range = self.visual_range(selection, self.view.granularity());
                self.byte_range(&range)
            });
        let from = match selected {
            Some(_) => selection.start(),
            None => selection.head,
        };
        let range = (count..)
            .map_while(|level| self.text_object_range(from, object, level))
            .find(|range| {
                let range = self.byte_range(range);
                selected
                    .as_ref()
                    .is_none_or(|selected| range.start < selected.start || range.end > selected.end)
            });
        let (anchor, head, granularity) = match range {
            Some(OperatorRange::Chars(bytes)) if !bytes.is_empty() => {
                let last = self.document.buffer().prev_grapheme_boundary(bytes.end);
                (bytes.start, last, SelectionGranularity::Char)
            }
            // 1行だけの場合も選択済みと分かるように、カーソルは行末の文字に置く。
            Some(OperatorRange::Lines { first, last }) => (
                self.line_start(first),
                self.clamp_normal_cursor(self.line_end(last)),
                SelectionGranularity::Line,
            ),
            _ => return,
        };
        self.view.set_selection(Selection::new(anchor, head));
        self.view.set_granularity(granularity);
        self.vim.set_visual_granularity(granularity);
        self.view.set_goal_column(None);
    }

    fn byte_range(&self, range: &OperatorRange) -> Range<ByteOffset> {
        match range {
            OperatorRange::Chars(bytes) => bytes.clone(),
            &OperatorRange::Lines { first, last } => self.line_start(first)..self.line_end(last),
        }
    }

    fn only_blanks_before(&self, line: usize, offset: ByteOffset) -> bool {
        let prefix = self
            .document
            .buffer()
            .slice_to_string(self.line_start(line)..offset);
        leading_whitespace(&prefix) == prefix
    }

    /// 段落の削除を行単位にする場合の行の範囲。Vimと同じく、行の途中で終わる複数行の範囲で、
    /// 始点が行頭の空白内にあり、終点の後ろに空白しか残らないときが当たる。行頭で終わる範囲には
    /// [`Self::exclusive_range`] の規則を使う。
    fn blank_remainder_lines(&self, start: ByteOffset, end: ByteOffset) -> Option<OperatorRange> {
        let buf = self.document.buffer();
        let first = buf.byte_to_point(start).line;
        let end_point = buf.byte_to_point(end);
        if end_point.line <= first
            || end_point.byte_col == 0
            || !self.only_blanks_before(first, start)
        {
            return None;
        }
        let rest = buf.slice_to_string(end..self.line_end(end_point.line));
        (leading_whitespace(&rest) == rest).then_some(OperatorRange::Lines {
            first,
            last: end_point.line,
        })
    }

    /// Vim's rule for exclusive motions that end in the first column of a later line: the line break
    /// before it stays, and whole lines are taken when only blanks precede the start.
    fn exclusive_range(&self, start: ByteOffset, end: ByteOffset) -> OperatorRange {
        let buf = self.document.buffer();
        let first = buf.byte_to_point(start).line;
        let end_point = buf.byte_to_point(end);
        if end_point.line <= first || end_point.byte_col != 0 {
            return OperatorRange::Chars(start..end);
        }
        let last = end_point.line - 1;
        if self.only_blanks_before(first, start) {
            OperatorRange::Lines { first, last }
        } else {
            OperatorRange::Chars(start..self.line_end(last))
        }
    }

    fn visual_range(&self, sel: Selection, granularity: SelectionGranularity) -> OperatorRange {
        let buf = self.document.buffer();
        match granularity {
            // 端が空の行にある場合は、Vimと同じく改行まで含める。
            SelectionGranularity::Char => {
                OperatorRange::Chars(sel.start()..buf.next_grapheme_boundary(sel.end()))
            }
            SelectionGranularity::Line => OperatorRange::Lines {
                first: buf.byte_to_point(sel.start()).line,
                last: buf.byte_to_point(sel.end()).line,
            },
        }
    }

    /// 選択の大きさ。バイトの範囲からは、末尾のカーソルがどの行にあるかが分からないため、
    /// 選択の位置から数える。
    fn extent_of(&self, sel: Selection, granularity: SelectionGranularity) -> VisualExtent {
        let buf = self.document.buffer();
        let first = buf.byte_to_point(sel.start()).line;
        let last = buf.byte_to_point(sel.end()).line;
        match granularity {
            SelectionGranularity::Line => VisualExtent::Lines(last - first + 1),
            SelectionGranularity::Char => {
                let mut cur = if first == last {
                    sel.start()
                } else {
                    self.line_start(last)
                };
                // 末尾のカーソル位置は、改行や文書の末尾でも1つに数える。
                let mut graphemes = 1;
                while cur < sel.end() {
                    cur = buf.next_grapheme_boundary(cur);
                    graphemes += 1;
                }
                VisualExtent::Chars {
                    line_span: last - first,
                    graphemes,
                }
            }
        }
    }

    /// The area of size `extent` starting at `cursor`.
    fn range_for_extent(&self, cursor: ByteOffset, extent: VisualExtent) -> OperatorRange {
        let buf = self.document.buffer();
        let line = buf.byte_to_point(cursor).line;
        let last_line = buf.line_count() - 1;
        match extent {
            VisualExtent::Lines(lines) => OperatorRange::Lines {
                first: line,
                last: line.saturating_add(lines.saturating_sub(1)).min(last_line),
            },
            VisualExtent::Chars {
                line_span,
                graphemes,
            } => {
                let end_line = line.saturating_add(line_span).min(last_line);
                let from = if end_line == line {
                    cursor
                } else {
                    self.line_start(end_line)
                };
                let mut limit = self.line_end(end_line);
                // 空の行では、改行を1文字として数える。
                if limit == self.line_start(end_line) {
                    limit = buf.next_grapheme_boundary(limit);
                }
                let end = self.advance_graphemes(from, graphemes, limit);
                OperatorRange::Chars(cursor..end.max(cursor))
            }
        }
    }

    fn line_text(&self, line: usize) -> String {
        self.document
            .buffer()
            .line_text(line)
            .unwrap_or_default()
            .into_owned()
    }

    fn line_start(&self, line: usize) -> ByteOffset {
        let buf = self.document.buffer();
        buf.line_start_byte(line).unwrap_or(buf.byte_len())
    }

    fn line_end(&self, line: usize) -> ByteOffset {
        let buf = self.document.buffer();
        buf.line_end_byte(line).unwrap_or(buf.byte_len())
    }

    fn line_content_range(&self, first: usize, last: usize) -> Range<ByteOffset> {
        self.line_start(first)..self.line_end(last)
    }

    /// Bytes to remove so that lines `first..=last` disappear, including one line break.
    fn line_delete_range(&self, first: usize, last: usize) -> Range<ByteOffset> {
        let buf = self.document.buffer();
        if last + 1 < buf.line_count() {
            self.line_start(first)..self.line_start(last + 1)
        } else if first > 0 {
            // The last line has no line break of its own: take the preceding one.
            self.line_end(first - 1)..buf.byte_len()
        } else {
            ByteOffset::ZERO..buf.byte_len()
        }
    }

    /// The line break used around `line`, falling back to the file's line ending.
    fn line_break_near(&self, line: usize) -> &'static str {
        let terminated = if line + 1 < self.document.buffer().line_count() {
            Some(line)
        } else {
            line.checked_sub(1)
        };
        match terminated {
            Some(l) if self.line_start(l + 1).0 - self.line_end(l).0 == 2 => "\r\n",
            Some(_) => "\n",
            None => self.line_ending.as_str(),
        }
    }

    fn advance_graphemes(&self, from: ByteOffset, count: usize, limit: ByteOffset) -> ByteOffset {
        let buf = self.document.buffer();
        let mut cur = from;
        for _ in 0..count {
            if cur >= limit {
                break;
            }
            cur = buf.next_grapheme_boundary(cur);
        }
        cur
    }

    /// Normal-mode cursor on the first non-blank of `line` (or of the last line).
    fn cursor_on_line(&self, line: usize) -> ByteOffset {
        let line = line.min(self.document.buffer().line_count() - 1);
        self.clamp_normal_cursor(self.first_non_blank_on_line(line))
    }

    /// Vim steps back one grapheme when leaving Insert mode (unless at line start).
    fn cursor_after_leaving_insert(&self, cursor: ByteOffset) -> ByteOffset {
        let buf = self.document.buffer();
        let line_start = self.line_start(buf.byte_to_point(cursor).line);
        let previous = if cursor > line_start {
            buf.prev_grapheme_boundary(cursor)
        } else {
            cursor
        };
        self.clamp_normal_cursor(previous)
    }

    fn first_non_blank_on_line(&self, line: usize) -> ByteOffset {
        self.document.buffer().first_non_blank(line)
    }

    fn clamp_normal_cursor(&self, offset: ByteOffset) -> ByteOffset {
        clamp_normal_cursor(self.document.buffer(), offset)
    }

    /// Position of the `count`-th `target` on the cursor line (or next to it for `till`).
    fn find_char_on_line(
        &self,
        from: ByteOffset,
        target: char,
        count: usize,
        forward: bool,
        till: bool,
    ) -> Option<ByteOffset> {
        let buf = self.document.buffer();
        let Point { line, byte_col } = buf.byte_to_point(from);
        let line_start = buf.line_start_byte(line)?;
        let text = buf.line_text(line)?;

        if forward {
            let start_after = buf
                .next_grapheme_boundary(from)
                .0
                .saturating_sub(line_start.0)
                .min(text.len());
            let (rel, _) = text[start_after..]
                .char_indices()
                .filter(|&(_, ch)| ch == target)
                .nth(count.saturating_sub(1))?;
            let hit = ByteOffset(line_start.0 + start_after + rel);
            Some(if till {
                buf.prev_grapheme_boundary(hit)
            } else {
                buf.clamp_to_grapheme_boundary(hit)
            })
        } else {
            let col = byte_col.min(text.len());
            let (rel, _) = text[..col]
                .char_indices()
                .rev()
                .filter(|&(_, ch)| ch == target)
                .nth(count.saturating_sub(1))?;
            let hit = ByteOffset(line_start.0 + rel);
            Some(if till {
                buf.next_grapheme_boundary(hit)
            } else {
                buf.clamp_to_grapheme_boundary(hit)
            })
        }
    }
}

/// 改行を含む内容を、貼り付け先の改行コードにそろえる。
pub(crate) fn with_line_breaks(text: &str, eol: &str) -> String {
    text.replace("\r\n", "\n").replace('\n', eol)
}
