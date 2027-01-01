//! ハンクの差し戻しで本文に適用する内容の組み立て（ADR-0047）。
//!
//! ファイル全体を走査するため、UIの背景処理から呼ぶ。行の一覧や差し戻した後の全文は作らない。

use std::ops::Range;

use super::DocumentHunk;
use crate::file_io::{FileFingerprint, FinalNewline, LineEnding};

/// `<Space>hr` の1つのハンクの差し戻し。保存済みの内容の行を、`HEAD` の行へ置き換える。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HunkRestoration {
    /// 比べた `HEAD` のコミット。
    pub(crate) head: String,
    /// 比べた保存済みの内容の指紋。
    pub(crate) saved: FileFingerprint,
    /// 保存済みの内容の行数。
    pub(crate) saved_lines: usize,
    /// 保存済みの内容が改行で終わるか。
    pub(crate) saved_terminated: bool,
    /// 置き換える行の先頭（0始まり）。
    pub(crate) first: usize,
    /// 置き換える行数。
    pub(crate) removed: usize,
    /// 置き換える行の代わりに入れる `HEAD` の行。改行を含む。
    pub(crate) replacement: String,
    /// 差し戻した後の内容の改行コード。改行がない場合は `None`。
    pub(crate) line_ending: Option<LineEnding>,
    pub(crate) final_newline: FinalNewline,
}

/// ハンクを差し戻せない理由。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HunkRevertError {
    /// 差し戻すハンクがない。
    NoHunk,
    /// 要求した後に内容が変わった。行の差分を取得し直す。
    Changed(String),
    /// 差し戻せない理由。
    Refused(String),
}

impl HunkRestoration {
    /// `saved`（保存済みのファイルの内容）の `hunk` を、`original` の行へ戻す方法を求める。
    ///
    /// `original` は `head` の内容を作業ツリーへ書き出す場合の形式にしたもの、`hunks` は
    /// `original` から `saved` への `git diff -U0` のハンク、`hunk` は差し戻しを要求した時点の
    /// ハンク。差し戻した後の内容を1種類の改行コードで保存できない場合は、対象外の行の改行コードか
    /// 差し戻す内容が失われるため、エラーにする。
    pub fn new(
        head: String,
        saved: &str,
        original: &str,
        hunks: &[DocumentHunk],
        hunk: Option<&DocumentHunk>,
    ) -> Result<Self, HunkRevertError> {
        let changed = |reason: &str| HunkRevertError::Changed(reason.to_string());
        if hunk.is_none() && hunks.is_empty() {
            return Err(HunkRevertError::NoHunk);
        }
        let hunk = hunk
            .and_then(|expected| {
                hunks.iter().find(|hunk| {
                    (head_range(hunk), saved_range(hunk))
                        == (head_range(expected), saved_range(expected))
                        && hunk.removed_lines == expected.removed_lines
                })
            })
            .ok_or_else(|| changed("the git diff changed"))?;
        let mismatch = || changed("the git diff does not match the file");
        if !explains(hunks, saved, original) {
            return Err(mismatch());
        }

        let lines = saved_range(hunk);
        let replaced = byte_range(saved, lines.clone());
        let before = &saved[..replaced.start];
        let after = &saved[replaced.end..];
        let replacement = &original[byte_range(original, head_range(hunk))];
        // 改行のない行の後ろに行が続くと、2つの行がつながる。
        let open = |part: &str| !part.is_empty() && !part.ends_with('\n');
        if (open(before) && !(replacement.is_empty() && after.is_empty()))
            || (open(replacement) && !after.is_empty())
        {
            return Err(mismatch());
        }

        let parts = [before, replacement, after];
        let line_ending = single_line_ending(parts).ok_or_else(|| {
            let reason = "mixed LF and CRLF line endings cannot be saved";
            HunkRevertError::Refused(reason.to_string())
        })?;
        let line_break = line_ending.unwrap_or_default().as_str();
        let last = parts.into_iter().rev().find(|part| !part.is_empty());
        let terminated = last.is_some_and(|part| part.ends_with('\n'));
        let only_line_break =
            terminated && parts.iter().map(|part| part.len()).sum::<usize>() == line_break.len();
        let final_newline = FinalNewline::of(last.is_none(), terminated, only_line_break);

        Ok(Self {
            head,
            saved: FileFingerprint::from_bytes(saved.as_bytes(), None),
            saved_lines: saved.split_inclusive('\n').count(),
            saved_terminated: saved.ends_with('\n'),
            first: lines.start,
            removed: lines.len(),
            replacement: replacement.to_string(),
            line_ending,
            final_newline,
        })
    }
}

