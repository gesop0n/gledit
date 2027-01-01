use serde_json::Value;

use super::PendingLspRequest;
use crate::effect::RequestId;
use crate::lsp::{JsonRpcError, LspRequestKind, LspServerId, ServerGeneration, single_line};
use crate::workspace::{LocationPickerKind, Workspace};

impl Workspace {
    pub(in crate::workspace) fn on_lsp_response(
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
        match result {
            Ok(result) => self.apply_lsp_result(kind, server, generation, &result),
            Err(error) => {
                let message = single_line(&error.message);
                self.report_lsp_failure(kind, format!("LSP: {} failed: {message}", kind.label()));
            }
        }
    }

    pub(in crate::workspace) fn on_lsp_request_timed_out(&mut self, request: RequestId) {
        if let Some(kind) = self.take_lsp_request(|pending| pending.request == request) {
            self.report_lsp_failure(kind, format!("LSP: {} timed out", kind.label()));
        }
    }

    /// 応答を使えなかった理由を表示する。検索のピッカーは、結果を待ち続けないようにする。
    fn report_lsp_failure(&mut self, kind: LspRequestKind, message: String) {
        if kind == LspRequestKind::WorkspaceSymbol {
            self.fail_symbol_search(&message);
        }
        self.report_lsp_request(message);
        match kind {
            LspRequestKind::Completion => self.on_completion_failed(),
            LspRequestKind::CompletionResolve => self.accept_unresolved_completion(),
            _ => {}
        }
    }

    /// 有効な待機中の要求が `matches` を満たせば、待つのをやめて種別を返す。
    fn take_lsp_request(
        &mut self,
        matches: impl Fn(&PendingLspRequest) -> bool,
    ) -> Option<LspRequestKind> {
        self.cancel_stale_lsp_requests();
        let (&slot, pending) = self
            .lsp_requests
            .iter()
            .find(|(_, pending)| matches(pending))?;
        let kind = pending.kind;
        // 時間切れの要求は、サーバーではまだ処理中のことがあるため、取り消しの対象にする。
        self.cancel_lsp_slot(slot);
        Some(kind)
    }

    fn apply_lsp_result(
        &mut self,
        kind: LspRequestKind,
        server: LspServerId,
        generation: ServerGeneration,
        result: &Value,
    ) {
        let list = match kind {
            LspRequestKind::Definition => LocationPickerKind::Definitions,
            LspRequestKind::References => LocationPickerKind::References,
            LspRequestKind::TypeDefinition => LocationPickerKind::TypeDefinitions,
            LspRequestKind::Implementation => LocationPickerKind::Implementations,
            LspRequestKind::Hover => return self.show_hover(result, server, generation),
            LspRequestKind::DocumentSymbol => return self.show_document_symbols(result),
            LspRequestKind::WorkspaceSymbol => return self.show_workspace_symbols(result),
            LspRequestKind::Completion => {
                return self.show_completion(result, server, generation);
            }
            LspRequestKind::CompletionResolve => return self.accept_resolved_completion(result),
            LspRequestKind::PrepareRename => return self.on_prepare_rename(result),
            LspRequestKind::Rename => return self.on_rename(result),
            LspRequestKind::CodeAction => return self.show_code_actions(result),
            LspRequestKind::CodeActionResolve => return self.on_code_action_resolved(result),
        };
        self.apply_locations(kind, list, result);
    }
}
