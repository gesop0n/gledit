//! `git` の出力を解釈する純粋な関数とデータモデル（ADR-0016、ADR-0031、ADR-0035、ADR-0047、
//! ADR-0048）。
//!
//! このモジュールは子プロセスを起動しない。`git` は呼び出し側が実行し、標準出力のバイト列を
//! 渡す（ADR-0009）。

mod revert;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::history::{AppliedEdit, EditHistory, HistoryNodeId, LineShift};
use crate::render::DiffLineKind;

pub use revert::{HunkRestoration, HunkRevertError};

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
    /// インデックスに記録しているモードとオブジェクトID（porcelain v2の `mI` と `hI`）。
    /// インデックスにないパス、未追跡、未解決の競合では `None`。
    pub index_object: Option<String>,
    /// 作業ツリーのモード（porcelain v2の `mW`）。ファイルがない場合と未追跡では `None`。
    pub worktree_mode: Option<String>,
    /// サブモジュールでなければ `None`。
    pub submodule: Option<GitSubmoduleState>,
}

/// porcelain v2のサブモジュールの状態 `S<c><m><u>`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GitSubmoduleState {
    /// サブモジュールのコミットが、インデックスの記録と異なる。
    pub commit_changed: bool,
    /// サブモジュール内の追跡ファイルに、未コミットの変更がある。
    pub modified: bool,
    /// サブモジュール内に、未追跡のファイルがある。
    pub untracked: bool,
}

impl GitSubmoduleState {
    /// コミットは同じで、内部の未コミットの変更だけがある。`git add` では何も記録されない。
    fn has_only_uncommitted_changes(self) -> bool {
        !self.commit_changed && (self.modified || self.untracked)
    }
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

    /// 未追跡か、追加した項目。
    pub fn is_added(&self) -> bool {
        self.is_untracked() || self.index == 'A' || self.worktree == 'A'
    }

    /// 名前の変更かコピー。
    pub fn is_moved(&self) -> bool {
        matches!(self.index, 'R' | 'C') || matches!(self.worktree, 'R' | 'C')
    }

    /// `HEAD` とインデックスに差分がある。未解決の競合は含まない。
    pub fn is_staged(&self) -> bool {
        !self.is_unmerged() && !self.is_untracked() && self.index != ' '
    }

    /// インデックスと作業ツリーに差分がある。未追跡と未解決の競合を含む。
    pub fn is_unstaged(&self) -> bool {
        self.is_unmerged() || self.is_untracked() || self.worktree != ' '
    }

    /// インデックスに項目がある。ステージ済みの削除と未追跡は含まない。
    fn is_in_index(&self) -> bool {
        self.is_unmerged() || !(self.is_untracked() || self.index == 'D')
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

/// 変更一覧の区分（ADR-0048）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitSection {
    /// インデックスと作業ツリーの差分。未追跡と未解決の競合を含む。
    Unstaged,
    /// `HEAD` とインデックスの差分。
    Staged,
}

/// 変更一覧の1行。部分ステージのファイルは、区分ごとに1行ずつになる。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitChange {
    pub section: GitSection,
    pub entry: GitStatusEntry,
}

impl GitChange {
    /// この区分の状態の1文字。
    fn code(&self) -> char {
        match self.section {
            GitSection::Unstaged => self.entry.worktree,
            GitSection::Staged => self.entry.index,
        }
    }

    /// この区分の差分が名前の変更かコピーの場合の、元のパス。
    pub fn orig_path(&self) -> Option<&Path> {
        let moved = matches!(self.code(), 'R' | 'C');
        self.entry.orig_path.as_deref().filter(|_| moved)
    }

    /// この行の差分の取り方。
    pub fn diff_kind(&self) -> GitDiffKind {
        // コピーの元は残るため、渡すと元のファイルの変更が差分に混ざる。
        let renamed = self.orig_path().filter(|_| self.code() == 'R');
        let orig_path = renamed.map(Path::to_path_buf);
        match self.section {
            GitSection::Staged => GitDiffKind::Staged { orig_path },
            GitSection::Unstaged if self.entry.is_untracked() => GitDiffKind::Untracked,
            GitSection::Unstaged if self.entry.is_unmerged() => GitDiffKind::Unmerged,
            GitSection::Unstaged => GitDiffKind::Unstaged { orig_path },
        }
    }
}

/// インデックスへの書き込みの向き（ADR-0048）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitIndexAction {
    /// `s`。削除を含めて、作業ツリーの内容をインデックスへ記録する。
    Stage,
    /// `u`。インデックスを `HEAD` の内容へ戻し、作業ツリーは変えない。
    Unstage,
}

