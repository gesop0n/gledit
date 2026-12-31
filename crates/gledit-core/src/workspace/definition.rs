//! 定義ジャンプ `gd` の要求と、応答の反映（ADR-0024）。
//!
//! 応答を待つ間に利用者が操作した場合は、要求を取り消して、後から突然移動しないようにする。

use serde_json::{Value, json};

use super::Workspace;
use super::lsp::LSP_NOT_READY;
use crate::effect::{RequestId, WorkspaceEffect};
use crate::jump::TargetPosition;
use crate::lsp::{
    DefinitionTarget, JsonRpcError, LspServerId, ServerGeneration, parse_definitions, single_line,
};
use crate::pane::PaneId;
use crate::{ByteOffset, DocumentId, DocumentRevision, ViewId};

/// 応答を待っている定義の要求。
#[derive(Debug)]
pub(super) struct PendingDefinition {
    request: RequestId,
    server: LspServerId,
    generation: ServerGeneration,
    origin: Origin,
}

/// 要求した時点の表示。変わった場合は、応答を使わない。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Origin {
    pane: PaneId,
    view: ViewId,
    document: DocumentId,
    revision: DocumentRevision,
    head: ByteOffset,
}

impl Workspace {
    fn origin(&self) -> Origin {
        Origin {
            pane: self.active_pane,
            view: self.active_view_id(),
            document: self.view().document_id(),
            revision: self.document().revision(),
            head: self.view().selection().head,
        }
    }

    /// 定義の要求を待つのをやめる。後から届く応答は使わない。
    pub(super) fn cancel_definition(&mut self) {
        if let Some(pending) = self.definition.take() {
            self.lsp.manager.forget_request(pending.request);
        }
    }

    /// `gd`。サーバーが応答できれば定義を要求し、できなければ理由を表示する。
    pub(super) fn go_to_definition(&mut self) {
        // 前の `gd` の応答は使わない。
        self.cancel_definition();
        self.interrupt_pending_open();
        // 開いた直後の文書も対象にし、`didOpen` が要求より先に届くようにする。
        self.sync_language_servers();
        let origin = self.origin();
        let (server, uri) = match self.lsp_request_target(origin.document) {
            Ok(target) => target,
            Err(reason) => {
                self.status_message = Some(reason);
                return;
            }
        };
        if !server.definition {
            self.status_message = Some("LSP: definition is not supported".to_string());
            return;
        }

        // 位置を指定する本文と、サーバーの本文をそろえる。
        self.flush_lsp_changes(origin.document);
        let (line, character) = self.document().buffer().byte_to_line_utf16(origin.head);
        let request = self.alloc_request_id();
        let params = json!({
            "textDocument": {"uri": uri},
            "position": {"line": line, "character": character},
        });
        self.lsp.manager.request(
            server.id,
            server.generation,
            "textDocument/definition",
            params,
            request,
        );
        self.definition = Some(PendingDefinition {
            request,
            server: server.id,
            generation: server.generation,
            origin,
        });
        self.effects
            .push(WorkspaceEffect::ScheduleLspRequestTimeout { request });
    }

    /// 要求した後に、利用者が操作するか本文が変わった場合と、サーバーが入れ替わった場合は、
    /// 定義の要求を取り消す。
    pub(super) fn cancel_stale_definition(&mut self) {
        let Some(pending) = &self.definition else {
            return;
        };
        if !self.is_idle() || self.origin() != pending.origin {
            self.cancel_definition();
        } else if self
            .lsp
            .manager
            .sync_options(pending.server, pending.generation)
            .is_none()
        {
            self.cancel_definition();
            // サーバーの失敗を知らせるメッセージがあれば残す。
            self.status_message
                .get_or_insert_with(|| LSP_NOT_READY.to_string());
        }
    }

    pub(super) fn on_definition_response(
        &mut self,
        request: RequestId,
        result: Result<Value, JsonRpcError>,
    ) {
        if !self.take_definition(request) {
            return;
        }
        match result {
            Ok(result) => {
                let mut targets = parse_definitions(&result);
                match targets.len() {
                    0 => self.report_definition("No definition found".to_string()),
                    1 => self.jump_to_definition(targets.remove(0)),
                    _ => self.open_definition_picker(targets),
                }
            }
            Err(error) => self.report_definition(format!(
                "LSP: definition failed: {}",
                single_line(&error.message)
            )),
        }
    }

    pub(super) fn on_lsp_request_timed_out(&mut self, request: RequestId) {
        if self.take_definition(request) {
            self.report_definition("LSP: definition timed out".to_string());
        }
    }

    /// `request` が有効な定義の要求なら、待つのをやめて `true` を返す。
    fn take_definition(&mut self, request: RequestId) -> bool {
        self.cancel_stale_definition();
        let waited = self
            .definition
            .as_ref()
            .is_some_and(|pending| pending.request == request);
        if waited {
            self.cancel_definition();
        }
        waited
    }

    /// 応答を待った結果を表示する。表示中の保存の失敗は上書きしない。
    fn report_definition(&mut self, message: String) {
        if !self.showing_save_error {
            self.status_message = Some(message);
        }
    }

    /// 定義の位置へ移る。移る前の位置は移動履歴に残る。
    pub(super) fn jump_to_definition(&mut self, target: DefinitionTarget) {
        let position = TargetPosition::Utf16 {
            line: target.line,
            utf16_col: target.utf16_col,
        };
        self.open_definition(&target.path, position);
    }
}
