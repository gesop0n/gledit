use serde_json::{Value, json};

use super::PendingLspRequest;
use crate::ByteOffset;
use crate::effect::WorkspaceEffect;
use crate::lsp::LspRequestKind;
use crate::workspace::Workspace;

impl Workspace {
    /// アクティブな文書について `kind` を要求する。サーバーが応答できなければ理由を表示する。
    pub(in crate::workspace) fn send_lsp_request(&mut self, kind: LspRequestKind) {
        // 前の要求の応答は使わない。
        self.cancel_lsp_request();
        self.interrupt_pending_open();
        // 開いた直後の文書も対象にし、`didOpen` が要求より先に届くようにする。
        self.sync_language_servers();
        let document = self.view().document_id();
        let (server, uri) = match self.lsp_request_target(document) {
            Ok(target) => target,
            Err(reason) => return self.report_lsp_request(reason),
        };
        if !server.capabilities.supports(kind) {
            return self.report_lsp_request(format!("LSP: {} is not supported", kind.label()));
        }

        // 応答が指す位置と、エディタの本文をそろえる。
        self.flush_lsp_changes(document);
        let scope = self.request_scope(kind);
        let request = self.alloc_request_id();
        let params = self.lsp_request_params(kind, &uri, scope.position());
        self.lsp
            .manager
            .request(server.id, server.generation, kind.method(), params, request);
        self.lsp_request = Some(PendingLspRequest {
            request,
            server: server.id,
            generation: server.generation,
            kind,
            scope,
        });
        self.effects
            .push(WorkspaceEffect::ScheduleLspRequestTimeout { request });
    }

    fn lsp_request_params(
        &self,
        kind: LspRequestKind,
        uri: &str,
        position: Option<ByteOffset>,
    ) -> Value {
        let mut params = json!({"textDocument": {"uri": uri}});
        if let Some(position) = position {
            let (line, character) = self.document().buffer().byte_to_line_utf16(position);
            params["position"] = json!({"line": line, "character": character});
        }
        if kind == LspRequestKind::References {
            // 宣言と利用箇所を、同じ一覧で見比べる（ADR-0030）。
            params["context"] = json!({"includeDeclaration": true});
        }
        params
    }
}
