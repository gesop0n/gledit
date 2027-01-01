//! 正規表現のコンパイル、スマートケース、置換文字列のキャプチャ展開と、安全上限（ADR-0054）。
//!
//! 文書内検索、プロジェクトGrep、置換で共有する。照合は呼び出し側が1行ずつ行うため、一致は行を
//! またがない。

use std::fmt;
use std::str::Chars;

use regex::{Captures, Regex, RegexBuilder};

use crate::search::CaseSensitivity;

/// 正規表現の検索語の長さ（UTF-8バイト）の上限。
pub const REGEX_PATTERN_LIMIT: usize = 1_000;

/// コンパイル後の正規表現の大きさ（バイト）の上限。検索欄への入力のたびにUIスレッドでコンパイル
/// するため、大きくなりすぎる検索語は受け付けない。
const REGEX_SIZE_LIMIT: usize = 4 * 1024 * 1024;

/// 照合中に使う遅延DFAのキャッシュ（バイト）の上限。
const REGEX_DFA_SIZE_LIMIT: usize = 4 * 1024 * 1024;

/// 正規表現で照合する1行の長さ（UTF-8バイト）の上限。`regex` で一致を順に列挙する時間は、最悪の
/// 場合に行の長さの2乗になる。
pub const REGEX_LINE_LIMIT: usize = 256 * 1024;

/// 正規表現の置換1回で、キャプチャを展開して挿入する文字列の合計（UTF-8バイト）の上限。
pub const SUBSTITUTE_EXPANSION_LIMIT: usize = 16 * 1024 * 1024;

/// 正規表現で照合できない理由。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegexError {
    PatternTooLong {
        limit: usize,
    },
    CompiledTooBig {
        limit: usize,
    },
    /// 構文の誤り。後方参照と先読み・後読みも含む。
    Syntax(String),
    /// 1始まりの行番号 `line` の行が長すぎる。
    LineTooLong {
        line: usize,
        limit: usize,
    },
}

impl fmt::Display for RegexError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PatternTooLong { limit } => write!(f, "Regex is longer than {limit} bytes"),
            Self::CompiledTooBig { limit } => {
                write!(f, "Regex is too large (limit: {limit} bytes)")
            }
            Self::Syntax(message) => write!(f, "Invalid regex: {message}"),
            Self::LineTooLong { line, limit } => write!(
                f,
                "Line {line} is too long for regex search (limit: {limit} bytes)"
            ),
        }
    }
}

impl std::error::Error for RegexError {}

/// `pattern` をコンパイルする。[`CaseSensitivity::Smart`] は、大文字のリテラルがなければ大文字と
/// 小文字を区別しない。
pub(crate) fn compile(pattern: &str, case: CaseSensitivity) -> Result<Regex, RegexError> {
    if pattern.len() > REGEX_PATTERN_LIMIT {
        return Err(RegexError::PatternTooLong {
            limit: REGEX_PATTERN_LIMIT,
        });
    }
    let ignore_case = match case {
        CaseSensitivity::Smart => !has_uppercase_literal(pattern),
        CaseSensitivity::IgnoreCase => true,
        CaseSensitivity::Exact => false,
    };
    RegexBuilder::new(pattern)
        .case_insensitive(ignore_case)
        .size_limit(REGEX_SIZE_LIMIT)
        .dfa_size_limit(REGEX_DFA_SIZE_LIMIT)
        .build()
        .map_err(|error| match error {
            regex::Error::CompiledTooBig(limit) => RegexError::CompiledTooBig { limit },
            error => {
                // 構文の誤りの説明は、位置を示す複数行の後に理由が続く。1行で表示できるように
                // 理由だけを残す。
                let message = error.to_string();
                let reason = message.lines().last().unwrap_or_default();
                RegexError::Syntax(reason.trim_start_matches("error: ").to_string())
            }
        })
}

/// `line`（0始まりの行番号 `number`、改行を除く）を照合できる長さか。
pub(crate) fn check_line_length(number: usize, line: &str) -> Result<(), RegexError> {
    if line.len() > REGEX_LINE_LIMIT {
        return Err(RegexError::LineTooLong {
            line: number + 1,
            limit: REGEX_LINE_LIMIT,
        });
    }
    Ok(())
}

/// 置換文字列 `template` の `$0`・`$1`・`${name}`・`$$` を展開する。定義されていない番号と名前は
/// 空文字列にし、それ以外の `$` は文字のまま残す。展開した長さが `budget` を超える場合は `None`。
pub(crate) fn expand(captures: &Captures<'_>, template: &str, budget: usize) -> Option<String> {
    let group = |name: &str| {
        let found = match name.parse() {
            Ok(number) => captures.get(number),
            Err(_) => captures.name(name),
        };
        found.map_or("", |found| found.as_str())
    };
    let mut expanded = String::new();
    let mut rest = template;
    loop {
        // 同じグループを何度も参照すると長くなるため、追加するたびに確かめる。
        if expanded.len() > budget {
            return None;
        }
        let Some((literal, after)) = rest.split_once('$') else {
            break;
        };
        expanded.push_str(literal);
        let digits = after.len()
            - after
                .trim_start_matches(|ch: char| ch.is_ascii_digit())
                .len();
        if let Some(after) = after.strip_prefix('$') {
            expanded.push('$');
            rest = after;
        } else if let Some((name, after)) = after
            .strip_prefix('{')
            .and_then(|braced| braced.split_once('}'))
        {
            expanded.push_str(group(name));
            rest = after;
        } else if digits > 0 {
            expanded.push_str(group(&after[..digits]));
            rest = &after[digits..];
        } else {
            expanded.push('$');
            rest = after;
        }
    }
    expanded.push_str(rest);
    (expanded.len() <= budget).then_some(expanded)
}

