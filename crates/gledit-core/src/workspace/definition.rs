//! 定義ジャンプ `gd` の応答の反映（ADR-0024）。要求の送信と待機は `lsp_request` が扱う。

use serde_json::Value;

use super::Workspace;
use crate::jump::TargetPosition;
use crate::lsp::{DefinitionTarget, parse_definitions};

impl Workspace {
    /// 候補が1件なら移り、2件以上なら選ぶ一覧を開く。
    pub(super) fn apply_definition(&mut self, result: &Value) {
        let mut targets = parse_definitions(result);
        match targets.len() {
            0 => self.report_lsp_request("No definition found".to_string()),
            1 => self.jump_to_definition(targets.remove(0)),
            _ => self.open_definition_picker(targets),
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
