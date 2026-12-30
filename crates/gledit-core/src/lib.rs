pub mod buffer;
pub mod position;
pub mod selection;

use std::ops::Range;

pub use buffer::{TextBuffer, TextSnapshot};
pub use position::{ByteOffset, DisplayColumn, Point, Utf16Offset};
pub use selection::{Selection, SelectionGranularity};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DocumentId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct DocumentRevision(pub u64);

impl DocumentRevision {
    pub fn next(self) -> Self {
        Self(self.0.saturating_add(1))
    }
}

#[derive(Debug)]
pub struct Document {
    id: DocumentId,
    buffer: TextBuffer,
    revision: DocumentRevision,
    saved_revision: DocumentRevision,
}

impl Document {
    pub fn new(id: DocumentId) -> Self {
        Self::from_text(id, "")
    }

    pub fn from_text(id: DocumentId, text: &str) -> Self {
        let initial = DocumentRevision::default();
        Self {
            id,
            buffer: TextBuffer::from_text(text),
            revision: initial,
            saved_revision: initial,
        }
    }

    pub fn id(&self) -> DocumentId {
        self.id
    }

    pub fn buffer(&self) -> &TextBuffer {
        &self.buffer
    }

    pub fn snapshot(&self) -> TextSnapshot {
        self.buffer.snapshot()
    }

    pub fn revision(&self) -> DocumentRevision {
        self.revision
    }

    pub fn is_dirty(&self) -> bool {
        self.revision != self.saved_revision
    }

    pub fn matches_revision(&self, id: DocumentId, revision: DocumentRevision) -> bool {
        self.id == id && self.revision == revision
    }

    /// Applies a low-level byte-range replacement and advances the document revision.
    ///
    /// Transaction grouping and undo/redo history will wrap this operation in a later ADR.
    pub fn replace_range(&mut self, range: Range<ByteOffset>, text: &str) {
        self.buffer.replace(range, text);
        self.revision = self.revision.next();
    }
}

#[derive(Debug)]
pub struct EditorView {
    document_id: DocumentId,
    selection: Selection,
    granularity: SelectionGranularity,
    goal_column: Option<DisplayColumn>,
}

impl EditorView {
    pub fn new(document_id: DocumentId) -> Self {
        Self {
            document_id,
            selection: Selection::cursor(ByteOffset::ZERO),
            granularity: SelectionGranularity::Char,
            goal_column: None,
        }
    }

    pub fn document_id(&self) -> DocumentId {
        self.document_id
    }

    pub fn selection(&self) -> Selection {
        self.selection
    }

    pub fn set_selection(&mut self, selection: Selection) {
        self.selection = selection;
    }

    pub fn granularity(&self) -> SelectionGranularity {
        self.granularity
    }

    pub fn set_granularity(&mut self, granularity: SelectionGranularity) {
        self.granularity = granularity;
    }

    pub fn goal_column(&self) -> Option<DisplayColumn> {
        self.goal_column
    }

    pub fn set_goal_column(&mut self, goal_column: Option<DisplayColumn>) {
        self.goal_column = goal_column;
    }
}

