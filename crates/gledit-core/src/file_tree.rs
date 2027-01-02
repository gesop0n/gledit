//! ファイルツリーで読み込んだディレクトリと、表示する行の組み立て（ADR-0026）。
//!
//! ディレクトリは読み込まず、読み込むディレクトリを呼び出し側へ返す。

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use crate::display::display_width;
use crate::effect::{DirectoryId, RequestId};
use crate::exclude::ExclusionSource;
use crate::file_tree_git::{FileTreeGitStatus, GitMarks};
use crate::file_walk::{DirectoryEntry, DirectoryEntryKind, DirectoryListing};
use crate::{FILE_TREE_INDENT, FILE_TREE_MARKER_COLUMNS};

/// 行のアイコンの一辺。単位は論理ピクセル（ADR-0042）。
pub const FILE_TREE_ICON_SIZE: f32 = 14.0;
/// アイコンと名前の間の幅。単位は論理ピクセル。
pub const FILE_TREE_ICON_GAP: f32 = 4.0;
/// 名前に含まれるタブを展開する表示列数。幅の計算と描画でそろえる。
pub const FILE_TREE_TAB_WIDTH: usize = 4;

/// ファイルツリーの行の種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileTreeRowKind {
    Directory { expanded: bool },
    File,
}

/// ファイルツリーの1行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileTreeRow {
    /// 行が指す絶対パス。連結表示した行では末尾のディレクトリ。
    pub path: PathBuf,
    /// 表示する名前。連結表示した行では `a/b/c`。
    pub name: String,
    pub depth: usize,
    pub kind: FileTreeRowKind,
    /// Gitの変更状態。ディレクトリでは配下の変更をまとめる（ADR-0033）。
    pub git: Option<FileTreeGitStatus>,
    /// ignore規則の対象。配下の対象は親にまとめない（ADR-0060）。
    pub ignored: bool,
    /// `path` がプロジェクトの検索の対象から外れる場合の、その規則。
    pub search_exclusion: Option<ExclusionSource>,
    /// 連結表示した行の先頭のディレクトリ。それ以外は `path` と同じ。
    pub(crate) head: PathBuf,
    /// `path` がシンボリックリンク。
    pub(crate) symlink: bool,
}

impl FileTreeRow {
    /// 行に表示する文字列。変更があれば、名前の後ろに種別の1文字を添える。
    pub fn label(&self) -> Cow<'_, str> {
        match self.git {
            Some(status) => Cow::Owned(format!("{} {}", self.name, status.mark())),
            None => Cow::Borrowed(&self.name),
        }
    }
}

#[derive(Debug)]
struct Directory {
    id: DirectoryId,
    expanded: bool,
    /// 読み込むまでは `None`。
    entries: Option<Vec<DirectoryEntry>>,
    /// リンクを解決した表記。読み込むまでは `None`。
    canonical: Option<PathBuf>,
    /// 結果を待っている要求。
    request: Option<RequestId>,
}

#[derive(Debug)]
pub(crate) struct FileTree {
    root: PathBuf,
    /// 一覧の起点。`root` か、その配下のディレクトリ。
    top: PathBuf,
    directories: HashMap<PathBuf, Directory>,
    rows: Vec<FileTreeRow>,
    /// 最も右まで伸びる行の `(表示列の幅, 右端)`。行を組み立て直すまで保持する。
    widest: Option<(f32, f32)>,
    git: GitMarks,
    next_id: u64,
}

impl FileTree {
    pub(crate) fn new(root: PathBuf) -> Self {
        let mut tree = Self {
            top: root.clone(),
            root: root.clone(),
            directories: HashMap::new(),
            rows: Vec::new(),
            widest: None,
            git: GitMarks::default(),
            next_id: 1,
        };
        tree.directory_mut(&root).expanded = true;
        tree
    }

    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    pub(crate) fn top(&self) -> &Path {
        &self.top
    }

    pub(crate) fn rows(&self) -> &[FileTreeRow] {
        &self.rows
    }

    /// 1表示列の幅が `cell_width` の場合の、最も右まで伸びる行の右端。行は、インデント、
    /// 展開の状態の記号、アイコン、名前と末尾の印の順に並ぶ。
    pub(crate) fn widest_row(&mut self, cell_width: f32) -> f32 {
        if let Some((cached, widest)) = self.widest
            && cached == cell_width
        {
            return widest;
        }
        let widest = self
            .rows
            .iter()
            .map(|row| {
                let columns =
                    FILE_TREE_MARKER_COLUMNS + display_width(&row.label(), FILE_TREE_TAB_WIDTH);
                row.depth as f32 * FILE_TREE_INDENT
                    + FILE_TREE_ICON_SIZE
                    + FILE_TREE_ICON_GAP
                    + columns as f32 * cell_width
            })
            .fold(0.0, f32::max);
        self.widest = Some((cell_width, widest));
        widest
    }

