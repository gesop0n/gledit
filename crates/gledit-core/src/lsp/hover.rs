//! `textDocument/hover` の応答を、ポップアップに表示するプレーンテキストの行にする（ADR-0032）。

use serde_json::Value;

use crate::display::{PopupLineKind, PopupRows};

/// `contents` の `MarkupContent`、`MarkedString`、`MarkedString[]` を行にする。`null` など、
/// 表示する文字がない応答では空になる。
///
/// コードフェンスの行を除き、[`PopupRows::push`] でタブの展開と折り返しをする。前後の空行は除き、
/// 続く空行は1行にまとめる。配列の要素の間は1行空ける。
pub(crate) fn parse_hover(result: &Value, tab_width: usize) -> PopupRows {
    let parts = match result.get("contents") {
        Some(Value::Array(parts)) => parts.as_slice(),
        Some(part) => std::slice::from_ref(part),
        None => &[],
    };
    let mut rows = PopupRows::default();
    for text in parts.iter().filter_map(text_of) {
        // 要素の間と空行は、後に内容の行が続く場合だけ、1行の空行にする。
        let mut blank = true;
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        for line in text.split('\n').filter(|line| !is_code_fence(line)) {
            let line = line.trim_end();
            if line.is_empty() {
                blank = true;
                continue;
            }
            if std::mem::take(&mut blank) && rows.count() > 0 {
                rows.push(PopupLineKind::Body, "", "", tab_width);
            }
            rows.push(PopupLineKind::Body, "", line, tab_width);
        }
    }
    rows
}

/// `MarkedString` の文字列か、`MarkupContent` と `{ language, value }` の `value`。
fn text_of(part: &Value) -> Option<&str> {
    part.as_str().or_else(|| part.get("value")?.as_str())
}

fn is_code_fence(line: &str) -> bool {
    let line = line.trim_start();
    // 後ろにもバッククォートがある行は、行内のコード。
    line.strip_prefix("```")
        .is_some_and(|rest| !rest.trim_start_matches('`').contains('`'))
        || line.starts_with("~~~")
}