/// 1ファイルについての、インデックスへの書き込み。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitIndexWrite {
    pub action: GitIndexAction,
    /// 作業ツリーのルートからの相対パス。名前の変更は、変更前のパスも含む。
    pub paths: Vec<PathBuf>,
    /// 一覧を取得した時点の、`paths` の書き込みで変わりうる項目。
    pub listed: Vec<GitStatusEntry>,
    /// 部分ステージを失うことを利用者が確認した。
    pub discards_partial: bool,
}

/// [`GitIndexWrite::inspect`] で調べた、対象の差分がある区分。
#[derive(Debug, Clone, Copy)]
pub(crate) struct GitIndexSides {
    pub(crate) staged: bool,
    pub(crate) unstaged: bool,
}

impl GitIndexWrite {
    /// 書き込みの直前に取得し直した `current` と照合し、書き込めない場合は理由を返す
    /// （ADR-0048）。呼び出し側は、`current` の取得が打ち切られた場合も書き込まないこと。
    pub fn verify(&self, current: &[GitStatusEntry]) -> Result<(), &'static str> {
        self.inspect(current)?;
        // 一覧と同じ状態であれば、部分ステージかどうかも、利用者が確認した内容と同じになる。
        if !self.listed.iter().eq(self.related(current)) {
            return Err(match self.action {
                GitIndexAction::Stage => "the file changed since it was listed; press s again",
                GitIndexAction::Unstage => "the file changed since it was listed; press u again",
            });
        }
        Ok(())
    }

    /// `entries` のうち、パスか移動元が `paths` と同じか、その配下か祖先にある項目。
    pub(crate) fn related<'a>(
        &'a self,
        entries: &'a [GitStatusEntry],
    ) -> impl Iterator<Item = &'a GitStatusEntry> {
        let touches = |path: &Path| {
            self.paths
                .iter()
                .any(|target| path.starts_with(target) || target.starts_with(path))
        };
        entries.iter().filter(move |entry| {
            touches(&entry.path) || entry.orig_path.as_deref().is_some_and(touches)
        })
    }

    /// `entries` の状態で書き込めるかを調べる。書き込めない場合は、その理由。
    pub(crate) fn inspect(
        &self,
        entries: &[GitStatusEntry],
    ) -> Result<GitIndexSides, &'static str> {
        let is_target = |path: &Path| self.paths.iter().any(|target| target == path);
        let nested = |path: &Path| {
            !is_target(path) && self.paths.iter().any(|target| path.starts_with(target))
        };
        let ancestor = |path: &Path| {
            !is_target(path) && self.paths.iter().any(|target| target.starts_with(path))
        };
        let targets = || entries.iter().filter(|entry| is_target(&entry.path));
        if targets().any(GitStatusEntry::is_unmerged) {
            return Err("unresolved merge conflict");
        }
        let staging = self.action == GitIndexAction::Stage;
        // パスの指定は配下にも一致するため、ファイルがディレクトリに変わった場合などは、選んで
        // いないファイルも書き込まれる。`add` は、インデックスだけに差分がある項目を書き換えない。
        if self.related(entries).any(|entry| {
            if staging {
                nested(&entry.path) && entry.is_unstaged()
            } else {
                nested(&entry.path)
                    || (entry.index == 'R' && entry.orig_path.as_deref().is_some_and(nested))
            }
        }) {
            return Err("other paths under it would also be written");
        }
        // 祖先のパスがインデックスにファイルとして残っていると、配下を記録する時に `git` が
        // その項目を取り除き、ステージ済みの内容が失われる。
        if self.related(entries).any(|entry| {
            (ancestor(&entry.path) && entry.is_in_index())
                || (entry.worktree == 'R' && entry.orig_path.as_deref().is_some_and(ancestor))
        }) {
            return Err("its parent path is a file in the index");
        }
        if staging
            && targets().any(|entry| {
                entry
                    .submodule
                    .is_some_and(GitSubmoduleState::has_only_uncommitted_changes)
            })
        {
            return Err("only uncommitted changes inside the submodule");
        }
        // 移動元にできた同名のファイルをステージすると、記録してある移動元の削除を置き換える。
        let replaces_removal = staging
            && entries.iter().any(|entry| {
                entry.index == 'R' && entry.orig_path.as_deref().is_some_and(is_target)
            });
        Ok(GitIndexSides {
            staged: replaces_removal || targets().any(GitStatusEntry::is_staged),
            unstaged: targets().any(GitStatusEntry::is_unstaged),
        })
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

