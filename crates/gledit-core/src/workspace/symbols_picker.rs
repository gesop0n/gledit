//! ドキュメント内シンボルの一覧（`<Space>s`、ADR-0045）と、ワークスペースシンボルの検索
//! （`<Space>S`、ADR-0053）の要求と候補。絞り込みと選択は `picker` が扱う。

use serde_json::Value;

use super::{Overlay, Workspace};
use crate::effect::RequestId;
use crate::jump::TargetPosition;
use crate::lsp::{
    DocumentSymbols, LspRequestKind, WorkspaceSymbols, parse_document_symbols,
    parse_workspace_symbols,
};
use crate::vim::{KeyCode, KeyEvent, VimOutcome};

/// 種別の表記の表示列数。短い表記に空白を足して、シンボル名の左端をそろえる。
const KIND_COLUMNS: usize = 6;

impl Workspace {
    /// `<Space>s`。アクティブな文書のシンボルを要求する。保存の失敗の表示は残すため、呼び出し側は
    /// ステータスメッセージを消さずに呼ぶ。
    pub(super) fn request_document_symbols(&mut self) {
        if !self.showing_save_error {
            self.clear_status();
        }
        self.send_lsp_request(LspRequestKind::DocumentSymbol);
    }

    /// 要求した文書を表示している間に届いた応答を、一覧にする。
    pub(super) fn show_document_symbols(&mut self, result: &Value) {
        // 言語サーバーへ要求した文書には、ファイルがある。
        let Some(file) = self.file() else {
            return;
        };
        let buffer = self.document().buffer();
        let DocumentSymbols { symbols, truncated } =
            parse_document_symbols(result, &file.canonical_path, buffer);
        if symbols.is_empty() {
            return self.report_lsp_request("No symbols found".to_string());
        }
        // 続きのキーが一覧の検索欄へ渡らないように、入力の途中では開かない。
        if self.pending_keys().is_some() || self.file_tree.is_confirming_delete() {
            return;
        }
        let buffer = self.document().buffer();
        let tab_width = self.tab_width();
        let items = symbols
            .iter()
            .map(|symbol| {
                let position = TargetPosition::Utf16 {
                    line: symbol.line,
                    utf16_col: symbol.utf16_col,
                };
                let label = label(symbol.kind, &symbol.name, symbol.container.as_deref());
                (label, position.resolve(buffer, tab_width))
            })
            .collect();
        self.open_symbol_picker(items, truncated);
    }

    /// `<Space>S`。アクティブな文書の言語サーバーで検索できる場合に、検索のピッカーを開く。
    /// 保存の失敗の表示は残すため、呼び出し側はステータスメッセージを消さずに呼ぶ。
    pub(super) fn open_workspace_symbol_picker(&mut self) {
        if !self.showing_save_error {
            self.clear_status();
        }
        // 開いた直後の文書も、サーバーの対象にする。
        self.sync_language_servers();
        if let Err(reason) = self.lsp_request_server(LspRequestKind::WorkspaceSymbol) {
            return self.report_lsp_request(reason);
        }
        self.open_picker(Overlay::WorkspaceSymbolPicker);
    }

    /// Gitビューで `<Space>` の後に `S` を入力した場合は、検索のピッカーを開く。それ以外のキーは
    /// `None` を返し、Gitビューが処理する。
    pub(super) fn handle_git_symbol_search_key(&mut self, key: KeyEvent) -> Option<VimOutcome> {
        let follows_leader = self.git.pending_keys() == Some("Space");
        if !follows_leader
            || key.code != KeyCode::Char('S')
            || key.modifiers.ctrl
            || key.modifiers.meta
        {
            return None;
        }
        self.git.drop_pending();
        self.open_workspace_symbol_picker();
        Some(VimOutcome::Consumed)
    }

    /// 検索欄の待ち時間が過ぎた場合に、現在の検索語を言語サーバーへ要求する。
    pub(super) fn on_workspace_symbol_search_due(&mut self, request: RequestId) {
        if !self.begin_symbol_search(request) {
            return;
        }
        self.sync_language_servers();
        // 待つ間にサーバーが停止した場合は、理由を一覧にも表示する。
        if let Err(reason) = self.lsp_request_server(LspRequestKind::WorkspaceSymbol) {
            self.fail_symbol_search(&reason);
            return self.report_lsp_request(reason);
        }
        self.send_lsp_request(LspRequestKind::WorkspaceSymbol);
    }

    /// 検索の応答を一覧にする。
    pub(super) fn show_workspace_symbols(&mut self, result: &Value) {
        let WorkspaceSymbols { symbols, truncated } = parse_workspace_symbols(result);
        let items = symbols
            .into_iter()
            .map(|symbol| {
                let path = self.relative_to_workspace_root(&symbol.target.path);
                let location = format!("{path}:{}", symbol.target.line + 1);
                let label = label(symbol.kind, &symbol.name, symbol.container.as_deref());
                let location_chars = location.chars().count();
                (
                    format!("{label}  {location}"),
                    location_chars,
                    symbol.target,
                )
            })
            .collect();
        self.set_symbol_results(items, truncated);
    }
}

/// 種別、名前、親のシンボル名を並べた行。
fn label(kind: &str, name: &str, container: Option<&str>) -> String {
    let mut label = format!("{kind:<KIND_COLUMNS$} {name}");
    if let Some(container) = container {
        label.push_str("  ");
        label.push_str(container);
    }
    label
}
