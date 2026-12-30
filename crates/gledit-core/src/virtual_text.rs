//! The text the OS input method sees: a base text with the uncommitted [`Composition`] spliced in.
//!
//! Every UTF-16 offset exchanged with the input method (GPUI `EntityInputHandler`) is an offset
//! into this virtual text, so all conversions live here. The base text is the document, or the
//! command line while in Command mode.

use std::ops::Range;

use crate::buffer::TextBuffer;
use crate::composition::Composition;
use crate::position::{ByteOffset, Utf16Offset};
use crate::selection::Selection;

/// Edit on the base text that is equivalent to an edit on the virtual text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Replacement {
    /// Base range to replace. Always covers the composition's `replace_range`, if there is one.
    pub range: Range<ByteOffset>,
    /// Replacement for `range`, including the parts of the preedit that the edit did not touch.
    pub text: String,
    /// Byte offset of the newly inserted text within `text`.
    pub inserted_at: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct VirtualText<'a> {
    base: &'a TextBuffer,
    composition: Option<&'a Composition>,
}

/// Byte positions of the preedit, in both the virtual text and the base text.
#[derive(Clone, Copy)]
struct Splice<'a> {
    /// Start of the preedit (identical in both texts).
    start: usize,
    /// End of the preedit in the virtual text.
    preedit_end: usize,
    /// End of the replaced range in the base text.
    base_end: usize,
    preedit: &'a str,
}

impl<'a> VirtualText<'a> {
    pub fn new(base: &'a TextBuffer, composition: Option<&'a Composition>) -> Self {
        Self { base, composition }
    }

