use std::borrow::Cow;
use std::ops::Range;

use crop::{Rope, RopeSlice};
use unicode_width::UnicodeWidthStr;

use crate::position::{ByteOffset, DisplayColumn, Point, Utf16Offset};

/// Text buffer backed by a UTF-8 B-tree rope (`crop::Rope`).
///
/// The backing implementation is encapsulated so callers never depend on contiguous memory
/// (`&str`) or `crop` types directly.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TextBuffer {
    rope: Rope,
}

/// Cheap O(1) read-only snapshot of a [`TextBuffer`] suitable for background threads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextSnapshot {
    inner: TextBuffer,
}

impl TextSnapshot {
    pub fn byte_len(&self) -> ByteOffset {
        self.inner.byte_len()
    }

    pub fn utf16_len(&self) -> Utf16Offset {
        self.inner.utf16_len()
    }

    pub fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }

    pub fn line_count(&self) -> usize {
        self.inner.line_count()
    }

    pub fn line_text(&self, line: usize) -> Option<Cow<'_, str>> {
        self.inner.line_text(line)
    }

    pub fn chunks(&self) -> impl Iterator<Item = &str> {
        self.inner.chunks()
    }

    pub fn byte_to_utf16(&self, offset: ByteOffset) -> Utf16Offset {
        self.inner.byte_to_utf16(offset)
    }

    pub fn utf16_to_byte(&self, offset: Utf16Offset) -> ByteOffset {
        self.inner.utf16_to_byte(offset)
    }

    pub fn byte_to_point(&self, offset: ByteOffset) -> Point {
        self.inner.byte_to_point(offset)
    }

    pub fn point_to_byte(&self, point: Point) -> ByteOffset {
        self.inner.point_to_byte(point)
    }

    pub fn slice_to_string(&self, range: Range<ByteOffset>) -> String {
        self.inner.slice_to_string(range)
    }

    pub(crate) fn buffer(&self) -> &TextBuffer {
        &self.inner
    }
}

impl TextBuffer {
    pub fn new() -> Self {
        Self { rope: Rope::new() }
    }

    pub fn from_text(text: &str) -> Self {
        Self {
            rope: Rope::from(text),
        }
    }

    /// Creates an explicit O(1) read-only snapshot sharing underlying chunks via `Arc`.
    pub fn snapshot(&self) -> TextSnapshot {
        TextSnapshot {
            inner: self.clone(),
        }
    }

    pub fn byte_len(&self) -> ByteOffset {
        ByteOffset(self.rope.byte_len())
    }

    pub fn utf16_len(&self) -> Utf16Offset {
        Utf16Offset(self.rope.utf16_len())
    }

    pub fn is_empty(&self) -> bool {
        self.rope.is_empty()
    }

    /// Number of logical lines in the buffer. Always at least 1.
    ///
    /// Unlike `crop::Rope::line_len`, an empty buffer has 1 line (`""`), and a trailing
    /// newline adds a trailing empty line (e.g., `"a\n"` has 2 lines: `"a"` and `""`).
    pub fn line_count(&self) -> usize {
        self.rope.line_of_byte(self.rope.byte_len()) + 1
    }

    pub fn line_start_byte(&self, line: usize) -> Option<ByteOffset> {
        if line >= self.line_count() {
            return None;
        }
        if line == self.rope.line_len() {
            return Some(ByteOffset(self.rope.byte_len()));
        }
        Some(ByteOffset(self.rope.byte_of_line(line)))
    }

    /// Byte offset at the end of `line`'s content (excluding any trailing `\n` or `\r\n`).
    pub fn line_end_byte(&self, line: usize) -> Option<ByteOffset> {
        let start = self.line_start_byte(line)?;
        if line == self.rope.line_len() {
            return Some(start);
        }
        let len = self.rope.line(line).byte_len();
        Some(ByteOffset(start.0 + len))
    }

    /// Byte offset immediately after `line`'s line break (or EOF on the last line).
    fn line_raw_end_byte(&self, line: usize) -> Option<ByteOffset> {
        if line >= self.line_count() {
            return None;
        }
        if line + 1 < self.line_count() {
            self.line_start_byte(line + 1)
        } else {
            Some(self.byte_len())
        }
    }

