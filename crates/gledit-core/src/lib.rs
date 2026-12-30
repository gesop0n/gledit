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
    revision: DocumentRevision,
    saved_revision: DocumentRevision,
}

impl Document {
    pub fn new(id: DocumentId) -> Self {
        let initial = DocumentRevision::default();
        Self {
            id,
            revision: initial,
            saved_revision: initial,
        }
    }

    pub fn id(&self) -> DocumentId {
        self.id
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
}

#[derive(Debug)]
pub struct EditorView {
    document_id: DocumentId,
}

impl EditorView {
    pub fn new(document_id: DocumentId) -> Self {
        Self { document_id }
    }

    pub fn document_id(&self) -> DocumentId {
        self.document_id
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
    }

    #[test]
    fn revision_advances_monotonically() {
        let rev = DocumentRevision(0);
        assert_eq!(rev.next(), DocumentRevision(1));
    }

    #[test]
    fn editor_view_tracks_document_id() {
        let view = EditorView::new(DocumentId(42));
        assert_eq!(view.document_id(), DocumentId(42));
    }
}