impl GitStatus {
    /// 変更一覧の行を、未ステージ、ステージ済みの順に並べる（ADR-0048）。区分の中は `entries`
    /// の順。
    pub fn changes(&self) -> Vec<GitChange> {
        let section = |section: GitSection, has: fn(&GitStatusEntry) -> bool| {
            self.entries
                .iter()
                .filter(move |entry| has(entry))
                .map(move |entry| GitChange {
                    section,
                    entry: entry.clone(),
                })
        };
        section(GitSection::Unstaged, GitStatusEntry::is_unstaged)
            .chain(section(GitSection::Staged, GitStatusEntry::is_staged))
            .collect()
    }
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
                index_object: None,
                worktree_mode: None,
                submodule: None,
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
    let parts: Vec<&[u8]> = rest.splitn(metadata + 1, |&byte| byte == b' ').collect();
    let path = *parts.get(metadata)?;
    let &[index, worktree] = parts[0] else {
        return None;
    };
    let submodule = match parts[1] {
        &[b'S', commit, modified, untracked] => Some(GitSubmoduleState {
            commit_changed: commit == b'C',
            modified: modified == b'M',
            untracked: untracked == b'U',
        }),
        _ => None,
    };
    let text = |bytes| String::from_utf8_lossy(bytes).into_owned();
    // 存在しない側のモードは `000000` になる。
    let present = |mode: &[u8]| mode != b"000000";
    // 競合の記録はインデックスの項目が段階ごとに分かれるため、持たない。
    let index_object = (kind != b"u " && present(parts[3]))
        .then(|| format!("{} {}", text(parts[3]), text(parts[6])));
    let worktree_mode = parts[if kind == b"u " { 5 } else { 4 }];
    let worktree_mode = present(worktree_mode).then(|| text(worktree_mode));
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
        directory: submodule.is_some(),
        index_object,
        worktree_mode,
        submodule,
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
    /// ステージ済みの差分。`HEAD`（コミットがなければ空のツリー）とインデックスを比べる。
    Staged { orig_path: Option<PathBuf> },
    /// 未ステージの差分。インデックスと作業ツリーを比べる。
    Unstaged { orig_path: Option<PathBuf> },
    /// 未解決のマージ競合。結合差分は表示できないため、`HEAD` と作業ツリーを比べる。
    Unmerged,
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
    /// ハンクの変更後の先頭行になる。[`FileDiff::follow_worktree`] の後は作業ツリーの行番号で、
    /// 変換できなければ `None`。
    pub target_line: Option<usize>,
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

    /// ステージ済みの差分の移動先を、インデックスの行番号から作業ツリーの行番号へ置き換える。
    /// `unstaged` は、同じファイルのインデックスから作業ツリーへの `git diff -U0` の出力。対応する
    /// 行がなくなっていれば、その位置の行にする。出力が打ち切られた場合は `None` を渡し、移動先を
    /// なくす。
    pub fn follow_worktree(&mut self, unstaged: Option<&[u8]>) {
        let Self::Text(rows) = self else {
            return;
        };
        let hunks: Option<Vec<HunkRange>> = unstaged.map(|unstaged| {
            let unstaged = String::from_utf8_lossy(unstaged);
            // 本文の行は記号で始まるため、`@@` で始まる行はハンク見出しだけになる。
            unstaged.lines().filter_map(parse_hunk_header).collect()
        });
        for row in rows {
            row.target_line = row
                .target_line
                .zip(hunks.as_deref())
                .map(|(line, hunks)| line_after(hunks, line));
        }
    }
}

/// 変更前の `line` 行目（1始まり）に対応する、変更後の行。`hunks` は行の順に並ぶ。
fn line_after(hunks: &[HunkRange], line: usize) -> usize {
    let mut mapped = line;
    for hunk in hunks {
        // 行がない側の開始行は、直前の行を指す。
        let old_first = hunk.old_start + usize::from(hunk.old_len == 0);
        let new_first = hunk.new_start + usize::from(hunk.new_len == 0);
        if line < old_first {
            break;
        }
        let offset = line - old_first;
        if offset < hunk.old_len {
            return new_first + offset.min(hunk.new_len.saturating_sub(1));
        }
        mapped = new_first + hunk.new_len + (offset - hunk.old_len);
    }
    mapped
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
            target_line: Some(self.target),
            text: content.strip_suffix('\r').unwrap_or(content).to_string(),
        };
        if matches!(kind, DiffRowKind::Removed | DiffRowKind::Context) {
            row.old_line = Some(self.old_line);
            self.old_line += 1;
            self.old_left = self.old_left.saturating_sub(1);
        }
        if matches!(kind, DiffRowKind::Added | DiffRowKind::Context) {
            row.new_line = Some(self.new_line);
            row.target_line = Some(self.new_line);
            self.new_line += 1;
            self.new_left = self.new_left.saturating_sub(1);
        }
        row
    }
}

