//! 整形前後の本文の差分。
//!
//! 同じ文書を表示する別のビューは、整形とそのUndo、Redoで置き換えの範囲の外にあるカーソルだけが
//! 同じ文字を指し続ける。そのため、変更していない文字は置き換えの範囲に含めない。

use std::collections::HashMap;
use std::ops::Range;

use crate::TextBuffer;
use crate::position::ByteOffset;

/// 置き換えの数の上限。超える場合は全体を1か所の置き換えにする。構文木は置き換えのたびに
/// 更新されるため、数に比例して整形、Undo、Redoの時間が増える。devビルドでは1件に約0.2ms
/// かかる。
const HUNK_LIMIT: usize = 1_000;

/// 本文の置き換え1か所分。
#[derive(Debug)]
pub(super) struct Hunk<'a> {
    /// 整形前の本文のバイト範囲。
    pub(super) range: Range<usize>,
    pub(super) text: &'a str,
}

impl<'a> Hunk<'a> {
    /// 整形前の `offset` から始まる `old` を `new` にする置き換え。前後の共通部分は含めない。
    fn between(old: &str, new: &'a str, offset: usize) -> Self {
        let common = |a: &mut dyn Iterator<Item = u8>, b: &mut dyn Iterator<Item = u8>| {
            a.zip(b).take_while(|(a, b)| a == b).count()
        };
        let mut start = common(&mut old.bytes(), &mut new.bytes());
        while !old.is_char_boundary(start) {
            start -= 1;
        }
        let mut suffix = common(
            &mut old[start..].bytes().rev(),
            &mut new[start..].bytes().rev(),
        );
        while !old.is_char_boundary(old.len() - suffix) {
            suffix -= 1;
        }
        Self {
            range: offset + start..offset + old.len() - suffix,
            text: &new[start..new.len() - suffix],
        }
    }

    /// 置き換える前の位置 `at` に対応する位置。範囲の前後にある位置は同じ文字を指し、範囲の中に
    /// ある位置は行と表示列を保つ。
    pub(super) fn map(
        &self,
        before: &TextBuffer,
        after: &TextBuffer,
        at: ByteOffset,
        tab_width: usize,
    ) -> ByteOffset {
        if at.0 < self.range.start {
            at
        } else if at.0 >= self.range.end {
            ByteOffset(at.0 - self.range.len() + self.text.len())
        } else {
            let line = before.byte_to_point(at).line;
            let column = before.byte_to_display_column(at, tab_width);
            after.display_column_to_byte(line, column, tab_width)
        }
    }
}

/// `old` を `new` にする置き換えを、前から順に重ならないように並べる。[`HUNK_LIMIT`] を超える
/// 場合は、前後の共通部分を除いた1か所にする。
pub(super) fn hunks<'a>(old: &str, new: &'a str) -> Vec<Hunk<'a>> {
    let old_lines: Vec<&str> = old.split_inclusive('\n').collect();
    let new_lines: Vec<&str> = new.split_inclusive('\n').collect();
    let matches = matching_lines(&keys(&old_lines), &keys(&new_lines));

    let mut hunks = Vec::new();
    let (mut old_at, mut new_at) = (0, 0);
    let (mut old_line, mut new_line) = (0, 0);
    let end = (old_lines.len(), new_lines.len());
    for (i, j) in matches.into_iter().chain([end]) {
        let (removed, inserted) = (&old_lines[old_line..i], &new_lines[new_line..j]);
        let old_gap = &old[old_at..old_at + length(removed)];
        let new_gap = &new[new_at..new_at + length(inserted)];
        // 行数が同じであれば行ごとに対応させ、間の行の変わらない文字を範囲に含めない。
        if removed.len() == inserted.len() && !same_apart_from_space(old_gap, new_gap) {
            let mut at = old_at;
            for (a, b) in removed.iter().zip(inserted) {
                push_segment(a, b, at, &mut hunks);
                at += a.len();
            }
        } else {
            push_segment(old_gap, new_gap, old_at, &mut hunks);
        }
        (old_at, new_at) = (old_at + old_gap.len(), new_at + new_gap.len());
        if (i, j) == end {
            break;
        }
        let (a, b) = (old_lines[i], new_lines[j]);
        push_segment(a, b, old_at, &mut hunks);
        (old_at, new_at) = (old_at + a.len(), new_at + b.len());
        (old_line, new_line) = (i + 1, j + 1);
    }
    if hunks.len() > HUNK_LIMIT {
        return vec![Hunk::between(old, new, 0)];
    }
    hunks
}

fn length(lines: &[&str]) -> usize {
    lines.iter().map(|line| line.len()).sum()
}

/// 行の対応を調べるときに比べる内容。整形は主に空白を変えるため、空白を除く。
fn keys(lines: &[&str]) -> Vec<String> {
    lines
        .iter()
        .map(|line| line.chars().filter(|c| !c.is_whitespace()).collect())
        .collect()
}

fn same_apart_from_space(old: &str, new: &str) -> bool {
    old.chars()
        .filter(|c| !c.is_whitespace())
        .eq(new.chars().filter(|c| !c.is_whitespace()))
}

