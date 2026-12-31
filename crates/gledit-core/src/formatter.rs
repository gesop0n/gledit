//! 外部フォーマッタの定義（ADR-0014）。このクレートはプロセスを起動しないため、実行は
//! 呼び出し側が行う。

use std::path::Path;

use crate::buffer::TextSnapshot;

/// 標準入力で本文を受け取り、整形した本文を標準出力へ書くコマンド。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FormatterSpec {
    pub program: &'static str,
    pub args: &'static [&'static str],
}

/// 拡張子とフォーマッタの対応。
const FORMATTERS: &[(&str, FormatterSpec)] = &[(
    "go",
    FormatterSpec {
        program: "gofmt",
        args: &[],
    },
)];

impl FormatterSpec {
    /// `path` の拡張子に対応するフォーマッタ。
    pub fn for_path(path: &Path) -> Option<Self> {
        let extension = path.extension()?;
        FORMATTERS
            .iter()
            .find(|(name, _)| extension == *name)
            .map(|&(_, spec)| spec)
    }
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
