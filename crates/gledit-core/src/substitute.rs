//! 置換 `:s` / `:%s` の構文解析と全件照合（ADR-0036、ADR-0054）。

use std::fmt;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use regex::Regex;

use crate::buffer::TextSnapshot;
use crate::position::ByteOffset;
use crate::regex_engine::{self, RegexError, SUBSTITUTE_EXPANSION_LIMIT};
use crate::search::{CANCEL_CHECK_LINES, CaseSensitivity, Matcher, line_content};

/// 1回の置換で扱う一致の上限。
pub const SUBSTITUTE_MATCH_LIMIT: usize = 100_000;

/// Visualの選択範囲を指す範囲指定。Visualで `:` を押すと、コマンドラインに最初から入る。
pub(crate) const VISUAL_RANGE: &str = "'<,'>";

/// 範囲に書く1行分のアドレス。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineAddress {
    /// `.`。
    Current,
    /// `$`。
    Last,
    /// 1始まりの行番号。
    Number(usize),
}

/// 置換の対象にする行の指定。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubstituteRange {
    /// 範囲の省略、または `.`。
    CurrentLine,
    /// `%`。
    WholeDocument,
    /// `'<,'>`。対象の行はVisualの選択範囲で決まる。
    VisualSelection,
    /// `開始,終了`、または単一の行アドレス。単一の場合は `start` と `end` が同じ。
    Lines {
        start: LineAddress,
        end: LineAddress,
    },
}

/// 置換の検索語、置換後の文字列、フラグ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubstituteSpec {
    pub pattern: String,
    pub replacement: String,
    /// `g`。行内のすべての一致を対象にする。
    pub global: bool,
    /// `c`。一致ごとに利用者が確認する。
    pub confirm: bool,
    pub case: CaseSensitivity,
    /// `r`。`pattern` を正規表現として照合し、`replacement` のキャプチャを展開する（ADR-0054）。
    pub regex: bool,
}

/// 解析した置換コマンド。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubstituteCommand {
    pub range: SubstituteRange,
    pub spec: SubstituteSpec,
}

/// 置換コマンドを実行できない理由。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubstituteError {
    InvalidRange(String),
    /// 検索語の後ろに区切り文字がない。
    MissingDelimiter(char),
    EmptyPattern,
    UnknownFlag(char),
    /// 1始まりの行番号 `line` が文書の外を指す。
    LineOutOfRange {
        line: usize,
        line_count: usize,
    },
    /// 開始の行が終了の行より後ろにある。
    ReversedRange {
        start: usize,
        end: usize,
    },
}

impl fmt::Display for SubstituteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRange(range) => write!(f, "Invalid range: {range}"),
            Self::MissingDelimiter(delimiter) => {
                write!(f, "Missing '{delimiter}' after the search pattern")
            }
            Self::EmptyPattern => f.write_str("Empty search pattern"),
            Self::UnknownFlag(flag) => write!(f, "Unknown substitute flag: {flag}"),
            Self::LineOutOfRange { line, line_count } => {
                write!(f, "Line {line} is out of range (1-{line_count})")
            }
            Self::ReversedRange { start, end } => write!(f, "Range is reversed: {start},{end}"),
        }
    }
}

impl std::error::Error for SubstituteError {}

impl SubstituteRange {
    /// 対象の行を、0始まりの行番号の範囲（終端は含まない）にする。`current_line` はカーソルの行
    /// （0始まり）、`line_count` は文書の行数。[`Self::VisualSelection`] の行はこの2つから
    /// 決まらないため、[`SubstituteError::InvalidRange`] になる。
    pub fn resolve(
        &self,
        current_line: usize,
        line_count: usize,
    ) -> Result<Range<usize>, SubstituteError> {
        let current = current_line + 1;
        let (start, end) = match *self {
            Self::CurrentLine => (current, current),
            Self::WholeDocument => (1, line_count),
            Self::VisualSelection => {
                return Err(SubstituteError::InvalidRange(VISUAL_RANGE.to_string()));
            }
            Self::Lines { start, end } => {
                let number = |address| match address {
                    LineAddress::Current => current,
                    LineAddress::Last => line_count,
                    LineAddress::Number(number) => number,
                };
                (number(start), number(end))
            }
        };
        if let Some(line) = [start, end]
            .into_iter()
            .find(|&line| line == 0 || line > line_count)
        {
            return Err(SubstituteError::LineOutOfRange { line, line_count });
        }
        if start > end {
            return Err(SubstituteError::ReversedRange { start, end });
        }
        Ok(start - 1..end)
    }