#[derive(Debug, Default)]
pub struct VimState;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_document_starts_clean_at_initial_revision() {
        let doc = Document::new(DocumentId(1));
        assert_eq!(doc.id(), DocumentId(1));
        assert_eq!(doc.revision(), DocumentRevision(0));
        assert!(!doc.is_dirty());
        assert!(doc.matches_revision(DocumentId(1), DocumentRevision(0)));
        assert!(!doc.matches_revision(DocumentId(1), DocumentRevision(1)));
        assert_eq!(doc.buffer().line_count(), 1);
        assert_eq!(doc.buffer().line_text(0).as_deref(), Some(""));
    }

    #[test]
    fn document_replace_advances_revision_and_preserves_snapshot() {
        let mut doc = Document::from_text(DocumentId(1), "hello");
        let snap = doc.snapshot();

        doc.replace_range(ByteOffset(5)..ByteOffset(5), " 世界");

        assert_eq!(doc.revision(), DocumentRevision(1));
        assert!(doc.is_dirty());
        assert_eq!(doc.buffer().line_text(0).as_deref(), Some("hello 世界"));
        assert_eq!(snap.line_text(0).as_deref(), Some("hello"));
    }

    #[test]
    fn line_count_and_boundaries_handle_empty_and_trailing_newlines() {
        let empty = TextBuffer::new();
        assert_eq!(empty.line_count(), 1);
        assert_eq!(empty.line_start_byte(0), Some(ByteOffset(0)));
        assert_eq!(empty.line_end_byte(0), Some(ByteOffset(0)));
        assert_eq!(empty.line_text(0).as_deref(), Some(""));
        assert_eq!(empty.line_text(1), None);

        let trailing_lf = TextBuffer::from_text("a\n");
        assert_eq!(trailing_lf.line_count(), 2);
        assert_eq!(trailing_lf.line_text(0).as_deref(), Some("a"));
        assert_eq!(trailing_lf.line_text(1).as_deref(), Some(""));
        assert_eq!(trailing_lf.line_start_byte(1), Some(ByteOffset(2)));
        assert_eq!(trailing_lf.line_end_byte(1), Some(ByteOffset(2)));

        let crlf = TextBuffer::from_text("foo\r\nbar\r\n");
        assert_eq!(crlf.line_count(), 3);
        assert_eq!(crlf.line_text(0).as_deref(), Some("foo"));
        assert_eq!(crlf.line_text(1).as_deref(), Some("bar"));
        assert_eq!(crlf.line_text(2).as_deref(), Some(""));
        assert_eq!(crlf.line_end_byte(0), Some(ByteOffset(3)));
        assert_eq!(crlf.line_start_byte(1), Some(ByteOffset(5)));
    }

    #[test]
    fn utf16_and_lsp_conversions_handle_japanese_and_zwj_emoji() {
        let text = "a\t日本👨‍👩‍👧‍👦\n次";
        let buf = TextBuffer::from_text(text);

        // "a" (1B, 1u16), "\t" (1B, 1u16), "日" (3B, 1u16), "本" (3B, 1u16),
        // "👨‍👩‍👧‍👦" (25B, 11u16), "\n" (1B, 1u16), "次" (3B, 1u16)
        assert_eq!(buf.byte_to_utf16(ByteOffset(0)), Utf16Offset(0));
        assert_eq!(buf.byte_to_utf16(ByteOffset(2)), Utf16Offset(2));
        assert_eq!(buf.byte_to_utf16(ByteOffset(8)), Utf16Offset(4));
        assert_eq!(buf.byte_to_utf16(ByteOffset(33)), Utf16Offset(15));
        assert_eq!(buf.byte_to_utf16(ByteOffset(34)), Utf16Offset(16));
        assert_eq!(buf.byte_to_utf16(ByteOffset(37)), Utf16Offset(17));

        assert_eq!(buf.utf16_to_byte(Utf16Offset(4)), ByteOffset(8));
        assert_eq!(buf.utf16_to_byte(Utf16Offset(15)), ByteOffset(33));
        // Midpoint inside a UTF-16 surrogate pair snaps safely without panicking.
        assert_eq!(buf.utf16_to_byte(Utf16Offset(5)), ByteOffset(8));
        assert_eq!(buf.utf16_to_byte(Utf16Offset(999)), buf.byte_len());

        // LSP (line, utf16_col) round-trip on line 1 ("次")
        assert_eq!(buf.byte_to_line_utf16(ByteOffset(34)), (1, 0));
        assert_eq!(buf.byte_to_line_utf16(ByteOffset(37)), (1, 1));
        assert_eq!(buf.line_utf16_to_byte(1, 1), Some(ByteOffset(37)));
        assert_eq!(buf.line_utf16_to_byte(1, 99), Some(ByteOffset(37)));
        assert_eq!(buf.line_utf16_to_byte(2, 0), None);
    }

    #[test]
    fn grapheme_navigation_respects_zwj_emoji_and_crlf() {
        let buf = TextBuffer::from_text("a日👨‍👩‍👧‍👦\r\nb");

        assert_eq!(buf.next_grapheme_boundary(ByteOffset(0)), ByteOffset(1)); // 'a' -> '日'
        assert_eq!(buf.next_grapheme_boundary(ByteOffset(1)), ByteOffset(4)); // '日' -> emoji
        assert_eq!(buf.next_grapheme_boundary(ByteOffset(4)), ByteOffset(29)); // emoji -> '\r\n'
        assert_eq!(buf.next_grapheme_boundary(ByteOffset(29)), ByteOffset(31)); // '\r\n' -> 'b'
        assert_eq!(buf.next_grapheme_boundary(ByteOffset(31)), ByteOffset(32)); // 'b' -> EOF

        assert_eq!(buf.prev_grapheme_boundary(ByteOffset(32)), ByteOffset(31));
        assert_eq!(buf.prev_grapheme_boundary(ByteOffset(31)), ByteOffset(29));
        assert_eq!(buf.prev_grapheme_boundary(ByteOffset(29)), ByteOffset(4));
        assert_eq!(buf.prev_grapheme_boundary(ByteOffset(4)), ByteOffset(1));
        assert_eq!(buf.prev_grapheme_boundary(ByteOffset(1)), ByteOffset(0));
        assert_eq!(buf.prev_grapheme_boundary(ByteOffset(0)), ByteOffset(0));
    }

    #[test]
    fn display_column_handles_tabs_and_wide_chars() {
        let buf = TextBuffer::from_text("a\t日本\nabcdefgh");
        // tab_width = 4: 'a' -> col 1, '\t' -> col 4, '日' -> col 6, '本' -> col 8
        assert_eq!(
            buf.byte_to_display_column(ByteOffset(0), 4),
            DisplayColumn(0)
        );
        assert_eq!(
            buf.byte_to_display_column(ByteOffset(1), 4),
            DisplayColumn(1)
        );
        assert_eq!(
            buf.byte_to_display_column(ByteOffset(2), 4),
            DisplayColumn(4)
        );
        assert_eq!(
            buf.byte_to_display_column(ByteOffset(5), 4),
            DisplayColumn(6)
        );
        assert_eq!(
            buf.byte_to_display_column(ByteOffset(8), 4),
            DisplayColumn(8)
        );

        // DisplayColumn -> ByteOffset snaps before wide char or tab when targeting its middle
        assert_eq!(
            buf.display_column_to_byte(0, DisplayColumn(0), 4),
            ByteOffset(0)
        );
        assert_eq!(
            buf.display_column_to_byte(0, DisplayColumn(2), 4),
            ByteOffset(1)
        );
        assert_eq!(
            buf.display_column_to_byte(0, DisplayColumn(4), 4),
            ByteOffset(2)
        );
        assert_eq!(
            buf.display_column_to_byte(0, DisplayColumn(5), 4),
            ByteOffset(2)
        );
        assert_eq!(
            buf.display_column_to_byte(0, DisplayColumn(6), 4),
            ByteOffset(5)
        );
        assert_eq!(
            buf.display_column_to_byte(0, DisplayColumn(99), 4),
            ByteOffset(8)
        );
    }

    #[test]
    fn point_conversion_clamps_out_of_bounds_safely() {
        let buf = TextBuffer::from_text("日本\nab");
        assert_eq!(buf.byte_to_point(ByteOffset(3)), Point::new(0, 3));
        assert_eq!(buf.byte_to_point(ByteOffset(7)), Point::new(1, 0));
        assert_eq!(buf.point_to_byte(Point::new(0, 4)), ByteOffset(3)); // mid-char snaps down
        assert_eq!(buf.point_to_byte(Point::new(0, 99)), ByteOffset(6));
        assert_eq!(buf.point_to_byte(Point::new(99, 99)), ByteOffset(9));
    }

    #[test]
    fn selection_and_editor_view_track_direction_granularity_and_goal_column() {
        let sel = Selection::new(ByteOffset(10), ByteOffset(3));
        assert!(!sel.is_empty());
        assert!(sel.is_reversed());
        assert_eq!(sel.start(), ByteOffset(3));
        assert_eq!(sel.end(), ByteOffset(10));
        assert_eq!(sel.byte_range(), ByteOffset(3)..ByteOffset(10));
        assert_eq!(
            sel.clamp(ByteOffset(6)),
            Selection::new(ByteOffset(6), ByteOffset(3))
        );

        let mut view = EditorView::new(DocumentId(42));
        assert_eq!(view.document_id(), DocumentId(42));
        assert!(view.selection().is_empty());
        assert_eq!(view.granularity(), SelectionGranularity::Char);
        assert_eq!(view.goal_column(), None);

        view.set_selection(sel);
        view.set_granularity(SelectionGranularity::Line);
        view.set_goal_column(Some(DisplayColumn(12)));
        assert_eq!(view.selection(), sel);
        assert_eq!(view.granularity(), SelectionGranularity::Line);
        assert_eq!(view.goal_column(), Some(DisplayColumn(12)));
    }
}