/// `git diff` の出力から、`paths` のファイル同士の差分だけを取り出す。`git` に指定したパスは、
/// 同名のディレクトリの配下にも一致するため。出力は、接頭辞 `a/`・`b/` と `core.quotePath=false`
/// を指定したものに限る。
pub fn filter_diff_sections(output: &[u8], paths: &[&Path]) -> Vec<u8> {
    let headers: Vec<Vec<u8>> = paths
        .iter()
        .flat_map(|old| paths.iter().map(move |new| diff_header(old, new)))
        .collect();
    let mut kept = Vec::new();
    let mut keep = false;
    for line in output.split_inclusive(|&byte| byte == b'\n') {
        // 本文の行は記号で始まるため、ファイルの境界と取り違えない。
        if line.starts_with(b"diff ") {
            let header = line.strip_suffix(b"\n").unwrap_or(line);
            keep = headers.iter().any(|expected| expected == header);
        }
        if keep {
            kept.extend_from_slice(line);
        }
    }
    kept
}

/// `git diff` が `old` から `new` への差分に付けるファイル見出し。
fn diff_header(old: &Path, new: &Path) -> Vec<u8> {
    [
        b"diff --git ".to_vec(),
        quoted_name(b"a/", old),
        b" ".to_vec(),
        quoted_name(b"b/", new),
    ]
    .concat()
}

/// `core.quotePath=false` の `git` が表示するパス。制御文字、`"`、`\` を含む場合は、C言語の
/// 文字列の形式で引用する。
fn quoted_name(prefix: &[u8], path: &Path) -> Vec<u8> {
    let name = [prefix, path.as_os_str().as_encoded_bytes()].concat();
    let special = |byte: u8| byte.is_ascii_control() || byte == b'"' || byte == b'\\';
    if !name.iter().copied().any(special) {
        return name;
    }
    let mut quoted = vec![b'"'];
    for byte in name {
        let escape = match byte {
            0x07 => Some(b'a'),
            0x08 => Some(b'b'),
            b'\t' => Some(b't'),
            b'\n' => Some(b'n'),
            0x0b => Some(b'v'),
            0x0c => Some(b'f'),
            b'\r' => Some(b'r'),
            b'"' | b'\\' => Some(byte),
            _ => None,
        };
        match escape {
            Some(escape) => quoted.extend([b'\\', escape]),
            None if special(byte) => quoted.extend(format!("\\{byte:03o}").into_bytes()),
            None => quoted.push(byte),
        }
    }
    quoted.push(b'"');
    quoted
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
                        target_line: Some(next.target),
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
        target_line: Some(1),
        text: format!("@@ -0,0 +1,{count} @@"),
    };
    let added = text.split_inclusive('\n').zip(1..).map(|(line, number)| {
        let line = line.strip_suffix('\n').unwrap_or(line);
        DiffRow {
            kind: DiffRowKind::Added,
            old_line: None,
            new_line: Some(number),
            target_line: Some(number),
            text: line.strip_suffix('\r').unwrap_or(line).to_string(),
        }
    });
    let no_newline = (!terminated).then(|| DiffRow {
        kind: DiffRowKind::NoNewline,
        old_line: None,
        new_line: None,
        target_line: Some(count),
        text: NO_NEWLINE.to_string(),
    });
    FileDiff::Text(
        std::iter::once(header)
            .chain(added)
            .chain(no_newline)
            .collect(),
    )
}

/// 本文のハンクの種類（ADR-0035）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HunkKind {
    /// `HEAD` にない行の追加。
    Added,
    /// `HEAD` の行の置き換え。
    Modified,
    /// `HEAD` の行の削除だけで、置き換えた行がない。
    Deleted,
}

/// ハンクが本文で対象にする行（0始まり）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HunkTarget {
    /// 追加・変更した行。`count` は1以上。
    Lines { start: usize, count: usize },
    /// 削除のみのハンクの停止行。削除した位置の直前の行で、先頭の行より前の削除では先頭の行。
    Anchor { anchor_line: usize },
}

