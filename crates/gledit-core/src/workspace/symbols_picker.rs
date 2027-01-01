//! ドキュメント内シンボルの一覧（`<Space>s`、ADR-0045）の要求と候補。絞り込みと選択は `picker`
//! が扱う。

use serde_json::Value;

use super::Workspace;
use crate::jump::TargetPosition;
use crate::lsp::{DocumentSymbols, LspRequestKind, Symbol, parse_document_symbols};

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
                (label(symbol), position.resolve(buffer, tab_width))
            })
            .collect();
        self.open_symbol_picker(items, truncated);
    }
}

/// 絞り込みの対象になる、種別、名前、親のシンボル名を並べた行。
fn label(symbol: &Symbol) -> String {
    let mut label = format!("{:<KIND_COLUMNS$} {}", symbol.kind, symbol.name);
    if let Some(container) = &symbol.container {
        label.push_str("  ");
        label.push_str(container);
    }
    label
}