    /// 一覧の起点の内容を、まだ一度も読み込んでいない。
    pub(crate) fn is_loading(&self) -> bool {
        self.directories
            .get(&self.top)
            .is_some_and(|directory| directory.entries.is_none() && directory.request.is_some())
    }

    /// `path` を表示する行。連結表示した行は、含むどのディレクトリでも見つかる。
    pub(crate) fn row_of(&self, path: &Path) -> Option<usize> {
        self.rows
            .iter()
            .position(|row| path.starts_with(&row.head) && row.path.starts_with(path))
    }

    /// `path` を含むディレクトリの読み込みを待っていて、まだ行がない可能性がある。
    pub(crate) fn is_loading_above(&self, path: &Path) -> bool {
        path.ancestors()
            .skip(1)
            .take_while(|ancestor| ancestor.starts_with(&self.root))
            .any(|ancestor| {
                self.directories
                    .get(ancestor)
                    .is_some_and(|directory| directory.request.is_some())
            })
    }

    /// 親ディレクトリの一覧から分かる、`path` の親のリンクを解決した表記。
    pub(crate) fn canonical(&self, path: &Path) -> Option<PathBuf> {
        let parent = self.directories.get(path.parent()?)?;
        Some(parent.canonical.as_ref()?.join(path.file_name()?))
    }

    /// `parent` の一覧を読み込んでいて、`name` がない。
    pub(crate) fn is_missing_from(&self, parent: &Path, name: &OsStr) -> bool {
        self.directories
            .get(parent)
            .and_then(|directory| directory.entries.as_ref())
            .is_some_and(|entries| entries.iter().all(|entry| entry.name != name))
    }

    /// 読み込んだことがあるか、読み込んでいるディレクトリ。親を先に並べる。
    pub(crate) fn known_directories(&self) -> Vec<PathBuf> {
        let mut paths: Vec<PathBuf> = self.directories.keys().cloned().collect();
        paths.sort();
        paths
    }

    /// 読み込み済みか、展開しているディレクトリ。親を先に並べる。
    pub(crate) fn loaded_directories(&self) -> Vec<PathBuf> {
        let mut paths: Vec<PathBuf> = self
            .directories
            .iter()
            .filter(|(_, directory)| directory.entries.is_some() || directory.expanded)
            .map(|(path, _)| path.clone())
            .collect();
        paths.sort();
        paths
    }

    pub(crate) fn set_git_marks(&mut self, git: GitMarks) {
        self.git = git;
        self.mark_rows();
    }

    pub(crate) fn has_git_marks(&self) -> bool {
        !self.git.is_empty()
    }

    /// `path` の読み込みを要求したことを記録する。
    pub(crate) fn request_started(&mut self, path: &Path, request: RequestId) -> DirectoryId {
        let directory = self.directory_mut(path);
        directory.request = Some(request);
        directory.id
    }

    /// 読み込んだ一覧を反映し、続けて読み込むディレクトリを返す。古い要求の結果では `None`。
    pub(crate) fn loaded(
        &mut self,
        request: RequestId,
        path: &Path,
        listing: DirectoryListing,
    ) -> Option<Vec<PathBuf>> {
        let directory = self.take_request(request, path)?;
        directory.canonical = Some(listing.canonical_path);
        directory.entries = Some(listing.entries);
        self.prune(path);
        let mut load = Vec::new();
        self.expand_single_child(path, &mut load);
        self.rebuild();
        Some(load)
    }

    /// 読み込めなかったディレクトリを折りたたむ。古い要求の結果では `false`。
    pub(crate) fn failed(&mut self, request: RequestId, path: &Path) -> bool {
        let is_top = path == self.top;
        let Some(directory) = self.take_request(request, path) else {
            return false;
        };
        directory.entries = None;
        directory.expanded = is_top;
        self.rebuild();
        true
    }

    /// `row` を展開し、読み直すディレクトリを返す。
    pub(crate) fn expand(&mut self, row: &FileTreeRow) -> Vec<PathBuf> {
        let mut load = chain(row);
        for path in &load {
            self.directory_mut(path).expanded = true;
        }
        self.expand_single_child(&row.path, &mut load);
        load.dedup();
        self.rebuild();
        load
    }

    pub(crate) fn collapse(&mut self, row: &FileTreeRow) {
        for path in chain(row) {
            self.directory_mut(&path).expanded = false;
        }
        self.rebuild();
    }

    /// `path` を含むディレクトリを展開済みにして、読み直すディレクトリを返す。
    pub(crate) fn expand_above(&mut self, path: &Path) -> Vec<PathBuf> {
        let mut above: Vec<PathBuf> = path
            .ancestors()
            .skip(1)
            .take_while(|ancestor| ancestor.starts_with(&self.root))
            .map(Path::to_path_buf)
            .collect();
        above.reverse();
        for ancestor in &above {
            self.directory_mut(ancestor).expanded = true;
        }
        self.rebuild();
        above
    }

