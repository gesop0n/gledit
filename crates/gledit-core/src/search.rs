//! 文書内検索の照合と、一致の間の移動（ADR-0013）。
//!
//! 照合方式はこのモジュールに閉じ込め、呼び出し側は [`SearchQuery`] と [`SearchMatches`] だけを
//! 扱う。固定文字列と正規表現（ADR-0054）は [`SearchQuery::regex`] で切り替える。

use std::collections::VecDeque;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};

use regex::Regex;

use crate::buffer::{TextBuffer, TextSnapshot};
use crate::position::ByteOffset;
use crate::regex_engine::{self, RegexError};
use crate::word::is_word_char;

/// 1回の検索で返す一致の上限（ADR-0013）。
pub const SEARCH_MATCH_LIMIT: usize = 10_000;

/// 打ち切りの要求を確認する行の間隔。
pub(crate) const CANCEL_CHECK_LINES: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SearchDirection {
    Forward,
    Backward,
}

impl SearchDirection {
    pub const fn reversed(self) -> Self {
        match self {
            Self::Forward => Self::Backward,
            Self::Backward => Self::Forward,
        }
    }
}

/// 大文字と小文字の区別。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CaseSensitivity {
    /// 検索語に大文字がなければ区別せず、あれば区別する。
    Smart,
    IgnoreCase,
    Exact,
}

/// 検索条件。`pattern` に大文字がなければ、大文字と小文字を区別しない。一致は行をまたがない。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchQuery {
    pub pattern: String,
    /// 単語全体と一致する箇所だけを対象にする（`*` / `#`）。
    pub whole_word: bool,
    /// `pattern` を正規表現として照合する（ADR-0054）。
    pub regex: bool,
}

/// 文書内の一致。上限を超える場合は、検索の基準位置の周りにある連続した一致だけを持つ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchMatches {
    /// 文書の順に並ぶ、重ならない一致。
    ranges: Vec<Range<ByteOffset>>,
    /// `ranges` より前にあり、上限のために除いた一致の数。
    skipped: usize,
    /// `ranges` より後ろにも一致がある。
    has_more: bool,
    /// 除いた一致は、すべてこの位置以前から始まる。
    origin: ByteOffset,
    /// 正規表現で照合できなかった理由。この場合、一致はない。
    failure: Option<RegexError>,
}

/// [`SearchMatches::step`] の結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    Found {
        index: usize,
        wrapped: bool,
    },
    /// 移動先が手元の範囲の外にある。`origin` の周りを検索し直して、`from` から探し直す。
    /// `from` が `None` の場合は、文書の端から折り返して探す。
    Refill {
        origin: ByteOffset,
        from: Option<ByteOffset>,
    },
    NotFound,
}

impl SearchMatches {
    fn failed(failure: RegexError, origin: ByteOffset) -> Self {
        Self {
            ranges: Vec::new(),
            skipped: 0,
            has_more: false,
            origin,
            failure: Some(failure),
        }
    }

    pub(crate) fn ranges(&self) -> &[Range<ByteOffset>] {
        &self.ranges
    }

    pub(crate) fn failure(&self) -> Option<&RegexError> {
        self.failure.as_ref()
    }

    /// `ranges` の `index` 番目が、文書全体で何番目の一致か（1始まり）。
    pub(crate) fn number(&self, index: usize) -> usize {
        self.skipped + index + 1
    }

    /// 一致の件数の表示。後ろを数えていない場合は `+` を付ける。
    pub(crate) fn total_label(&self) -> String {
        let counted = self.skipped + self.ranges.len();
        let more = if self.has_more { "+" } else { "" };
        format!("{counted}{more}")
    }

