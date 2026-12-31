//! Preparing a logical line for rendering.

use std::ops::Range;

use crate::buffer::grapheme_display_width;

/// 表示テキストの書記素1つ分の位置。タブは展開した空白ごとに1つになる。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayCell {
    /// [`DisplayLine::text`] 内のバイト範囲。
    pub range: Range<usize>,
    /// 左端の表示列。
    pub column: usize,
    /// 占める表示列数。
    pub width: usize,
}

/// A line with tabs expanded to spaces, using the same tab stops as
/// [`crate::TextBuffer::byte_to_display_column`], plus the byte mapping back to the source line.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DisplayLine {
    text: String,
    /// `(source byte offset of a tab, number of spaces it became)`, in source order.
    tabs: Vec<(usize, usize)>,
    cells: Vec<DisplayCell>,
}

impl DisplayLine {
    pub fn expand(source: &str, tab_width: usize) -> Self {
        let tab_width = tab_width.max(1);
        let mut text = String::with_capacity(source.len());
        let mut tabs = Vec::new();
        let mut cells = Vec::new();
        let mut column = 0;
        let mut source_byte = 0;
        for grapheme in crop::Rope::from(source).graphemes() {
            let width = grapheme_display_width(&grapheme, column, tab_width);
            let start = text.len();
            if grapheme == "\t" {
                tabs.push((source_byte, width));
                text.extend(std::iter::repeat_n(' ', width));
                cells.extend((0..width).map(|space| DisplayCell {
                    range: start + space..start + space + 1,
                    column: column + space,
                    width: 1,
                }));
            } else {
                text.push_str(&grapheme);
                cells.push(DisplayCell {
                    range: start..text.len(),
                    column,
                    width,
                });
            }
            column += width;
            source_byte += grapheme.len();
        }
        Self { text, tabs, cells }
    }

    /// The text to shape and paint.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Byte offset in [`Self::text`] of a byte offset in the source line.
    pub fn to_display(&self, source_byte: usize) -> usize {
        let added: usize = self
            .tabs
            .iter()
            .take_while(|(position, _)| *position < source_byte)
            .map(|(_, spaces)| spaces - 1)
            .sum();
        (source_byte + added).min(self.text.len())
    }

    /// 表示順に並ぶ書記素の位置。
    pub fn cells(&self) -> &[DisplayCell] {
        &self.cells
    }

    /// 行全体の表示列数。
    pub fn width(&self) -> usize {
        self.cells.last().map_or(0, |cell| cell.column + cell.width)
    }

    /// `display_byte` を含む書記素の左端の表示列。末尾以降では行全体の表示列数。
    pub fn column_of(&self, display_byte: usize) -> usize {
        let index = self
            .cells
            .partition_point(|cell| cell.range.end <= display_byte);
        self.cells
            .get(index)
            .map_or_else(|| self.width(), |cell| cell.column)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ByteOffset, TextBuffer};

    #[test]
    fn tabs_expand_to_the_same_stops_as_display_columns() {
        let source = "\ta\t日\tb";
        let line = DisplayLine::expand(source, 4);
        assert_eq!(line.text(), "    a   日  b");

        let buf = TextBuffer::from_text(source);
        for (byte, _) in source.char_indices() {
            let column = buf.byte_to_display_column(ByteOffset(byte), 4).0;
            assert_eq!(
                line.column_of(line.to_display(byte)),
                column,
                "source byte {byte}"
            );
        }
        assert_eq!(line.to_display(source.len()), line.text().len());
        assert_eq!(line.width(), 13);
    }
}