impl HunkTarget {
    /// 対象の最初の行。
    pub fn line(self) -> usize {
        match self {
            Self::Lines { start, .. } => start,
            Self::Anchor { anchor_line } => anchor_line,
        }
    }

    fn set_line(&mut self, line: usize) {
        match self {
            Self::Lines { start, .. } => *start = line,
            Self::Anchor { anchor_line } => *anchor_line = line,
        }
    }
}

/// 保存済みの内容と `HEAD` の差分のハンク。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentHunk {
    /// `HEAD` の範囲の先頭（1始まり）。`old_len` が0の場合は、追加した位置の直前の行。
    pub old_start: usize,
    pub old_len: usize,
    /// 保存済みの内容の範囲の先頭（1始まり）。`new_len` が0の場合は、削除した位置の直前の行。
    pub new_start: usize,
    pub new_len: usize,
    /// `target` の行に対する種類。置き換えた行を編集ですべて削除すると
    /// [`HunkKind::Deleted`] になる。
    pub kind: HunkKind,
    pub target: HunkTarget,
    /// `HEAD` の範囲の行。改行と行末の `\r` は含まない。
    pub removed_lines: Vec<String>,
}

/// 保存済みの内容と `HEAD` の差分。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DocumentDiff {
    /// 行の順に並ぶハンク。本文の行に差分がなければ空。
    Hunks(Vec<DocumentHunk>),
    /// 差分を本文のハンクにできない。バイナリ、行数か大きさの上限超過、途中で切れた出力の場合で、
    /// 差分がないことは意味しない。
    Omitted,
}

impl Default for DocumentDiff {
    /// 差分がない。
    fn default() -> Self {
        Self::Hunks(Vec::new())
    }
}

impl DocumentDiff {
    /// 行の順に並ぶハンク。省略した場合は空。
    pub fn hunks(&self) -> &[DocumentHunk] {
        match self {
            Self::Hunks(hunks) => hunks,
            Self::Omitted => &[],
        }
    }

    /// 本文のガターに付ける印。削除した行と置き換えた追加行は [`DiffLineKind::Modified`]、
    /// それ以外の追加行は [`DiffLineKind::Added`]、追加のない削除は停止行の
    /// [`DiffLineKind::DeletedBelow`] になる。
    pub fn marks(&self) -> BTreeMap<usize, DiffLineKind> {
        gutter_marks(self.hunks(), &changed_lines(self.hunks()))
    }
}

/// `git diff -U0` の出力を解釈する。削除されたファイルの節は、名前の変更を検出できなかった場合の
/// 変更元で、本文の差分ではないため読み飛ばす。
///
/// バイナリの差分、ハンクが対象にする行か削除した行の総数が `max_lines` を超える差分、途中で
/// 切れた出力は、一部のハンクだけを返さずに [`DocumentDiff::Omitted`] にする。
pub fn parse_document_diff(output: &[u8], max_lines: usize) -> DocumentDiff {
    let text = String::from_utf8_lossy(output);
    let mut hunks: Vec<DocumentHunk> = Vec::new();
    let mut body: Option<Hunk> = None;
    let mut deleted_file = false;
    let (mut targeted, mut removed) = (0usize, 0usize);
    for line in text.split('\n') {
        if let Some(current) = &mut body
            && (current.expects_lines() || line.starts_with('\\'))
        {
            // `-U0` の本文に文脈の行はないため、記号のない行があれば途中で切れている。
            if !line.starts_with(['-', '+', '\\']) {
                return DocumentDiff::Omitted;
            }
            let row = current.row(line);
            if row.kind == DiffRowKind::Removed
                && let Some(hunk) = hunks.last_mut()
            {
                hunk.removed_lines.push(row.text);
            }
            continue;
        }
        body = None;
        if line.starts_with("diff --git ") {
            deleted_file = false;
        } else if line.starts_with("deleted file mode ") {
            deleted_file = true;
        } else if deleted_file {
            continue;
        } else if line.starts_with("Binary files ") || line == "GIT binary patch" {
            return DocumentDiff::Omitted;
        } else if line.starts_with("@@ -") {
            let Some(range) = parse_hunk_header(line) else {
                return DocumentDiff::Omitted;
            };
            targeted = targeted.saturating_add(range.new_len.max(1));
            removed = removed.saturating_add(range.old_len);
            if targeted > max_lines || removed > max_lines {
                return DocumentDiff::Omitted;
            }
            body = Some(Hunk::new(&range));
            hunks.push(document_hunk(&range));
        }
    }
    if body.is_some_and(|hunk| hunk.expects_lines()) {
        return DocumentDiff::Omitted;
    }
    DocumentDiff::Hunks(hunks)
}

