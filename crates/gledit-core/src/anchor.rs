//! 編集、Undo、Redo、再読み込みに追従する行の位置（ADR-0017）。

use std::collections::HashMap;

use crate::history::{AppliedEdit, EditHistory, HistoryNodeId};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct AnchorId(u64);

#[derive(Debug, Clone, Copy)]
struct Anchor {
    /// `line` が指す本文の、履歴の位置。
    node: HistoryNodeId,
    line: usize,
    /// Redoから捨てた保存済みの本文と、その本文での行。
    saved: Option<(HistoryNodeId, usize)>,
}

impl Anchor {
    fn current_line(&self, history: &EditHistory) -> usize {
        history
            .edits_since(self.node)
            .map_or(self.line, |edits| replay(self.line, edits))
    }

    fn saved_line(&self, history: &EditHistory, saved_node: HistoryNodeId) -> usize {
        if let Some(edits) = history.edits_between(self.node, saved_node) {
            return replay(self.line, edits);
        }
        match self.saved {
            Some((node, line)) if node == saved_node => line,
            _ => self.current_line(history),
        }
    }
}

fn replay<'a>(line: usize, edits: impl IntoIterator<Item = (&'a AppliedEdit, bool)>) -> usize {
    edits.into_iter().fold(line, |line, (edit, inverted)| {
        edit.line_shift(inverted)
            .map_or(line, |shift| shift.follow(line))
    })
}

/// 1つの文書の行の位置。指された本文から現在の本文まで履歴をたどって行を求めるため、削除した
/// 行の位置はUndoすると元の行に戻る。
#[derive(Debug, Default)]
pub(crate) struct LineAnchors {
    anchors: HashMap<AnchorId, Anchor>,
    next_id: u64,
}

impl LineAnchors {
    /// 現在の本文の `line` 行目を指す位置を追加する。
    pub(crate) fn add(&mut self, line: usize, history: &EditHistory) -> AnchorId {
        let node = history.current_node();
        // 確定していない編集を含む本文は指せないため、その編集の前の行にする。
        let open = history.edits_since(node).unwrap_or_default();
        let line = replay(
            line,
            open.into_iter()
                .rev()
                .map(|(edit, inverted)| (edit, !inverted)),
        );
        self.next_id += 1;
        let id = AnchorId(self.next_id);
        self.anchors.insert(
            id,
            Anchor {
                node,
                line,
                saved: None,
            },
        );
        id
    }

    /// 現在の本文での行。
    pub(crate) fn line(&self, id: AnchorId, history: &EditHistory) -> Option<usize> {
        self.anchors
            .get(&id)
            .map(|anchor| anchor.current_line(history))
    }

    /// `saved_node` が指す保存済みの本文での行。その本文へたどれない場合は、現在の本文での行。
    pub(crate) fn saved_line(
        &self,
        id: AnchorId,
        history: &EditHistory,
        saved_node: HistoryNodeId,
    ) -> Option<usize> {
        self.anchors
            .get(&id)
            .map(|anchor| anchor.saved_line(history, saved_node))
    }

    pub(crate) fn retain(&mut self, keep: impl Fn(AnchorId) -> bool) {
        self.anchors.retain(|&id, _| keep(id));
    }

    /// 新しい編集を記録する前に呼ぶ。Redoで進める本文は捨てられるため、その本文を指す位置は
    /// 現在の本文へ移し、保存済みの本文が捨てられる場合はその行を控える。
    pub(crate) fn rebase_before_edit(&mut self, history: &EditHistory, saved_node: HistoryNodeId) {
        if !history.can_redo() {
            return;
        }
        let discards_saved = history.can_redo_to(saved_node);
        for anchor in self.anchors.values_mut() {
            if discards_saved {
                anchor.saved = Some((saved_node, anchor.saved_line(history, saved_node)));
            }
            if history.can_redo_to(anchor.node) {
                anchor.line = anchor.current_line(history);
                anchor.node = history.current_node();
            }
        }
    }

    /// 本文をディスクの内容に置き換える前に呼ぶ。保存していない編集は破棄されるため、保存済みの
    /// 本文の行にする。置き換えた後に [`Self::rebase`] を呼ぶ。
    pub(crate) fn revert_to_saved(&mut self, history: &EditHistory, saved_node: HistoryNodeId) {
        for anchor in self.anchors.values_mut() {
            anchor.line = anchor.saved_line(history, saved_node);
            anchor.saved = None;
        }
    }

    /// すべての位置が指す本文を `node` にする。行は変えない。
    pub(crate) fn rebase(&mut self, node: HistoryNodeId) {
        for anchor in self.anchors.values_mut() {
            anchor.node = node;
        }
    }
}
