//! `git` の出力を解釈する純粋な関数とデータモデル（ADR-0016、ADR-0031）。
//!
//! このモジュールは子プロセスを起動しない。`git` は呼び出し側が実行し、標準出力のバイト列を
//! 渡す（ADR-0009）。

use std::collections::BTreeMap;
use std::path::PathBuf;

use crate::history::{AppliedEdit, EditHistory, HistoryNodeId, LineShift};
use crate::render::DiffLineKind;

/// 差分ビューに表示する行数（ハンク見出しを除く）の上限。超える差分は表示を省略する。
pub const DIFF_LINE_LIMIT: usize = 10_000;

const NO_NEWLINE: &str = "\\ No newline at end of file";

/// 変更一覧の1件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitStatusEntry {
    /// リポジトリのルートからの相対パス。
    pub path: PathBuf,
    /// 名前の変更やコピーの元。
    pub orig_path: Option<PathBuf>,
    /// porcelain形式の1文字目（インデックス側の状態）。変更がなければ空白。
    pub index: char,
    /// porcelain形式の2文字目（作業ツリー側の状態）。変更がなければ空白。
    pub worktree: char,
    /// 未追跡の入れ子のリポジトリやサブモジュールのように、ファイルではなくディレクトリを指す。
    pub directory: bool,
}

impl GitStatusEntry {
    /// 画面に表示するパス。ディレクトリには末尾に `/` を付ける。
    pub fn display_path(&self) -> String {
        let path = self.path.to_string_lossy();
        if self.directory {
            format!("{path}/")
        } else {
            path.into_owned()
        }
    }

    pub fn is_untracked(&self) -> bool {
        self.index == '?'
    }

    /// マージの競合が解決されていない。
    pub fn is_unmerged(&self) -> bool {
        self.index == 'U'
            || self.worktree == 'U'
            || matches!((self.index, self.worktree), ('A', 'A') | ('D', 'D'))
    }

    /// 作業ツリーにファイルがない。
    pub fn is_deleted(&self) -> bool {
        match (self.index, self.worktree) {
            ('D', 'D') => true,
            // 片方だけが削除した競合では、残した側の内容が作業ツリーにある。
            _ if self.is_unmerged() => false,
            (index, worktree) => worktree == 'D' || (index == 'D' && worktree == ' '),
        }
    }
}

/// 作業ツリーが指すブランチ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitBranch {
    /// ブランチ名。コミットがないリポジトリでは、最初のコミットを作るブランチの名前。
    Named(String),
    /// detached HEAD。コミットのハッシュの先頭7文字を持ち、分からなければ `None`。
    Detached(Option<String>),
}

impl GitBranch {
    /// 画面に表示する名前。
    pub fn label(&self) -> String {
        match self {
            Self::Named(name) => name.clone(),
            Self::Detached(Some(commit)) => format!("HEAD@{commit}"),
            Self::Detached(None) => "HEAD".to_string(),
        }
    }
}

/// リポジトリのブランチと変更の一覧。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitStatus {
    /// 作業ツリーのルート。
    pub root: PathBuf,
    /// 出力にブランチの見出しがなければ `None`。
    pub branch: Option<GitBranch>,
    pub entries: Vec<GitStatusEntry>,
    /// 要求の `root` を含むリポジトリか。`fallback` から見つけた場合は `false`。シンボリック
    /// リンクを解決して判定できるように、[`parse_git_status`] の呼び出し側が `git` の結果から
    /// 設定する。
    pub contains_workspace_root: bool,
}

/// `git status --porcelain=v2 -z` の出力を解釈する。ブランチは `--branch` を指定した出力だけが
/// 持つ。`root` は作業ツリーのルート。
pub fn parse_git_status(root: PathBuf, output: &[u8]) -> GitStatus {
    let mut fields = output.split(|&byte| byte == 0);
    let mut commit = None;
    let mut head = None;
    let mut entries = Vec::new();
    while let Some(field) = fields.next() {
        if let Some(value) = field.strip_prefix(b"# branch.oid ") {
            commit = Some(value);
        } else if let Some(value) = field.strip_prefix(b"# branch.head ") {
            head = Some(value);
        } else if let Some(entry) = status_entry(field, &mut fields) {
            entries.push(entry);
        }
    }
    GitStatus {
        root,
        branch: head.map(|head| branch(head, commit)),
        entries,
        contains_workspace_root: false,
    }
}