/// 対応する範囲 `old` を `new` にする置き換えを追加する。空白を除いた文字が先頭と末尾で一致する
/// 部分は空白の並びごとに置き換え、残った中央をまとめて置き換える。字下げと一緒に行末の文字が
/// 変わる場合にも、間の変わらない文字を置き換えの範囲に含めない。
fn push_segment<'a>(old: &str, new: &'a str, offset: usize, hunks: &mut Vec<Hunk<'a>>) {
    if old == new {
        return;
    }
    let (mut at, mut to) = (0, 0);
    loop {
        let old_space = old[at..].len() - old[at..].trim_start().len();
        let new_space = new[to..].len() - new[to..].trim_start().len();
        let next = old[at + old_space..].chars().next();
        let Some(next) = next.filter(|_| next == new[to + new_space..].chars().next()) else {
            break;
        };
        push_changed(
            &old[at..at + old_space],
            &new[to..to + new_space],
            offset + at,
            hunks,
        );
        at += old_space + next.len_utf8();
        to += new_space + next.len_utf8();
    }
    let (mut old_end, mut new_end) = (old.len(), new.len());
    let mut tail = Vec::new();
    loop {
        let old_rest = &old[at..old_end];
        let new_rest = &new[to..new_end];
        let old_space = old_rest.len() - old_rest.trim_end().len();
        let new_space = new_rest.len() - new_rest.trim_end().len();
        let previous = old_rest.trim_end().chars().next_back();
        let Some(previous) =
            previous.filter(|_| previous == new_rest.trim_end().chars().next_back())
        else {
            break;
        };
        push_changed(
            &old[old_end - old_space..old_end],
            &new[new_end - new_space..new_end],
            offset + old_end - old_space,
            &mut tail,
        );
        old_end -= old_space + previous.len_utf8();
        new_end -= new_space + previous.len_utf8();
    }
    push_changed(&old[at..old_end], &new[to..new_end], offset + at, hunks);
    hunks.extend(tail.into_iter().rev());
}

fn push_changed<'a>(old: &str, new: &'a str, offset: usize, hunks: &mut Vec<Hunk<'a>>) {
    if old != new {
        hunks.push(Hunk::between(old, new, offset));
    }
}

/// 内容が同じ行の対応を、前から順に返す。両方に1回だけ現れる行を手掛かりに対応させる
/// （patience diff）。
fn matching_lines(old: &[String], new: &[String]) -> Vec<(usize, usize)> {
    let mut matches = Vec::new();
    let mut ranges = vec![(0..old.len(), 0..new.len())];
    while let Some((mut a, mut b)) = ranges.pop() {
        while !a.is_empty() && !b.is_empty() && old[a.start] == new[b.start] {
            matches.push((a.start, b.start));
            (a.start, b.start) = (a.start + 1, b.start + 1);
        }
        while !a.is_empty() && !b.is_empty() && old[a.end - 1] == new[b.end - 1] {
            (a.end, b.end) = (a.end - 1, b.end - 1);
            matches.push((a.end, b.end));
        }
        let anchors = unique_pairs(old, new, a.clone(), b.clone());
        if anchors.is_empty() {
            continue;
        }
        let (mut from_a, mut from_b) = (a.start, b.start);
        for (i, j) in longest_increasing(&anchors) {
            matches.push((i, j));
            ranges.push((from_a..i, from_b..j));
            (from_a, from_b) = (i + 1, j + 1);
        }
        ranges.push((from_a..a.end, from_b..b.end));
    }
    matches.sort_unstable();
    matches
}

/// それぞれの範囲に1回だけ現れる、同じ内容の行の組。`old` の行の順に並べる。
fn unique_pairs(
    old: &[String],
    new: &[String],
    a: Range<usize>,
    b: Range<usize>,
) -> Vec<(usize, usize)> {
    let in_old = positions(old, a.clone());
    let in_new = positions(new, b);
    a.filter_map(|i| {
        in_old[old[i].as_str()]?;
        Some((i, (*in_new.get(old[i].as_str())?)?))
    })
    .collect()
}

/// `range` の行の内容ごとの位置。2回以上現れる内容は `None`。
fn positions(lines: &[String], range: Range<usize>) -> HashMap<&str, Option<usize>> {
    let mut positions = HashMap::new();
    for index in range {
        positions
            .entry(lines[index].as_str())
            .and_modify(|position| *position = None)
            .or_insert(Some(index));
    }
    positions
}

/// `pairs` のうち、2つ目の値が増え続ける最長の部分列。
fn longest_increasing(pairs: &[(usize, usize)]) -> Vec<(usize, usize)> {
    // `tails[n]` は、長さ n+1 の部分列の末尾にできる要素のうち、2つ目の値が最も小さいもの。
    let mut tails: Vec<usize> = Vec::new();
    let mut previous = vec![None; pairs.len()];
    for (index, &(_, value)) in pairs.iter().enumerate() {
        let length = tails.partition_point(|&tail| pairs[tail].1 < value);
        previous[index] = length.checked_sub(1).map(|n| tails[n]);
        match tails.get_mut(length) {
            Some(tail) => *tail = index,
            None => tails.push(index),
        }
    }
    let mut result = Vec::new();
    let mut next = tails.last().copied();
    while let Some(index) = next {
        result.push(pairs[index]);
        next = previous[index];
    }
    result.reverse();
    result
}
