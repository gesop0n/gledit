//! 診断の受け取り、件数とメッセージの取り出し、`]d` / `[d` の移動（ADR-0025）。

use serde_json::Value;

use super::{Focus, PaneFocus, Workspace};
use crate::editor::clamp_normal_cursor;
use crate::lsp::{
    DiagnosticSeverity, DocumentDiagnostic, LspServerId, ServerGeneration,
    parse_publish_diagnostics,
};
use crate::selection::Selection;
use crate::{ByteOffset, DocumentRevision, ViewId};

/// 下線を引く診断の件数。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DiagnosticCounts {
    pub errors: usize,
    pub warnings: usize,
}

/// `]d` / `[d` で選んだ診断。同じ位置の診断を順に選び、選んだもののメッセージを表示する。
/// カーソル、本文、診断のどれかが変わると使わない。
#[derive(Debug)]
pub(super) struct SelectedDiagnostic {
    view: ViewId,
    cursor: ByteOffset,
    revision: DocumentRevision,
    /// 診断の一覧内の番号と、選んだ時点の内容。
    index: usize,
    item: DocumentDiagnostic,
}

impl Workspace {
    /// 診断が届くか消えるたびに変わる番号。呼び出し側は、番号が変わった場合に描画し直す。
    pub fn diagnostics_revision(&self) -> u64 {
        self.lsp.diagnostics_revision
    }

    /// アクティブな文書の `Error` と `Warning` の件数。
    pub fn diagnostic_counts(&self) -> DiagnosticCounts {
        let mut counts = DiagnosticCounts::default();
        for item in self.active_diagnostics() {
            match item.severity {
                DiagnosticSeverity::Error => counts.errors += 1,
                DiagnosticSeverity::Warning => counts.warnings += 1,
                DiagnosticSeverity::Information | DiagnosticSeverity::Hint => {}
            }
        }
        counts
    }

    /// ステータスバーに表示する診断のメッセージ。`]d` / `[d` で選んだ診断があれば、その
    /// メッセージ。なければカーソルを含む診断、次に同じ行の診断を選び、重い方を優先して、同じ
    /// 重さでは前の方を選ぶ。操作のメッセージがある場合と、本文を表示するNormalモードで入力
    /// 途中の操作がない状態でない場合は `None`。
    pub fn diagnostic_message(&self) -> Option<&str> {
        if self.status_message.is_some()
            || self.active_focus() != Focus::Pane(PaneFocus::Editor)
            || !self.is_idle()
        {
            return None;
        }
        let items = self.active_diagnostics();
        if let Some(index) = self.selected_diagnostic() {
            return Some(&items[index].message);
        }
        let buffer = self.document().buffer();
        let head = self.view().selection().head;
        let line = buffer.byte_to_point(head).line;
        let line_start = buffer.line_start_byte(line)?;
        let line_end = buffer.line_end_byte(line)?;
        items
            .iter()
            .filter(|item| item.range.start == head || item.range.contains(&head))
            .min_by_key(|item| item.severity)
            .or_else(|| {
                items
                    .iter()
                    .filter(|item| {
                        item.range.start <= line_end
                            && (item.range.start >= line_start || item.range.end > line_start)
                    })
                    .min_by_key(|item| item.severity)
            })
            .map(|item| item.message.as_str())
    }

    pub(super) fn receive_diagnostics(
        &mut self,
        server: LspServerId,
        generation: ServerGeneration,
        params: &Value,
    ) {
        let Some(published) = parse_publish_diagnostics(params) else {
            return;
        };
        let Some((document, sent)) = self.synced_document(server, generation, &published.path)
        else {
            return;
        };
        if published.version.is_some_and(|version| version < sent) {
            return;
        }
        if self
            .entry_mut(document)
            .document
            .set_diagnostics(server, generation, &published)
        {
            self.lsp.diagnostics_revision += 1;
        }
    }

    /// 選んだ後にカーソル、本文、診断が変わっていれば忘れる。移動して戻っても、選び直すまでは
    /// カーソル位置から診断を選ぶ。
    pub(super) fn forget_stale_diagnostic(&mut self) {
        if self.selected_diagnostic().is_none() {
            self.lsp.selected_diagnostic = None;
        }
    }

    /// 選んだ診断の、一覧内の番号。
    fn selected_diagnostic(&self) -> Option<usize> {
        let selected = self.lsp.selected_diagnostic.as_ref()?;
        (selected.view == self.active_view_id()
            && selected.cursor == self.view().selection().head
            && selected.revision == self.document().revision()
            && self.active_diagnostics().get(selected.index) == Some(&selected.item))
        .then_some(selected.index)
    }

    /// `]d`（`forward`）と `[d`。位置の順に、同じ位置では重い順に1件ずつ移り、端まで進んだら
    /// 反対の端へ折り返す。
    pub(super) fn jump_to_diagnostic(&mut self, forward: bool) {
        self.interrupt_pending_open();
        let buffer = self.document().buffer();
        let head = self.view().selection().head;
        let items = self.active_diagnostics();
        let mut targets: Vec<_> = items
            .iter()
            .enumerate()
            .map(|(index, item)| {
                let at = clamp_normal_cursor(buffer, item.range.start);
                (at, item.severity, index)
            })
            .collect();
        targets.sort_unstable();
        let selected = self
            .selected_diagnostic()
            .and_then(|selected| targets.iter().position(|&(.., index)| index == selected));
        let target = match selected {
            Some(selected) => {
                let step = if forward { 1 } else { targets.len() - 1 };
                targets.get((selected + step) % targets.len())
            }
            None if forward => targets
                .iter()
                .find(|&&(at, ..)| at > head)
                .or(targets.first()),
            None => targets
                .iter()
                .rev()
                .find(|&&(at, ..)| at < head)
                .or(targets.last()),
        };
        let Some(&(at, _, index)) = target else {
            self.status_message = Some("No diagnostics".to_string());
            return;
        };
        let item = items[index].clone();
        self.record_jump_by(|ws| {
            let view = ws.active_view_mut();
            view.set_selection(Selection::cursor(at));
            view.set_goal_column(None);
            view.seen_cursor = None;
        });
        self.lsp.selected_diagnostic = Some(SelectedDiagnostic {
            view: self.active_view_id(),
            cursor: at,
            revision: self.document().revision(),
            index,
            item,
        });
    }

    fn active_diagnostics(&self) -> &[DocumentDiagnostic] {
        self.document()
            .diagnostics()
            .map_or(&[], |diagnostics| &diagnostics.items)
    }
}
