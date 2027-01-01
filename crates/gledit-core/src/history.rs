use std::ops::Range;

use crate::buffer::TextBuffer;
use crate::file_io::FileFormat;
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
    /// この編集で行が増減する場合に、位置が変わり始める行。打ち消す向きに適用する場合も
    /// 同じ行になる。
    pub first_moved_line: usize,
}

/// 編集による行の追加と削除。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LineShift {
    /// 位置が変わり始める行。
    pub(crate) first: usize,
    pub(crate) removed: usize,
    pub(crate) added: usize,
}

impl LineShift {
    /// 編集前の `line` 行目の、編集後の行番号。削除した行は、削除した位置の行になる。
    pub(crate) fn follow(self, line: usize) -> usize {
        if line >= self.first + self.removed {
            line - self.removed + self.added
        } else {
            line.min(self.first + self.added)
        }
    }
}

impl AppliedEdit {
    /// 行数が変わる場合の増減。`inverted` は、この編集を打ち消す向き。
    pub(crate) fn line_shift(&self, inverted: bool) -> Option<LineShift> {
        let newlines = |text: &str| text.bytes().filter(|&byte| byte == b'\n').count();
        let (mut removed, mut added) = (newlines(&self.old_text), newlines(&self.new_text));
        if inverted {
            std::mem::swap(&mut removed, &mut added);
        }
        (removed != added).then_some(LineShift {
            first: self.first_moved_line,
            removed,
            added,
        })
    }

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

/// 本文の置き換え1回分。同じ文書を表示する別のビューの位置を追従させる（ADR-0021）。
#[derive(Debug, Clone, Copy)]
pub(crate) struct Splice {
    start: usize,
    removed: usize,
    inserted: usize,
    /// `start` がある行。
    line: usize,
    lines: Option<LineShift>,
}

impl Splice {
    /// `applied` を本文に適用した直後に作る。`line` は置き換えを始める行で、`inverted` は
    /// 打ち消す向きに適用した場合。
    pub(crate) fn new(applied: &AppliedEdit, line: usize, inverted: bool) -> Self {
        let (mut removed, mut inserted) = (applied.old_text.len(), applied.new_text.len());
        if inverted {
            std::mem::swap(&mut removed, &mut inserted);
        }
        Self {
            start: applied.range.start.0,
            removed,
            inserted,
            line,
            lines: applied.line_shift(inverted),
        }
    }

    /// 置き換える前の位置 `at` より前から置き換えるか。
    pub(crate) fn starts_before(&self, at: ByteOffset) -> bool {
        self.start < at.0
    }

    /// 置き換えが `at` より前だけを変える場合の、`at` の移った先。ほかの場合は `None`。
    pub(crate) fn shift_after(&self, at: ByteOffset) -> Option<ByteOffset> {
        (at.0 >= self.start + self.removed).then(|| ByteOffset(at.0 - self.removed + self.inserted))
    }

    /// 置き換える前の位置 `at` と同じ文字を指す位置。置き換えた範囲の中は、置き換えた後の
    /// 範囲に収める。
    pub(crate) fn offset(&self, at: ByteOffset) -> ByteOffset {
        if at.0 < self.start {
            at
        } else if at.0 >= self.start + self.removed {
            ByteOffset(at.0 - self.removed + self.inserted)
        } else {
            ByteOffset(at.0.min(self.start + self.inserted))
        }
    }

    /// 置き換える前の範囲 `range` と同じ文字を指す範囲。置き換えた範囲と重なる場合と、空の
    /// `range` に置き換えが接する場合は `None`。
    pub(crate) fn shift_range(&self, range: Range<ByteOffset>) -> Option<Range<ByteOffset>> {
        let replaced_end = self.start + self.removed;
        if range.is_empty() && (self.start..=replaced_end).contains(&range.start.0) {
            None
        } else if range.end.0 <= self.start {
            Some(range)
        } else if range.start.0 >= replaced_end {
            let shift = |at: ByteOffset| ByteOffset(at.0 - self.removed + self.inserted);
            Some(shift(range.start)..shift(range.end))
        } else {
            None
        }
    }

    /// 先頭に表示していた `top` 行目と同じ内容を表示する行。置き換える行より上は変わらない。
    pub(crate) fn top_line(&self, top: usize) -> usize {
        match self.lines {
            Some(shift) if top > self.line => shift.follow(top),
            _ => top,
        }
    }
}

/// 本文の編集と同じUndo単位で戻す、保存に使うファイルの形式の変更（ADR-0047）。値は
/// [`crate::Document::format_override`]。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FormatChange {
    pub(crate) before: Option<FileFormat>,
    pub(crate) after: Option<FileFormat>,
}