/// `# branch.head` の値 `head` と、`# branch.oid` の値 `commit` からブランチを求める。
fn branch(head: &[u8], commit: Option<&[u8]>) -> GitBranch {
    if head != b"(detached)" {
        return GitBranch::Named(String::from_utf8_lossy(head).into_owned());
    }
    // コミットがない場合の値は `(initial)` になる。
    let short = commit
        .and_then(|commit| commit.get(..7))
        .filter(|short| short.iter().all(u8::is_ascii_hexdigit));
    GitBranch::Detached(short.map(|short| String::from_utf8_lossy(short).into_owned()))
}

/// 変更一覧の1件を表すレコードを解釈する。名前の変更とコピーでは、元のパスを `fields` から取る。
/// それ以外のレコードと、無視しているファイルは `None`。
fn status_entry<'a>(
    record: &[u8],
    fields: &mut impl Iterator<Item = &'a [u8]>,
) -> Option<GitStatusEntry> {
    let (kind, rest) = record.split_at_checked(2)?;
    // パスより前にある、空白区切りの項目の数。
    let metadata = match kind {
        b"? " => {
            let directory = rest.strip_suffix(b"/");
            return Some(GitStatusEntry {
                path: path_from_bytes(directory.unwrap_or(rest)),
                orig_path: None,
                index: '?',
                worktree: '?',
                directory: directory.is_some(),
            });
        }
        b"1 " => 7,
        b"2 " => 8,
        b"u " => 9,
        _ => return None,
    };
    // `-z` では、移動先の次の要素が移動元になる。
    let orig_path = (kind == b"2 ")
        .then(|| fields.next().map(path_from_bytes))
        .flatten();
    let mut parts = rest.splitn(metadata + 1, |&byte| byte == b' ');
    let &[index, worktree] = parts.next()? else {
        return None;
    };
    let submodule = parts.next()?.starts_with(b"S");
    let path = parts.nth(metadata - 2)?;
    // 変更がない側は `.` で表す。
    let code = |code| match code {
        b'.' => ' ',
        code => char::from(code),
    };
    Some(GitStatusEntry {
        path: path_from_bytes(path),
        orig_path,
        index: code(index),
        worktree: code(worktree),
        directory: submodule,
    })
}

#[cfg(unix)]
fn path_from_bytes(bytes: &[u8]) -> PathBuf {
    use std::os::unix::ffi::OsStrExt;
    PathBuf::from(std::ffi::OsStr::from_bytes(bytes))
}

#[cfg(not(unix))]
fn path_from_bytes(bytes: &[u8]) -> PathBuf {
    PathBuf::from(String::from_utf8_lossy(bytes).into_owned())
}

/// 差分の取り方。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitDiffKind {
    /// 追跡しているファイル。`HEAD` と作業ツリーを比べる。
    Tracked { orig_path: Option<PathBuf> },
    /// 未追跡のファイル。内容全体を追加として扱う。
    Untracked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffRowKind {
    HunkHeader,
    Context,
    Added,
    Removed,
    /// `\ No newline at end of file`。
    NoNewline,
}

/// ユニファイド差分の1行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffRow {
    pub kind: DiffRowKind,
    /// 変更前の行番号（1始まり）。
    pub old_line: Option<usize>,
    /// 変更後の行番号（1始まり）。
    pub new_line: Option<usize>,
    /// この行から本文を開くときに移動する、変更後の行番号（1始まり）。削除した行とハンク見出しは
    /// ハンクの変更後の先頭行になる。
    pub target_line: usize,
    /// 行頭の記号と改行を除いた内容。ハンク見出しは行全体。
    pub text: String,
}

/// 1ファイルの差分。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileDiff {
    Text(Vec<DiffRow>),
    /// バイナリファイルのため表示しない。
    Binary,
    /// 大きすぎるため表示しない。
    TooLarge,
    /// 内容の変更がない（モードの変更や名前の変更だけの場合など）。
    Empty,
}

impl FileDiff {
    pub fn rows(&self) -> &[DiffRow] {
        match self {
            Self::Text(rows) => rows,
            Self::Binary | Self::TooLarge | Self::Empty => &[],
        }
    }
}

/// `@@ -a,b +c,d @@` の範囲。
struct HunkRange {
    old_start: usize,
    old_len: usize,
    new_start: usize,
    new_len: usize,
}

