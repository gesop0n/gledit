use std::ops::Range;

use crate::position::ByteOffset;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SelectionGranularity {
    #[default]
    Char,
    Line,
}

/// Directed selection range defined by an anchor (start) and head (active cursor).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Selection {
    pub anchor: ByteOffset,
    pub head: ByteOffset,
}

impl Selection {
    pub const fn cursor(offset: ByteOffset) -> Self {
        Self {
            anchor: offset,
            head: offset,
        }
    }

    pub const fn new(anchor: ByteOffset, head: ByteOffset) -> Self {
        Self { anchor, head }
    }

    pub const fn is_empty(&self) -> bool {
        self.anchor.0 == self.head.0
    }

    pub const fn is_reversed(&self) -> bool {
        self.head.0 < self.anchor.0
    }

    pub fn start(&self) -> ByteOffset {
        self.anchor.min(self.head)
    }

    pub fn end(&self) -> ByteOffset {
        self.anchor.max(self.head)
    }

    pub fn byte_range(&self) -> Range<ByteOffset> {
        self.start()..self.end()
    }

    pub fn clamp(&self, max_len: ByteOffset) -> Self {
        Self {
            anchor: self.anchor.min(max_len),
            head: self.head.min(max_len),
        }
    }
}