/// 削除した行を読み込む前のハンク。
fn document_hunk(range: &HunkRange) -> DocumentHunk {
    let &HunkRange {
        old_start,
        old_len,
        new_start,
        new_len,
    } = range;
    // 追加のないハンクの開始位置は、削除の直前の行を指す。先頭の行より前の削除は、上に行が
    // ないため先頭の行に付ける。
    let first = new_start.saturating_sub(1);
    let (kind, target) = if new_len == 0 {
        (HunkKind::Deleted, HunkTarget::Anchor { anchor_line: first })
    } else {
        let kind = if old_len == 0 {
            HunkKind::Added
        } else {
            HunkKind::Modified
        };
        let target = HunkTarget::Lines {
            start: first,
            count: new_len,
        };
        (kind, target)
    };
    DocumentHunk {
        old_start,
        old_len,
        new_start,
        new_len,
        kind,
        target,
        removed_lines: Vec::new(),
    }
}

/// 全体が追加されたファイル（未追跡など）の内容の差分。全体を1つの追加ハンクにし、空の内容は
/// 差分なしにする。バイナリと、`max_lines` 行を超える内容は [`DocumentDiff::Omitted`] にする。
pub fn new_file_document_diff(content: &[u8], max_lines: usize) -> DocumentDiff {
    match text_line_count(content) {
        Some(0) => DocumentDiff::default(),
        Some(count) if count <= max_lines => DocumentDiff::Hunks(vec![document_hunk(&HunkRange {
            old_start: 0,
            old_len: 0,
            new_start: 1,
            new_len: count,
        })]),
        Some(_) | None => DocumentDiff::Omitted,
    }
}

/// 追加・変更した行の印。
fn changed_lines(hunks: &[DocumentHunk]) -> BTreeMap<usize, DiffLineKind> {
    hunks
        .iter()
        .filter_map(|hunk| match hunk.target {
            HunkTarget::Lines { start, count } => Some((hunk.old_len, start, count)),
            HunkTarget::Anchor { .. } => None,
        })
        .flat_map(|(old_len, start, count)| {
            (0..count).map(move |offset| {
                let kind = if offset < old_len {
                    DiffLineKind::Modified
                } else {
                    DiffLineKind::Added
                };
                (start + offset, kind)
            })
        })
        .collect()
}

/// 追加・変更した行の印 `lines` に、削除のみのハンクの停止行の印を加える。取得した時点の行が
/// 編集ですべてなくなり、挿入した行だけが残るハンクは、先頭の行に印を付ける。
fn gutter_marks(
    hunks: &[DocumentHunk],
    lines: &BTreeMap<usize, DiffLineKind>,
) -> BTreeMap<usize, DiffLineKind> {
    let mut marks = lines.clone();
    for hunk in hunks {
        match hunk.target {
            // 同じ行の追加・変更の印を優先する。
            HunkTarget::Anchor { anchor_line } => {
                marks
                    .entry(anchor_line)
                    .or_insert(DiffLineKind::DeletedBelow);
            }
            HunkTarget::Lines { start, count } => {
                if lines.range(start..start + count).next().is_none() {
                    let kind = match hunk.kind {
                        HunkKind::Added => DiffLineKind::Added,
                        HunkKind::Modified | HunkKind::Deleted => DiffLineKind::Modified,
                    };
                    marks.insert(start, kind);
                }
            }
        }
    }
    marks
}

/// ある本文の行に対応させた、差分のハンクと行の印。
#[derive(Debug, Clone, Default)]
struct Positions {
    hunks: Vec<DocumentHunk>,
    /// 追加・変更した行の印。差分を取得した後に挿入した行には付かない。
    lines: BTreeMap<usize, DiffLineKind>,
}

impl Positions {
    fn new(diff: DocumentDiff) -> Self {
        let hunks = match diff {
            DocumentDiff::Hunks(hunks) => hunks,
            DocumentDiff::Omitted => Vec::new(),
        };
        Self {
            lines: changed_lines(&hunks),
            hunks,
        }
    }

