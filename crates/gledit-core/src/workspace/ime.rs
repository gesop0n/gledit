//! OSの入力メソッドからのテキスト入力（ADR-0005、ADR-0006、ADR-0010）。
//!
//! 入力先は、ピッカーが開いていれば検索欄、Commandモードではコマンドライン、それ以外では
//! 本文である。UTF-16の範囲はすべて、入力先の文字列に変換中の文字列を差し込んだものを指す
//! （[`VirtualText`] を参照）。

use std::ops::Range;

use super::{CompletionInput, Focus, Overlay, Workspace};
use crate::buffer::TextBuffer;
use crate::command_history::SearchMode;
use crate::composition::Composition;
use crate::position::ByteOffset;
use crate::selection::Selection;
use crate::virtual_text::{Replacement, VirtualText, utf16_offset_to_str_byte};

/// テキスト入力の反映先。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InputTarget {
    PickerQuery,
    CommandLine,
    Document,
}

impl Workspace {
    fn input_target(&self) -> InputTarget {
        match self.active_focus() {
            // Gitのペインと置換の確認やプレビューはテキスト入力を受け付けないため、入力先は本文の
            // ままになる。
            Focus::Overlay(Overlay::ReplacePreview | Overlay::EditPreview)
            | Focus::ConfirmSubstitute
            | Focus::Pane(_) => InputTarget::Document,
            Focus::Overlay(_) => InputTarget::PickerQuery,
            Focus::CommandLine => InputTarget::CommandLine,
        }
    }

    /// 入力先の変換中の文字列。
    pub fn composition(&self) -> Option<&Composition> {
        match self.input_target() {
            InputTarget::PickerQuery => self
                .picker
                .as_ref()
                .and_then(|picker| picker.composition.as_ref()),
            InputTarget::CommandLine => self.command_composition.as_ref(),
            InputTarget::Document => self.view().composition(),
        }
    }

    /// Command line as displayed, including the uncommitted preedit.
    pub fn command_line_text(&self) -> String {
        let command_line = TextBuffer::from_text(self.vim.command_buffer());
        let text = VirtualText::new(&command_line, self.command_composition.as_ref());
        text.text_for_utf16_range(0..text.utf16_len()).0
    }

    /// 検索欄に入力中の検索の条件。`/` / `?` を開くと固定文字列のスマートケースになり、履歴から
    /// 呼び出すと、その項目の条件になる。確定すると、この条件で履歴に記録する。
    pub fn search_mode(&self) -> SearchMode {
        self.search_mode
    }

    /// 1行の入力欄（検索欄、コマンドライン）の内容。本文では `None`。
    fn input_line(&self) -> Option<&str> {
        match self.input_target() {
            InputTarget::PickerQuery => self.picker.as_ref().map(|picker| picker.query.as_str()),
            InputTarget::CommandLine => Some(self.vim.command_buffer()),
            InputTarget::Document => None,
        }
    }

