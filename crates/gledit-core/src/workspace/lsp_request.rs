//! カーソル位置から起動するLSPリクエストの送信、待機、応答の振り分け（ADR-0028）。
//!
//! 待つ要求は同時に1件だけにする。応答を待つ間に利用者が操作した場合は取り消して、後から突然
//! 表示が変わらないようにする。

use serde_json::{Value, json};

use super::lsp::LSP_NOT_READY;
use super::{LocationPickerKind, Workspace};
use crate::effect::{RequestId, WorkspaceEffect};
use crate::lsp::{JsonRpcError, LspRequestKind, LspServerId, ServerGeneration, single_line};
use crate::pane::PaneId;
use crate::{ByteOffset, DocumentId, DocumentRevision, ViewId};

/// 応答を待っている要求。
#[derive(Debug)]
pub(super) struct PendingLspRequest {
    request: RequestId,
    server: LspServerId,
    generation: ServerGeneration,
    kind: LspRequestKind,
    origin: Origin,
}

/// ある時点の表示。要求した後に変わった場合は、応答を使わない。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Origin {
    pane: PaneId,
    view: ViewId,
    document: DocumentId,
    revision: DocumentRevision,
    pub(super) head: ByteOffset,
}

impl Workspace {
    pub(super) fn origin(&self) -> Origin {
        Origin {
            pane: self.active_pane,
            view: self.active_view_id(),
            document: self.view().document_id(),
            revision: self.document().revision(),
            head: self.view().selection().head,
        }
    }

    /// カーソル位置について `kind` を要求する。サーバーが応答できなければ理由を表示する。
    pub(super) fn request_at_cursor(&mut self, kind: LspRequestKind) {
        // 前の要求の応答は使わない。
        self.cancel_lsp_request();
        self.interrupt_pending_open();
        // 開いた直後の文書も対象にし、`didOpen` が要求より先に届くようにする。
        self.sync_language_servers();
        let origin = self.origin();
        let (server, uri) = match self.lsp_request_target(origin.document) {
            Ok(target) => target,
            Err(reason) => return self.report_lsp_request(reason),
        };
        if !server.capabilities.supports(kind) {
            return self.report_lsp_request(format!("LSP: {} is not supported", kind.label()));
        }

        // 位置を指定する本文と、サーバーの本文をそろえる。
        self.flush_lsp_changes(origin.document);
        let (line, character) = self.document().buffer().byte_to_line_utf16(origin.head);
        let request = self.alloc_request_id();
        let mut params = json!({
            "textDocument": {"uri": uri},
            "position": {"line": line, "character": character},
        });
        if kind == LspRequestKind::References {
            // 宣言と利用箇所を、同じ一覧で見比べる（ADR-0030）。
            params["context"] = json!({"includeDeclaration": true});
        }
        self.lsp
            .manager
            .request(server.id, server.generation, kind.method(), params, request);
        self.lsp_request = Some(PendingLspRequest {
            request,
            server: server.id,
            generation: server.generation,
            kind,
            origin,
        });
        self.effects
            .push(WorkspaceEffect::ScheduleLspRequestTimeout { request });
    }

    /// 要求を待つのをやめる。後から届く応答は使わない。
    pub(super) fn cancel_lsp_request(&mut self) {
        if let Some(pending) = self.lsp_request.take() {
            self.lsp.manager.forget_request(pending.request);
        }
    }

    /// ホバーの応答だけを待つのをやめる。応答は表示中の位置に重ねるため、表示位置が変わると
    /// 使えない。移動先を返すほかの要求は、待ち続ける。
    pub(super) fn cancel_hover_request(&mut self) {
        if self
            .lsp_request
            .as_ref()
            .is_some_and(|pending| pending.kind == LspRequestKind::Hover)
        {
            self.cancel_lsp_request();
        }
    }

    /// 要求した後に、利用者が操作するか本文が変わった場合と、サーバーが入れ替わった場合は、
    /// 要求を取り消す。
    pub(super) fn cancel_stale_lsp_request(&mut self) {
        let Some(pending) = &self.lsp_request else {
            return;
        };
        if !self.is_idle() || self.origin() != pending.origin {
            self.cancel_lsp_request();
        } else if self
            .lsp
            .manager
            .sync_options(pending.server, pending.generation)
            .is_none()
        {
            self.cancel_lsp_request();
            // サーバーの失敗を知らせるメッセージがあれば残す。
            self.status_message
                .get_or_insert_with(|| LSP_NOT_READY.to_string());
        }
    }

    pub(super) fn on_lsp_response(
        &mut self,
        server: LspServerId,
        generation: ServerGeneration,
        request: RequestId,
        result: Result<Value, JsonRpcError>,
    ) {
        let Some(kind) = self.take_lsp_request(|pending| {
            pending.request == request
                && pending.server == server
                && pending.generation == generation
        }) else {
            return;
        };
        let result = match result {
            Ok(result) => result,
            Err(error) => {
                return self.report_lsp_request(format!(
                    "LSP: {} failed: {}",
                    kind.label(),
                    single_line(&error.message)
                ));
            }
        };
        let list = match kind {
            LspRequestKind::Definition => LocationPickerKind::Definitions,
            LspRequestKind::References => LocationPickerKind::References,
            LspRequestKind::TypeDefinition => LocationPickerKind::TypeDefinitions,
            LspRequestKind::Implementation => LocationPickerKind::Implementations,
            LspRequestKind::Hover => return self.show_hover(&result, server, generation),
        };
        self.apply_locations(kind, list, &result);
    }

    pub(super) fn on_lsp_request_timed_out(&mut self, request: RequestId) {
        if let Some(kind) = self.take_lsp_request(|pending| pending.request == request) {
            self.report_lsp_request(format!("LSP: {} timed out", kind.label()));
        }
    }

    /// 有効な待機中の要求が `matches` を満たせば、待つのをやめて種別を返す。
    fn take_lsp_request(
        &mut self,
        matches: impl FnOnce(&PendingLspRequest) -> bool,
    ) -> Option<LspRequestKind> {
        self.cancel_stale_lsp_request();
        let kind = self
            .lsp_request
            .as_ref()
            .filter(|pending| matches(pending))?
            .kind;
        self.cancel_lsp_request();
        Some(kind)
    }

    /// 要求の結果か、要求できない理由を表示する。表示中の保存の失敗は上書きしない。
    pub(super) fn report_lsp_request(&mut self, message: String) {
        if !self.showing_save_error {
            self.status_message = Some(message);
        }
    }
}
