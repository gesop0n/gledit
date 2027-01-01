//! Vim word boundaries (`w` / `b` / `e` / `iw` / `aw` / `dw` / `cw`) over grapheme clusters.
//!
//! Classifying whole grapheme clusters keeps combining marks (e.g. decomposed dakuten) attached to
//! their base character. Only the lines that a motion actually walks are read from the buffer.

use std::ops::Range;

use crate::buffer::TextBuffer;
use crate::position::ByteOffset;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WordKind {
    Whitespace,
    Word,
    Punctuation,
    /// An empty line. It counts as a word of its own, although `e` does not stop on it.
    EmptyLine,
}

/// Graphemes of one kind that are next to each other on a line, or an empty line.
#[derive(Debug, Clone, Copy)]
struct Run {
    start: ByteOffset,
    end: ByteOffset,
    kind: WordKind,
}

pub(crate) fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

fn word_kind(grapheme: &str) -> WordKind {
    match grapheme.chars().next() {
        Some(ch) if is_word_char(ch) => WordKind::Word,
        Some(ch) if !ch.is_whitespace() => WordKind::Punctuation,
        _ => WordKind::Whitespace,
    }
}

fn content_kinds(buf: &TextBuffer, line: usize) -> Vec<(ByteOffset, WordKind)> {
    buf.line_graphemes(line)
        .map(|(offset, grapheme)| (offset, word_kind(&grapheme)))
        .collect()
}

/// [`content_kinds`] (or one [`WordKind::EmptyLine`] entry) plus one whitespace entry standing for
/// the line break, if the line has one.
fn line_kinds(buf: &TextBuffer, line: usize) -> Vec<(ByteOffset, WordKind)> {
    let mut kinds = content_kinds(buf, line);
    if kinds.is_empty()
        && let Some(line_start) = buf.line_start_byte(line)
    {
        kinds.push((line_start, WordKind::EmptyLine));
    }
    if line + 1 < buf.line_count()
        && let Some(line_end) = buf.line_end_byte(line)
    {
        kinds.push((line_end, WordKind::Whitespace));
    }
    kinds
}

/// Graphemes starting at or after `from`, in document order.
fn kinds_from(
    buf: &TextBuffer,
    from: ByteOffset,
) -> impl Iterator<Item = (ByteOffset, WordKind)> + '_ {
    (buf.byte_to_point(from).line..buf.line_count())
        .flat_map(move |line| line_kinds(buf, line))
        .skip_while(move |&(offset, _)| offset < from)
}

/// Graphemes starting before `from`, in reverse document order.
fn kinds_before(
    buf: &TextBuffer,
    from: ByteOffset,
) -> impl Iterator<Item = (ByteOffset, WordKind)> + '_ {
    (0..=buf.byte_to_point(from).line)
        .rev()
        .flat_map(move |line| line_kinds(buf, line).into_iter().rev())
        .skip_while(move |&(offset, _)| offset >= from)
}

pub(crate) fn next_word_start(buf: &TextBuffer, from: ByteOffset) -> ByteOffset {
    let mut kinds = kinds_from(buf, from).peekable();
    let Some((_, first)) = kinds.next() else {
        return from;
    };
    if first != WordKind::Whitespace {
        while kinds.next_if(|&(_, kind)| kind == first).is_some() {}
    }
    kinds
        .find(|&(_, kind)| kind != WordKind::Whitespace)
        .map_or(buf.byte_len(), |(offset, _)| offset)
}

pub(crate) fn next_word_end(buf: &TextBuffer, from: ByteOffset) -> ByteOffset {
    let mut kinds = kinds_from(buf, from)
        .skip_while(|&(offset, kind)| {
            offset <= from || matches!(kind, WordKind::Whitespace | WordKind::EmptyLine)
        })
        .peekable();
    let Some((mut end, word)) = kinds.next() else {
        return from;
    };
    while let Some((offset, _)) = kinds.next_if(|&(_, kind)| kind == word) {
        end = offset;
    }
    end
}

pub(crate) fn prev_word_start(buf: &TextBuffer, from: ByteOffset) -> ByteOffset {
    let mut kinds = kinds_before(buf, from)
        .skip_while(|&(_, kind)| kind == WordKind::Whitespace)
        .peekable();
    let Some((mut start, word)) = kinds.next() else {
        return ByteOffset::ZERO;
    };
    while let Some((offset, _)) = kinds.next_if(|&(_, kind)| kind == word) {
        start = offset;
    }
    start
}

/// Where the operated text of `dw`, `yw` and `cw` on a blank ends. Unlike the motion `w`, the last
/// word moved over does not take the line break or the next line's indentation with it.
pub(crate) fn operator_word_end(buf: &TextBuffer, cursor: ByteOffset, count: usize) -> ByteOffset {
    let mut last = cursor;
    for _ in 1..count {
        last = next_word_start(buf, last);
    }
    let line = buf.byte_to_point(last).line;
    match (buf.line_start_byte(line), buf.line_end_byte(line)) {
        // An empty line is a whole word: moving over it reaches the next line.
        (Some(start), Some(end)) if start == end => buf.line_start_byte(line + 1).unwrap_or(last),
        (_, Some(end)) => next_word_start(buf, last).min(end),
        _ => last,
    }
}