fn parse_hunk_header(line: &str) -> Option<HunkRange> {
    let body = line.strip_prefix("@@ -")?;
    let (old, rest) = body.split_once(" +")?;
    let (new, _) = rest.split_once(" @@")?;
    let range = |range: &str| -> Option<(usize, usize)> {
        match range.split_once(',') {
            Some((start, len)) => Some((start.parse().ok()?, len.parse().ok()?)),
            None => Some((range.parse().ok()?, 1)),
        }
    };
    let (old_start, old_len) = range(old)?;
    let (new_start, new_len) = range(new)?;
    Some(HunkRange {
        old_start,
        old_len,
        new_start,
        new_len,
    })
}

/// 読んでいるハンクの、次の行番号と残りの行数。
struct Hunk {
    old_line: usize,
    new_line: usize,
    old_left: usize,
    new_left: usize,
    /// 削除した行から移動する、変更後の行番号。
    target: usize,
}

impl Hunk {
    fn new(range: &HunkRange) -> Self {
        Self {
            old_line: range.old_start,
            new_line: range.new_start,
            old_left: range.old_len,
            new_left: range.new_len,
            target: range.new_start.max(1),
        }
    }

    fn expects_lines(&self) -> bool {
        self.old_left > 0 || self.new_left > 0
    }

    fn row(&mut self, line: &str) -> DiffRow {
        let (kind, content) = match line.as_bytes().first() {
            Some(b'+') => (DiffRowKind::Added, &line[1..]),
            Some(b'-') => (DiffRowKind::Removed, &line[1..]),
            Some(b'\\') => (DiffRowKind::NoNewline, line),
            Some(b' ') => (DiffRowKind::Context, &line[1..]),
            // `diff.suppressBlankEmpty` を設定していると、空の行には空白が付かない。
            _ => (DiffRowKind::Context, line),
        };
        let mut row = DiffRow {
            kind,
            old_line: None,
            new_line: None,
            target_line: self.target,
            text: content.strip_suffix('\r').unwrap_or(content).to_string(),
        };
        if matches!(kind, DiffRowKind::Removed | DiffRowKind::Context) {
            row.old_line = Some(self.old_line);
            self.old_line += 1;
            self.old_left = self.old_left.saturating_sub(1);
        }
        if matches!(kind, DiffRowKind::Added | DiffRowKind::Context) {
            row.new_line = Some(self.new_line);
            row.target_line = self.new_line;
            self.new_line += 1;
            self.new_left = self.new_left.saturating_sub(1);
        }
        row
    }
}

/// `git diff` のユニファイド差分を解釈する。ハンク見出しを除く行が `max_lines` を超える場合は
/// [`FileDiff::TooLarge`] を返す。
pub fn parse_unified_diff(output: &[u8], max_lines: usize) -> FileDiff {
    let text = String::from_utf8_lossy(output);
    let mut rows: Vec<DiffRow> = Vec::new();
    let mut hunk: Option<Hunk> = None;
    let mut binary = false;
    let mut lines = 0usize;
    for line in text.split('\n') {
        match &mut hunk {
            // 行数を数えて読むため、`--- ` で始まる削除行をファイル見出しと取り違えない。
            Some(current) if current.expects_lines() || line.starts_with('\\') => {
                let mut row = current.row(line);
                if row.kind == DiffRowKind::NoNewline {
                    row.target_line = rows.last().map_or(row.target_line, |last| last.target_line);
                } else {
                    lines += 1;
                    if lines > max_lines {
                        return FileDiff::TooLarge;
                    }
                }
                rows.push(row);
            }
            _ => match parse_hunk_header(line) {
                Some(range) => {
                    let next = Hunk::new(&range);
                    rows.push(DiffRow {
                        kind: DiffRowKind::HunkHeader,
                        old_line: None,
                        new_line: None,
                        target_line: next.target,
                        text: line.strip_suffix('\r').unwrap_or(line).to_string(),
                    });
                    hunk = Some(next);
                }
                None => {
                    hunk = None;
                    binary |= line.starts_with("Binary files ") || line == "GIT binary patch";
                }
            },
        }
    }
    if binary {
        FileDiff::Binary
    } else if rows.is_empty() {
        FileDiff::Empty
    } else {
        FileDiff::Text(rows)
    }
}