/// エスケープシーケンス、グループの名前とフラグ、`x` フラグのコメントを除いて、大文字を含むか。
/// `\D` や `(?U)` の大文字は検索する文字ではないため、大文字と小文字の区別に使わない。文字クラス内
/// の `(` と `?` は文字そのものを指すため、グループの始まりとみなさない。
fn has_uppercase_literal(pattern: &str) -> bool {
    let mut chars = pattern.chars();
    // `x` フラグが有効な間は、空白と、`#` から行末までが無視される。フラグはグループの終わりまで
    // 有効なため、グループの外の値を積んでおく。
    let mut verbose = false;
    let mut outer_verbose = Vec::new();
    let mut class_depth = 0_usize;
    while let Some(ch) = chars.next() {
        let in_class = class_depth > 0;
        match ch {
            '#' if verbose => skip_comment(&mut chars),
            _ if verbose && ch.is_whitespace() => {}
            '[' => {
                class_depth += 1;
                skip_class_prefix(&mut chars, verbose);
            }
            ']' if in_class => class_depth -= 1,
            // 集合演算の `&&`・`--`・`~~`。
            '&' | '-' | '~' if in_class && chars.as_str().starts_with(ch) => {
                chars.next();
            }
            '(' if !in_class => {
                let outer = verbose;
                skip_insignificant(&mut chars, verbose);
                if skip_group_header(&mut chars, &mut verbose) {
                    outer_verbose.push(outer);
                }
            }
            ')' if !in_class => verbose = outer_verbose.pop().unwrap_or(verbose),
            _ => {
                if ch == '\\' {
                    skip_escape(&mut chars, verbose);
                } else if ch.is_uppercase() {
                    return true;
                }
                if in_class && skip_range_end(&mut chars, verbose) {
                    return true;
                }
            }
        }
    }
    false
}

/// `[` の直後の `^` と、文字を指す `-` と `]` を読み飛ばす。先頭の `]` は、クラスの終わりではない。
fn skip_class_prefix(chars: &mut Chars<'_>, verbose: bool) {
    skip_insignificant(chars, verbose);
    consume(chars, "^");
    skip_insignificant(chars, verbose);
    let mut hyphen = false;
    while consume(chars, "-") {
        hyphen = true;
        skip_insignificant(chars, verbose);
    }
    if !hyphen {
        consume(chars, "]");
    }
}

/// クラス内の文字の後ろに範囲の `-` と終端があれば読み飛ばし、終端が大文字かを返す。終端の `[` は、
/// 入れ子のクラスの始まりではなく文字を指す。
fn skip_range_end(chars: &mut Chars<'_>, verbose: bool) -> bool {
    let mut ahead = chars.clone();
    skip_insignificant(&mut ahead, verbose);
    if !consume(&mut ahead, "-") {
        return false;
    }
    skip_insignificant(&mut ahead, verbose);
    // 後ろが `]` なら文字の `-`、`-` なら集合の差になる。
    if ahead.as_str().starts_with([']', '-']) {
        return false;
    }
    let uppercase = match ahead.next() {
        Some('\\') => {
            skip_escape(&mut ahead, verbose);
            false
        }
        end => end.is_some_and(char::is_uppercase),
    };
    *chars = ahead;
    uppercase
}

/// `\` より後ろの、エスケープシーケンスを読み飛ばす。
fn skip_escape(chars: &mut Chars<'_>, verbose: bool) {
    // `\pL` のクラス名や `\x4A` の16進数は、検索する文字ではない。
    let argument_len = match chars.next() {
        Some('p' | 'P') => 1,
        Some('x') => 2,
        Some('u') => 4,
        Some('U') => 8,
        _ => return,
    };
    // `x` フラグでは、引数の間にも空白を書ける。
    skip_insignificant(chars, verbose);
    if consume(chars, "{") {
        chars.find(|&ch| ch == '}');
    } else {
        for _ in 0..argument_len {
            skip_insignificant(chars, verbose);
            chars.next();
        }
    }
}

/// `(` より後ろの `?P<name>`・`?<name>`・`?flags` を読み飛ばし、`x` フラグを `verbose` に反映する。
/// グループを開かない `(?flags)` の場合は `false`。
fn skip_group_header(chars: &mut Chars<'_>, verbose: &mut bool) -> bool {
    if consume(chars, "?P<") || consume(chars, "?<") {
        // 後読みの `?<=` と `?<!` は、コンパイルで構文の誤りになる。
        chars.find(|&ch| ch == '>');
        return true;
    }
    if !consume(chars, "?") {
        return true;
    }
    let mut enabled = true;
    for ch in chars {
        match ch {
            '-' => enabled = false,
            'x' => *verbose = enabled,
            ':' => return true,
            ')' => return false,
            _ => {}
        }
    }
    true
}

/// `x` フラグが有効なら、空白とコメントを読み飛ばす。
fn skip_insignificant(chars: &mut Chars<'_>, verbose: bool) {
    if !verbose {
        return;
    }
    loop {
        match chars.as_str().chars().next() {
            Some('#') => skip_comment(chars),
            Some(ch) if ch.is_whitespace() => {
                chars.next();
            }
            _ => break,
        }
    }
}

fn skip_comment(chars: &mut Chars<'_>) {
    chars.find(|&ch| ch == '\n');
}

/// 残りが `prefix` で始まれば、読み飛ばして `true`。
fn consume(chars: &mut Chars<'_>, prefix: &str) -> bool {
    let Some(rest) = chars.as_str().strip_prefix(prefix) else {
        return false;
    };
    *chars = rest.chars();
    true
}