    /// 一覧の起点を `top` にする。
    pub(crate) fn set_top(&mut self, top: PathBuf) {
        self.directory_mut(&top).expanded = true;
        self.top = top;
        self.rebuild();
    }

    fn directory_mut(&mut self, path: &Path) -> &mut Directory {
        let next_id = &mut self.next_id;
        self.directories
            .entry(path.to_path_buf())
            .or_insert_with(|| {
                let id = DirectoryId(*next_id);
                *next_id += 1;
                Directory {
                    id,
                    expanded: false,
                    entries: None,
                    canonical: None,
                    request: None,
                }
            })
    }

    fn take_request(&mut self, request: RequestId, path: &Path) -> Option<&mut Directory> {
        let directory = self.directories.get_mut(path)?;
        directory.request.take_if(|current| *current == request)?;
        Some(directory)
    }

    /// 一覧に出る子がディレクトリ1件だけの場合の、その項目。循環しないように、リンクは数えない。
    /// ignore規則の対象は、生成物を大量に読み込まないように、境界でもその中でも連結しない
    /// （ADR-0060）。
    fn single_child(&self, path: &Path) -> Option<&DirectoryEntry> {
        match self.directories.get(path)?.entries.as_deref()? {
            [entry] if entry.kind == DirectoryEntryKind::Directory && !entry.ignored => Some(entry),
            _ => None,
        }
    }

    /// 展開中のディレクトリの子がディレクトリ1件だけなら、その子も展開する。起点は行として
    /// 表示しないため、対象にしない。
    fn expand_single_child(&mut self, path: &Path, load: &mut Vec<PathBuf>) {
        if path == self.top || !self.directories.get(path).is_some_and(|d| d.expanded) {
            return;
        }
        let Some(entry) = self.single_child(path) else {
            return;
        };
        let child = path.join(&entry.name);
        let directory = self.directory_mut(&child);
        directory.expanded = true;
        if directory.entries.is_some() {
            self.expand_single_child(&child, load);
        } else if directory.request.is_none() {
            load.push(child);
        }
    }

    /// `path` の一覧からなくなったディレクトリの状態を捨てる。起点がなくなった場合は、残っている
    /// 親まで戻る。
    fn prune(&mut self, path: &Path) {
        let Some(entries) = self.directories.get(path).and_then(|d| d.entries.as_ref()) else {
            return;
        };
        let names: HashSet<_> = entries
            .iter()
            .filter(|entry| entry.kind.is_directory())
            .map(|entry| entry.name.clone())
            .collect();
        self.directories.retain(|cached, _| {
            cached
                .strip_prefix(path)
                .ok()
                .and_then(|rest| rest.components().next())
                .is_none_or(|child| names.contains(child.as_os_str()))
        });
        while !self.directories.contains_key(&self.top) && self.top.pop() {}
    }

    fn rebuild(&mut self) {
        let mut rows = Vec::new();
        self.append_rows(&self.top, 0, &mut rows);
        self.rows = rows;
        self.mark_rows();
    }

    fn mark_rows(&mut self) {
        let mut rows = std::mem::take(&mut self.rows);
        for row in &mut rows {
            row.git = self.git_status_of(row);
        }
        self.rows = rows;
        self.widest = None;
    }

    /// `git` が出力するパスは実パスのため、親ディレクトリのリンクを解決した表記で照合する。
    fn git_status_of(&self, row: &FileTreeRow) -> Option<FileTreeGitStatus> {
        if self.git.is_empty() {
            return None;
        }
        match row.kind {
            FileTreeRowKind::File => self.git.file(&self.canonical(&row.path)?),
            FileTreeRowKind::Directory { .. } => {
                // 連結表示した下の階層は、先頭の配下にある。先頭がシンボリックリンクなら、配下は
                // 解決した先のパスになるため、そちらも調べる。
                let head = self.canonical(&row.head);
                let target = (row.head != row.path)
                    .then(|| self.directories.get(&row.head)?.canonical.as_deref())
                    .flatten();
                [head.as_deref(), target]
                    .into_iter()
                    .flatten()
                    .filter_map(|path| self.git.directory(path))
                    .max()
            }
        }
    }