/// 内容の行数。NULを含むバイナリでは `None`。
fn text_line_count(content: &[u8]) -> Option<usize> {
    if content.contains(&0) {
        return None;
    }
    let newlines = content.iter().filter(|&&byte| byte == b'\n').count();
    let unterminated = !content.is_empty() && !content.ends_with(b"\n");
    Some(newlines + usize::from(unterminated))
}

/// 全体が追加されたファイル（未追跡など）の内容を、差分にする。NULを含む内容はバイナリとして
/// 扱い、`max_lines` 行を超える場合は [`FileDiff::TooLarge`] を返す。
pub fn new_file_diff(content: &[u8], max_lines: usize) -> FileDiff {
    let Some(count) = text_line_count(content) else {
        return FileDiff::Binary;
    };
    if count == 0 {
        return FileDiff::Empty;
    }
    if count > max_lines {
        return FileDiff::TooLarge;
    }
    let terminated = content.ends_with(b"\n");
    let text = String::from_utf8_lossy(content);
    let header = DiffRow {
        kind: DiffRowKind::HunkHeader,
        old_line: None,
        new_line: None,
        target_line: 1,
        text: format!("@@ -0,0 +1,{count} @@"),
    };
    let added = text.split_inclusive('\n').zip(1..).map(|(line, number)| {
        let line = line.strip_suffix('\n').unwrap_or(line);
        DiffRow {
            kind: DiffRowKind::Added,
            old_line: None,
            new_line: Some(number),
            target_line: number,
            text: line.strip_suffix('\r').unwrap_or(line).to_string(),
        }
    });
    let no_newline = (!terminated).then(|| DiffRow {
        kind: DiffRowKind::NoNewline,
        old_line: None,
        new_line: None,
        target_line: count,
        text: NO_NEWLINE.to_string(),
    });
    FileDiff::Text(
        std::iter::once(header)
            .chain(added)
            .chain(no_newline)
            .collect(),
    )
}

/// `git diff -U0` の出力のハンク見出しから、変更後の本文の行（0始まり）に付ける印を求める。
/// 削除した行と置き換えた追加行は [`DiffLineKind::Modified`]、それ以外の追加行は
/// [`DiffLineKind::Added`]、追加のない削除は直前の行の [`DiffLineKind::DeletedBelow`] になる。
/// 差分の本文は読み込まない。印が `max_lines` 行を超える場合は、一部の印だけを返さずに空にする。
pub fn hunk_marks(output: &[u8], max_lines: usize) -> BTreeMap<usize, DiffLineKind> {
    let mut marks = BTreeMap::new();
    // 内容の行は記号で始まるため、見出しと取り違えない。
    let headers = output
        .split(|&byte| byte == b'\n')
        .filter(|line| line.starts_with(b"@@ -"))
        .filter_map(|line| parse_hunk_header(&String::from_utf8_lossy(line)));
    for range in headers {
        if marks.len().saturating_add(range.new_len.max(1)) > max_lines {
            return BTreeMap::new();
        }
        // 追加のないハンクの開始位置は、削除の直前の行を指す。先頭の行より前の削除は、上に
        // 行がないため先頭の行に付ける。
        if range.new_len == 0 {
            if range.old_len > 0 {
                marks
                    .entry(range.new_start.saturating_sub(1))
                    .or_insert(DiffLineKind::DeletedBelow);
            }
            continue;
        }
        for offset in 0..range.new_len {
            let kind = if offset < range.old_len {
                DiffLineKind::Modified
            } else {
                DiffLineKind::Added
            };
            marks.insert(range.new_start.saturating_sub(1) + offset, kind);
        }
    }
    marks
}

/// 全体が追加されたファイル（未追跡など）の内容の印。バイナリと、`max_lines` 行を超える内容では
/// 空にする。
pub fn new_file_marks(content: &[u8], max_lines: usize) -> BTreeMap<usize, DiffLineKind> {
    match text_line_count(content) {
        Some(count) if count <= max_lines => {
            (0..count).map(|line| (line, DiffLineKind::Added)).collect()
        }
        Some(_) | None => BTreeMap::new(),
    }
}