    /// Returns the content of `line` without its trailing line break (`\n` or `\r\n`).
    pub fn line_text(&self, line: usize) -> Option<Cow<'_, str>> {
        if line >= self.line_count() {
            return None;
        }
        if line == self.rope.line_len() {
            return Some(Cow::Borrowed(""));
        }
        Some(slice_to_cow(self.rope.line(line)))
    }

    pub fn chunks(&self) -> impl Iterator<Item = &str> {
        self.rope.chunks()
    }

    /// `range` の本文を分割して返す。両端は文書内の文字の境界にそろえる。
    pub(crate) fn chunks_in(&self, range: Range<usize>) -> impl Iterator<Item = &str> {
        let start = self.floor_char_boundary(ByteOffset(range.start)).0;
        let end = self.floor_char_boundary(ByteOffset(range.end)).0.max(start);
        self.rope.byte_slice(start..end).chunks()
    }

    /// `range` のバイトを順に返す。両端は文書内の文字の境界でなければならない。
    pub(crate) fn bytes(
        &self,
        range: Range<ByteOffset>,
    ) -> impl DoubleEndedIterator<Item = u8> + '_ {
        self.rope.byte_slice(range.start.0..range.end.0).bytes()
    }

    /// 改行を含む行を先頭から順に返す。末尾の改行の後ろの空の行は含まない。
    pub(crate) fn raw_lines(&self) -> impl Iterator<Item = Cow<'_, str>> {
        self.rope.raw_lines().map(slice_to_cow)
    }

    /// `line` の先頭の非空白文字の位置。空白だけの行と存在しない行では行頭。
    pub(crate) fn first_non_blank(&self, line: usize) -> ByteOffset {
        let start = self.line_start_byte(line).unwrap_or(ByteOffset::ZERO);
        let indent = self
            .line_text(line)
            .and_then(|text| text.find(|ch| ch != ' ' && ch != '\t'));
        ByteOffset(start.0 + indent.unwrap_or(0))
    }

    /// Grapheme clusters of `line` (without its line break), each with its start offset.
    pub fn line_graphemes(&self, line: usize) -> impl Iterator<Item = (ByteOffset, Cow<'_, str>)> {
        let start = self.line_start_byte(line).unwrap_or(self.byte_len());
        let end = self.line_end_byte(line).unwrap_or(start);
        let mut offset = start;
        self.rope
            .byte_slice(start.0..end.0)
            .graphemes()
            .map(move |grapheme| {
                let at = offset;
                offset.0 += grapheme.len();
                (at, grapheme)
            })
    }

    pub fn slice_to_string(&self, range: Range<ByteOffset>) -> String {
        let start = self.floor_char_boundary(range.start);
        let end = self.floor_char_boundary(range.end).max(start);
        let slice = self.rope.byte_slice(start.0..end.0);
        let mut out = String::with_capacity(slice.byte_len());
        for chunk in slice.chunks() {
            out.push_str(chunk);
        }
        out
    }

    pub fn insert(&mut self, offset: ByteOffset, text: &str) {
        let pos = self.floor_char_boundary(offset);
        self.rope.insert(pos.0, text);
    }

    pub fn delete(&mut self, range: Range<ByteOffset>) {
        let start = self.floor_char_boundary(range.start);
        let end = self.floor_char_boundary(range.end).max(start);
        if start < end {
            self.rope.delete(start.0..end.0);
        }
    }

    pub fn replace(&mut self, range: Range<ByteOffset>, text: &str) {
        let start = self.floor_char_boundary(range.start);
        let end = self.floor_char_boundary(range.end).max(start);
        self.rope.replace(start.0..end.0, text);
    }

    /// Clamps `offset` to EOF and snaps down to the nearest valid UTF-8 char boundary.
    pub fn floor_char_boundary(&self, offset: ByteOffset) -> ByteOffset {
        let mut pos = offset.0.min(self.rope.byte_len());
        while pos > 0 && !self.rope.is_char_boundary(pos) {
            pos -= 1;
        }
        ByteOffset(pos)
    }

    pub(crate) fn is_grapheme_boundary(&self, offset: ByteOffset) -> bool {
        let len = self.rope.byte_len();
        offset.0 == 0
            || offset.0 == len
            || (offset.0 < len
                && self.rope.is_char_boundary(offset.0)
                && self.rope.is_grapheme_boundary(offset.0))
    }

    /// Clamps `offset` to EOF and snaps down to the nearest valid grapheme cluster boundary.
    pub fn clamp_to_grapheme_boundary(&self, offset: ByteOffset) -> ByteOffset {
        let pos = self.floor_char_boundary(offset);
        if pos.0 == 0 || pos.0 == self.rope.byte_len() {
            return pos;
        }
        if self.rope.is_grapheme_boundary(pos.0) {
            return pos;
        }

        let line = self.rope.line_of_byte(pos.0);
        let line_start = self.line_start_byte(line).unwrap_or(ByteOffset::ZERO);
        let raw_end = self.line_raw_end_byte(line).unwrap_or(self.byte_len());
        let rel = pos.0 - line_start.0;

        let mut boundary = 0;
        for grapheme in self.rope.byte_slice(line_start.0..raw_end.0).graphemes() {
            let next = boundary + grapheme.len();
            if next > rel {
                break;
            }
            boundary = next;
        }
        ByteOffset(line_start.0 + boundary)
    }

    pub fn prev_grapheme_boundary(&self, offset: ByteOffset) -> ByteOffset {
        let pos = self.clamp_to_grapheme_boundary(offset);
        if pos.0 == 0 {
            return ByteOffset::ZERO;
        }

        let line = self.rope.line_of_byte(pos.0);
        let line_start = self.line_start_byte(line).unwrap_or(ByteOffset::ZERO);
        if pos == line_start {
            // Step back across the previous line's terminator (\n or \r\n).
            return self.line_end_byte(line - 1).unwrap_or(ByteOffset::ZERO);
        }

        let rel = pos.0 - line_start.0;
        let mut prev = 0;
        let mut cursor = 0;
        for grapheme in self.rope.byte_slice(line_start.0..pos.0).graphemes() {
            let next = cursor + grapheme.len();
            if next >= rel {
                prev = cursor;
                break;
            }
            cursor = next;
        }
        ByteOffset(line_start.0 + prev)
    }

    pub fn next_grapheme_boundary(&self, offset: ByteOffset) -> ByteOffset {
        let pos = self.clamp_to_grapheme_boundary(offset);
        let len = self.rope.byte_len();
        if pos.0 >= len {
            return ByteOffset(len);
        }

        let line = self.rope.line_of_byte(pos.0);
        let raw_end = self.line_raw_end_byte(line).unwrap_or(ByteOffset(len));
        let slice = self.rope.byte_slice(pos.0..raw_end.0);
        let step = slice.graphemes().next().map_or(0, |g| g.len());
        ByteOffset((pos.0 + step).min(len))
    }

    pub fn byte_to_utf16(&self, offset: ByteOffset) -> Utf16Offset {
        let pos = self.floor_char_boundary(offset);
        Utf16Offset(self.rope.utf16_code_unit_of_byte(pos.0))
    }

    pub fn utf16_to_byte(&self, offset: Utf16Offset) -> ByteOffset {
        let clamped = offset.0.min(self.rope.utf16_len());
        ByteOffset(self.rope.byte_of_utf16_code_unit(clamped))
    }

    /// Converts a UTF-8 byte offset to `(line, utf16_col)` for LSP compatibility.
    pub fn byte_to_line_utf16(&self, offset: ByteOffset) -> (usize, usize) {
        let pos = self.floor_char_boundary(offset);
        let line = self.rope.line_of_byte(pos.0);
        let line_start = self.line_start_byte(line).unwrap_or(ByteOffset::ZERO);
        let start_utf16 = self.rope.utf16_code_unit_of_byte(line_start.0);
        let pos_utf16 = self.rope.utf16_code_unit_of_byte(pos.0);
        (line, pos_utf16.saturating_sub(start_utf16))
    }

    /// Converts an LSP `(line, utf16_col)` position to a clamped UTF-8 byte offset.
    pub fn line_utf16_to_byte(&self, line: usize, utf16_col: usize) -> Option<ByteOffset> {
        let line_start = self.line_start_byte(line)?;
        let line_end = self.line_end_byte(line)?;
        let start_utf16 = self.rope.utf16_code_unit_of_byte(line_start.0);
        let end_utf16 = self.rope.utf16_code_unit_of_byte(line_end.0);
        let target_utf16 = start_utf16.saturating_add(utf16_col).min(end_utf16);
        Some(ByteOffset(self.rope.byte_of_utf16_code_unit(target_utf16)))
    }

    pub fn byte_to_point(&self, offset: ByteOffset) -> Point {
        let pos = self.floor_char_boundary(offset);
        let line = self.rope.line_of_byte(pos.0);
        let line_start = self.line_start_byte(line).unwrap_or(ByteOffset::ZERO);
        Point::new(line, pos.0 - line_start.0)
    }

    pub fn point_to_byte(&self, point: Point) -> ByteOffset {
        let max_line = self.line_count() - 1;
        let line = point.line.min(max_line);
        let line_start = self.line_start_byte(line).unwrap_or(ByteOffset::ZERO);
        let line_end = self.line_end_byte(line).unwrap_or(line_start);
        let target = ByteOffset(line_start.0.saturating_add(point.byte_col).min(line_end.0));
        self.floor_char_boundary(target)
    }

    pub fn byte_to_display_column(&self, offset: ByteOffset, tab_width: usize) -> DisplayColumn {
        let tab_width = tab_width.max(1);
        let pos = self.clamp_to_grapheme_boundary(offset);
        let line = self.rope.line_of_byte(pos.0);
        let line_start = self.line_start_byte(line).unwrap_or(ByteOffset::ZERO);
        let line_end = self.line_end_byte(line).unwrap_or(line_start);
        let clamped_end = pos.min(line_end);

        let mut col = 0usize;
        for grapheme in self
            .rope
            .byte_slice(line_start.0..clamped_end.0)
            .graphemes()
        {
            col += grapheme_display_width(&grapheme, col, tab_width);
        }
        DisplayColumn(col)
    }

    pub fn display_column_to_byte(
        &self,
        line: usize,
        target_col: DisplayColumn,
        tab_width: usize,
    ) -> ByteOffset {
        let tab_width = tab_width.max(1);
        let max_line = self.line_count() - 1;
        let line = line.min(max_line);
        let line_start = self.line_start_byte(line).unwrap_or(ByteOffset::ZERO);
        let line_end = self.line_end_byte(line).unwrap_or(line_start);

        let mut col = 0usize;
        let mut rel_byte = 0usize;
        for grapheme in self.rope.byte_slice(line_start.0..line_end.0).graphemes() {
            let width = grapheme_display_width(&grapheme, col, tab_width);
            if col + width > target_col.0 {
                break;
            }
            col += width;
            rel_byte += grapheme.len();
        }
        ByteOffset(line_start.0 + rel_byte)
    }
}

pub(crate) fn grapheme_display_width(
    grapheme: &str,
    current_col: usize,
    tab_width: usize,
) -> usize {
    if grapheme == "\t" {
        tab_width - (current_col % tab_width)
    } else {
        UnicodeWidthStr::width(grapheme)
    }
}

fn slice_to_cow(slice: RopeSlice<'_>) -> Cow<'_, str> {
    let mut chunks = slice.chunks();
    let Some(first) = chunks.next() else {
        return Cow::Borrowed("");
    };
    if let Some(second) = chunks.next() {
        let mut owned = String::with_capacity(slice.byte_len());
        owned.push_str(first);
        owned.push_str(second);
        for chunk in chunks {
            owned.push_str(chunk);
        }
        Cow::Owned(owned)
    } else {
        Cow::Borrowed(first)
    }
}
