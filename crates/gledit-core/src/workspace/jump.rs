//! 移動履歴の記録と、`Ctrl+o` / `Ctrl+i` の移動（ADR-0017）。

use std::collections::HashSet;
use std::path::Path;

use super::{Workspace, absolute};
use crate::jump::{JumpDirection, JumpEntry, TargetPosition};
use crate::{ByteOffset, DocumentId};

impl Workspace {
    /// アクティブなビューのカーソル位置。
    pub(super) fn current_place(&self) -> JumpEntry {
        let point = self
            .document()
            .buffer()
            .byte_to_point(self.view().selection().head);
        JumpEntry {
            document: Some(self.view().document_id()),
            path: self.file().map(|file| file.path.clone()),
            canonical_path: self.file().map(|file| file.canonical_path.clone()),
            line: point.line,
            byte_col: point.byte_col,
            anchor: None,
        }
    }

    /// 開いている `document` の `at` へ、アクティブペインで移る。移る前の位置は移動履歴に残る。
    pub(super) fn jump_to_offset(&mut self, document: DocumentId, at: ByteOffset) {
        let point = self.documents[&document]
            .document
            .buffer()
            .byte_to_point(at);
        // 外部の変更の再読み込みで移り直せるように、行と行内の位置で指定する。
        let position = TargetPosition::Byte {
            line: point.line,
            byte_col: point.byte_col,
        };
        let from = self.current_place();
        self.show_document(document, Some(position));
        let origin = self.record_jump(from);
        self.hold_goto(Some(position), origin);
    }

    /// `jump` を実行し、別のファイルか別の行へ移った場合は、移る前の位置を履歴に残す。
    pub(super) fn record_jump_by(&mut self, jump: impl FnOnce(&mut Self)) {
        let from = self.current_place();
        jump(self);
        self.record_jump(from);
    }

    /// `from` から現在の位置へ移った後に呼ぶ。同じ行にいて履歴に残さなかった場合は、`from` を
    /// 返す。
    pub(super) fn record_jump(&mut self, from: JumpEntry) -> Option<JumpEntry> {
        // 移動で置き換えた空の無名バッファには戻れない。
        if from
            .document
            .is_some_and(|id| !self.documents.contains_key(&id))
        {
            return None;
        }
        if self.current_place().is_same_line(&from) {
            return Some(from);
        }
        self.sync_jumps();
        let from = self.anchored(from);
        self.pane_mut().jumps.record(from);
        None
    }

    /// 開いている文書の位置は、編集に追従させる。
    fn anchored(&mut self, mut place: JumpEntry) -> JumpEntry {
        if let Some(entry) = place.document.and_then(|id| self.documents.get_mut(&id)) {
            place.anchor = Some(entry.document.add_line_anchor(place.line));
        }
        place
    }

    /// すべてのペインの履歴の行番号を、現在の本文の行にする。
    fn sync_jumps(&mut self) {
        let documents = &self.documents;
        for pane in self.panes.values_mut() {
            pane.jumps.refresh(|document, anchor| {
                let text = &documents.get(&document)?.document;
                // 末尾の行を削除した位置は、同じ行かを判定する前に本文内に収める。
                let last = text.buffer().line_count().saturating_sub(1);
                Some(text.anchored_line(anchor)?.min(last))
            });
        }
        // どのペインの履歴からも外れた件の位置は、追従をやめる。
        for (&id, entry) in &mut self.documents {
            let used: HashSet<_> = self
                .panes
                .values()
                .flat_map(|pane| pane.jumps.anchors(id))
                .collect();
            entry
                .document
                .retain_line_anchors(|anchor| used.contains(&anchor));
        }
    }

    /// `document` がファイルと結び付いたときに呼ぶ。
    pub(super) fn attach_jumps(&mut self, document: DocumentId) {
        let Some(entry) = self.documents.get_mut(&document) else {
            return;
        };
        let Some(file) = &entry.file else {
            return;
        };
        let spelled = absolute(&file.path);
        let text = &mut entry.document;
        for pane in self.panes.values_mut() {
            pane.jumps.attach(
                document,
                file,
                |path| absolute(path) == spelled,
                |line| text.add_line_anchor(line),
            );
        }
    }

    pub(super) fn navigate_jumps(&mut self, direction: JumpDirection) {
        // 読み込みを待つ移動は表示がまだ変わらないため、ここでLSPの要求を取り消す。
        self.cancel_lsp_request();
        self.interrupt_pending_open();
        self.follow_jumps(direction);
    }

    fn follow_jumps(&mut self, direction: JumpDirection) {
        self.sync_jumps();
        let Some((id, entry)) = self.pane().jumps.target(&self.current_place(), direction) else {
            self.status_message.get_or_insert_with(|| {
                match direction {
                    JumpDirection::Older => "Already at oldest position",
                    JumpDirection::Newer => "Already at newest position",
                }
                .to_string()
            });
            return;
        };
        let position = entry.position();
        let open = entry
            .document
            .or_else(|| self.find_document(entry.path.as_deref()?));
        match open {
            Some(document) => self.arrive_at_jump(id, document, Some(position)),
            // 閉じた文書の件には、必ずパスがある。
            None => {
                if let Some(path) = entry.path {
                    self.reopen_for_jump(path, position, id, direction);
                }
            }
        }
    }

    /// 開いている `document` の、履歴の件の位置へ移る。
    pub(super) fn arrive_at_jump(
        &mut self,
        id: u64,
        document: DocumentId,
        position: Option<TargetPosition>,
    ) {
        self.step_jumps(id);
        self.show_document(document, position);
        self.hold_goto(position, None);
    }

    /// 履歴の `id` の件へ移る直前に呼ぶ。
    pub(super) fn step_jumps(&mut self, id: u64) {
        self.sync_jumps();
        let current = self.current_place();
        let current = self.anchored(current);
        self.pane_mut().jumps.step(id, current);
    }

    /// 開き直すファイルがなくなっていたため、その件を飛ばして次の件へ移る。
    pub(super) fn skip_missing_jump(&mut self, path: &Path, direction: JumpDirection) {
        self.status_message = Some(format!("File not found: {}", path.display()));
        self.pane_mut().jumps.forget(path);
        self.follow_jumps(direction);
    }
}