    fn parse(text: &str) -> Option<Self> {
        match text {
            "" | "." => Some(Self::CurrentLine),
            "%" => Some(Self::WholeDocument),
            VISUAL_RANGE => Some(Self::VisualSelection),
            _ => {
                let (start, end) = text.split_once(',').unwrap_or((text, text));
                Some(Self::Lines {
                    start: LineAddress::parse(start)?,
                    end: LineAddress::parse(end)?,
                })
            }
        }
    }
}

impl LineAddress {
    fn parse(text: &str) -> Option<Self> {
        match text {
            "." => Some(Self::Current),
            "$" => Some(Self::Last),
            // `usize` の解析は先頭の `+` を受け付けるため、数字だけかを先に確かめる。
            _ if text.bytes().all(|byte| byte.is_ascii_digit()) => {
                text.parse().ok().map(Self::Number)
            }
            _ => None,
        }
    }
}

/// `:` を除いたExコマンド `command` が置換コマンドなら、解析した結果を返す。置換コマンドでない
/// 場合は `None`。`s` または `substitute` の直後が区切り文字のコマンドを、置換コマンドとみなす。
pub fn parse_substitute(command: &str) -> Option<Result<SubstituteCommand, SubstituteError>> {
    let command = command.trim();
    // 範囲はASCIIの英字を含まないため、最初の英字がコマンド名の先頭になる。
    let name_start = command.find(|ch: char| ch.is_ascii_alphabetic())?;
    let (range, rest) = command.split_at(name_start);
    let rest = rest
        .strip_prefix("substitute")
        .or_else(|| rest.strip_prefix('s'))?;
    let mut body = rest.chars();
    let delimiter = body.next().filter(|&ch| is_delimiter(ch))?;
    Some(parse_parts(range, delimiter, body.as_str()))
}

/// `:` を除いたExコマンド `command` が `replace` と区切り文字で始まれば、プロジェクト横断置換の
/// 条件を解析した結果を返す（ADR-0058）。区切り文字とエスケープの規則は `:s` と同じである。常に
/// すべての一致を対象にし、確認はプレビューで行うため `c` は受け付けない。
pub fn parse_project_replace(command: &str) -> Option<Result<SubstituteSpec, SubstituteError>> {
    let mut body = command.trim().strip_prefix("replace")?.chars();
    let delimiter = body.next().filter(|&ch| is_delimiter(ch))?;
    Some(
        parse_spec(delimiter, body.as_str(), |flag| flag != 'c').map(|spec| SubstituteSpec {
            global: true,
            ..spec
        }),
    )
}

fn is_delimiter(ch: char) -> bool {
    ch.is_ascii_punctuation() && !matches!(ch, '\\' | '"')
}

/// 区切り文字より後ろの `body` を解析する。
fn parse_parts(
    range: &str,
    delimiter: char,
    body: &str,
) -> Result<SubstituteCommand, SubstituteError> {
    let range = SubstituteRange::parse(range)
        .ok_or_else(|| SubstituteError::InvalidRange(range.to_string()))?;
    let spec = parse_spec(delimiter, body, |_| true)?;
    Ok(SubstituteCommand { range, spec })
}