    /// `from` の次の一致。`from` が `None` の場合は、`direction` の起点側の端にある一致。
    /// `end` は文書の長さ。
    pub(crate) fn step(
        &self,
        from: Option<ByteOffset>,
        direction: SearchDirection,
        end: ByteOffset,
    ) -> Step {
        let (Some(first), Some(last)) = (self.ranges.first(), self.ranges.last()) else {
            return Step::NotFound;
        };
        let refill = |origin, from| Step::Refill { origin, from };
        match direction {
            SearchDirection::Forward => {
                let index = match from {
                    Some(from) => {
                        if self.skipped > 0 && from < self.origin && from < first.start {
                            return refill(from, Some(from));
                        }
                        self.ranges.partition_point(|range| range.start <= from)
                    }
                    None if self.skipped > 0 => return refill(ByteOffset::ZERO, None),
                    None => 0,
                };
                if index < self.ranges.len() {
                    Step::Found {
                        index,
                        wrapped: false,
                    }
                } else if self.has_more {
                    refill(from.unwrap_or(ByteOffset::ZERO), from)
                } else if self.skipped > 0 {
                    refill(ByteOffset::ZERO, None)
                } else {
                    Step::Found {
                        index: 0,
                        wrapped: true,
                    }
                }
            }
            SearchDirection::Backward => {
                let index = match from {
                    Some(from) => {
                        if self.has_more && from > last.start {
                            return refill(from, Some(from));
                        }
                        self.ranges.partition_point(|range| range.start < from)
                    }
                    None if self.has_more => return refill(end, None),
                    None => self.ranges.len(),
                };
                if index > 0 {
                    Step::Found {
                        index: index - 1,
                        wrapped: false,
                    }
                } else if self.skipped > 0 {
                    refill(from.unwrap_or(end), from)
                } else if self.has_more {
                    refill(end, None)
                } else {
                    Step::Found {
                        index: self.ranges.len() - 1,
                        wrapped: true,
                    }
                }
            }
        }
    }
}

/// `query` に一致する範囲を、最大 `limit` 件集める。上限を超える場合は `origin` の前後を残す。
/// `cancel` が `true` になると途中で打ち切るため、その結果は使わないこと。正規表現が不正な場合と、
/// 正規表現で照合できない長さの行がある場合は、一致を返さずに理由を返す。
pub(crate) fn find_matches(
    snapshot: &TextSnapshot,
    query: &SearchQuery,
    origin: ByteOffset,
    limit: usize,
    cancel: &AtomicBool,
) -> SearchMatches {
    let buffer = snapshot.buffer();
    let matcher = match LineMatcher::new(&query.pattern, query.regex) {
        Ok(matcher) => matcher,
        Err(failure) => return SearchMatches::failed(failure, origin),
    };
    // `step` が同じ検索を繰り返さないように、`origin` の前後の両方に一致が残る件数にする。
    let limit = limit.max(4);
    let mut found: VecDeque<Range<ByteOffset>> = VecDeque::new();
    let mut skipped = 0;
    let mut has_more = false;
    let mut line_start = 0;

    // 空の文書の行は `raw_lines` に含まれないため、`^` などが一致するように追加する。末尾の改行の
    // 後ろにある空行は、Vimと同じように照合しない。
    let empty_document = buffer.is_empty().then_some(None);
    let lines = buffer.raw_lines().map(Some).chain(empty_document);

    'lines: for (number, raw) in lines.enumerate() {
        if number % CANCEL_CHECK_LINES == 0 && cancel.load(Ordering::Relaxed) {
            break;
        }
        let raw = raw.as_deref().unwrap_or_default();
        let line = line_content(raw);
        if query.regex
            && let Err(failure) = regex_engine::check_line_length(number, line)
        {
            return SearchMatches::failed(failure, origin);
        }
        let absolute = |range: &Range<usize>| {
            ByteOffset(line_start + range.start)..ByteOffset(line_start + range.end)
        };
        let accept = |range: &Range<usize>| {
            !query.whole_word || is_whole_word(buffer, &absolute(range), line, line_start)
        };
        for range in matcher.matches(line, accept) {
            // 一致の多い長い行でも、行の途中で打ち切れるようにする。
            if query.regex && cancel.load(Ordering::Relaxed) {
                break 'lines;
            }
            if found.len() == limit {
                if found.partition_point(|range| range.start <= origin) > limit / 2 {
                    found.pop_front();
                    skipped += 1;
                } else {
                    has_more = true;
                    break 'lines;
                }
            }
            found.push_back(absolute(&range));
        }
        line_start += raw.len();
    }

    SearchMatches {
        ranges: found.into(),
        skipped,
        has_more,
        origin,
        failure: None,
    }
}

/// 行単位の照合。文書内検索とプロジェクトGrepで共有する。
pub(crate) enum LineMatcher<'a> {
    Literal(Matcher<'a>),
    Regex(Regex),
}

impl<'a> LineMatcher<'a> {
    /// スマートケースの照合。
    pub(crate) fn new(pattern: &'a str, regex: bool) -> Result<Self, RegexError> {
        if regex {
            regex_engine::compile(pattern, CaseSensitivity::Smart).map(Self::Regex)
        } else {
            Ok(Self::Literal(Matcher::new(pattern)))
        }
    }

