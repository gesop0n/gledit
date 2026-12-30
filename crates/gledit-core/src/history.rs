use std::ops::Range;

use crate::buffer::TextBuffer;
use crate::position::ByteOffset;
use crate::selection::Selection;

/// Unique identifier for a committed state in [`EditHistory`].
///
/// Using an opaque node ID rather than a stack index allows `EditHistory` to evolve from
/// a linear stack to an undo tree without changing callers or dirty-state tracking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct HistoryNodeId(pub u64);

/// Atomic UTF-8 byte-range replacement applied to a [`TextBuffer`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextEdit {
    pub range: Range<ByteOffset>,
    pub new_text: String,
}

impl TextEdit {
    pub fn new(range: Range<ByteOffset>, new_text: impl Into<String>) -> Self {
        Self {
            range,
            new_text: new_text.into(),
        }
    }

    pub fn insert(offset: ByteOffset, text: impl Into<String>) -> Self {
        Self::new(offset..offset, text)
    }

    pub fn delete(range: Range<ByteOffset>) -> Self {
        Self::new(range, String::new())
    }
}

/// Recorded edit storing both the applied range and the replaced text so it can be inverted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedEdit {
    pub range: Range<ByteOffset>,
    pub old_text: String,
    pub new_text: String,
}

impl AppliedEdit {
    pub fn forward_edit(&self) -> TextEdit {
        TextEdit {
            range: self.range.clone(),
            new_text: self.new_text.clone(),
        }
    }

    pub fn inverse_edit(&self) -> TextEdit {
        let start = self.range.start;
        let end = ByteOffset(start.0 + self.new_text.len());
        TextEdit {
            range: start..end,
            new_text: self.old_text.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HistoryEntry {
    pub before_node: HistoryNodeId,
    pub after_node: HistoryNodeId,
    pub edits: Vec<AppliedEdit>,
    pub selection_before: Selection,
    pub selection_after: Selection,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OpenTransaction {
    pub selection_before: Selection,
    pub edits: Vec<AppliedEdit>,
}

/// Linear delta-based edit history encapsulated behind [`HistoryNodeId`].
#[derive(Debug, Clone)]
pub struct EditHistory {
    undo_stack: Vec<HistoryEntry>,
    redo_stack: Vec<HistoryEntry>,
    current_node: HistoryNodeId,
    next_node_id: u64,
    open_transaction: Option<OpenTransaction>,
}

impl Default for EditHistory {
    fn default() -> Self {
        Self::new()
    }
}

impl EditHistory {
    pub fn new() -> Self {
        Self {
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            current_node: HistoryNodeId(0),
            next_node_id: 1,
            open_transaction: None,
        }
    }

    pub fn current_node(&self) -> HistoryNodeId {
        self.current_node
    }

    /// Forgets all entries. The new current node gets a fresh ID so that IDs taken before the
    /// reset never match a later state.
    pub(crate) fn reset(&mut self) {
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.open_transaction = None;
        self.current_node = self.alloc_node_id();
    }

    pub fn has_open_transaction(&self) -> bool {
        self.open_transaction.is_some()
    }

    pub fn has_uncommitted_edits(&self) -> bool {
        self.open_transaction
            .as_ref()
            .is_some_and(|tx| !tx.edits.is_empty())
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty() || self.has_uncommitted_edits()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty() && !self.has_uncommitted_edits()
    }

    pub fn begin_transaction(&mut self, selection_before: Selection) {
        if self.open_transaction.is_none() {
            self.open_transaction = Some(OpenTransaction {
                selection_before,
                edits: Vec::new(),
            });
        }
    }

    pub(crate) fn record_applied_edit(
        &mut self,
        applied: AppliedEdit,
        selection_before: Selection,
        selection_after: Selection,
    ) {
        self.redo_stack.clear();
        if let Some(tx) = &mut self.open_transaction {
            tx.edits.push(applied);
        } else {
            let after_node = self.alloc_node_id();
            let entry = HistoryEntry {
                before_node: self.current_node,
                after_node,
                edits: vec![applied],
                selection_before,
                selection_after,
            };
            self.undo_stack.push(entry);
            self.current_node = after_node;
        }
    }

    pub fn commit_transaction(&mut self, selection_after: Selection) -> bool {
        let Some(tx) = self.open_transaction.take() else {
            return false;
        };
        if tx.edits.is_empty() {
            return false;
        }
        self.redo_stack.clear();
        let after_node = self.alloc_node_id();
        let entry = HistoryEntry {
            before_node: self.current_node,
            after_node,
            edits: tx.edits,
            selection_before: tx.selection_before,
            selection_after,
        };
        self.undo_stack.push(entry);
        self.current_node = after_node;
        true
    }

    pub(crate) fn pop_undo(&mut self) -> Option<HistoryEntry> {
        // Close any dangling open transaction before undoing so its edits can be reverted cleanly.
        if let Some(tx) = self.open_transaction.take()
            && !tx.edits.is_empty()
        {
            self.redo_stack.clear();
            let after_node = self.alloc_node_id();
            let fallback_sel = tx.selection_before;
            self.undo_stack.push(HistoryEntry {
                before_node: self.current_node,
                after_node,
                edits: tx.edits,
                selection_before: tx.selection_before,
                selection_after: fallback_sel,
            });
            self.current_node = after_node;
        }

        let entry = self.undo_stack.pop()?;
        self.current_node = entry.before_node;
        self.redo_stack.push(entry.clone());
        Some(entry)
    }

    pub(crate) fn pop_redo(&mut self) -> Option<HistoryEntry> {
        if self.has_uncommitted_edits() {
            return None;
        }
        self.open_transaction = None;
        let entry = self.redo_stack.pop()?;
        self.current_node = entry.after_node;
        self.undo_stack.push(entry.clone());
        Some(entry)
    }

    fn alloc_node_id(&mut self) -> HistoryNodeId {
        let id = HistoryNodeId(self.next_node_id);
        self.next_node_id = self.next_node_id.saturating_add(1);
        id
    }
}

/// Applies a [`TextEdit`] to `buffer`, clamping boundaries safely and returning the recorded delta.
pub(crate) fn apply_text_edit(buffer: &mut TextBuffer, edit: TextEdit) -> AppliedEdit {
    let start = buffer.floor_char_boundary(edit.range.start);
    let end = buffer.floor_char_boundary(edit.range.end).max(start);
    let clamped_range = start..end;
    let old_text = buffer.slice_to_string(clamped_range.clone());
    buffer.replace(clamped_range.clone(), &edit.new_text);
    AppliedEdit {
        range: clamped_range,
        old_text,
        new_text: edit.new_text,
    }
}
