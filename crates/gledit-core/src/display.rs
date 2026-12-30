//! Preparing a logical line for rendering.

use crate::buffer::grapheme_display_width;

/// A line with tabs expanded to spaces, using the same tab stops as
/// [`crate::TextBuffer::byte_to_display_column`], plus the byte mapping back to the source line.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DisplayLine {
    text: String,
    /// `(source byte offset of a tab, number of spaces it became)`, in source order.
    tabs: Vec<(usize, usize)>,
}

impl DisplayLine {
    pub fn expand(source: &str, tab_width: usize) -> Self {
        let tab_width = tab_width.max(1);
        let mut text = String::with_capacity(source.len());
        let mut tabs = Vec::new();
        let mut column = 0;
        let mut source_byte = 0;
        for grapheme in crop::Rope::from(source).graphemes() {
            let width = grapheme_display_width(&grapheme, column, tab_width);
            if grapheme == "\t" {
                tabs.push((source_byte, width));
                text.extend(std::iter::repeat_n(' ', width));
            } else {
                text.push_str(&grapheme);
            }
            column += width;
            source_byte += grapheme.len();
        }
        Self { text, tabs }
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
            let shown = &line.text()[..line.to_display(byte)];
            assert_eq!(
                unicode_width::UnicodeWidthStr::width(shown),
                column,
                "source byte {byte}"
            );
        }
        assert_eq!(line.to_display(source.len()), line.text().len());
    }
}
