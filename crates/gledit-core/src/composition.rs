use std::ops::Range;

use crate::position::ByteOffset;

/// Uncommitted IME preedit text held outside [`crate::Document`].
///
/// Keeping composing text here ensures canceling IME never mutates the document buffer,
/// edit history, dirty state, or [`crate::DocumentRevision`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Composition {
    /// Range in the document that will be replaced once the composition commits.
    pub replace_range: Range<ByteOffset>,
    /// Current uncommitted preedit string (e.g. `"にほんご"`).
    pub text: String,
    /// Selected UTF-8 byte range within `text` reported by the IME.
    pub selected_range: Range<usize>,
}

impl Composition {
    pub fn new(replace_range: Range<ByteOffset>, text: impl Into<String>) -> Self {
        let text = text.into();
        let end = text.len();
        Self {
            replace_range,
            text,
            selected_range: end..end,
        }
    }

    pub fn with_selected_range(mut self, range: Range<usize>) -> Self {
        let start = floor_str_boundary(&self.text, range.start);
        let end = floor_str_boundary(&self.text, range.end).max(start);
        self.selected_range = start..end;
        self
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }
}

fn floor_str_boundary(s: &str, idx: usize) -> usize {
    let mut pos = idx.min(s.len());
    while pos > 0 && !s.is_char_boundary(pos) {
        pos -= 1;
    }
    pos
}