    fn splice(&self) -> Option<Splice<'a>> {
        let composition = self.composition?;
        let start = self
            .base
            .floor_char_boundary(composition.replace_range.start)
            .0;
        let base_end = self
            .base
            .floor_char_boundary(composition.replace_range.end)
            .0
            .max(start);
        Some(Splice {
            start,
            preedit_end: start + composition.text.len(),
            base_end,
            preedit: &composition.text,
        })
    }

    pub fn utf16_len(&self) -> usize {
        let base = self.base.utf16_len().0;
        match self.splice() {
            Some(s) => {
                base - (self.base_u16(s.base_end) - self.base_u16(s.start)) + utf16_len(s.preedit)
            }
            None => base,
        }
    }

    /// UTF-16 range of the preedit (the "marked text").
    pub fn marked_utf16_range(&self) -> Option<Range<usize>> {
        let s = self.splice()?;
        let start = self.base_u16(s.start);
        Some(start..start + utf16_len(s.preedit))
    }

    /// Selection reported to the input method: inside the preedit while composing, otherwise
    /// `selection` in the base text. The flag is `true` when the selection is reversed.
    pub fn selected_utf16_range(&self, selection: Selection) -> (Range<usize>, bool) {
        if let Some(composition) = self.composition
            && let Some(marked) = self.marked_utf16_range()
        {
            let within = |byte: usize| {
                marked.start + utf16_len(&composition.text[..byte.min(composition.text.len())])
            };
            let selected = &composition.selected_range;
            return (within(selected.start)..within(selected.end), false);
        }
        let start = self.base_u16(selection.start().0);
        let end = self.base_u16(selection.end().0);
        (start..end, selection.is_reversed())
    }

    /// Virtual UTF-8 byte offset of a virtual UTF-16 offset.
    fn utf16_to_byte(&self, offset: usize) -> usize {
        let base_byte = |u16_offset: usize| self.base.utf16_to_byte(Utf16Offset(u16_offset)).0;
        let Some(s) = self.splice() else {
            return base_byte(offset);
        };
        let marked_start = self.base_u16(s.start);
        let marked_end = marked_start + utf16_len(s.preedit);
        if offset <= marked_start {
            base_byte(offset)
        } else if offset <= marked_end {
            s.start + utf16_offset_to_str_byte(s.preedit, offset - marked_start)
        } else {
            let in_base = base_byte(self.base_u16(s.base_end) + (offset - marked_end));
            s.preedit_end + (in_base - s.base_end)
        }
    }

    /// Virtual UTF-16 offset of a virtual UTF-8 byte offset.
    fn byte_to_utf16(&self, offset: usize) -> usize {
        let Some(s) = self.splice() else {
            return self.base_u16(offset);
        };
        if offset <= s.start {
            self.base_u16(offset)
        } else if offset <= s.preedit_end {
            self.base_u16(s.start) + utf16_len(&s.preedit[..offset - s.start])
        } else {
            let in_base = s.base_end + (offset - s.preedit_end);
            self.base_u16(s.start)
                + utf16_len(s.preedit)
                + (self.base_u16(in_base) - self.base_u16(s.base_end))
        }
    }

    fn base_u16(&self, byte: usize) -> usize {
        self.base.byte_to_utf16(ByteOffset(byte)).0
    }

    fn slice(&self, range: Range<usize>) -> String {
        let base_slice = |start: usize, end: usize| {
            self.base
                .slice_to_string(ByteOffset(start)..ByteOffset(end))
        };
        let Some(s) = self.splice() else {
            return base_slice(range.start, range.end);
        };
        let mut out = base_slice(range.start.min(s.start), range.end.min(s.start));

        let in_preedit = |byte: usize| byte.clamp(s.start, s.preedit_end) - s.start;
        out.push_str(&s.preedit[in_preedit(range.start)..in_preedit(range.end)]);

        let after_preedit = |byte: usize| s.base_end + byte.saturating_sub(s.preedit_end);
        out.push_str(&base_slice(
            after_preedit(range.start),
            after_preedit(range.end),
        ));
        out
    }

    /// Text of a virtual UTF-16 range, plus the range actually returned after boundary snapping.
    pub fn text_for_utf16_range(&self, range: Range<usize>) -> (String, Range<usize>) {
        let start = self.utf16_to_byte(range.start);
        let end = self.utf16_to_byte(range.end).max(start);
        let actual = self.byte_to_utf16(start)..self.byte_to_utf16(end);
        (self.slice(start..end), actual)
    }

    /// Whether `range` touches or overlaps the marked text.
    pub fn touches_marked(&self, range: &Range<usize>) -> bool {
        self.marked_utf16_range()
            .is_some_and(|marked| range.start <= marked.end && range.end >= marked.start)
    }

    /// Translates "replace virtual `range` with `new_text`" into an edit on the base text.
    pub fn replacement(&self, range: Range<usize>, new_text: &str) -> Replacement {
        let start = self.utf16_to_byte(range.start);
        let end = self.utf16_to_byte(range.end).max(start);
        let Some(s) = self.splice() else {
            return Replacement {
                range: ByteOffset(start)..ByteOffset(end),
                text: new_text.to_string(),
                inserted_at: 0,
            };
        };

        let low = start.min(s.start);
        let high = end.max(s.preedit_end);
        let mut text = self.slice(low..start);
        let inserted_at = text.len();
        text.push_str(new_text);
        text.push_str(&self.slice(end..high));
        Replacement {
            range: ByteOffset(low)..ByteOffset(s.base_end + (high - s.preedit_end)),
            text,
            inserted_at,
        }
    }

    /// Position of a virtual UTF-16 offset as `(base line, byte column in that rendered line)`,
    /// where the rendered line has the preedit spliced in. Used to place the IME candidate window.
    pub fn utf16_to_line_column(&self, offset: usize) -> (usize, usize) {
        let byte = self.utf16_to_byte(offset);
        let point = |at: usize| self.base.byte_to_point(ByteOffset(at));
        let Some(s) = self.splice() else {
            let p = point(byte);
            return (p.line, p.byte_col);
        };

        let marked_line = point(s.start);
        if byte <= s.start {
            let p = point(byte);
            (p.line, p.byte_col)
        } else if byte <= s.preedit_end {
            (marked_line.line, marked_line.byte_col + (byte - s.start))
        } else {
            let in_base = s.base_end + (byte - s.preedit_end);
            let p = point(in_base);
            if p.line == point(s.base_end).line {
                let column = marked_line.byte_col + s.preedit.len() + (in_base - s.base_end);
                (marked_line.line, column)
            } else {
                (p.line, p.byte_col)
            }
        }
    }
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// Byte offset of a UTF-16 offset within `text`, snapping down inside a surrogate pair.
pub fn utf16_offset_to_str_byte(text: &str, target: usize) -> usize {
    let mut units = 0;
    for (index, ch) in text.char_indices() {
        if units + ch.len_utf16() > target {
            return index;
        }
        units += ch.len_utf16();
    }
    text.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn composing(at: Range<usize>, text: &str) -> Composition {
        Composition::new(ByteOffset(at.start)..ByteOffset(at.end), text)
    }

    #[test]
    fn utf16_offsets_cover_document_and_preedit() {
        // Virtual text: "a𠮷" + "にほ" + "b😀". `𠮷` and `😀` take two UTF-16 units each.
        let base = TextBuffer::from_text("a𠮷b😀");
        let composition = composing(5..5, "にほ");
        let text = VirtualText::new(&base, Some(&composition));

        assert_eq!(text.utf16_len(), 8);
        assert_eq!(text.marked_utf16_range(), Some(3..5));
        assert_eq!(text.text_for_utf16_range(0..8).0, "a𠮷にほb😀");
        assert_eq!(text.text_for_utf16_range(1..4).0, "𠮷に");
        assert_eq!(text.text_for_utf16_range(4..6).0, "ほb");
        assert_eq!(
            text.text_for_utf16_range(6..8),
            ("😀".to_string(), 6..8),
            "offsets after the preedit must not be shifted"
        );
        // An offset inside a surrogate pair snaps down and reports the adjusted range.
        assert_eq!(text.text_for_utf16_range(2..3), ("𠮷".to_string(), 1..3));
    }

    #[test]
    fn replacement_maps_virtual_ranges_back_to_the_document() {
        let base = TextBuffer::from_text("abcdef");
        let composition = composing(3..3, "XY");
        let text = VirtualText::new(&base, Some(&composition));

        // Inside the preedit: the rest of the preedit is kept.
        assert_eq!(
            text.replacement(4..5, "Z"),
            Replacement {
                range: ByteOffset(3)..ByteOffset(3),
                text: "XZ".to_string(),
                inserted_at: 1,
            }
        );
        // Overlapping document text before the preedit.
        assert_eq!(
            text.replacement(2..4, "Z"),
            Replacement {
                range: ByteOffset(2)..ByteOffset(3),
                text: "ZY".to_string(),
                inserted_at: 0,
            }
        );
        // Disjoint range after the preedit ("de" in "abcXYdef").
        assert_eq!(
            text.replacement(5..7, "Z"),
            Replacement {
                range: ByteOffset(3)..ByteOffset(5),
                text: "XYZ".to_string(),
                inserted_at: 2,
            }
        );
        assert!(text.touches_marked(&(5..7)));
        assert!(!text.touches_marked(&(6..7)));
    }

    #[test]
    fn line_column_accounts_for_the_preedit_on_the_marked_line_only() {
        let base = TextBuffer::from_text("ab\ncd");
        let composition = composing(1..1, "日本");
        let text = VirtualText::new(&base, Some(&composition));

        assert_eq!(text.utf16_to_line_column(1), (0, 1));
        assert_eq!(text.utf16_to_line_column(2), (0, 4));
        assert_eq!(text.utf16_to_line_column(4), (0, 8));
        assert_eq!(text.utf16_to_line_column(5), (1, 0));
    }
}