    /// `edits` の行の追加と削除に合わせて移動する。移動するものがない場合は `false`。
    fn shift<'a>(&mut self, edits: impl IntoIterator<Item = (&'a AppliedEdit, bool)>) -> bool {
        if self.hunks.is_empty() {
            return false;
        }
        let shifts: Vec<LineShift> = edits
            .into_iter()
            .filter_map(|(edit, inverted)| edit.line_shift(inverted))
            .collect();
        if shifts.is_empty() {
            return false;
        }
        shift_marks(&mut self.lines, &shifts);
        shift_hunks(&mut self.hunks, &shifts);
        true
    }
}

/// 文書の行差分。保存済みの内容に対して取得し、その内容から現在の本文までの行の追加と
/// 削除に合わせて移動する。編集中の本文と `HEAD` の差分は計算しない。
#[derive(Debug, Clone, Default)]
pub(crate) struct LineDiff {
    saved: Positions,
    /// `saved` が対応する本文を指す、履歴の位置。
    saved_node: HistoryNodeId,
    shown: Positions,
    /// `shown` から作ったガターの印。
    marks: BTreeMap<usize, DiffLineKind>,
}

impl LineDiff {
    /// 現在の本文の行に対応する印。
    pub(crate) fn marks(&self) -> &BTreeMap<usize, DiffLineKind> {
        &self.marks
    }

    /// 現在の本文の行に対応するハンク。
    pub(crate) fn hunks(&self) -> &[DocumentHunk] {
        &self.shown.hunks
    }

    /// `saved_node` の本文に対する差分 `diff` に置き換える。
    pub(crate) fn set(
        &mut self,
        diff: DocumentDiff,
        saved_node: HistoryNodeId,
        history: &EditHistory,
    ) {
        if diff.hunks().is_empty() {
            self.shown = Positions::default();
            self.marks.clear();
        } else if history.edits_since(saved_node).is_none() {
            // 現在の本文の行へ対応づけられないため、表示中の差分を残す。
            return;
        }
        self.saved = Positions::new(diff);
        self.saved_node = saved_node;
        self.replay(history);
    }

    /// 差分を取得した内容から現在の本文まで履歴をたどり、位置を計算し直す。削除した行のハンクと
    /// 印は、Undoするとこれで戻る。たどれない場合は、[`Self::follow_edits`] で移動した位置を残す。
    pub(crate) fn replay(&mut self, history: &EditHistory) {
        if self.saved.hunks.is_empty() {
            return;
        }
        if let Some(edits) = history.edits_since(self.saved_node) {
            self.shown.clone_from(&self.saved);
            self.shown.shift(edits);
            self.marks = gutter_marks(&self.shown.hunks, &self.shown.lines);
        }
    }

    /// 新しい編集を記録する前に呼ぶ。Redoが捨てられて差分を取得した内容へ進めなくなる場合は、
    /// 現在の位置と表示中の差分を、以後の基準にする。
    pub(crate) fn rebase_before_edit(&mut self, history: &EditHistory) {
        if history.can_redo_to(self.saved_node) {
            self.saved.clone_from(&self.shown);
            self.saved_node = history.current_node();
        }
    }

    /// 本文に順に適用した `edits` に合わせて、ハンクと印の行を動かす。2つ目の値が `true` の
    /// 編集は、打ち消す向きに適用した。
    pub(crate) fn follow_edits<'a>(
        &mut self,
        edits: impl IntoIterator<Item = (&'a AppliedEdit, bool)>,
    ) {
        if self.shown.shift(edits) {
            self.marks = gutter_marks(&self.shown.hunks, &self.shown.lines);
        }
    }
}

