//! 外部フォーマッタの定義（ADR-0014、ADR-0018）。このクレートはプロセスを起動しないため、
//! 実行は呼び出し側が行う。

use crate::buffer::TextSnapshot;

/// 標準入力で本文を受け取り、整形した本文を標準出力へ書くコマンド。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormatterSpec {
    pub program: String,
    pub args: Vec<String>,
}

/// 言語キーと、組み込みのフォーマッタのプログラム名と引数。
const FORMATTERS: &[(&str, &str, &[&str])] = &[("go", "gofmt", &[])];

/// 言語キー `key` の組み込みのフォーマッタ。
pub(crate) fn builtin_formatter(key: &str) -> Option<(&'static str, &'static [&'static str])> {
    FORMATTERS
        .iter()
        .find(|(language, _, _)| *language == key)
        .map(|&(_, program, args)| (program, args))
}

/// フォーマッタの標準入力へ渡す本文。改行をLFにそろえ、ファイルと同じように末尾にも改行を
/// 付ける。
pub fn formatter_input(snapshot: &TextSnapshot) -> String {
    if snapshot.is_empty() {
        return String::new();
    }
    let mut input = String::with_capacity(snapshot.byte_len().0 + 1);
    for line in 0..snapshot.line_count() {
        input.push_str(&snapshot.line_text(line).unwrap_or_default());
        input.push('\n');
    }
    input
}
