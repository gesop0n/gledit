//! 利用者の操作で起動するLSPリクエストの送信、待機、応答の振り分け（ADR-0028、ADR-0045）。
//!
//! 待つ要求は同時に1件だけにする。応答を待つ間に利用者が操作した場合は取り消して、後から突然
//! 表示が変わらないようにする。取り消す操作は、要求がカーソル位置と文書全体のどちらについて
//! 尋ねたかで異なる。

mod response;
mod scope;
mod send;

pub(super) use scope::Origin;
use scope::RequestScope;

use super::Workspace;
use crate::effect::RequestId;
use crate::lsp::{LspRequestKind, LspServerId, ServerGeneration};

/// 応答を待っている要求。
#[derive(Debug)]
pub(super) struct PendingLspRequest {
    request: RequestId,
    server: LspServerId,
    generation: ServerGeneration,
    kind: LspRequestKind,
    scope: RequestScope,
}

impl Workspace {
    /// 要求を待つのをやめる。後から届く応答は使わない。
    pub(super) fn cancel_lsp_request(&mut self) {
        if let Some(pending) = self.lsp_request.take() {
            self.lsp.manager.forget_request(pending.request);
        }
    }

    /// 要求の結果か、要求できない理由を表示する。表示中の保存の失敗は上書きしない。
    pub(super) fn report_lsp_request(&mut self, message: String) {
        if !self.showing_save_error {
            self.status_message = Some(message);
        }
    }
}
