use std::ops::Range;
use std::path::{Path, PathBuf};

use crate::composition::Composition;
use crate::file_io::{
    ExternalChange, FileFormat, FileIoError, FileMeta, check_external_change, load_utf8_file,
    save_file_atomic,
};
use crate::history::TextEdit;
use crate::position::{ByteOffset, Point};
use crate::selection::{Selection, SelectionGranularity};
use crate::vim::{
    EditorCommand, ExCommand, InsertPosition, KeyEvent, LastEdit, Motion, Operator, OperatorTarget,
    RepeatableAction, TextObject, VimMode, VimOutcome, VimState, VisualExtent,
};
use crate::{Document, DocumentId, EditorView, word};

mod ime;
#[cfg(test)]
mod tests;

/// Contents of the unnamed register.
#[derive(Debug, Clone)]
struct Register {
    /// For a linewise register: the lines joined by `\n`, without a trailing line break.
    text: String,
    linewise: bool,
}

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

/// Whether two paths name the same file, including a file that does not exist yet.
fn same_file(a: &Path, b: &Path) -> bool {
    let same = |resolve: fn(&Path) -> std::io::Result<PathBuf>| match (resolve(a), resolve(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    };
    same(|path| std::path::absolute(path)) || same(|path| path.canonicalize())
}

/// Pure-Rust editor session coordinating [`Document`], [`EditorView`], [`VimState`], and file I/O.
#[derive(Debug)]
pub struct EditorSession {
    document: Document,
    view: EditorView,
    vim: VimState,
    file: Option<FileMeta>,
    /// Directory given on the command line, kept until there is a file tree to open it in.
    working_directory: Option<PathBuf>,
    register: Option<Register>,
    /// IME preedit of the command line. The document's preedit lives on [`EditorView`].
    command_composition: Option<Composition>,
    status_message: Option<String>,
    external_conflict: bool,
    tab_width: usize,
    should_quit: bool,
}

impl EditorSession {
    pub fn new_empty() -> Self {
        Self::from_text("")
    }

    pub fn from_text(text: &str) -> Self {
        let document = Document::from_text(DocumentId(1), text);
        let view = EditorView::new(document.id());
        Self {
            document,
            view,
            vim: VimState::new(),
            file: None,
            working_directory: None,
            register: None,
            command_composition: None,
            status_message: None,
            external_conflict: false,
            tab_width: 4,
            should_quit: false,
        }
    }

    pub fn open_file(
        path: &Path,
        line_1based: Option<usize>,
        col_1based: Option<usize>,
    ) -> Result<Self, FileIoError> {
        let (text, meta) = load_utf8_file(path)?;
        let mut session = Self::from_text(&text);
        session.file = Some(meta);

        if let Some(line) = line_1based {
            let line_idx = line.saturating_sub(1);
            let col_idx = col_1based.unwrap_or(1).saturating_sub(1);
            let target = session.document.buffer().display_column_to_byte(
                line_idx,
                crate::DisplayColumn(col_idx),
                session.tab_width,
            );
            let clamped = session.clamp_normal_cursor(target);
            session.view.set_selection(Selection::cursor(clamped));
        }

        Ok(session)
    }

    /// Creates a new unsaved session bound to a non-existent file path (e.g., `gle new_file.rs`).
    pub fn new_for_path(path: &Path) -> Self {
        let mut session = Self::new_empty();
        session.file = Some(FileMeta {
            path: path.to_path_buf(),
            format: FileFormat::default(),
            fingerprint: crate::FileFingerprint::from_bytes(&[], None),
            existed_on_disk: false,
        });
        session.status_message = Some(format!("[New File] {}", path.display()));
        session
    }

    /// Creates an empty buffer for `gle <directory>`.
    pub fn new_in_directory(directory: &Path) -> Self {
        let mut session = Self::new_empty();
        session.working_directory = Some(directory.to_path_buf());
        session.status_message = Some(format!("[Directory] {}", directory.display()));
        session
    }

    pub fn document(&self) -> &Document {
        &self.document
    }

    pub fn view(&self) -> &EditorView {
        &self.view
    }

    pub fn vim(&self) -> &VimState {
        &self.vim
    }

    pub fn file(&self) -> Option<&FileMeta> {
        self.file.as_ref()
    }

    pub fn working_directory(&self) -> Option<&Path> {
        self.working_directory.as_deref()
    }

    pub fn status_message(&self) -> Option<&str> {
        self.status_message.as_deref()
    }

    pub fn has_external_conflict(&self) -> bool {
        self.external_conflict
    }

    pub fn should_quit(&self) -> bool {
        self.should_quit
    }

    pub fn tab_width(&self) -> usize {
        self.tab_width
    }

    pub fn on_focus_lost(&mut self) {
        self.vim.on_focus_lost();
    }

    /// Scrolls the viewport without moving the cursor (ADR-0006).
    pub fn scroll_by_lines(&mut self, delta: isize) {
        let line_count = self.document.buffer().line_count();
        self.view.scroll_by_lines(delta, line_count);
    }

    /// Scrolls so that the cursor is inside a viewport of `capacity` lines.
    pub fn ensure_cursor_visible(&mut self, capacity: usize) {
        let buf = self.document.buffer();
        let line = buf.byte_to_point(self.view.selection().head).line;
        self.view
            .ensure_line_visible(line, capacity, buf.line_count());
    }

    /// Returns whether the session may be closed. With unsaved changes it refuses and explains
    /// why in the status message.
    pub fn request_quit(&mut self) -> bool {
        if !self.document.is_dirty() {
            return true;
        }
        // The command line would hide the warning.
        self.vim.cancel_command_line();
        self.command_composition = None;
        self.status_message =
            Some("Unsaved changes (:w to save, :q! to quit without saving)".to_string());
        false
    }

    /// Checks for external disk changes (called on window focus gain, ADR-0007).
    pub fn check_external_change(&mut self) {
        let Some(meta) = self.file.clone() else {
            return;
        };
        match check_external_change(&meta.path, &meta.fingerprint) {
            Ok(ExternalChange::Unchanged) => self.external_conflict = false,
            Ok(ExternalChange::MetadataOnly(new_fp)) => {
                if let Some(file) = &mut self.file {
                    file.fingerprint = new_fp;
                    file.existed_on_disk = true;
                }
                self.external_conflict = false;
            }
            Ok(ExternalChange::ContentChanged(_)) => {
                if self.document.is_dirty() {
                    self.external_conflict = true;
                    self.status_message =
                        Some("File changed on disk (:e! to reload, :w! to overwrite)".to_string());
                } else if self.reload_from_disk(true).is_ok() {
                    self.status_message = Some("Reloaded from disk".to_string());
                } else {
                    self.external_conflict = true;
                }
            }
            Ok(ExternalChange::Missing) => {
                if meta.existed_on_disk {
                    self.external_conflict = true;
                    self.status_message =
                        Some("File deleted on disk (:w! to recreate)".to_string());
                }
            }
            Err(err) => {
                self.status_message = Some(format!("External check failed: {err}"));
            }
        }
    }

    pub fn reload_from_disk(&mut self, force: bool) -> Result<(), FileIoError> {
        let Some(meta) = self.file.clone() else {
            self.status_message = Some("No file associated with buffer".to_string());
            return Ok(());
        };
        if !force && self.document.is_dirty() {
            self.status_message =
                Some("Unsaved changes exist (use :e! to discard and reload)".to_string());
            return Ok(());
        }

        let prev_point = self
            .document
            .buffer()
            .byte_to_point(self.view.selection().head);
        let (text, new_meta) = match load_utf8_file(&meta.path) {
            Ok(loaded) => loaded,
            Err(err) => {
                self.status_message = Some(format!("Reload failed: {err}"));
                return Err(err);
            }
        };
        self.document.reload_from_text(&text);
        self.file = Some(new_meta);
        self.external_conflict = false;
        self.view.clear_composition();

        let restored = self.document.buffer().point_to_byte(prev_point);
        let clamped = self.clamp_cursor_for_mode(restored);
        self.view.set_selection(Selection::cursor(clamped));
        self.view.clamp_scroll(self.document.buffer().line_count());
        // Insert mode continues, so keep grouping what is typed into one undo unit.
        if self.vim.mode() == VimMode::Insert {
            self.document.begin_transaction(self.view.selection());
        }
        self.status_message = Some(format!("Reloaded {}", meta.path.display()));
        Ok(())
    }

    pub fn save(&mut self, force: bool) -> Result<(), FileIoError> {
        let Some(meta) = self.file.clone() else {
            self.status_message = Some("No file name".to_string());
            return Ok(());
        };
        let expected = meta.existed_on_disk.then_some(&meta.fingerprint);

        match save_file_atomic(
            &meta.path,
            self.document.buffer(),
            meta.format,
            expected,
            force,
        ) {
            Ok(updated_meta) => {
                self.finish_save(updated_meta);
                Ok(())
            }
            Err(FileIoError::ExternalConflict) => {
                self.external_conflict = true;
                let message = if meta.existed_on_disk && !meta.path.exists() {
                    "File deleted on disk; save aborted (:w! to recreate)"
                } else {
                    "File changed on disk; save aborted (:w! to overwrite, :e! to reload)"
                };
                self.status_message = Some(message.to_string());
                Err(FileIoError::ExternalConflict)
            }
            Err(err) => {
                self.status_message = Some(format!("Save failed: {err}"));
                Err(err)
            }
        }
    }

    /// `:w <path>`. An unnamed buffer takes the path as its name. A named buffer writes a copy
    /// there and goes on editing its own file.
    pub fn save_as(&mut self, path: &Path, force: bool) -> Result<(), FileIoError> {
        // `join` keeps an absolute `path` as it is.
        let path = match &self.working_directory {
            Some(directory) => directory.join(path),
            None => path.to_path_buf(),
        };
        let own = self
            .file
            .as_ref()
            .map(|meta| (meta.path.clone(), meta.format));
        if let Some((own_path, _)) = &own
            && same_file(own_path, &path)
        {
            return self.save(force);
        }
        let format = own
            .as_ref()
            .map_or_else(FileFormat::default, |&(_, format)| format);

        match save_file_atomic(&path, self.document.buffer(), format, None, force) {
            Ok(meta) => {
                match own {
                    Some((own_path, _)) => {
                        self.status_message = Some(format!(
                            "Written {} (still editing {})",
                            path.display(),
                            own_path.display()
                        ));
                    }
                    None => self.finish_save(meta),
                }
                Ok(())
            }
            Err(FileIoError::ExternalConflict) => {
                self.status_message =
                    Some(format!("{} exists (add ! to overwrite)", path.display()));
                Err(FileIoError::ExternalConflict)
            }
            Err(err) => {
                self.status_message = Some(format!("Save failed: {err}"));
                Err(err)
            }
        }
    }

    /// Records that the buffer now matches the file `meta` describes.
    fn finish_save(&mut self, meta: FileMeta) {
        // Edits of the open Insert transaction were written too. Commit it so the saved state is a
        // history node, and open the next one because Insert mode continues.
        if self.document.history().has_uncommitted_edits() {
            self.document.commit_transaction(self.view.selection());
            if self.vim.mode() == VimMode::Insert {
                self.document.begin_transaction(self.view.selection());
            }
        }
        self.document.mark_saved();
        self.external_conflict = false;
        self.status_message = Some(format!("Written {}", meta.path.display()));
        self.file = Some(meta);
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> VimOutcome {
        let has_comp = self.composition().is_some();
        let outcome = self.vim.handle_key(key, has_comp);
        if let VimOutcome::Command(cmd) = &outcome {
            self.execute_command(cmd.clone());
        }
        outcome
    }

    fn execute_command(&mut self, cmd: EditorCommand) {
        self.status_message = None;
        match cmd {
            EditorCommand::Move { motion, count } => self.execute_move(motion, count),
            EditorCommand::ApplyOperator {
                operator,
                target,
                count,
            } => {
                if !self.execute_operator(operator, target, count) && operator != Operator::Yank {
                    self.vim.abort_edit();
                }
            }
            EditorCommand::ApplyVisualOperator { operator } => {
                self.execute_visual_operator(operator)
            }
            EditorCommand::DeleteChar { count } => {
                if !self.execute_delete_char(count) {
                    self.vim.abort_edit();
                }
            }
            EditorCommand::Paste { before, count } => {
                if !self.execute_paste(before, count) {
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
                        self.status_message = Some("Already at oldest change".to_string());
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
                        self.status_message = Some("Already at newest change".to_string());
                        break;
                    }
                }
            }
            EditorCommand::RepeatLastEdit(last_edit) => self.execute_repeat_last_edit(last_edit),
            EditorCommand::EnterInsert(pos) => self.execute_enter_insert(pos),
            EditorCommand::ExitInsert => {
                self.view.clear_composition();
                let cursor = self.cursor_after_leaving_insert(self.view.selection().head);
                let final_sel = Selection::cursor(cursor);
                self.document.commit_transaction(final_sel);
                self.view.set_selection(final_sel);
                self.view.set_goal_column(None);
            }
            EditorCommand::EnterVisual(granularity) => {
                self.view.set_granularity(granularity);
                let head = self.view.selection().head;
                if matches!(self.vim.mode(), VimMode::Visual { .. })
                    && self.view.selection().is_empty()
                {
                    self.view.set_selection(Selection::new(head, head));
                }
            }
            EditorCommand::ExitVisual => {
                let head = self.clamp_normal_cursor(self.view.selection().head);
                self.view.set_granularity(SelectionGranularity::Char);
                self.view.set_selection(Selection::cursor(head));
            }
            EditorCommand::EnterCommand | EditorCommand::ExitCommand => {
                self.cancel_composition();
            }
            EditorCommand::ExecuteExCommand(ex) => {
                self.command_composition = None;
                self.execute_ex_command(ex);
            }
            EditorCommand::InsertBackspace => self.execute_insert_backspace(),
            EditorCommand::InsertNewline => self.commit_text_input("\n"),
            EditorCommand::InsertTab => self.commit_text_input("\t"),
        }
    }

    fn execute_ex_command(&mut self, ex: ExCommand) {
        match ex {
            ExCommand::Write { force, path } => {
                // The failure is reported in the status message.
                let _ = self.write(path.as_deref(), force);
            }
            ExCommand::Quit { force } => {
                if force || self.request_quit() {
                    self.should_quit = true;
                }
            }
            ExCommand::WriteAndQuit { force, path } => {
                if self.write(path.as_deref(), force).is_ok() && !self.document.is_dirty() {
                    self.should_quit = true;
                }
            }
            ExCommand::Reload { force } => {
                // The failure is reported in the status message.
                let _ = self.reload_from_disk(force);
            }
            ExCommand::Unknown(cmd) => {
                self.status_message = Some(format!("Unknown command: :{cmd}"));
            }
        }
    }

    fn write(&mut self, path: Option<&str>, force: bool) -> Result<(), FileIoError> {
        match path {
            Some(path) => self.save_as(Path::new(path), force),
            None => self.save(force),
        }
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
                let line_end = self
                    .document
                    .buffer()
                    .line_end_byte(line)
                    .unwrap_or(ByteOffset::ZERO);
                let next = ByteOffset(line_end.0 + 1);
                let sel_after = Selection::cursor(next);
                self.document
                    .apply_edit(TextEdit::insert(line_end, "\n"), sel_before, sel_after);
                self.view.set_selection(sel_after);
            }
            InsertPosition::NewLineAbove => {
                let line_start = self
                    .document
                    .buffer()
                    .line_start_byte(line)
                    .unwrap_or(ByteOffset::ZERO);
                let sel_after = Selection::cursor(line_start);
                self.document
                    .apply_edit(TextEdit::insert(line_start, "\n"), sel_before, sel_after);
                self.view.set_selection(sel_after);
            }
        }
        self.view.set_goal_column(None);
    }

    /// Replaces `range` with `text` as Insert-mode input, leaving the cursor `cursor` bytes into
    /// `text`.
    fn replace_in_insert(&mut self, range: Range<ByteOffset>, text: &str, cursor: usize) {
        let buf = self.document.buffer();
        let start = buf.floor_char_boundary(range.start);
        let end = buf.floor_char_boundary(range.end).max(start);
        let sel_before = self.view.selection();
        if start < end && end == sel_before.head {
            let erased = buf.slice_to_string(start..end);
            self.vim.record_insert_deletion(&erased);
        }
        self.vim.record_inserted_text(text);

        let sel_after = Selection::cursor(ByteOffset(start.0 + cursor));
        self.document
            .apply_edit(TextEdit::new(start..end, text), sel_before, sel_after);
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
                .byte_to_display_column(head, self.tab_width);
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
        let sel_before = self.view.selection();
        let standalone = !self.document.history().has_open_transaction();
        if standalone {
            self.document.begin_transaction(sel_before);
        }
        self.document.apply_edit(edit, sel_before, sel_before);
        let sel_after = Selection::cursor(cursor(self));
        self.view.set_selection(sel_after);
        if standalone {
            self.document.commit_transaction(sel_after);
        }
        self.view.set_goal_column(None);
    }

    /// Returns `false` when the motion or text object of `target` does not exist.
    fn execute_operator(
        &mut self,
        operator: Operator,
        target: OperatorTarget,
        count: usize,
    ) -> bool {
        let cursor = self.view.selection().head;
        let Some(range) = self.resolve_operator_range(operator, cursor, target, count) else {
            return false;
        };
        self.apply_operator(operator, range);
        true
    }

    /// `Change` leaves the transaction open for the text typed afterwards.
    fn apply_operator(&mut self, operator: Operator, range: OperatorRange) {
        match operator {
            Operator::Yank => self.store_register(&range),
            Operator::Delete => match range {
                OperatorRange::Chars(ref bytes) if !bytes.is_empty() => {
                    self.store_register(&range);
                    let start = bytes.start;
                    self.edit_and_place_cursor(TextEdit::delete(bytes.clone()), |session| {
                        session.clamp_normal_cursor(start)
                    });
                }
                OperatorRange::Chars(_) => {}
                OperatorRange::Lines { first, last } => {
                    let bytes = self.line_delete_range(first, last);
                    if bytes.is_empty() {
                        return;
                    }
                    self.store_register(&range);
                    self.edit_and_place_cursor(TextEdit::delete(bytes), |session| {
                        session.cursor_on_line(first)
                    });
                }
            },
            Operator::Change => {
                self.store_register(&range);
                let bytes = match range {
                    OperatorRange::Chars(bytes) => bytes,
                    // Keep the last line break so that typing stays on its own line.
                    OperatorRange::Lines { first, last } => self.line_content_range(first, last),
                };
                let sel_before = self.view.selection();
                let sel_after = Selection::cursor(bytes.start);
                self.document.begin_transaction(sel_before);
                self.document
                    .apply_edit(TextEdit::delete(bytes), sel_before, sel_after);
                self.view.set_selection(sel_after);
                self.view.set_goal_column(None);
            }
        }
    }

    fn store_register(&mut self, range: &OperatorRange) {
        self.register = match range {
            OperatorRange::Chars(bytes) if bytes.is_empty() => return,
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
        };
    }

    fn execute_visual_operator(&mut self, operator: Operator) {
        let selection = self.view.selection();
        let range = self.visual_range(selection, self.view.granularity());
        let extent = self.extent_of(&range);
        self.vim.record_visual_edit(operator, extent);
        self.view.set_granularity(SelectionGranularity::Char);

        if operator == Operator::Yank {
            let start = match range {
                OperatorRange::Chars(ref bytes) => bytes.start,
                OperatorRange::Lines { first, .. } => self.line_start(first),
            };
            self.store_register(&range);
            let cursor = self.clamp_normal_cursor(start);
            self.view.set_selection(Selection::cursor(cursor));
        } else {
            self.apply_operator(operator, range);
        }
        self.view.set_goal_column(None);
    }

    /// Returns `false` when there is nothing to delete under the cursor.
    fn execute_delete_char(&mut self, count: usize) -> bool {
        let start = self.view.selection().head;
        let line = self.document.buffer().byte_to_point(start).line;
        let line_end = self.line_end(line);
        if start >= line_end {
            return false;
        }
        let end = self.advance_graphemes(start, count, line_end);
        self.store_register(&OperatorRange::Chars(start..end));
        self.edit_and_place_cursor(TextEdit::delete(start..end), |session| {
            session.clamp_normal_cursor(start)
        });
        true
    }

    /// Returns `false` when the register is empty.
    fn execute_paste(&mut self, before: bool, count: usize) -> bool {
        let Some(register) = self.register.clone() else {
            return false;
        };
        let head = self.view.selection().head;
        let line = self.document.buffer().byte_to_point(head).line;

        if register.linewise {
            let eol = self.line_break_near(line);
            let lines = register.text.replace('\n', eol);
            let body = vec![lines.as_str(); count.max(1)].join(eol);
            // Inserting at the end of the current line also works on the last line, which has no
            // line break of its own.
            let (at, payload, first_pasted_line) = if before {
                (self.line_start(line), format!("{body}{eol}"), line)
            } else {
                (self.line_end(line), format!("{eol}{body}"), line + 1)
            };
            self.edit_and_place_cursor(TextEdit::insert(at, payload), |session| {
                session.cursor_on_line(first_pasted_line)
            });
        } else {
            let text = register.text.repeat(count.max(1));
            let at = if before || head >= self.line_end(line) {
                head
            } else {
                self.document.buffer().next_grapheme_boundary(head)
            };
            let end = ByteOffset(at.0 + text.len());
            self.edit_and_place_cursor(TextEdit::insert(at, text), |session| {
                let last = session.document.buffer().prev_grapheme_boundary(end);
                session.clamp_normal_cursor(last)
            });
        }
        true
    }

    fn execute_repeat_last_edit(&mut self, last_edit: LastEdit) {
        let sel_before = self.view.selection();
        self.document.begin_transaction(sel_before);
        match last_edit.action {
            RepeatableAction::DeleteChar { count } => {
                self.execute_delete_char(count);
            }
            RepeatableAction::Paste { before, count } => {
                self.execute_paste(before, count);
            }
            RepeatableAction::Operator {
                operator,
                target,
                count,
            } => {
                let range = self.resolve_operator_range(operator, sel_before.head, target, count);
                if let Some(range) = range {
                    self.repeat_operator(operator, range, &last_edit);
                }
            }
            RepeatableAction::Visual { operator, extent } => {
                let range = self.range_for_extent(sel_before.head, extent);
                self.repeat_operator(operator, range, &last_edit);
            }
            RepeatableAction::Insert { position } => {
                self.execute_enter_insert(position);
                self.replay_insert(&last_edit);
            }
        }
        let final_sel = self.view.selection();
        self.document.commit_transaction(final_sel);
    }

    fn repeat_operator(&mut self, operator: Operator, range: OperatorRange, last_edit: &LastEdit) {
        self.apply_operator(operator, range);
        if operator == Operator::Change {
            self.replay_insert(last_edit);
        }
    }

    /// Replays what was typed during the recorded Insert session, including leaving it.
    fn replay_insert(&mut self, last_edit: &LastEdit) {
        for _ in 0..last_edit.deleted_before {
            self.execute_insert_backspace();
        }
        let head = self.view.selection().head;
        let text = &last_edit.inserted_text;
        self.replace_in_insert(head..head, text, text.len());
        let cursor = self.cursor_after_leaving_insert(self.view.selection().head);
        self.view.set_selection(Selection::cursor(cursor));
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
                .unwrap_or_else(|| buf.byte_to_display_column(from, self.tab_width))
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
                buf.display_column_to_byte(target_line, goal_column(), self.tab_width)
            }
            Motion::Up => {
                if point.line == 0 {
                    return None;
                }
                let target_line = point.line.saturating_sub(count);
                buf.display_column_to_byte(target_line, goal_column(), self.tab_width)
            }
            Motion::LineStart => self.line_start(point.line),
            Motion::FirstNonBlank => self.first_non_blank_on_line(point.line),
            Motion::LineEnd => self.line_end(point.line),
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
            OperatorTarget::TextObject(obj) => {
                let around = matches!(obj, TextObject::AroundWord);
                word::word_object(buf, cursor, around, count).map(OperatorRange::Chars)
            }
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
        if start <= self.first_non_blank_on_line(first) {
            OperatorRange::Lines { first, last }
        } else {
            OperatorRange::Chars(start..self.line_end(last))
        }
    }

    fn visual_range(&self, sel: Selection, granularity: SelectionGranularity) -> OperatorRange {
        let buf = self.document.buffer();
        match granularity {
            SelectionGranularity::Char => {
                let start = sel.start();
                let end_inclusive = sel.end();
                let line_end = self.line_end(buf.byte_to_point(end_inclusive).line);
                let end = if end_inclusive < line_end {
                    buf.next_grapheme_boundary(end_inclusive)
                } else {
                    end_inclusive
                };
                OperatorRange::Chars(start..end)
            }
            SelectionGranularity::Line => OperatorRange::Lines {
                first: buf.byte_to_point(sel.start()).line,
                last: buf.byte_to_point(sel.end()).line,
            },
        }
    }

    fn extent_of(&self, range: &OperatorRange) -> VisualExtent {
        match range {
            &OperatorRange::Lines { first, last } => VisualExtent::Lines(last - first + 1),
            OperatorRange::Chars(bytes) => {
                let buf = self.document.buffer();
                let first = buf.byte_to_point(bytes.start).line;
                let last = buf.byte_to_point(bytes.end).line;
                let from = if first == last {
                    bytes.start
                } else {
                    self.line_start(last)
                };
                let mut graphemes = 0;
                let mut cur = from;
                while cur < bytes.end {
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
                let end = self.advance_graphemes(from, graphemes, self.line_end(end_line));
                OperatorRange::Chars(cursor..end.max(cursor))
            }
        }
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
            None => self
                .file
                .as_ref()
                .map_or("\n", |file| file.format.line_ending.as_str()),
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
        let buf = self.document.buffer();
        let line_start = buf.line_start_byte(line).unwrap_or(ByteOffset::ZERO);
        let Some(text) = buf.line_text(line) else {
            return line_start;
        };
        for (idx, ch) in text.char_indices() {
            if ch != ' ' && ch != '\t' {
                return ByteOffset(line_start.0 + idx);
            }
        }
        line_start
    }

    fn clamp_cursor_for_mode(&self, offset: ByteOffset) -> ByteOffset {
        match self.vim.mode() {
            VimMode::Insert | VimMode::Command => {
                self.document.buffer().clamp_to_grapheme_boundary(offset)
            }
            VimMode::Normal | VimMode::Visual { .. } => self.clamp_normal_cursor(offset),
        }
    }

    /// Clamps a cursor to a valid Normal-mode position (never past the last grapheme on a line).
    pub fn clamp_normal_cursor(&self, offset: ByteOffset) -> ByteOffset {
        let buf = self.document.buffer();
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