/// 文書の行差分の印。保存済みの内容に対して取得し、その内容から現在の本文までの行の追加と
/// 削除に合わせて移動する。編集中の本文と `HEAD` の差分は計算しない。
#[derive(Debug, Clone, Default)]
pub(crate) struct LineMarks {
    saved: BTreeMap<usize, DiffLineKind>,
    /// `saved` が対応する本文を指す、履歴の位置。
    saved_node: HistoryNodeId,
    shown: BTreeMap<usize, DiffLineKind>,
}

impl LineMarks {
    /// 現在の本文の行に対応する印。
    pub(crate) fn get(&self) -> &BTreeMap<usize, DiffLineKind> {
        &self.shown
    }

    /// `saved_node` の本文に対する印 `marks` に置き換える。
    pub(crate) fn set(
        &mut self,
        marks: BTreeMap<usize, DiffLineKind>,
        saved_node: HistoryNodeId,
        history: &EditHistory,
    ) {
        if marks.is_empty() {
            self.shown.clear();
        } else if history.edits_since(saved_node).is_none() {
            // 現在の本文の行へ対応づけられないため、表示中の印を残す。
            return;
        }
        self.saved = marks;
        self.saved_node = saved_node;
        self.replay(history);
    }

    /// 印を取得した内容から現在の本文まで履歴をたどり、印の位置を計算し直す。削除した行の印は、
    /// Undoするとこれで戻る。たどれない場合は、[`Self::follow_edit`] で移動した位置を残す。
    pub(crate) fn replay(&mut self, history: &EditHistory) {
        if self.saved.is_empty() {
            return;
        }
        if let Some(edits) = history.edits_since(self.saved_node) {
            self.shown.clone_from(&self.saved);
            shift_marks(&mut self.shown, edits);
        }
    }

    /// 新しい編集を記録する前に呼ぶ。Redoが捨てられて印を取得した内容へ進めなくなる場合は、
    /// 現在の位置と表示中の印を、以後の基準にする。
    pub(crate) fn rebase_before_edit(&mut self, history: &EditHistory) {
        if history.can_redo_to(self.saved_node) {
            self.saved.clone_from(&self.shown);
            self.saved_node = history.current_node();
        }
    }

    /// 本文に順に適用した `edits` に合わせて、印の行を動かす。2つ目の値が `true` の編集は、
    /// 打ち消す向きに適用した。
    pub(crate) fn follow_edits<'a>(
        &mut self,
        edits: impl IntoIterator<Item = (&'a AppliedEdit, bool)>,
    ) {
        shift_marks(&mut self.shown, edits);
    }
}

/// `edits` の行の追加と削除に合わせて、印の行を順に動かす。
///
/// 編集ごとに印を作り直すと、印の数と編集の数の積の時間がかかる。そのため、印を直前の編集の位置で
/// 前後に分けて持ち、後ろの印は行の増減をまとめて記録する。前か後ろへ順に進む編集では、印と編集の
/// 数の和に比例する時間で終わる。
fn shift_marks<'a>(
    marks: &mut BTreeMap<usize, DiffLineKind>,
    edits: impl IntoIterator<Item = (&'a AppliedEdit, bool)>,
) {
    let mut shifts = edits
        .into_iter()
        .filter_map(|(edit, inverted)| edit.line_shift(inverted))
        .peekable();
    if marks.is_empty() || shifts.peek().is_none() {
        return;
    }
    // どちらも末尾が直前の編集に最も近い。`below` の行は、`offset` を足すと現在の行になる。
    let mut above: Vec<(usize, DiffLineKind)> = std::mem::take(marks).into_iter().collect();
    let mut below: Vec<(isize, DiffLineKind)> = Vec::new();
    let mut offset = 0;
    for LineShift {
        first,
        removed,
        added,
    } in shifts
    {
        while let Some((line, kind)) = above.pop_if(|(line, _)| *line >= first) {
            below.push((line as isize - offset, kind));
        }
        while let Some((line, kind)) =
            below.pop_if(|(line, _)| ((*line + offset) as usize) < first + removed)
        {
            // 削除した行の印は、同じ行数を追加した範囲に収まれば残る。
            let line = (line + offset) as usize;
            if line < first + added {
                above.push((line, kind));
            }
        }
        offset += added as isize - removed as isize;
    }
    let below = below
        .into_iter()
        .rev()
        .map(|(line, kind)| ((line + offset) as usize, kind));
    *marks = above.into_iter().chain(below).collect();
}

#[cfg(test)]
mod tests;