    /// 改行を含まない `line` の、`accept` が受け付ける重ならない一致を左から順に返す。固定文字列は、
    /// 受け付けない一致の次の文字から探し直す。正規表現は空の一致も返すが、直前の一致の終端に
    /// ある空の一致は返さない。
    pub(crate) fn matches<'s>(
        &'s self,
        line: &'s str,
        accept: impl Fn(&Range<usize>) -> bool + 's,
    ) -> impl Iterator<Item = Range<usize>> + 's {
        let mut at = 0;
        let mut found = match self {
            Self::Literal(_) => None,
            Self::Regex(regex) => Some(regex.find_iter(line)),
        };
        std::iter::from_fn(move || match self {
            Self::Literal(matcher) => loop {
                let range = matcher.find_at(line, at)?;
                if accept(&range) {
                    at = range.end;
                    return Some(range);
                }
                at = range.start + line[range.start..].chars().next().map_or(1, char::len_utf8);
            },
            Self::Regex(_) => found.as_mut()?.map(|found| found.range()).find(&accept),
        })
    }
}

/// 改行を含む行から、改行を除いた部分。
pub(crate) fn line_content(raw: &str) -> &str {
    raw.strip_suffix('\n')
        .map_or(raw, |line| line.strip_suffix('\r').unwrap_or(line))
}

/// 固定文字列の照合。文書内検索、プロジェクトGrep、置換で共有する。
pub(crate) enum Matcher<'a> {
    Exact(&'a str),
    /// 小文字にそろえた検索語。
    IgnoreCase(Vec<char>),
}

impl<'a> Matcher<'a> {
    /// スマートケースの照合。
    pub(crate) fn new(pattern: &'a str) -> Self {
        Self::with_case(pattern, CaseSensitivity::Smart)
    }

    pub(crate) fn with_case(pattern: &'a str, case: CaseSensitivity) -> Self {
        let exact = match case {
            CaseSensitivity::Smart => pattern.chars().any(char::is_uppercase),
            CaseSensitivity::IgnoreCase => false,
            CaseSensitivity::Exact => true,
        };
        if exact {
            Self::Exact(pattern)
        } else {
            Self::IgnoreCase(pattern.chars().flat_map(char::to_lowercase).collect())
        }
    }

    /// `line` の `at` バイト目以降にある、最初の一致のバイト範囲。空の検索語は一致しない。
    pub(crate) fn find_at(&self, line: &str, at: usize) -> Option<Range<usize>> {
        let rest = &line[at..];
        match self {
            Self::Exact("") => None,
            Self::Exact(pattern) => rest
                .find(pattern)
                .map(|start| at + start..at + start + pattern.len()),
            Self::IgnoreCase(needle) if needle.is_empty() => None,
            Self::IgnoreCase(needle) => rest.char_indices().find_map(|(start, _)| {
                let len = lowercase_prefix_len(&rest[start..], needle)?;
                Some(at + start..at + start + len)
            }),
        }
    }
}

/// `text` を小文字にすると `needle` で始まる場合の、対応する `text` のバイト数。
fn lowercase_prefix_len(text: &str, needle: &[char]) -> Option<usize> {
    let mut rest = needle;
    let mut len = 0;
    for ch in text.chars() {
        if rest.is_empty() {
            break;
        }
        // 小文字にすると複数の文字になる文字は、その全体が一致する場合だけ対象にする。
        for lower in ch.to_lowercase() {
            let (&expected, tail) = rest.split_first()?;
            if lower != expected {
                return None;
            }
            rest = tail;
        }
        len += ch.len_utf8();
    }
    rest.is_empty().then_some(len)
}

/// `range` の両端が書記素の境界で、前後の書記素が単語の文字ではないか。
fn is_whole_word(
    buffer: &TextBuffer,
    range: &Range<ByteOffset>,
    line: &str,
    line_start: usize,
) -> bool {
    if !buffer.is_grapheme_boundary(range.start) || !buffer.is_grapheme_boundary(range.end) {
        return false;
    }
    let word_at = |offset: usize| {
        line[offset - line_start..]
            .chars()
            .next()
            .is_some_and(is_word_char)
    };
    if word_at(range.end.0) {
        return false;
    }
    if range.start.0 == line_start {
        return true;
    }
    // 結合文字は基底の文字と同じ単語に属するため、直前の書記素の先頭の文字で判定する。
    let mut previous = buffer.floor_char_boundary(ByteOffset(range.start.0 - 1));
    while !buffer.is_grapheme_boundary(previous) {
        previous = buffer.floor_char_boundary(ByteOffset(previous.0 - 1));
    }
    !word_at(previous.0)
}