/// 区切り文字より後ろの `body` を、検索語、置換後の文字列、フラグに分けて解析する。`accepts` が
/// `false` を返すフラグは、未知のフラグとして扱う。
fn parse_spec(
    delimiter: char,
    body: &str,
    accepts: impl Fn(char) -> bool,
) -> Result<SubstituteSpec, SubstituteError> {
    let (pattern, rest) = split_field(body, delimiter);
    if pattern.is_empty() {
        return Err(SubstituteError::EmptyPattern);
    }
    let rest = rest.ok_or(SubstituteError::MissingDelimiter(delimiter))?;
    let (replacement, flags) = split_field(rest, delimiter);
    let literal = |next| next == delimiter || next == '\\';

    let mut spec = SubstituteSpec {
        pattern: String::new(),
        replacement: unescape(replacement, literal),
        global: false,
        confirm: false,
        case: CaseSensitivity::Smart,
        regex: false,
    };
    for flag in flags.unwrap_or_default().chars() {
        match flag {
            _ if !accepts(flag) => return Err(SubstituteError::UnknownFlag(flag)),
            'g' => spec.global = true,
            'c' => spec.confirm = true,
            'i' => spec.case = CaseSensitivity::IgnoreCase,
            'I' => spec.case = CaseSensitivity::Exact,
            'r' => spec.regex = true,
            _ => return Err(SubstituteError::UnknownFlag(flag)),
        }
    }
    spec.pattern = if spec.regex {
        // 正規表現のエスケープは保つ。区切り文字を打ち消す `\` も、残すと文字そのものを指す。
        // ただし `\<` と `\>` は単語の境界を指すため、区切り文字なら `\` を除く。
        unescape(pattern, |next| {
            next == delimiter && matches!(delimiter, '<' | '>')
        })
    } else {
        unescape(pattern, literal)
    };
    Ok(spec)
}

/// `text` を、`\` で打ち消していない最初の区切り文字の前と後ろに分ける。区切り文字がなければ、
/// 後ろは `None`。
fn split_field(text: &str, delimiter: char) -> (&str, Option<&str>) {
    let mut chars = text.char_indices();
    while let Some((at, ch)) = chars.next() {
        if ch == delimiter {
            return (&text[..at], Some(&text[at + ch.len_utf8()..]));
        }
        if ch == '\\' {
            chars.next();
        }
    }
    (text, None)
}

/// `\` の後ろの文字が `strip` に当たれば `\` を除き、当たらなければ2文字とも残す。
fn unescape(field: &str, strip: impl Fn(char) -> bool) -> String {
    let mut unescaped = String::new();
    let mut chars = field.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            unescaped.push(ch);
            continue;
        }
        match chars.next() {
            Some(next) if strip(next) => unescaped.push(next),
            Some(next) => unescaped.extend(['\\', next]),
            None => unescaped.push('\\'),
        }
    }
    unescaped
}

/// 一致1件の置き換え。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubstituteMatch {
    pub range: Range<ByteOffset>,
    /// 置き換えた後の文字列。固定文字列の置換では、すべての一致が同じ確保を共有する。正規表現の
    /// 置換では、キャプチャを展開している。
    pub new_text: Arc<str>,
}

/// [`find_substitute_matches`] の結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubstituteMatchResult {
    Matched {
        /// 文書の順に並ぶ、重ならない一致。
        matches: Vec<SubstituteMatch>,
        /// 一致を含む行の数。
        matched_lines: usize,
    },
    /// 一致が `limit` 件を超える。一部だけを置換しないように、一致は返さない。
    TooMany {
        limit: usize,
    },
    /// 正規表現の置換で、展開した文字列の合計が `limit` バイトを超える。一致は返さない。
    TooLarge {
        limit: usize,
    },
    /// 正規表現で照合できない。
    Failed(RegexError),
    Canceled,
}

/// `lines`（0始まりの行番号、終端は含まない）の各行で、`spec` の検索語に一致する範囲を集めて、
/// 一致ごとの置き換えを作る。一致は行をまたがず、行内では左から重ならないように数える。
/// `spec.global` でなければ、各行の最初の一致だけを集める。`cancel` が `true` になると打ち切る。
///
/// 末尾の改行の後ろにある空行は、`lines` がその行だけを指す場合にだけ照合する。空の文書の行も
/// 照合する。
pub fn find_substitute_matches(
    snapshot: &TextSnapshot,
    spec: &SubstituteSpec,
    lines: Range<usize>,
    limit: usize,
    cancel: &AtomicBool,
) -> SubstituteMatchResult {
    match SubstituteMatcher::new(spec) {
        Ok(matcher) => matcher.find(snapshot, lines, limit, cancel),
        Err(error) => SubstituteMatchResult::Failed(error),
    }
}

