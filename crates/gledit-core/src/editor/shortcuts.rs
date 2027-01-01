//! `r`、`J`、`~` とコメントの切り替え（ADR-0044）。

use super::{Editor, OperatorRange};
use crate::history::TextEdit;
use crate::indent::{column_after, leading_whitespace};
use crate::position::ByteOffset;
use crate::selection::Selection;

const BYTE_ORDER_MARK: char = '\u{feff}';

impl Editor<'_> {
    /// `r`。カーソル位置から `count` 書記素を `ch` に置き換える。`ch` が改行の場合は、まとめて
    /// 1つの改行にする。行末までの書記素が `count` より少なければ、何もせず `false` を返す。
    pub(super) fn replace_chars(&mut self, ch: char, count: usize) -> bool {
        let start = self.view.selection().head;
        let line = self.document.buffer().byte_to_point(start).line;
        let line_end = self.line_end(line);
        let mut end = start;
        for _ in 0..count {
            if end >= line_end {
                return false;
            }
            end = self.document.buffer().next_grapheme_boundary(end);
        }

        if ch != '\n' {
            let text = ch.to_string().repeat(count);
            let last = ByteOffset(start.0 + text.len() - ch.len_utf8());
            self.edit_and_place_cursor(TextEdit::new(start..end, text), |editor| {
                editor.clamp_normal_cursor(last)
            });
            return true;
        }

        // Enterと同じく、行のインデントを引き継ぎ、次の行へ送る部分の行頭の空白は捨てる。
        let buf = self.document.buffer();
        let before = buf.slice_to_string(self.line_start(line)..start);
        let after = buf.slice_to_string(end..line_end);
        let indent = self.indent_after(&self.line_text(line), &before);
        let end = ByteOffset(end.0 + leading_whitespace(&after).len());
        let text = format!("{}{indent}", self.line_break_near(line));
        let typed_end = ByteOffset(start.0 + text.len());
        self.edit_and_place_cursor(TextEdit::new(start..end, text), |editor| {
            editor.cursor_after_leaving_insert(typed_end)
        });
        true
    }

    /// `J`。カーソル行から `count` 行（2未満は2行）を1行にする。後ろの行の行頭の空白は削り、
    /// 手前にも後ろにも文字があって手前が空白で終わらなければ、空白を1つ挟む。カーソル行が
    /// 最終行の場合は、何もせず `false` を返す。
    pub(super) fn join_lines(&mut self, count: usize) -> bool {
        let buf = self.document.buffer();
        let first = buf.byte_to_point(self.view.selection().head).line;
        let last_line = buf.line_count() - 1;
        if first == last_line {
            return false;
        }
        let last = first.saturating_add(count.max(2) - 1).min(last_line);

        let text = self.line_text(first);
        let mut tail = text.chars().next_back();
        let mut joined_len = text.len();
        let mut join_at = joined_len;
        let mut edits = Vec::with_capacity(last - first);
        for line in first + 1..=last {
            let text = self.line_text(line);
            let indent = leading_whitespace(&text).len();
            let rest = &text[indent..];
            let spaced = !rest.is_empty() && tail.is_some_and(|ch| ch != ' ' && ch != '\t');
            let separator = if spaced { " " } else { "" };
            let line_break = self.line_end(line - 1)..ByteOffset(self.line_start(line).0 + indent);
            edits.push(TextEdit::new(line_break, separator));
            join_at = joined_len;
            joined_len += separator.len() + rest.len();
            tail = rest.chars().next_back().or(tail);
        }
        // 手前の位置が変わらないように、後ろから編集する。
        edits.reverse();
        let cursor = ByteOffset(self.line_start(first).0 + join_at);
        self.edits_and_place_cursor(edits, |editor| editor.clamp_normal_cursor(cursor));
        true
    }

    /// Normalモードの `~`。カーソル位置から、行末を超えない `count` 書記素の大文字と小文字を
    /// 入れ替えて、カーソルをその次へ進める。カーソルの下に文字がなければ `false` を返す。
    pub(super) fn swap_case_at_cursor(&mut self, count: usize) -> bool {
        let start = self.view.selection().head;
        let line_end = self.line_end(self.document.buffer().byte_to_point(start).line);
        if start >= line_end {
            return false;
        }
        let end = self.advance_graphemes(start, count, line_end);
        let swapped = swap_case(&self.document.buffer().slice_to_string(start..end));
        let next = ByteOffset(start.0 + swapped.len());
        self.edit_and_place_cursor(TextEdit::new(start..end, swapped), |editor| {
            editor.clamp_normal_cursor(next)
        });
        true
    }

    /// Visualモードの `~`。カーソルは対象の先頭へ移す。
    pub(super) fn swap_case_range(&mut self, range: OperatorRange) {
        let (ranges, start) = match range {
            OperatorRange::Chars(bytes) => {
                let start = bytes.start;
                (vec![bytes], start)
            }
            OperatorRange::Lines { first, last } => (
                (first..=last)
                    .map(|line| self.line_content_range(line, line))
                    .collect(),
                self.line_start(first),
            ),
        };
        // 大文字と小文字でバイト数が違う文字があるため、後ろから編集して手前の位置を保つ。
        let edits: Vec<_> = ranges
            .into_iter()
            .rev()
            .map(|range| {
                let swapped = swap_case(&self.document.buffer().slice_to_string(range.clone()));
                TextEdit::new(range, swapped)
            })
            .collect();
        self.edits_and_place_cursor(edits, |editor| editor.clamp_normal_cursor(start));
    }

    /// `range` がかかる行のコメントを切り替える。コメント記号がない言語と、空白だけの行しか
    /// ない場合は、本文を変更せずに `false` を返す。
    pub(super) fn toggle_comment(&mut self, range: OperatorRange) -> bool {
        let (first, last) = match range {
            OperatorRange::Chars(bytes) => {
                let buf = self.document.buffer();
                let first = buf.byte_to_point(bytes.start).line;
                // 改行で終わる範囲は、次の行にかからない。
                let last = if bytes.is_empty() {
                    first
                } else {
                    buf.byte_to_point(buf.prev_grapheme_boundary(bytes.end))
                        .line
                };
                (first, last)
            }
            OperatorRange::Lines { first, last } => (first, last),
        };
        let edits = self
            .comment_prefix
            .map_or_else(Vec::new, |prefix| self.comment_edits(prefix, first, last));
        if edits.is_empty() {
            // Visualモードの選択は、本文を変更しない場合も解除する。
            let cursor = self.clamp_normal_cursor(self.view.selection().start());
            self.view.set_selection(Selection::cursor(cursor));
            return false;
        }
        self.edits_and_place_cursor(edits, |editor| editor.cursor_on_line(first));
        true
    }

    /// 行 `first..=last` のコメントを切り替える編集を、後ろの行から順に返す。
    fn comment_edits(&self, prefix: &str, first: usize, last: usize) -> Vec<TextEdit> {
        // 空白だけではない行の、インデントが始まる位置と、そこから行末までの本文。
        let lines: Vec<(ByteOffset, String)> = (first..=last)
            .rev()
            .filter_map(|line| {
                let mut start = self.line_start(line);
                let mut text = self.line_text(line);
                // 先頭行のBOMは、インデントやコメントに含めず、手前に残す。
                if line == 0 && text.starts_with(BYTE_ORDER_MARK) {
                    text.remove(0);
                    start.0 += BYTE_ORDER_MARK.len_utf8();
                }
                (leading_whitespace(&text).len() < text.len()).then_some((start, text))
            })
            .collect();
        let commented = lines
            .iter()
            .all(|(_, text)| text[leading_whitespace(text).len()..].starts_with(prefix));
        if commented {
            return lines
                .iter()
                .map(|(start, text)| {
                    let indent = leading_whitespace(text).len();
                    let spaced = text[indent + prefix.len()..].starts_with(' ');
                    let start = ByteOffset(start.0 + indent);
                    let end = ByteOffset(start.0 + prefix.len() + usize::from(spaced));
                    TextEdit::delete(start..end)
                })
                .collect();
        }

        // タブと空白が混ざっていてもコメント記号の位置がそろうように、表示列で比べる。
        let width = self.indent.width();
        let column = lines
            .iter()
            .map(|(_, text)| {
                leading_whitespace(text)
                    .chars()
                    .fold(0, |column, ch| column_after(column, ch, width))
            })
            .min()
            .unwrap_or(0);
        lines
            .iter()
            .map(|(start, text)| {
                insert_comment(prefix, *start, leading_whitespace(text), column, width)
            })
            .collect()
    }
}

