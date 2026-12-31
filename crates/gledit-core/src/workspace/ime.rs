//! Text input from the OS input method (ADR-0005, ADR-0006).
//!
//! The text being edited is the document, or the command line in Command mode. All UTF-16 ranges
//! refer to that text with the uncommitted preedit spliced in (see [`VirtualText`]).

use std::ops::Range;

use super::Workspace;
use crate::buffer::TextBuffer;
use crate::composition::Composition;
use crate::position::ByteOffset;
use crate::selection::Selection;
use crate::vim::VimMode;
use crate::virtual_text::{Replacement, VirtualText, utf16_offset_to_str_byte};

impl Workspace {
    /// Active preedit: of the command line in Command mode, of the document otherwise.
    pub fn composition(&self) -> Option<&Composition> {
        if self.vim.mode() == VimMode::Command {
            self.command_composition.as_ref()
        } else {
            self.view().composition()
        }
    }

    /// Command line as displayed, including the uncommitted preedit.
    pub fn command_line_text(&self) -> String {
        self.with_virtual_text(|text| text.text_for_utf16_range(0..text.utf16_len()).0)
    }

    fn with_virtual_text<R>(&self, f: impl FnOnce(VirtualText<'_>) -> R) -> R {
        if self.vim.mode() == VimMode::Command {
            let command_line = TextBuffer::from_text(self.vim.command_buffer());
            f(VirtualText::new(
                &command_line,
                self.command_composition.as_ref(),
            ))
        } else {
            f(VirtualText::new(
                self.document().buffer(),
                self.view().composition(),
            ))
        }
    }

    /// Range that input without an explicit range replaces.
    fn input_target_range(&self) -> Range<ByteOffset> {
        if let Some(composition) = self.composition() {
            composition.replace_range.clone()
        } else if self.vim.mode() == VimMode::Command {
            let end = ByteOffset(self.vim.command_buffer().len());
            end..end
        } else {
            self.view().selection().byte_range()
        }
    }

    pub fn ime_text_len_utf16(&self) -> usize {
        self.with_virtual_text(|text| text.utf16_len())
    }

    /// Text in a UTF-16 range and the range actually returned. `None` when input is disabled.
    pub fn ime_text_for_range(&self, range: Range<usize>) -> Option<(String, Range<usize>)> {
        self.vim
            .accepts_text_input()
            .then(|| self.with_virtual_text(|text| text.text_for_utf16_range(range)))
    }

    /// Selected UTF-16 range and whether it is reversed.
    pub fn ime_selected_range(&self) -> (Range<usize>, bool) {
        let selection = if self.vim.mode() == VimMode::Command {
            Selection::cursor(ByteOffset(self.vim.command_buffer().len()))
        } else {
            self.view().selection()
        };
        self.with_virtual_text(|text| text.selected_utf16_range(selection))
    }

    pub fn ime_marked_range(&self) -> Option<Range<usize>> {
        self.with_virtual_text(|text| text.marked_utf16_range())
    }

    /// `(line, byte column in the rendered line)` of a UTF-16 offset. In Command mode the line is
    /// always 0 and the column is a byte offset into [`Self::command_line_text`].
    pub fn ime_line_column(&self, offset: usize) -> (usize, usize) {
        self.with_virtual_text(|text| text.utf16_to_line_column(offset))
    }

    /// Commits `text` (`insertText:replacementRange:`), ending any composition. Without a range it
    /// replaces the preedit, or the selection when there is none.
    pub fn ime_replace_text(&mut self, range: Option<Range<usize>>, text: &str) {
        if !self.vim.accepts_text_input() {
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
        if self.vim.mode() == VimMode::Command {
            let range = replacement.range.start.0..replacement.range.end.0;
            self.vim.replace_command_text(range, &replacement.text);
        } else {
            self.editor()
                .replace_in_insert(replacement.range, &replacement.text, cursor);
            self.sync_views(self.view().document_id());
        }
    }

    /// Updates the preedit (`setMarkedText:selectedRange:replacementRange:`). `selected` is a
    /// UTF-16 range within `text`. Neither the document nor the command line changes.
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
        if !self.vim.accepts_text_input() {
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
        if self.vim.mode() == VimMode::Command {
            self.command_composition = Some(composition);
        } else {
            self.active_view_mut().set_composition(composition);
        }
    }

    /// Updates the preedit at its current position; `selected_range` is in UTF-8 bytes of `text`.
    pub fn update_composition(&mut self, text: &str, selected_range: Range<usize>) {
        self.set_preedit(None, text, selected_range);
    }

    /// Cancels active IME composition without modifying the document or command line.
    pub fn cancel_composition(&mut self) {
        self.active_view_mut().clear_composition();
        self.command_composition = None;
    }

    /// Commits text at the preedit or selection (typed characters and paste).
    pub fn commit_text_input(&mut self, text: &str) {
        self.ime_replace_text(None, text);
    }
}