/// `spec` の検索語をコンパイルした照合の条件。多くの本文を照合する呼び出し側は、1つを使い回す。
pub(crate) struct SubstituteMatcher<'a> {
    spec: &'a SubstituteSpec,
    regex: Option<Regex>,
    literal: Matcher<'a>,
    replacement: Arc<str>,
}

impl<'a> SubstituteMatcher<'a> {
    pub(crate) fn new(spec: &'a SubstituteSpec) -> Result<Self, RegexError> {
        let regex = spec
            .regex
            .then(|| regex_engine::compile(&spec.pattern, spec.case))
            .transpose()?;
        Ok(Self {
            spec,
            regex,
            literal: Matcher::with_case(&spec.pattern, spec.case),
            replacement: spec.replacement.as_str().into(),
        })
    }

    /// `line`（0始まりの行番号 `number`、改行を除く）に一致があるか。
    pub(crate) fn matches_line(&self, number: usize, line: &str) -> Result<bool, RegexError> {
        match &self.regex {
            Some(regex) => {
                regex_engine::check_line_length(number, line)?;
                Ok(regex.is_match(line))
            }
            None => Ok(self.literal.find_at(line, 0).is_some()),
        }
    }

    /// [`find_substitute_matches`] と同じ条件で、一致を集める。
    pub(crate) fn find(
        &self,
        snapshot: &TextSnapshot,
        lines: Range<usize>,
        limit: usize,
        cancel: &AtomicBool,
    ) -> SubstituteMatchResult {
        let per_line = if self.spec.global { usize::MAX } else { 1 };
        let mut matches = Vec::new();
        let mut expanded_len = 0;
        let mut matched_lines = 0;
        let mut line_start = 0;

        // 末尾の改行の後ろにある空行と、空の文書の行は、`raw_lines` に含まれない。改行は直前の行の
        // 終端なので、`%` のように複数の行を指す範囲では、改行の後ろへ挿入しない。
        let buffer = snapshot.buffer();
        let empty_last_line =
            !lines.is_empty() && buffer.line_start_byte(lines.start) == Some(buffer.byte_len());
        let all_lines = buffer
            .raw_lines()
            .map(Some)
            .chain(empty_last_line.then_some(None));

        for (number, raw) in all_lines.enumerate().take(lines.end) {
            if number % CANCEL_CHECK_LINES == 0 && cancel.load(Ordering::Relaxed) {
                return SubstituteMatchResult::Canceled;
            }
            let raw = raw.as_deref().unwrap_or_default();
            if number >= lines.start {
                let line = line_content(raw);
                let found_before = matches.len();
                let in_document = |range: Range<usize>| {
                    ByteOffset(line_start + range.start)..ByteOffset(line_start + range.end)
                };
                if let Some(regex) = &self.regex {
                    if let Err(error) = regex_engine::check_line_length(number, line) {
                        return SubstituteMatchResult::Failed(error);
                    }
                    for captures in regex.captures_iter(line).take(per_line) {
                        // 一致の多い長い行でも、行の途中で打ち切れるようにする。
                        if cancel.load(Ordering::Relaxed) {
                            return SubstituteMatchResult::Canceled;
                        }
                        if matches.len() == limit {
                            return SubstituteMatchResult::TooMany { limit };
                        }
                        let budget = SUBSTITUTE_EXPANSION_LIMIT - expanded_len;
                        let Some(new_text) =
                            regex_engine::expand(&captures, &self.spec.replacement, budget)
                        else {
                            return SubstituteMatchResult::TooLarge {
                                limit: SUBSTITUTE_EXPANSION_LIMIT,
                            };
                        };
                        expanded_len += new_text.len();
                        matches.push(SubstituteMatch {
                            range: in_document(captures.get_match().range()),
                            new_text: new_text.into(),
                        });
                    }
                } else {
                    let mut at = 0;
                    let found = std::iter::from_fn(|| {
                        let range = self.literal.find_at(line, at)?;
                        at = range.end;
                        Some(range)
                    });
                    for range in found.take(per_line) {
                        if matches.len() == limit {
                            return SubstituteMatchResult::TooMany { limit };
                        }
                        matches.push(SubstituteMatch {
                            range: in_document(range),
                            new_text: self.replacement.clone(),
                        });
                    }
                }
                matched_lines += usize::from(matches.len() > found_before);
            }
            line_start += raw.len();
        }

        SubstituteMatchResult::Matched {
            matches,
            matched_lines,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::{
        DocumentId, DocumentRevision, EditorCommand, ExCommand, KeyEvent, RequestId, SplitAxis,
        TaskSlot, TextBuffer, VimOutcome, VimState, Workspace, WorkspaceEffect, WorkspaceEvent,
    };

    fn parse(command: &str) -> SubstituteCommand {
        parse_substitute(command)
            .unwrap_or_else(|| panic!("{command:?} is not a substitute command"))
            .unwrap_or_else(|error| panic!("{command:?}: {error}"))
    }

    fn spec(pattern: &str) -> SubstituteSpec {
        parse(&format!("s/{pattern}/x")).spec
    }

    fn global(pattern: &str) -> SubstituteSpec {
        SubstituteSpec {
            global: true,
            ..spec(pattern)
        }
    }

    fn search(
        text: &str,
        spec: &SubstituteSpec,
        lines: Range<usize>,
        limit: usize,
    ) -> SubstituteMatchResult {
        let snapshot = TextBuffer::from_text(text).snapshot();
        find_substitute_matches(&snapshot, spec, lines, limit, &AtomicBool::new(false))
    }

    fn found(text: &str, spec: &SubstituteSpec) -> Vec<Range<usize>> {
        let lines = 0..TextBuffer::from_text(text).line_count();
        match search(text, spec, lines, SUBSTITUTE_MATCH_LIMIT) {
            SubstituteMatchResult::Matched { matches, .. } => matches
                .into_iter()
                .map(|found| found.range.start.0..found.range.end.0)
                .collect(),
            other => panic!("{other:?}"),
        }
    }

    /// [`spec`] の置換後の文字列 `x` で、`range` を置き換える一致。
    fn x_at(range: Range<usize>) -> SubstituteMatch {
        SubstituteMatch {
            range: ByteOffset(range.start)..ByteOffset(range.end),
            new_text: "x".into(),
        }
    }

    fn execute_ex(command: &str) -> ExCommand {
        let mut vim = VimState::new();
        vim.handle_key(KeyEvent::char(':'), false);
        vim.push_command_text(command);
        match vim.handle_key(KeyEvent::enter(), false) {
            VimOutcome::Command(EditorCommand::ExecuteExCommand(ex)) => ex,
            other => panic!("{command:?}: {other:?}"),
        }
    }

    #[test]
    fn a_range_is_omitted_or_written_with_line_addresses() {
        use LineAddress::{Current, Last, Number};
        let lines = |start, end| SubstituteRange::Lines { start, end };

        for (command, range) in [
            ("s/a/b", SubstituteRange::CurrentLine),
            (".s/a/b", SubstituteRange::CurrentLine),
            ("%s/a/b", SubstituteRange::WholeDocument),
            ("3s/a/b", lines(Number(3), Number(3))),
            ("$s/a/b", lines(Last, Last)),
            ("10,20s/a/b", lines(Number(10), Number(20))),
            (".,$s/a/b", lines(Current, Last)),
            ("'<,'>s/a/b/g", SubstituteRange::VisualSelection),
        ] {
            assert_eq!(parse(command).range, range, "{command:?}");
        }
    }

    #[test]
    fn a_range_resolves_to_the_lines_it_names() {
        for (command, lines) in [
            ("s/a/b", 2..3),
            ("%s/a/b", 0..10),
            ("1s/a/b", 0..1),
            ("$s/a/b", 9..10),
            ("2,4s/a/b", 1..4),
            (".,$s/a/b", 2..10),
            ("3,.s/a/b", 2..3),
        ] {
            assert_eq!(
                parse(command).range.resolve(2, 10),
                Ok(lines),
                "{command:?}"
            );
        }
    }

    #[test]
    fn a_range_outside_the_document_reversed_or_without_a_selection_does_not_resolve() {
        let out_of_range = |line| SubstituteError::LineOutOfRange {
            line,
            line_count: 10,
        };
        for (command, error) in [
            ("0s/a/b", out_of_range(0)),
            ("11s/a/b", out_of_range(11)),
            ("1,11s/a/b", out_of_range(11)),
            ("0,3s/a/b", out_of_range(0)),
            (
                "4,2s/a/b",
                SubstituteError::ReversedRange { start: 4, end: 2 },
            ),
            (
                "$,.s/a/b",
                SubstituteError::ReversedRange { start: 10, end: 3 },
            ),
            (
                "'<,'>s/a/b",
                SubstituteError::InvalidRange("'<,'>".to_string()),
            ),
        ] {
            assert_eq!(
                parse(command).range.resolve(2, 10),
                Err(error),
                "{command:?}"
            );
        }
    }

    #[test]
    fn punctuation_after_the_command_name_delimits_the_pattern_and_the_replacement() {
        for (command, pattern, replacement) in [
            ("s/old/new/", "old", "new"),
            ("substitute/old/new/", "old", "new"),
            ("s#src/a#src/b#", "src/a", "src/b"),
            ("s|a b| c d ", "a b", " c d"),
            ("  %s,a.b*,(c)  ", "a.b*", "(c)"),
            ("s/日本/にほん/", "日本", "にほん"),
            ("s_a_b_", "a", "b"),
        ] {
            let spec = parse(command).spec;
            assert_eq!(
                (spec.pattern.as_str(), spec.replacement.as_str()),
                (pattern, replacement),
                "{command:?}"
            );
        }
    }

    #[test]
    fn a_backslash_escapes_only_the_delimiter_and_itself() {
        for (command, pattern, replacement) in [
            (r"s/a\/b/c\/d/", "a/b", "c/d"),
            (r"s#a\#b#c/d#", "a#b", "c/d"),
            (r"s/a\\/b\\/", r"a\", r"b\"),
            (r"s/a\\\/b/c", r"a\/b", "c"),
            (r"s/\n\./\1\t/", r"\n\.", r"\1\t"),
            (r"s/a\#b/c\", r"a\#b", r"c\"),
        ] {
            let spec = parse(command).spec;
            assert_eq!(
                (spec.pattern.as_str(), spec.replacement.as_str()),
                (pattern, replacement),
                "{command:?}"
            );
        }
    }

    #[test]
    fn the_replacement_may_be_empty_and_the_last_delimiter_may_be_omitted() {
        for (command, replacement, global) in [
            ("s/old//g", "", true),
            ("s/old//", "", false),
            ("s/old/", "", false),
            ("s/old/new", "new", false),
        ] {
            let spec = parse(command).spec;
            assert_eq!(
                (spec.replacement.as_str(), spec.global),
                (replacement, global),
                "{command:?}"
            );
        }
    }

    #[test]
    fn flags_set_the_scope_the_confirmation_and_the_last_written_case_rule() {
        use CaseSensitivity::{Exact, IgnoreCase, Smart};
        for (flags, global, confirm, case) in [
            ("", false, false, Smart),
            ("g", true, false, Smart),
            ("c", false, true, Smart),
            ("gc", true, true, Smart),
            ("i", false, false, IgnoreCase),
            ("I", false, false, Exact),
            ("iI", false, false, Exact),
            ("Igi", true, false, IgnoreCase),
        ] {
            let spec = parse(&format!("s/a/b/{flags}")).spec;
            assert_eq!(
                (spec.global, spec.confirm, spec.case),
                (global, confirm, case),
                "{flags:?}"
            );
        }
    }

    #[test]
    fn a_malformed_substitution_reports_why_it_cannot_run() {
        let invalid = |range: &str| SubstituteError::InvalidRange(range.to_string());
        for (command, error) in [
            ("s//new/g", SubstituteError::EmptyPattern),
            ("s/", SubstituteError::EmptyPattern),
            ("s/old", SubstituteError::MissingDelimiter('/')),
            (r"s#old\#new", SubstituteError::MissingDelimiter('#')),
            ("s/a/b/x", SubstituteError::UnknownFlag('x')),
            ("s/a/b/g/", SubstituteError::UnknownFlag('/')),
            ("s/a/b/ g", SubstituteError::UnknownFlag(' ')),
            ("1,s/a/b", invalid("1,")),
            (",5s/a/b", invalid(",5")),
            ("1,2,3s/a/b", invalid("1,2,3")),
            ("+5s/a/b", invalid("+5")),
            (".,.+3s/a/b", invalid(".,.+3")),
            ("99999999999999999999s/a/b", invalid("99999999999999999999")),
            ("'<s/a/b", invalid("'<")),
            ("'>s/a/b", invalid("'>")),
            ("'>,'<s/a/b", invalid("'>,'<")),
            ("'<,$s/a/b", invalid("'<,$")),
            ("1,'>s/a/b", invalid("1,'>")),
        ] {
            assert_eq!(parse_substitute(command), Some(Err(error)), "{command:?}");
        }
    }

    #[test]
    fn commands_without_a_delimiter_after_the_name_are_not_substitutions() {
        for command in [
            "",
            "s",
            "%",
            "12",
            "sp",
            "sp a/b",
            "split /tmp/a",
            "sub/a/b",
            "s /a/b",
            r"s\a\b",
            r#"s"a"b"#,
            "s1a1b",
            "w s/a/b",
            "e s.txt",
            "noh",
        ] {
            assert_eq!(parse_substitute(command), None, "{command:?}");
        }
    }

    #[test]
    fn the_command_line_keeps_split_commands_apart_from_substitutions() {
        let split = |path: Option<&str>| ExCommand::Split {
            axis: SplitAxis::Horizontal,
            path: path.map(str::to_string),
        };
        for (command, expected) in [
            ("sp", split(None)),
            ("split a/b", split(Some("a/b"))),
            (
                "%s/a b/c d/g",
                ExCommand::Substitute(Ok(parse("%s/a b/c d/g"))),
            ),
            (
                "s//x",
                ExCommand::Substitute(Err(SubstituteError::EmptyPattern)),
            ),
        ] {
            assert_eq!(execute_ex(command), expected, "{command:?}");
        }
    }

    #[test]
    fn a_malformed_substitution_is_reported_in_the_status_bar() {
        let mut ws = Workspace::from_text("old");

        for ch in ":s/old/new/x".chars() {
            if ws.handle_key(KeyEvent::char(ch)) == VimOutcome::ExpectTextInput {
                ws.commit_text_input(&ch.to_string());
            }
        }
        ws.handle_key(KeyEvent::enter());

        assert_eq!(ws.status_message(), Some("Unknown substitute flag: x"));
    }

    #[test]
    fn only_the_first_match_of_each_line_is_found_without_the_global_flag() {
        let text = "aaaa\naa aa\nb";

        assert_eq!(found(text, &spec("aa")), [0..2, 5..7]);
        assert_eq!(found(text, &global("aa")), [0..2, 2..4, 5..7, 8..10]);
    }

    #[test]
    fn matches_are_byte_ranges_that_stay_inside_a_line() {
        let text = "日本 ab\r\nab\nxa\nbx 本";

        assert_eq!(found(text, &global("ab")), [7..9, 11..13]);
        assert_eq!(found(text, &global("本")), [3..6, 20..23]);
        assert!(found(text, &global("b\r")).is_empty());
    }

    #[test]
    fn only_the_lines_in_the_range_are_searched_and_counted() {
        let result = search("a a\na a\nb\na\na", &global("a"), 1..4, 10);

        assert_eq!(
            result,
            SubstituteMatchResult::Matched {
                matches: [4..5, 6..7, 10..11].map(x_at).into(),
                matched_lines: 2,
            }
        );
    }

    #[test]
    fn the_case_rule_decides_which_spellings_match() {
        use CaseSensitivity::{Exact, IgnoreCase, Smart};
        let text = "Éa éa ÉA";
        for (pattern, case, count) in [
            ("éa", Smart, 3),
            ("Éa", Smart, 1),
            ("Éa", IgnoreCase, 3),
            ("éa", Exact, 1),
            ("", Smart, 0),
            ("", Exact, 0),
        ] {
            let spec = SubstituteSpec {
                pattern: pattern.to_string(),
                case,
                ..global("a")
            };
            assert_eq!(found(text, &spec).len(), count, "{pattern:?} {case:?}");
        }
    }

    #[test]
    fn exceeding_the_limit_returns_no_matches_at_all() {
        let text = "a a\na";

        assert!(matches!(
            search(text, &global("a"), 0..2, 3),
            SubstituteMatchResult::Matched { matches, .. } if matches.len() == 3
        ));
        assert_eq!(
            search(text, &global("a"), 0..2, 2),
            SubstituteMatchResult::TooMany { limit: 2 }
        );
    }

    #[test]
    fn a_canceled_search_returns_no_matches() {
        let snapshot = TextBuffer::from_text("a\n").snapshot();

        let result =
            find_substitute_matches(&snapshot, &spec("a"), 0..1, 10, &AtomicBool::new(true));

        assert_eq!(result, SubstituteMatchResult::Canceled);
    }

    #[test]
    fn the_effect_searches_the_snapshot_and_identifies_the_request_in_its_event() {
        let effect = WorkspaceEffect::FindSubstituteMatches {
            request: RequestId(7),
            document: DocumentId(2),
            revision: DocumentRevision(3),
            snapshot: TextBuffer::from_text("ab\nab").snapshot(),
            spec: spec("b"),
            lines: 1..2,
            limit: SUBSTITUTE_MATCH_LIMIT,
            cancel: Arc::new(AtomicBool::new(false)),
        };
        assert_eq!(effect.request(), Some(RequestId(7)));
        assert_eq!(effect.slot(), Some(TaskSlot::Substitute));

        let Some(WorkspaceEvent::SubstituteMatchesFound {
            request,
            document,
            revision,
            result,
        }) = effect.run()
        else {
            panic!("the search reports its result");
        };

        assert_eq!(
            (request, document, revision),
            (RequestId(7), DocumentId(2), DocumentRevision(3))
        );
        assert_eq!(
            result,
            SubstituteMatchResult::Matched {
                matches: vec![x_at(4..5)],
                matched_lines: 1,
            }
        );
    }

    #[test]
    fn a_comment_of_the_x_flag_ends_at_a_newline_even_inside_a_class() {
        let text = "ab aB AB";
        for (pattern, matched) in [
            // コメントの後ろの `B` は大文字の指定になる。
            ("(?x) a # x\n B", &["aB"][..]),
            ("(?x)[a # B\n]b", &["ab", "aB", "AB"]),
        ] {
            let spec = SubstituteSpec {
                pattern: pattern.to_string(),
                regex: true,
                ..global("a")
            };

            let ranges = found(text, &spec);

            let found: Vec<&str> = ranges.into_iter().map(|range| &text[range]).collect();
            assert_eq!(found, matched, "{pattern:?}");
        }
    }

    #[test]
    fn the_matches_of_a_fixed_string_share_one_replacement_without_a_size_limit() {
        let replacement = "x".repeat(1024 * 1024);
        let spec = SubstituteSpec {
            replacement,
            ..global("a")
        };
        let text = "a".repeat(SUBSTITUTE_EXPANSION_LIMIT / (1024 * 1024) + 1);

        let SubstituteMatchResult::Matched { matches, .. } =
            search(&text, &spec, 0..1, SUBSTITUTE_MATCH_LIMIT)
        else {
            panic!("a fixed string substitution was rejected");
        };

        assert_eq!(matches.len(), text.len());
        assert!(
            matches
                .iter()
                .all(|found| Arc::ptr_eq(&found.new_text, &matches[0].new_text))
        );
    }
}