/// `shifts` の行の追加と削除に合わせて、印の行を順に動かす。
///
/// 編集ごとに印を作り直すと、印の数と編集の数の積の時間がかかる。そのため、印を直前の編集の位置で
/// 前後に分けて持ち、後ろの印は行の増減をまとめて記録する。前か後ろへ順に進む編集では、印と編集の
/// 数の和に比例する時間で終わる。
fn shift_marks(marks: &mut BTreeMap<usize, DiffLineKind>, shifts: &[LineShift]) {
    if marks.is_empty() {
        return;
    }
    // どちらも末尾が直前の編集に最も近い。`below` の行は、`offset` を足すと現在の行になる。
    let mut above: Vec<(usize, DiffLineKind)> = std::mem::take(marks).into_iter().collect();
    let mut below: Vec<(isize, DiffLineKind)> = Vec::new();
    let mut offset = 0;
    for &LineShift {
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

/// [`shift_hunks`] で、直前の編集より前にあるハンク。
#[derive(Default)]
struct Passed {
    hunks: Vec<DocumentHunk>,
    /// `hunks` のうち、追加・変更ハンクの添字。削除のみのハンクを読み飛ばさずに、直前の追加・
    /// 変更ハンクを取り出す。
    lines: Vec<usize>,
}

impl Passed {
    fn push(&mut self, hunk: DocumentHunk) {
        if matches!(hunk.target, HunkTarget::Lines { .. }) {
            self.lines.push(self.hunks.len());
        }
        self.hunks.push(hunk);
    }

    /// 末尾のハンクが `line` 行目以降にあれば取り出す。
    fn pop_from(&mut self, line: usize) -> Option<DocumentHunk> {
        let hunk = self.hunks.pop_if(|hunk| hunk.target.line() >= line)?;
        if self.lines.last() == Some(&self.hunks.len()) {
            self.lines.pop();
        }
        Some(hunk)
    }

    /// 最後の追加・変更ハンクの、先頭の行と行数。
    fn last_lines(&mut self) -> Option<(usize, &mut usize)> {
        match &mut self.hunks[*self.lines.last()?].target {
            HunkTarget::Lines { start, count } => Some((*start, count)),
            HunkTarget::Anchor { .. } => None,
        }
    }
}

/// `shifts` の行の追加と削除に合わせて、ハンクの対象を順に動かす（ADR-0035）。
///
/// [`shift_marks`] と同じく、ハンクを直前の編集の位置で前後に分けて持つ。追加・変更ハンクは、
/// 内部か末尾に行を挿入すると伸び、行を削除すると縮む。すべての行を削除すると、削除した行を持つ
/// ハンクは停止行へ縮退し、持たないハンクはなくなる。
fn shift_hunks(hunks: &mut Vec<DocumentHunk>, shifts: &[LineShift]) {
    // どちらも末尾が直前の編集に最も近い。`below` のハンクは、1つ目の値に `offset` を足した行に
    // ある。
    let mut above = Passed::default();
    for hunk in hunks.drain(..) {
        above.push(hunk);
    }
    let mut below: Vec<(isize, DocumentHunk)> = Vec::new();
    let mut offset = 0;
    for &LineShift {
        first,
        removed,
        added,
    } in shifts
    {
        // `at` より前の行は残る。行が増える場合は `at` の前に挿入し、減る場合は `at` から `end`
        // の手前までを削除する。
        let at = first + removed.min(added);
        let end = first + removed;
        while let Some(hunk) = above.pop_from(at) {
            below.push((hunk.target.line() as isize - offset, hunk));
        }
        while let Some((line, mut hunk)) =
            below.pop_if(|(line, _)| ((*line + offset) as usize) < at)
        {
            hunk.target.set_line((line + offset) as usize);
            above.push(hunk);
        }
        // 追加・変更ハンクは重ならないため、`at` をまたぐのは手前の最後の1つだけ。
        let preceding = above.last_lines();
        if added > removed {
            if let Some((start, count)) = preceding
                && start + *count >= at
            {
                *count += added - removed;
            }
            offset += (added - removed) as isize;
        } else {
            if let Some((start, count)) = preceding {
                *count -= (start + *count).min(end).saturating_sub(at);
            }
            let mut remaining = None;
            while let Some((line, mut hunk)) =
                below.pop_if(|(line, _)| ((*line + offset) as usize) < end)
            {
                let line = (line + offset) as usize;
                match hunk.target {
                    HunkTarget::Lines { count, .. } if line + count > end => {
                        hunk.target = HunkTarget::Lines {
                            start: at,
                            count: line + count - end,
                        };
                        remaining = Some(hunk);
                    }
                    HunkTarget::Lines { .. } if hunk.removed_lines.is_empty() => {}
                    HunkTarget::Lines { .. } | HunkTarget::Anchor { .. } => {
                        hunk.kind = HunkKind::Deleted;
                        hunk.target = HunkTarget::Anchor {
                            anchor_line: at.saturating_sub(1),
                        };
                        above.push(hunk);
                    }
                }
            }
            offset -= (removed - added) as isize;
            // 削除した範囲より後ろの行が残るハンクは、残りの先頭が `at` になる。
            if let Some(hunk) = remaining {
                below.push((at as isize - offset, hunk));
            }
        }
    }
    *hunks = above.hunks;
    hunks.extend(below.into_iter().rev().map(|(line, mut hunk)| {
        hunk.target.set_line((line + offset) as usize);
        hunk
    }));
}

#[cfg(test)]
mod tests;