    fn append_rows(&self, directory: &Path, depth: usize, rows: &mut Vec<FileTreeRow>) {
        let Some(entries) = self
            .directories
            .get(directory)
            .and_then(|directory| directory.entries.as_ref())
        else {
            return;
        };
        for entry in entries {
            let head = directory.join(&entry.name);
            let mut path = head.clone();
            let mut name = entry.name.to_string_lossy().into_owned();
            if !entry.kind.is_directory() {
                rows.push(FileTreeRow {
                    path,
                    name,
                    depth,
                    kind: FileTreeRowKind::File,
                    git: None,
                    ignored: entry.ignored,
                    search_exclusion: entry.search_exclusion,
                    head,
                    symlink: entry.kind == DirectoryEntryKind::SymlinkFile,
                });
                continue;
            }
            let mut expanded = self.directories.get(&path).is_some_and(|d| d.expanded);
            let mut search_exclusion = entry.search_exclusion;
            while let Some(child) = self.single_child(&path) {
                name.push('/');
                name.push_str(&child.name.to_string_lossy());
                path.push(&child.name);
                search_exclusion = child.search_exclusion;
                expanded &= self.directories.get(&path).is_some_and(|d| d.expanded);
            }
            // 連結した先は、リンクをたどらないため実ディレクトリになる。
            let symlink = entry.kind == DirectoryEntryKind::SymlinkDirectory && path == head;
            rows.push(FileTreeRow {
                path: path.clone(),
                name,
                depth,
                kind: FileTreeRowKind::Directory { expanded },
                git: None,
                ignored: entry.ignored,
                search_exclusion,
                head,
                symlink,
            });
            if expanded {
                self.append_rows(&path, depth + 1, rows);
            }
        }
    }
}

/// 連結表示した行のディレクトリを、先頭から順に並べる。
fn chain(row: &FileTreeRow) -> Vec<PathBuf> {
    let mut chain: Vec<PathBuf> = row
        .path
        .ancestors()
        .take_while(|path| path.starts_with(&row.head))
        .map(Path::to_path_buf)
        .collect();
    chain.reverse();
    chain
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::{FILE_TREE_ICON_GAP, FILE_TREE_ICON_SIZE};
    use crate::{
        FILE_TREE_MARKER_COLUMNS, FILE_TREE_PADDING, GitStatus, KeyEvent, Workspace,
        WorkspaceEffect, WorkspaceEvent, parse_git_status,
    };

    /// UIの代わりに要求がなくなるまで処理し、`git status` には `status` を返す。
    fn settle(ws: &mut Workspace, status: &GitStatus) {
        loop {
            let effects = ws.take_effects();
            if effects.is_empty() {
                break;
            }
            for effect in effects {
                let event = match effect {
                    WorkspaceEffect::LoadGitStatus { request, .. } => {
                        Some(WorkspaceEvent::GitStatusLoaded {
                            request,
                            result: Ok(status.clone()),
                        })
                    }
                    effect => effect.run(),
                };
                if let Some(event) = event {
                    ws.handle_event(event);
                }
            }
        }
    }

    const CELL: f32 = 10.0;

    /// `name` のファイルだけを持つツリーを右端まで送り、末尾の印が右の余白の手前にあることを
    /// 確かめる。`label_columns` は、名前と印を合わせた表示列数。
    fn assert_the_mark_is_shown_at_the_right_end(name: &str, label_columns: usize) {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("gledit-tree-width-{}-{unique}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(name), "").unwrap();
        let status = GitStatus {
            contains_workspace_root: true,
            ..parse_git_status(
                dir.canonicalize().unwrap(),
                format!("? {name}\0").as_bytes(),
            )
        };
        let mut ws = Workspace::new_in_directory(&dir);
        ws.load_startup_git_status();
        ws.handle_key(KeyEvent::char(' '));
        ws.handle_key(KeyEvent::char('e'));
        settle(&mut ws, &status);
        ws.set_file_tree_viewport(10, CELL);

        ws.scroll_file_tree_by(0, f32::MAX);

        let tree = ws.file_tree().unwrap();
        assert_eq!(tree.rows[0].label(), format!("{name} ?"));
        let columns = FILE_TREE_MARKER_COLUMNS + label_columns;
        let row_end =
            FILE_TREE_PADDING + FILE_TREE_ICON_SIZE + FILE_TREE_ICON_GAP + columns as f32 * CELL;
        assert_eq!(row_end - tree.scroll_left, tree.width - FILE_TREE_PADDING);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn scrolling_to_the_right_end_shows_the_git_mark_after_the_icon() {
        let name = "a-long-file-name-that-does-not-fit-in-the-sidebar.rs";

        assert_the_mark_is_shown_at_the_right_end(name, name.len() + " ?".len());
    }

    #[test]
    fn a_tab_in_a_name_is_measured_up_to_the_next_tab_stop() {
        let rest = "a-long-file-name-that-does-not-fit-in-the-sidebar.rs";

        // 先頭の `a` の後のタブは、次のタブ位置の4列目まで進む。
        assert_the_mark_is_shown_at_the_right_end(
            &format!("a\t{rest}"),
            4 + rest.len() + " ?".len(),
        );
    }
}