/// The last grapheme that `cw` changes, or `None` when the cursor is on a blank or an empty line.
/// This is `ce`, except that a cursor at the end of a word stays in that word.
pub(crate) fn change_word_end(
    buf: &TextBuffer,
    cursor: ByteOffset,
    count: usize,
) -> Option<ByteOffset> {
    let graphemes = content_kinds(buf, buf.byte_to_point(cursor).line);
    let index = graphemes
        .iter()
        .rposition(|&(offset, _)| offset <= cursor)?;
    let kind = graphemes[index].1;
    if kind == WordKind::Whitespace {
        return None;
    }
    let (mut end, _) = *graphemes[index..]
        .iter()
        .take_while(|&&(_, other)| other == kind)
        .last()?;
    for _ in 1..count {
        end = next_word_end(buf, end);
    }
    Some(end)
}

fn line_runs(buf: &TextBuffer, line: usize) -> Vec<Run> {
    let (Some(line_start), Some(line_end)) = (buf.line_start_byte(line), buf.line_end_byte(line))
    else {
        return Vec::new();
    };
    if line_start == line_end {
        return vec![Run {
            start: line_start,
            end: line_end,
            kind: WordKind::EmptyLine,
        }];
    }
    let mut runs: Vec<Run> = Vec::new();
    for (offset, kind) in content_kinds(buf, line) {
        if runs.last().is_none_or(|run| run.kind != kind) {
            if let Some(previous) = runs.last_mut() {
                previous.end = offset;
            }
            runs.push(Run {
                start: offset,
                end: line_end,
                kind,
            });
        }
    }
    runs
}

/// `*` / `#` の検索語と、単語全体の一致にするか。カーソル位置か、その行のカーソルより後ろに
/// ある単語を使う。単語がなければ記号の並びを使う。
pub(crate) fn search_word(
    buf: &TextBuffer,
    cursor: ByteOffset,
) -> Option<(Range<ByteOffset>, bool)> {
    let runs = line_runs(buf, buf.byte_to_point(cursor).line);
    let from = runs.iter().rposition(|run| run.start <= cursor)?;
    let find = |kind| runs[from..].iter().find(|run| run.kind == kind);
    find(WordKind::Word)
        .map(|run| (run.start..run.end, true))
        .or_else(|| find(WordKind::Punctuation).map(|run| (run.start..run.end, false)))
}

/// カーソル位置の単語。カーソル位置が単語の文字でなければ `None`。
pub(crate) fn word_at(buf: &TextBuffer, cursor: ByteOffset) -> Option<Range<ByteOffset>> {
    line_runs(buf, buf.byte_to_point(cursor).line)
        .into_iter()
        .find(|run| run.kind == WordKind::Word && (run.start..run.end).contains(&cursor))
        .map(|run| run.start..run.end)
}

/// Range of the `iw` (or `aw` when `around`) text object under `cursor`, extended over `count`
/// objects, or `None` when there are not that many. For `iw` the blanks between words count too;
/// for `aw` only words count. Line breaks never count.
pub(crate) fn word_object(
    buf: &TextBuffer,
    cursor: ByteOffset,
    around: bool,
    count: usize,
) -> Option<Range<ByteOffset>> {
    let line = buf.byte_to_point(cursor).line;
    if cursor >= buf.line_end_byte(line)? {
        return None;
    }
    let cursor_line = line_runs(buf, line);
    let index = cursor_line.iter().rposition(|run| run.start <= cursor)?;
    let first = cursor_line[index];
    let mut runs = cursor_line[index..].iter().copied().chain(
        (line + 1..buf.line_count()).flat_map(|following| line_runs(buf, following).into_iter()),
    );
    let skipped = count.saturating_sub(1);

    if !around {
        return Some(first.start..runs.nth(skipped)?.end);
    }

    let last_word = runs
        .by_ref()
        .filter(|run| run.kind != WordKind::Whitespace)
        .nth(skipped)?;
    // Starting on blanks, `aw` is those blanks and the word after them.
    if first.kind == WordKind::Whitespace {
        return Some(first.start..last_word.end);
    }
    // Otherwise it takes the blanks after the last word. Without any it takes the blanks before
    // the first word, unless those are the indentation of the line.
    if let Some(blank) = runs.next()
        && blank.kind == WordKind::Whitespace
        && blank.start == last_word.end
    {
        return Some(first.start..blank.end);
    }
    let start = match index.checked_sub(1).map(|previous| cursor_line[previous]) {
        Some(blank)
            if blank.kind == WordKind::Whitespace
                && Some(blank.start) != buf.line_start_byte(line) =>
        {
            blank.start
        }
        _ => first.start,
    };
    Some(start..last_word.end)
}