/// 保存中のテキストを指すための、トランザクション途中の位置。
///
/// 保存が失敗したときにUndo単位が分かれないように、保存が成功するまでは区切らない。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Checkpoint {
    edit_count: usize,
    node: HistoryNodeId,
    selection: Selection,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HistoryEntry {
    pub before_node: HistoryNodeId,
    pub after_node: HistoryNodeId,
    pub edits: Vec<AppliedEdit>,
    pub selection_before: Selection,
    pub selection_after: Selection,
    checkpoints: Vec<Checkpoint>,
    pub format: Option<FormatChange>,
}

impl HistoryEntry {
    /// `checkpoints[index]` の位置で2つに分ける。
    fn split(mut self, index: usize) -> (Self, Self) {
        let checkpoint = self.checkpoints[index];
        let mut later = self.checkpoints.split_off(index);
        later.remove(0);
        for other in &mut later {
            other.edit_count -= checkpoint.edit_count;
        }
        let second = Self {
            before_node: checkpoint.node,
            after_node: self.after_node,
            edits: self.edits.split_off(checkpoint.edit_count),
            selection_before: checkpoint.selection,
            selection_after: self.selection_after,
            checkpoints: later,
            format: None,
        };
        self.after_node = checkpoint.node;
        self.selection_after = checkpoint.selection;
        (self, second)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OpenTransaction {
    pub selection_before: Selection,
    pub edits: Vec<AppliedEdit>,
    checkpoints: Vec<Checkpoint>,
    format: Option<FormatChange>,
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

    /// `node` の状態の本文を現在の本文にする編集を、適用する順に返す。2つ目の値が `true` の
    /// 編集は、打ち消す向きに適用する。`node` が今の履歴からたどれない場合は `None`。
    pub(crate) fn edits_since(&self, node: HistoryNodeId) -> Option<Vec<(&AppliedEdit, bool)>> {
        let done = if node == self.current_node {
            Some(self.undo_stack.len())
        } else {
            self.undo_stack
                .iter()
                .position(|entry| entry.before_node == node)
        };
        if let Some(from) = done {
            let open = self.open_transaction.iter().flat_map(|tx| &tx.edits);
            let edits = self.undo_stack[from..]
                .iter()
                .flat_map(|entry| &entry.edits)
                .chain(open);
            return Some(edits.map(|edit| (edit, false)).collect());
        }
        // `node` より前まで戻っている。Redoの並びは、`node` に近い側が先頭になる。
        let from = self
            .redo_stack
            .iter()
            .position(|entry| entry.after_node == node)?;
        let edits = self.redo_stack[from..]
            .iter()
            .flat_map(|entry| entry.edits.iter().rev());
        Some(edits.map(|edit| (edit, true)).collect())
    }

    /// `from` の状態の本文を `to` の状態の本文にする編集を、[`Self::edits_since`] と同じ形で
    /// 返す。どちらかが今の履歴からたどれない場合は `None`。
    pub(crate) fn edits_between(
        &self,
        from: HistoryNodeId,
        to: HistoryNodeId,
    ) -> Option<Vec<(&AppliedEdit, bool)>> {
        let mut edits = self.edits_since(from)?;
        let mut back = self.edits_since(to)?;
        // 現在の本文へ進んでから戻る、重複した部分を除く。
        while let (Some(&(ahead, ahead_inverted)), Some(&(behind, behind_inverted))) =
            (edits.last(), back.last())
            && std::ptr::eq(ahead, behind)
            && ahead_inverted == behind_inverted
        {
            edits.pop();
            back.pop();
        }
        edits.extend(
            back.into_iter()
                .rev()
                .map(|(edit, inverted)| (edit, !inverted)),
        );
        Some(edits)
    }

    /// Redoで `node` の状態へ進めるか。
    pub(crate) fn can_redo_to(&self, node: HistoryNodeId) -> bool {
        self.redo_stack.iter().any(|entry| entry.after_node == node)
    }

    pub fn begin_transaction(&mut self, selection_before: Selection) {
        if self.open_transaction.is_none() {
            self.open_transaction = Some(OpenTransaction {
                selection_before,
                edits: Vec::new(),
                checkpoints: Vec::new(),
                format: None,
            });
        }
    }

    /// 開いているトランザクションに、ファイルの形式の変更を含める。本文が変わらず形式だけが
    /// 変わる場合も、1つのUndo単位になる。
    pub(crate) fn record_format_change(&mut self, change: FormatChange) {
        self.redo_stack.clear();
        let transaction = self
            .open_transaction
            .as_mut()
            .expect("a transaction is open");
        transaction.format = Some(change);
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
                checkpoints: Vec::new(),
                format: None,
            };
            self.undo_stack.push(entry);
            self.current_node = after_node;
        }
    }

