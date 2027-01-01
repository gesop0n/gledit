//! 定義、参照、型定義、実装の応答の反映（ADR-0024、ADR-0030）。要求の送信と待機は
//! `lsp_request` が扱う。

use serde_json::Value;

use super::{LocationPickerKind, Workspace};
use crate::jump::TargetPosition;
use crate::lsp::{LocationTarget, Locations, LspRequestKind, parse_locations};

impl Workspace {
    /// 候補が1件なら移り、2件以上なら `list` の一覧を開く。参照は、1件でも一覧を開く。
    pub(super) fn apply_locations(
        &mut self,
        kind: LspRequestKind,
        list: LocationPickerKind,
        result: &Value,
    ) {
        let Locations {
            mut targets,
            truncated,
        } = parse_locations(result);
        if targets.is_empty() {
            return self.report_lsp_request(format!("No {} found", kind.label()));
        }
        // 参照が宣言の1件だけでも、画面が変わらずに結果が分からなくならないようにする。
        if targets.len() == 1 && list != LocationPickerKind::References {
            return self.jump_to_location(targets.remove(0));
        }
        self.open_location_picker(list, targets, truncated);
    }

    /// 候補の位置へ移る。移る前の位置は移動履歴に残る。
    pub(super) fn jump_to_location(&mut self, target: LocationTarget) {
        let position = TargetPosition::Utf16 {
            line: target.line,
            utf16_col: target.utf16_col,
        };
        self.open_definition(&target.path, position);
    }
}
