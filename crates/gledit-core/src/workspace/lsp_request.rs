//! 利用者の操作で起動するLSPリクエストの送信、待機、応答の振り分け（ADR-0028、ADR-0045、
//! ADR-0052）。
//!
//! 待つ要求は枠（[`LspRequestSlot`]）ごとに1件だけにする。応答を待つ間に利用者が操作した場合は
//! 取り消して、後から突然表示が変わらないようにする。取り消す操作は、要求のスコープで異なる。

mod response;
mod scope;
mod send;

pub(super) use scope::Origin;
use scope::RequestScope;

use super::Workspace;
use crate::DocumentId;
use crate::effect::{LspRequestSlot, RequestId};
use crate::lsp::{LspRequestKind, LspServerId, ServerGeneration};

/// 応答を待っている要求。
#[derive(Debug)]
pub(super) struct PendingLspRequest {
    request: RequestId,
    server: LspServerId,
    generation: ServerGeneration,
    /// 要求した時点のアクティブな文書。この文書を担当するサーバーが変わると、応答を使わない。
    document: DocumentId,
    kind: LspRequestKind,
    scope: RequestScope,
}

impl Workspace {
    /// 表示を移す操作やファイルを開く操作の前に呼ぶ。後から届く応答で表示や本文が変わらない
    /// ように、Normalモードで指示した要求と編集の要求を待つのをやめる。
    pub(super) fn cancel_lsp_request(&mut self) {
        self.cancel_lsp_slot(LspRequestSlot::Normal);
        self.cancel_lsp_slot(LspRequestSlot::Edit);
        self.close_rename_input();
        self.drop_code_action_listing();
    }

    /// `slot` の要求を待つのをやめる。後から届く応答は使わない。
    pub(super) fn cancel_lsp_slot(&mut self, slot: LspRequestSlot) {
        if let Some(pending) = self.lsp_requests.remove(&slot) {
            self.lsp.manager.cancel_request(pending.request);
        }
    }

    /// `kind` の応答を待っているか。
    pub(super) fn is_awaiting_lsp(&self, kind: LspRequestKind) -> bool {
        self.lsp_requests
            .values()
            .any(|pending| pending.kind == kind)
    }

    /// 要求の結果か、要求できない理由を表示する。表示中の保存の失敗は上書きしない。
    pub(super) fn report_lsp_request(&mut self, message: String) {
        if !self.showing_save_error {
            self.status_message = Some(message);
        }
    }
}
