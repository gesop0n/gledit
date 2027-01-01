//! `textDocument/hover` の応答を、ポップアップに表示するプレーンテキストの行にする（ADR-0032）。

use serde_json::Value;

use crate::display::DisplayLine;

const MAX_COLUMNS: usize = 72;

/// `contents` の `MarkupContent`、`MarkedString`、`MarkedString[]` を行にする。`null` など、
/// 表示する文字がない応答では空になる。
///
/// コードフェンスの行を除き、タブを `tab_width` の位置まで展開して、[`MAX_COLUMNS`] 表示列以下に
/// 折り返す。前後の空行は除き、続く空行は1行にまとめる。配列の要素の間は1行空ける。
pub(crate) fn parse_hover(result: &Value, tab_width: usize) -> Vec<String> {
    let parts = match result.get("contents") {
        Some(Value::Array(parts)) => parts.as_slice(),
        Some(part) => std::slice::from_ref(part),
        None => &[],
    };
    let mut lines = Vec::new();
    for text in parts.iter().filter_map(text_of) {
        push_blank(&mut lines);
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        for line in text.split('\n').filter(|line| !is_code_fence(line)) {
            let line = line.trim_end();
            if line.is_empty() {
                push_blank(&mut lines);
            } else {
                // 描画できない制御文字は置き換える。
                let line = line.replace(|ch: char| ch.is_control() && ch != '\t', "\u{fffd}");
                let display = DisplayLine::expand(&line, tab_width);
                lines.extend(display.wrap(MAX_COLUMNS).into_iter().map(str::to_string));
            }
        }
    }
    if lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    lines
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

fn push_blank(lines: &mut Vec<String>) {
    if lines.last().is_some_and(|last| !last.is_empty()) {
        lines.push(String::new());
    }
}