    fn with_virtual_text<R>(&self, f: impl FnOnce(VirtualText<'_>) -> R) -> R {
        match self.input_line() {
            Some(line) => {
                let line = TextBuffer::from_text(line);
                f(VirtualText::new(&line, self.composition()))
            }
            None => f(VirtualText::new(
                self.document().buffer(),
                self.composition(),
            )),
        }
    }

    /// 入力欄ではカーソルが常に末尾にある。
    fn input_selection(&self) -> Selection {
        match self.input_line() {
            Some(line) => Selection::cursor(ByteOffset(line.len())),
            None => self.view().selection(),
        }
    }

    /// Range that input without an explicit range replaces.
    fn input_target_range(&self) -> Range<ByteOffset> {
        match self.composition() {
            Some(composition) => composition.replace_range.clone(),
            None => self.input_selection().byte_range(),
        }
    }

    pub fn ime_text_len_utf16(&self) -> usize {
        self.with_virtual_text(|text| text.utf16_len())
    }

    /// Text in a UTF-16 range and the range actually returned. `None` when input is disabled.
    pub fn ime_text_for_range(&self, range: Range<usize>) -> Option<(String, Range<usize>)> {
        self.accepts_text_input()
            .then(|| self.with_virtual_text(|text| text.text_for_utf16_range(range)))
    }

    /// Selected UTF-16 range and whether it is reversed.
    pub fn ime_selected_range(&self) -> (Range<usize>, bool) {
        let selection = self.input_selection();
        self.with_virtual_text(|text| text.selected_utf16_range(selection))
    }

    pub fn ime_marked_range(&self) -> Option<Range<usize>> {
        self.with_virtual_text(|text| text.marked_utf16_range())
    }

    /// UTF-16の位置に対応する `(行, 表示上の行内のバイト位置)`。検索欄とコマンドラインでは
    /// 行が常に0になる。
    pub fn ime_line_column(&self, offset: usize) -> (usize, usize) {
        self.with_virtual_text(|text| text.utf16_to_line_column(offset))
    }

    /// Commits `text` (`insertText:replacementRange:`), ending any composition. Without a range it
    /// replaces the preedit, or the selection when there is none.
    pub fn ime_replace_text(&mut self, range: Option<Range<usize>>, text: &str) {
        self.input_text(range, text, true);
    }

    /// `typed` は、貼り付けではなく利用者が打った入力。
    fn input_text(&mut self, range: Option<Range<usize>>, text: &str, typed: bool) {
        if !self.accepts_text_input() {
            return;
        }
        let replacement = match range {
            Some(range) => {
                self.with_virtual_text(|virtual_text| virtual_text.replacement(range, text))
            }
            None => Replacement {
                range: self.input_target_range(),
                text: text.to_string(),
                inserted_at: 0,
            },
        };
        let cursor = replacement.inserted_at + text.len();
        self.cancel_composition();
        let range = replacement.range.start.0..replacement.range.end.0;
        match self.input_target() {
            InputTarget::PickerQuery => self.replace_picker_query(range, &replacement.text),
            InputTarget::CommandLine => {
                self.vim.replace_command_text(range, &replacement.text);
                self.history.stop_browsing();
                self.sync_search_input();
            }
            InputTarget::Document => {
                self.dismiss_stale_completion();
                // 補完の候補の位置がずれないのは、カーソルの位置への挿入だけ。
                let selection = self.view().selection();
                let appends = selection.is_empty()
                    && replacement.range == (selection.head..selection.head)
                    && cursor == replacement.text.len();
                self.take_search_jump();
                self.active_view_mut().seen_cursor = None;
                let bracket = ['}', ')', ']'].into_iter().find(|&bracket| {
                    typed && replacement.text == text && text.chars().eq(std::iter::once(bracket))
                });
                match bracket {
                    Some(bracket) => self
                        .editor()
                        .type_closing_bracket(replacement.range, bracket),
                    None => self.editor().replace_in_insert(
                        replacement.range,
                        &replacement.text,
                        cursor,
                    ),
                }
                self.sync_views(self.view().document_id());
                self.update_completion_after_input(if typed && appends {
                    CompletionInput::Typed(&replacement.text)
                } else {
                    CompletionInput::Replace
                });
            }
        }
    }

    /// 変換中の文字列を更新する（`setMarkedText:selectedRange:replacementRange:`）。
    /// `selected` は `text` 内のUTF-16の範囲。入力先の文字列は変更しない。
    pub fn ime_replace_and_mark_text(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
    ) {
        let selected = match selected {
            Some(selected) => {
                let start = utf16_offset_to_str_byte(text, selected.start);
                let end = utf16_offset_to_str_byte(text, selected.end).max(start);
                start..end
            }
            None => text.len()..text.len(),
        };
        self.set_preedit(range, text, selected);
    }

    fn set_preedit(&mut self, range: Option<Range<usize>>, text: &str, selected: Range<usize>) {
        if !self.accepts_text_input() {
            return;
        }
        if let Some(range) = &range
            && let Some(composition) = self.composition()
            && !self.with_virtual_text(|virtual_text| virtual_text.touches_marked(range))
        {
            // The input method moved the marked text elsewhere: the old preedit stays as ordinary
            // text, which leaves every virtual offset unchanged.
            let kept = composition.text.clone();
            self.ime_replace_text(None, &kept);
        }

        let replacement = match range {
            Some(range) => {
                self.with_virtual_text(|virtual_text| virtual_text.replacement(range, text))
            }
            None => Replacement {
                range: self.input_target_range(),
                text: text.to_string(),
                inserted_at: 0,
            },
        };
        if replacement.text.is_empty() {
            self.cancel_composition();
            return;
        }
        let selected =
            replacement.inserted_at + selected.start..replacement.inserted_at + selected.end;
        let composition =
            Composition::new(replacement.range, replacement.text).with_selected_range(selected);
        match self.input_target() {
            InputTarget::PickerQuery => {
                if let Some(picker) = &mut self.picker {
                    picker.composition = Some(composition);
                }
            }
            InputTarget::CommandLine => self.command_composition = Some(composition),
            InputTarget::Document => {
                let view = self.active_view_mut();
                view.seen_cursor = None;
                view.set_composition(composition);
                // 変換中のキーはIMEが使うため、候補を閉じて要求を取り消す（ADR-0057）。
                self.close_completion();
            }
        }
    }

    /// Updates the preedit at its current position; `selected_range` is in UTF-8 bytes of `text`.
    pub fn update_composition(&mut self, text: &str, selected_range: Range<usize>) {
        self.set_preedit(None, text, selected_range);
    }

    /// 入力先の文字列を変更せずに、変換中の文字列を破棄する。
    pub fn cancel_composition(&mut self) {
        match self.input_target() {
            InputTarget::PickerQuery => {
                if let Some(picker) = &mut self.picker {
                    picker.composition = None;
                }
            }
            InputTarget::CommandLine => self.command_composition = None,
            InputTarget::Document => {
                self.active_view_mut().clear_composition();
            }
        }
    }

    /// 打った文字で、変換中の文字列か選択範囲を置き換えて確定する。
    pub fn commit_text_input(&mut self, text: &str) {
        self.ime_replace_text(None, text);
    }

    /// 変換中の文字列か選択範囲を `text` で置き換える（`Cmd+V`）。打鍵と違い、閉じ括弧の
    /// インデントは調整しない。
    pub fn paste_text(&mut self, text: &str) {
        self.input_text(None, text, false);
    }
}