    pub fn commit_transaction(&mut self, selection_after: Selection) -> bool {
        let Some(tx) = self.open_transaction.take() else {
            return false;
        };
        if tx.edits.is_empty() && tx.format.is_none() {
            return false;
        }
        self.push_transaction(tx, selection_after);
        true
    }

    fn push_transaction(&mut self, mut tx: OpenTransaction, selection_after: Selection) {
        self.redo_stack.clear();
        // 末尾の区切りは確定後の状態と同じテキストを指すため、そのIDをそのまま使う。
        let after_node = match tx.checkpoints.last() {
            Some(&last) if last.edit_count == tx.edits.len() => {
                tx.checkpoints.pop();
                last.node
            }
            _ => self.alloc_node_id(),
        };
        self.undo_stack.push(HistoryEntry {
            before_node: self.current_node,
            after_node,
            edits: tx.edits,
            selection_before: tx.selection_before,
            selection_after,
            checkpoints: tx.checkpoints,
            format: tx.format,
        });
        self.current_node = after_node;
    }

    /// 現在のテキストを指すノードIDを返す。未コミットの編集がある場合は、[`Self::split_at`] で
    /// その位置を区切れるように記録する。
    pub(crate) fn checkpoint(&mut self, selection: Selection) -> HistoryNodeId {
        let edit_count = match &self.open_transaction {
            Some(tx) if !tx.edits.is_empty() => tx.edits.len(),
            _ => return self.current_node,
        };
        if let Some(last) = self
            .open_transaction
            .as_ref()
            .and_then(|tx| tx.checkpoints.last())
            && last.edit_count == edit_count
        {
            return last.node;
        }
        let node = self.alloc_node_id();
        if let Some(tx) = &mut self.open_transaction {
            tx.checkpoints.push(Checkpoint {
                edit_count,
                node,
                selection,
            });
        }
        node
    }

    /// `node` の位置で履歴を区切り、UndoとRedoがそこで止まるようにする。`node` が区切りとして
    /// 記録されていなければ何もしない。
    pub(crate) fn split_at(&mut self, node: HistoryNodeId) {
        let find = |checkpoints: &[Checkpoint]| checkpoints.iter().position(|c| c.node == node);

        if let Some(tx) = &mut self.open_transaction
            && let Some(index) = find(&tx.checkpoints)
        {
            let open = HistoryEntry {
                before_node: self.current_node,
                // 2つ目は開いたままのトランザクションになるため、終了側の値は使わない。
                after_node: node,
                edits: std::mem::take(&mut tx.edits),
                selection_before: tx.selection_before,
                selection_after: tx.selection_before,
                checkpoints: std::mem::take(&mut tx.checkpoints),
                format: tx.format.take(),
            };
            let (done, rest) = open.split(index);
            tx.selection_before = rest.selection_before;
            tx.edits = rest.edits;
            tx.checkpoints = rest.checkpoints;
            self.undo_stack.push(done);
            self.current_node = node;
            return;
        }

        if let Some((at, index)) = self
            .undo_stack
            .iter()
            .enumerate()
            .find_map(|(at, entry)| Some((at, find(&entry.checkpoints)?)))
        {
            let (first, second) = self.undo_stack.remove(at).split(index);
            self.undo_stack.splice(at..at, [first, second]);
        } else if let Some((at, index)) = self
            .redo_stack
            .iter()
            .enumerate()
            .find_map(|(at, entry)| Some((at, find(&entry.checkpoints)?)))
        {
            // Redoは末尾から取り出すため、後半を先に並べる。
            let (first, second) = self.redo_stack.remove(at).split(index);
            self.redo_stack.splice(at..at, [second, first]);
        }
    }

    pub(crate) fn pop_undo(&mut self) -> Option<HistoryEntry> {
        // Close any dangling open transaction before undoing so its edits can be reverted cleanly.
        if let Some(tx) = self.open_transaction.take()
            && !tx.edits.is_empty()
        {
            let fallback_sel = tx.selection_before;
            self.push_transaction(tx, fallback_sel);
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
    let point = buffer.byte_to_point(start);
    let line_was_empty = point.byte_col == 0 && buffer.line_end_byte(point.line) == Some(start);
    buffer.replace(clamped_range.clone(), &edit.new_text);
    // 行の途中から編集した行は残る。空行の後ろへの行の追加と削除（末尾の行の `dd`、空行への
    // 行の貼り付け）も、編集の前後で空行が残る。改行で終わる内容は、空行自体を削除または
    // 追加している。
    let keeps_start_line = point.byte_col > 0
        || (line_was_empty
            && buffer.line_end_byte(point.line) == Some(start)
            && !old_text.ends_with('\n')
            && !edit.new_text.ends_with('\n'));
    AppliedEdit {
        range: clamped_range,
        old_text,
        new_text: edit.new_text,
        first_moved_line: point.line + usize::from(keeps_start_line),
    }
}