/// `start` から始まるインデント `indent` の表示列 `column` に、コメント記号を追加する編集。
/// `column` がタブの途中にある場合は、記号の開始列がそろうように、そのタブを空白に分ける。
fn insert_comment(
    prefix: &str,
    start: ByteOffset,
    indent: &str,
    column: usize,
    tab_width: usize,
) -> TextEdit {
    let mut reached = 0;
    let mut at = start;
    for ch in indent.chars() {
        let next = column_after(reached, ch, tab_width);
        if next > column {
            break;
        }
        reached = next;
        at.0 += ch.len_utf8();
    }
    if reached == column {
        return TextEdit::insert(at, format!("{prefix} "));
    }
    // 列を飛び越すのはタブだけなので、そのタブを空白に分けて間に記号を入れる。
    let before = " ".repeat(column - reached);
    let after = " ".repeat(column_after(reached, '\t', tab_width) - column);
    TextEdit::new(
        at..ByteOffset(at.0 + 1),
        format!("{before}{prefix} {after}"),
    )
}

/// 大文字と小文字を入れ替える。入れ替えた結果が1文字にならないもの（`İ` など）は、2回の
/// 入れ替えで元に戻らないため、そのまま残す。
fn swap_case(text: &str) -> String {
    fn single(mut mapped: impl Iterator<Item = char>) -> Option<char> {
        let first = mapped.next()?;
        mapped.next().is_none().then_some(first)
    }
    text.chars()
        .map(|ch| {
            // `ß` の `to_uppercase` は `SS` になるため、Vimと同じく `ẞ` にする。
            let swapped = if ch == 'ß' {
                Some('ẞ')
            } else if ch.is_lowercase() {
                single(ch.to_uppercase())
            } else if ch.is_uppercase() {
                single(ch.to_lowercase())
            } else {
                None
            };
            swapped.unwrap_or(ch)
        })
        .collect()
}