/// `hunk` が対象にする、保存済みの内容の行（0始まり）。
fn saved_range(hunk: &DocumentHunk) -> Range<usize> {
    zero_based(hunk.new_start, hunk.new_len)
}

/// `hunk` が対象にする、`HEAD` の行（0始まり）。
fn head_range(hunk: &DocumentHunk) -> Range<usize> {
    zero_based(hunk.old_start, hunk.old_len)
}

/// 行数が0の範囲の開始位置は、直前の行の番号（1始まり）を指す。
fn zero_based(start: usize, len: usize) -> Range<usize> {
    let first = if len == 0 {
        start
    } else {
        start.saturating_sub(1)
    };
    first..first.saturating_add(len)
}

/// `content` の `lines` の行が占めるバイト位置。
fn byte_range(content: &str, lines: Range<usize>) -> Range<usize> {
    let mut lengths = content.split_inclusive('\n').map(str::len);
    let start: usize = lengths.by_ref().take(lines.start).sum();
    let len: usize = lengths.take(lines.len()).sum();
    start..start + len
}

/// 改行を除いた行の内容。
fn content(line: &str) -> &str {
    match line.strip_suffix('\n') {
        Some(line) => line.strip_suffix('\r').unwrap_or(line),
        None => line,
    }
}

/// `parts` を続けた内容の改行コードが1種類ならその種類、改行がなければ `Some(None)`。
/// 混在する場合は `None`。
fn single_line_ending(parts: [&str; 3]) -> Option<Option<LineEnding>> {
    let mut found = None;
    for line in parts.iter().flat_map(|part| part.split_inclusive('\n')) {
        let Some(line) = line.strip_suffix('\n') else {
            continue;
        };
        let ending = if line.ends_with('\r') {
            LineEnding::Crlf
        } else {
            LineEnding::Lf
        };
        if *found.get_or_insert(ending) != ending {
            return None;
        }
    }
    Some(found)
}

/// `hunks` の外の行がすべて一致し、ハンクが削除した行が `original` の行と一致するか。
///
/// 改行コードは `git` の設定で変換されるため比べず、改行の有無だけを比べる。
fn explains(hunks: &[DocumentHunk], saved: &str, original: &str) -> bool {
    let same =
        |a: &str, b: &str| content(a) == content(b) && a.ends_with('\n') == b.ends_with('\n');
    let mut saved = saved.split_inclusive('\n');
    let mut original = original.split_inclusive('\n');
    let (mut saved_at, mut original_at) = (0, 0);
    for hunk in hunks {
        let (new, old) = (saved_range(hunk), head_range(hunk));
        let Some(unchanged) = new.start.checked_sub(saved_at) else {
            return false;
        };
        let consistent = old.start.checked_sub(original_at) == Some(unchanged)
            && hunk.removed_lines.len() == old.len()
            && (0..unchanged).all(
                |_| matches!((saved.next(), original.next()), (Some(a), Some(b)) if same(a, b)),
            )
            && hunk
                .removed_lines
                .iter()
                .all(|removed| original.next().is_some_and(|line| content(line) == removed))
            && (0..new.len()).all(|_| saved.next().is_some());
        if !consistent {
            return false;
        }
        (saved_at, original_at) = (new.end, old.end);
    }
    loop {
        match (saved.next(), original.next()) {
            (None, None) => return true,
            (Some(a), Some(b)) if same(a, b) => {}
            _ => return false,
        }
    }
}
