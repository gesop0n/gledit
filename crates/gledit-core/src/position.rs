/// UTF-8 byte offset from the start of a document.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct ByteOffset(pub usize);

impl ByteOffset {
    pub const ZERO: Self = Self(0);

    pub const fn new(offset: usize) -> Self {
        Self(offset)
    }
}

/// UTF-16 code unit offset from the start of a document (used by GPUI IME and LSP).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Utf16Offset(pub usize);

impl Utf16Offset {
    pub const ZERO: Self = Self(0);

    pub const fn new(offset: usize) -> Self {
        Self(offset)
    }
}

/// 0-based logical line and UTF-8 byte column within that line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Point {
    pub line: usize,
    pub byte_col: usize,
}

impl Point {
    pub const ZERO: Self = Self {
        line: 0,
        byte_col: 0,
    };

    pub const fn new(line: usize, byte_col: usize) -> Self {
        Self { line, byte_col }
    }
}

/// 0-based visual column on a line, accounting for tab expansion and Unicode display width.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct DisplayColumn(pub usize);

impl DisplayColumn {
    pub const ZERO: Self = Self(0);

    pub const fn new(column: usize) -> Self {
        Self(column)
    }
}
