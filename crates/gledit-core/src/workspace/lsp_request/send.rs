use serde_json::{Map, Value, json};

use super::{PendingLspRequest, RequestScope};
use crate::ByteOffset;
use crate::effect::{LspRequestSlot, WorkspaceEffect};
use crate::lsp::{LspRequestKind, ReadyServer};
use crate::workspace::Workspace;

impl Workspace {
    /// アクティブな文書か、開いているピッカーの検索語について `kind` を要求する。サーバーが
    /// 応答できなければ理由を表示し、`kind` のスコープの条件を満たさなければ送らない。
    pub(in crate::workspace) fn send_lsp_request(&mut self, kind: LspRequestKind) {
        self.send_lsp_request_with(kind, Map::new());
    }

    /// [`Self::send_lsp_request`] のパラメータに `arguments` の項目を追加して要求する。同じ名前の
    /// 項目は置き換える。
    pub(in crate::workspace) fn send_lsp_request_with(
        &mut self,
        kind: LspRequestKind,
        arguments: Map<String, Value>,
    ) -> Option<ReadyServer> {
        let scope = self.request_scope(kind);
        let slot = scope.slot();
        // 前の要求の応答は使わない。
        self.cancel_lsp_slot(slot);
        // 補完と検索の応答は表示を移さないため、読み込み中のファイルの表示は取りやめない。
        if matches!(slot, LspRequestSlot::Normal | LspRequestSlot::Edit) {
            self.interrupt_pending_open();
        }
        // 開いた直後の文書も対象にし、`didOpen` が要求より先に届くようにする。
        self.sync_language_servers();
        let document = self.view().document_id();
        let (server, uri) = match self.lsp_request_server(kind) {
            Ok(target) => target,
            Err(reason) => {
                self.report_lsp_request(reason);
                return None;
            }
        };
        if !self.is_current_scope(&scope) {
            if matches!(scope, RequestScope::Edit(_)) && self.documents[&document].is_saving() {
                self.report_lsp_request(format!(
                    "LSP: {} is not available while saving",
                    kind.label()
                ));
            }
            return None;
        }

        // 応答が指す位置と、エディタの本文をそろえる。ワークスペースシンボルの位置と、編集の要求の
        // 置き換えは表示していない文書も指すため、同じサーバーで開いている文書をすべてそろえる。
        if kind == LspRequestKind::WorkspaceSymbol || matches!(scope, RequestScope::Edit(_)) {
            self.flush_server_lsp_changes(server.id);
        } else {
            self.flush_lsp_changes(document);
        }
        if matches!(scope, RequestScope::Edit(_))
            && let Some(reason) = self.unsynced_origin(server.id, server.generation, document)
        {
            self.report_lsp_request(format!("LSP: {} is not available: {reason}", kind.label()));
            return None;
        }
        let request = self.alloc_request_id();
        let mut params = self.lsp_request_params(kind, &uri, scope.position());
        for (name, value) in arguments {
            params[name] = value;
        }
        self.lsp.manager.request(
            server.id,
            server.generation,
            kind.method(),
            params,
            request,
            scope.cancellation(),
        );
        self.lsp_requests.insert(
            slot,
            PendingLspRequest {
                request,
                server: server.id,
                generation: server.generation,
                document,
                kind,
                scope,
            },
        );
        self.effects
            .push(WorkspaceEffect::ScheduleLspRequestTimeout { request, slot });
        Some(server)
    }

    /// `kind` を要求するサーバーと、アクティブな文書のURI。要求できない場合は、表示する理由を
    /// 返す。
    pub(in crate::workspace) fn lsp_request_server(
        &self,
        kind: LspRequestKind,
    ) -> Result<(ReadyServer, String), String> {
        let (server, uri) = self.lsp_request_target(self.view().document_id())?;
        if !server.capabilities.supports(kind) {
            return Err(format!("LSP: {} is not supported", kind.label()));
        }
        Ok((server, uri))
    }

    fn lsp_request_params(
        &self,
        kind: LspRequestKind,
        uri: &str,
        position: Option<ByteOffset>,
    ) -> Value {
        if kind == LspRequestKind::WorkspaceSymbol {
            // 検索欄の未確定文字は含めない。
            let query = self
                .picker
                .as_ref()
                .map_or("", |picker| picker.query.as_str());
            return json!({"query": query});
        }
        // 候補・コードアクションの解決は、`arguments` で渡す項目そのものがパラメータになる。
        if matches!(
            kind,
            LspRequestKind::CompletionResolve | LspRequestKind::CodeActionResolve
        ) {
            return json!({});
        }
        let mut params = json!({"textDocument": {"uri": uri}});
        if let Some(position) = position {
            let (line, character) = self.document().buffer().byte_to_line_utf16(position);
            let position = json!({"line": line, "character": character});
            if kind == LspRequestKind::CodeAction {
                // コードアクションは、位置ではなく範囲と診断を受け取る。
                params["range"] = json!({"start": position, "end": position});
                params["context"] = json!({"diagnostics": []});
            } else {
                params["position"] = position;
            }
        }
        if kind == LspRequestKind::References {
            // 宣言と利用箇所を、同じ一覧で見比べる（ADR-0030）。
            params["context"] = json!({"includeDeclaration": true});
        }
        params
    }
}
