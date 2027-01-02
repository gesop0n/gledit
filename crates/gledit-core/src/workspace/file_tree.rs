//! 左サイドバーのファイルツリーの操作と、ディレクトリの読み込みやファイル操作の反映
//! （ADR-0026）。

use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use super::{PaneFocus, Workspace, absolute, indent_for};
use crate::DocumentId;
use crate::effect::{RequestId, WorkspaceEffect};
use crate::exclude::DirectoryFilter;
use crate::file_io::{FileIoError, FileMeta};
use crate::file_operation::{
    EntryKind, FileOperation, FileOperationResult, OpenPath, Renamed, rebase,
};
use crate::file_tree::{FileTree, FileTreeRow, FileTreeRowKind};
use crate::file_tree_git::GitMarks;
use crate::file_walk::DirectoryListing;
use crate::pane::SplitAxis;
use crate::vim::{CommandLineKind, KeyCode, KeyEvent, VimMode, VimOutcome};

/// サイドバーの幅の既定値。単位は論理ピクセル。
pub const FILE_TREE_DEFAULT_WIDTH: f32 = 240.0;
pub const FILE_TREE_MIN_WIDTH: f32 = 160.0;
/// `>` / `<` で変える幅。
pub const FILE_TREE_WIDTH_STEP: f32 = 24.0;
/// 1段のインデント。
pub const FILE_TREE_INDENT: f32 = 12.0;
/// 行の左右の余白。
pub const FILE_TREE_PADDING: f32 = 8.0;
/// 名前の前に置く、展開の状態を示す記号の表示列数。
pub const FILE_TREE_MARKER_COLUMNS: usize = 2;

/// ツリーで入力している、複数キーの操作の先頭。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Prefix {
    /// `<Space>`。
    Leader,
    /// `g`。`gg`。
    G,
    /// `z`。横スクロール。
    Z,
    /// `Ctrl+w`。
    Window,
}

impl Prefix {
    const fn label(self) -> &'static str {
        match self {
            Self::Leader => "Space",
            Self::G => "g",
            Self::Z => "z",
            Self::Window => "Ctrl+w",
        }
    }
}

/// コマンド欄で入力している操作の対象。
#[derive(Debug)]
enum TreeInput {
    /// `prefix` は初期入力にした、一覧の起点 `top` から作成先 `base` までの相対パス。
    Create {
        top: PathBuf,
        base: PathBuf,
        prefix: String,
    },
    Rename {
        from: PathBuf,
    },
}

/// 呼び出し側が表示に使う大きさ。
#[derive(Debug, Clone, Copy)]
struct Metrics {
    /// 一覧に収まる行数。
    rows: usize,
    /// 1表示列の幅。
    cell_width: f32,
    max_width: f32,
}

impl Default for Metrics {
    fn default() -> Self {
        Self {
            rows: 20,
            cell_width: 8.0,
            max_width: f32::INFINITY,
        }
    }
}

#[derive(Debug)]
pub(super) struct FileTreeState {
    open: bool,
    tree: Option<FileTree>,
    /// `.` キーで切り替えた、ignore規則の対象の表示。`None` は設定の指定に従う。
    show_ignored: Option<bool>,
    /// 利用者が指定した幅。表示する幅は、ウィンドウに合わせて狭めることがある。
    width: f32,
    metrics: Metrics,
    /// 選択中の行のパス。読み込みを待つ間は、まだ行がないパスを指すことがある。
    selected: Option<PathBuf>,
    /// 選択中の行の位置。選択中のパスがなくなった場合は、同じ位置の行を選ぶ。
    index: usize,
    scroll_top: usize,
    scroll_left: f32,
    /// 次に一覧へ反映するときに、選択中の行が見えるようにスクロールする。
    reveal: bool,
    pending: Option<Prefix>,
    /// 削除の確認を待っているパスと、確認した時点の種類。
    confirm: Option<(PathBuf, EntryKind)>,
    input: Option<TreeInput>,
}

impl Default for FileTreeState {
    fn default() -> Self {
        Self {
            open: false,
            tree: None,
            show_ignored: None,
            width: FILE_TREE_DEFAULT_WIDTH,
            metrics: Metrics::default(),
            selected: None,
            index: 0,
            scroll_top: 0,
            scroll_left: 0.0,
            reveal: false,
            pending: None,
            confirm: None,
            input: None,
        }
    }
}

impl FileTreeState {
    pub(super) fn pending_keys(&self) -> Option<&'static str> {
        self.pending.map(Prefix::label)
    }

    /// 入力途中のキー列を取り消す。
    pub(super) fn drop_pending_keys(&mut self) {
        self.pending = None;
    }

    pub(super) fn is_confirming_delete(&self) -> bool {
        self.confirm.is_some()
    }

    /// 入力途中のキー列と、削除の確認を取り消す。
    pub(super) fn drop_pending(&mut self) {
        self.drop_pending_keys();
        self.confirm = None;
    }

    fn effective_width(&self) -> f32 {
        self.width.clamp(
            FILE_TREE_MIN_WIDTH,
            self.metrics.max_width.max(FILE_TREE_MIN_WIDTH),
        )
    }

    fn rows(&self) -> &[FileTreeRow] {
        self.tree.as_ref().map_or(&[], FileTree::rows)
    }

    fn selected_row(&self) -> Option<&FileTreeRow> {
        self.rows().get(self.index)
    }

    fn select(&mut self, index: usize) {
        let index = index.min(self.rows().len().saturating_sub(1));
        self.index = index;
        self.selected = self.rows().get(index).map(|row| row.path.clone());
        self.show_selection();
    }

    /// 非表示になるignore規則の対象の行を選んでいれば、表示し続ける最寄りの親の行を選ぶ。
    /// 親の行がなければ、選択は変えない。
    fn leave_ignored_rows(&mut self) {
        let Some(tree) = &self.tree else {
            return;
        };
        let Some(mut row) = self.selected_row() else {
            return;
        };
        if !row.ignored {
            return;
        }
        let mut index = self.index;
        while row.ignored {
            let Some(parent) = row.head.parent().and_then(|parent| tree.row_of(parent)) else {
                return;
            };
            index = parent;
            row = &tree.rows()[parent];
        }
        self.select(index);
    }

    fn is_selection_visible(&self) -> bool {
        (self.scroll_top..self.scroll_top + self.metrics.rows).contains(&self.index)
    }

    fn show_selection(&mut self) {
        let lowest = (self.index + 1).saturating_sub(self.metrics.rows);
        self.scroll_top = self.scroll_top.clamp(lowest, self.index.max(lowest));
    }

    /// 行の追加や削除の後に、選択とスクロール位置を一覧に合わせる。
    fn sync(&mut self) {
        // 行は組み立て直されているが、`index` と `scroll_top` は変更前の位置を指している。
        let previous = self.index;
        let was_visible = self.is_selection_visible();
        let Some(tree) = &self.tree else {
            return;
        };
        let found = self
            .selected
            .as_deref()
            .and_then(|selected| tree.row_of(selected));
        let mut waiting = false;
        if let Some(index) = found {
            self.index = index;
            self.selected = Some(tree.rows()[index].path.clone());
        } else {
            self.index = self.index.min(tree.rows().len().saturating_sub(1));
            waiting = self
                .selected
                .as_deref()
                .is_some_and(|selected| tree.is_loading_above(selected));
            if !waiting {
                self.selected = tree.rows().get(self.index).map(|row| row.path.clone());
            }
        }
        // 表示していた選択行が動いた場合は追従する。ホイールで離れた位置は保つ。
        if !waiting && (std::mem::take(&mut self.reveal) || was_visible && self.index != previous) {
            self.show_selection();
        }
        self.clamp_scroll();
    }

    fn clamp_scroll(&mut self) {
        let lowest = self.rows().len().saturating_sub(self.metrics.rows);
        self.scroll_top = self.scroll_top.min(lowest);
        let max = self.max_scroll_left();
        self.scroll_left = self.scroll_left.clamp(0.0, max);
    }

    fn max_scroll_left(&mut self) -> f32 {
        let cell_width = self.metrics.cell_width;
        let widest = self
            .tree
            .as_mut()
            .map_or(0.0, |tree| tree.widest_row(cell_width));
        (widest + 2.0 * FILE_TREE_PADDING - self.effective_width()).max(0.0)
    }
}

/// サイドバーの表示に使う状態。
#[derive(Debug, Clone)]
pub struct FileTreeView<'a> {
    /// サイドバーがキー入力を受け取る。
    pub focused: bool,
    /// 一覧の起点。`workspace_root` ならその名前、配下のディレクトリなら相対パス。
    pub header: String,
    pub rows: &'a [FileTreeRow],
    /// 選択中の行。一覧が空なら `None`。
    pub selected: Option<usize>,
    /// 先頭に表示する行。
    pub scroll_top: usize,
    /// 横スクロール量。単位は論理ピクセル。
    pub scroll_left: f32,
    pub width: f32,
    /// 起点の一覧の結果を待っている。
    pub loading: bool,
    /// 削除の確認を待っている場合の、対象の `workspace_root` からの相対パス。
    pub confirm_delete: Option<String>,
    /// 選択中の行の、`workspace_root` からの相対パス。
    pub selected_path: Option<String>,
}

impl Workspace {
    /// サイドバーを表示している場合の状態。Gitビューを表示している間は隠す。
    pub fn file_tree(&self) -> Option<FileTreeView<'_>> {
        let state = &self.file_tree;
        if !state.open || self.is_git_view_open() {
            return None;
        }
        let tree = state.tree.as_ref()?;
        let header = tree
            .top()
            .strip_prefix(tree.root())
            .ok()
            .filter(|relative| !relative.as_os_str().is_empty())
            .or_else(|| tree.root().file_name().map(Path::new))
            .unwrap_or(tree.root())
            .display()
            .to_string();
        Some(FileTreeView {
            focused: self.pane_focus == PaneFocus::FileTree,
            header,
            rows: tree.rows(),
            selected: (!tree.rows().is_empty()).then_some(state.index),
            scroll_top: state.scroll_top,
            scroll_left: state.scroll_left,
            width: state.effective_width(),
            loading: tree.is_loading(),
            confirm_delete: state
                .confirm
                .as_ref()
                .map(|(path, _)| self.tree_label(path)),
            selected_path: state.selected_row().map(|row| {
                let relative = row.path.strip_prefix(tree.root()).unwrap_or(&row.path);
                let slash = if row.kind == FileTreeRowKind::File {
                    ""
                } else {
                    "/"
                };
                format!("{}{slash}", relative.display())
            }),
        })
    }

    /// サイドバーの幅の上限（ウィンドウ幅の半分）を渡す。
    pub fn set_file_tree_max_width(&mut self, max_width: f32) {
        self.file_tree.metrics.max_width = max_width;
        self.file_tree.clamp_scroll();
    }

    /// サイドバーの一覧に欠けずに収まる行数と、1表示列の幅を渡す。選択の追従と横スクロールの
    /// 範囲に使う。
    pub fn set_file_tree_viewport(&mut self, rows: usize, cell_width: f32) {
        let state = &mut self.file_tree;
        let was_visible = state.is_selection_visible();
        state.metrics.rows = rows.max(1);
        state.metrics.cell_width = cell_width;
        // 一覧が狭くなって選択中の行が隠れる場合は、追従する。ホイールで離れた位置は保つ。
        if was_visible {
            state.show_selection();
        }
        state.clamp_scroll();
    }

    /// 選択とフォーカスを変えずに、サイドバーを `rows` 行と `pixels` ピクセルだけスクロールする
    /// （ADR-0006）。読み取り専用ポップアップは閉じる（ADR-0032）。
    pub fn scroll_file_tree_by(&mut self, rows: isize, pixels: f32) {
        self.dismiss_popup();
        let state = &mut self.file_tree;
        state.scroll_top = state.scroll_top.saturating_add_signed(rows);
        state.scroll_left += pixels;
        state.clamp_scroll();
    }

    /// `workspace_root` からの相対パス。ディレクトリは末尾に `/` を付ける。
    fn tree_label(&self, path: &Path) -> String {
        let root = self.file_tree.tree.as_ref().map(FileTree::root);
        let relative = root
            .and_then(|root| path.strip_prefix(root).ok())
            .unwrap_or(path);
        let is_directory =
            self.file_tree.rows().iter().any(|row| {
                row.path == path && matches!(row.kind, FileTreeRowKind::Directory { .. })
            });
        let slash = if is_directory { "/" } else { "" };
        format!("{}{slash}", relative.display())
    }

    /// `<Space>e`。閉じていれば開いて読み直し、サイドバーへフォーカスを移す。
    pub(super) fn open_file_tree(&mut self) {
        let was_open = std::mem::replace(&mut self.file_tree.open, true);
        self.focus_file_tree();
        if !self.sync_file_tree() && !was_open {
            self.reload_file_tree();
        }
        self.file_tree.reveal = true;
        self.file_tree.sync();
    }

    pub(super) fn is_file_tree_open(&self) -> bool {
        self.file_tree.open
    }

    pub(super) fn focus_file_tree(&mut self) {
        self.leave_active_view();
        self.file_tree.drop_pending();
        self.pane_focus = PaneFocus::FileTree;
    }

    /// 直前のアクティブペインへフォーカスを戻す。
    fn focus_editor_from_tree(&mut self) {
        self.file_tree.drop_pending();
        self.pane_focus = PaneFocus::Editor;
        self.check_document(self.view().document_id());
        self.show_disk_guidance();
    }

    fn close_file_tree(&mut self) {
        self.file_tree.open = false;
        self.file_tree.input = None;
        self.focus_editor_from_tree();
    }

    /// 開いているツリーの起点を `workspace_root` に合わせる。作り直した場合は `true`。
    pub(super) fn sync_file_tree(&mut self) -> bool {
        if !self.file_tree.open {
            return false;
        }
        // 作業ディレクトリの切り替えなどで状態を捨てた後は、取得し直すまで前の印を残さない。
        if self.git_status().is_none()
            && self
                .file_tree
                .tree
                .as_ref()
                .is_some_and(FileTree::has_git_marks)
        {
            self.sync_file_tree_git_marks();
        }
        let root = absolute(&self.workspace_root());
        if self
            .file_tree
            .tree
            .as_ref()
            .is_some_and(|tree| tree.root() == root)
        {
            return false;
        }
        let state = &mut self.file_tree;
        state.tree = Some(FileTree::new(root.clone()));
        state.selected = None;
        state.index = 0;
        state.scroll_top = 0;
        state.scroll_left = 0.0;
        state.confirm = None;
        state.input = None;
        // 開く前に取得したリポジトリの状態も、新しい一覧に反映する。
        self.sync_file_tree_git_marks();
        self.read_directories(vec![root]);
        true
    }

    /// 共有しているリポジトリの状態を、ツリーの行へ反映する（ADR-0033）。
    pub(super) fn sync_file_tree_git_marks(&mut self) {
        if self.file_tree.tree.is_none() {
            return;
        }
        let marks = self.git_status().map(GitMarks::new).unwrap_or_default();
        if let Some(tree) = &mut self.file_tree.tree {
            tree.set_git_marks(marks);
            self.file_tree.clamp_scroll();
        }
    }

    /// 開いているツリーの、読み込み済みと展開中のディレクトリを読み直す（ADR-0033）。削除の
    /// 確認中と、作成やリネームの入力中は、操作の対象が変わらないように読み直さない。
    pub(super) fn refresh_file_tree(&mut self) {
        let state = &self.file_tree;
        if !state.open || state.confirm.is_some() || self.is_entering_tree_input() {
            return;
        }
        let Some(tree) = &state.tree else {
            return;
        };
        let directories = tree.loaded_directories();
        self.read_directories(directories);
    }

    /// 作成かリネームの名前を、コマンド欄で入力している。
    fn is_entering_tree_input(&self) -> bool {
        self.vim.mode() == VimMode::Command
            && matches!(
                self.vim.command_line_kind(),
                CommandLineKind::NewEntry | CommandLineKind::Rename
            )
    }

    /// 作業ディレクトリを切り替えた後に呼ぶ。開いていれば新しいルートの一覧を読み、閉じていれば
    /// 前のルートの一覧を捨てる。
    pub(super) fn switch_file_tree_root(&mut self) {
        if !self.file_tree.open {
            let root = absolute(&self.workspace_root());
            self.file_tree.tree.take_if(|tree| tree.root() != root);
        } else if !self.sync_file_tree() {
            self.reload_file_tree();
        } else if self.is_entering_tree_input() {
            // 作成とリネームの入力欄は、前のルートのパスを対象にしている。
            self.cancel_command_line();
        }
    }

    /// ignore規則の対象を表示するか。
    fn shows_ignored(&self) -> bool {
        self.file_tree
            .show_ignored
            .unwrap_or(self.settings.config().file_tree.show_ignored)
    }

    /// `.`。ignore規則の対象の表示を切り替える。検索の対象は変えない（ADR-0060）。
    fn toggle_ignored_entries(&mut self) {
        let show = !self.shows_ignored();
        self.file_tree.show_ignored = Some(show);
        if !show {
            self.file_tree.leave_ignored_rows();
        }
        self.file_tree.reveal = true;
        self.reload_file_tree();
    }

    /// 除外の規則の設定が変わった後に呼ぶ。`show_ignored_changed` なら、`.` キーでの切り替えを
    /// 捨てて設定の指定に従う。
    pub(super) fn apply_file_tree_exclusions(&mut self, show_ignored_changed: bool) {
        if show_ignored_changed {
            self.file_tree.show_ignored = None;
        }
        if !self.shows_ignored() {
            self.file_tree.leave_ignored_rows();
        }
        self.reload_file_tree();
    }

    fn read_directories(&mut self, paths: Vec<PathBuf>) {
        // 閉じている間は走査しない（ADR-0033）。保存の完了や、閉じる前に始めた読み込みとファイル
        // 操作の結果からも呼ばれる。開き直すと、読み込んだことのあるディレクトリを読み直す。
        if !self.file_tree.open {
            return;
        }
        let filter = DirectoryFilter::new(self.settings.config(), self.shows_ignored());
        for path in paths {
            let request = self.alloc_request_id();
            let Some(tree) = &mut self.file_tree.tree else {
                return;
            };
            let directory = tree.request_started(&path, request);
            self.effects.push(WorkspaceEffect::ReadDirectory {
                request,
                directory,
                root: tree.root().to_path_buf(),
                path,
                filter: filter.clone(),
            });
        }
    }

    fn reload_file_tree(&mut self) {
        let Some(tree) = &self.file_tree.tree else {
            return;
        };
        let directories = tree.known_directories();
        self.read_directories(directories);
    }

    /// 保存でできたファイルを一覧に反映する。
    pub(super) fn refresh_tree_for_saved_file(&mut self, path: &Path) {
        let path = absolute(path);
        let Some(tree) = &self.file_tree.tree else {
            return;
        };
        let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
            return;
        };
        if tree.is_missing_from(parent, name) {
            self.read_directories(vec![parent.to_path_buf()]);
        }
    }

    pub(super) fn on_directory_loaded(
        &mut self,
        request: RequestId,
        path: &Path,
        result: Result<DirectoryListing, FileIoError>,
    ) {
        let Some(tree) = &mut self.file_tree.tree else {
            return;
        };
        match result {
            Ok(listing) => {
                let Some(load) = tree.loaded(request, path, listing) else {
                    return;
                };
                self.read_directories(load);
            }
            Err(err) => {
                // 外部で削除されたディレクトリは、親の読み直しで一覧から消えるため知らせない。
                let removed = matches!(&err, FileIoError::Io(err) if matches!(
                    err.kind(),
                    ErrorKind::NotFound | ErrorKind::NotADirectory
                )) && tree.is_loading_above(path);
                if !tree.failed(request, path) {
                    return;
                }
                if !removed && !self.showing_save_error {
                    self.status_message =
                        Some(format!("Failed to read {}: {err}", self.tree_label(path)));
                }
            }
        }
        self.file_tree.sync();
    }

    /// サイドバーにフォーカスがある場合のキー入力（ADR-0010）。
    pub(super) fn handle_file_tree_key(&mut self, key: KeyEvent) -> VimOutcome {
        if key.modifiers.meta {
            return VimOutcome::Ignored;
        }
        let ctrl = key.modifiers.ctrl;
        if let Some((path, kind)) = self.file_tree.confirm.take() {
            self.clear_status();
            if !ctrl && matches!(key.code, KeyCode::Char('y' | 'Y')) {
                self.delete_entry(path, kind);
            }
            return VimOutcome::Consumed;
        }
        let prefix = self.file_tree.pending.take();
        if key.code == KeyCode::Escape {
            // 入力途中のキー列がある場合は、それだけを取り消す。
            if prefix.is_none() {
                self.clear_status();
                self.focus_editor_from_tree();
            }
            return VimOutcome::Consumed;
        }
        if let Some(prefix) = prefix {
            // Vimと同じく、`Ctrl+w` の2打目は `Ctrl` を押したままでもよい。
            if !ctrl || prefix == Prefix::Window {
                // 診断とシンボルの一覧は、開かない場合に保存の失敗の表示を残すため、各処理で
                // 消す。
                if !matches!(
                    (prefix, key.code),
                    (Prefix::Leader, KeyCode::Char('d' | 's' | 'S'))
                ) {
                    self.clear_status();
                }
                self.finish_tree_sequence(prefix, key.code);
            }
            return VimOutcome::Consumed;
        }
        // US配列の `Ctrl+^` はShiftを伴い `^` として届くため、両方を受け付ける。
        if ctrl && matches!(key.code, KeyCode::Char('6' | '^')) {
            self.clear_status();
            self.switch_tab_from_tree(Self::switch_to_previous_tab);
            return VimOutcome::Consumed;
        }
        let next_prefix = match key.code {
            KeyCode::Char('w') if ctrl => Some(Prefix::Window),
            _ if ctrl => None,
            KeyCode::Char(' ') => Some(Prefix::Leader),
            KeyCode::Char('g') => Some(Prefix::G),
            KeyCode::Char('z') => Some(Prefix::Z),
            _ => None,
        };
        if next_prefix.is_some() {
            self.file_tree.pending = next_prefix;
            return VimOutcome::Pending;
        }
        self.clear_status();
        if ctrl {
            return VimOutcome::Consumed;
        }
        let state = &mut self.file_tree;
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => state.select(state.index + 1),
            KeyCode::Char('k') | KeyCode::Up => state.select(state.index.saturating_sub(1)),
            KeyCode::Char('G') => state.select(usize::MAX),
            KeyCode::Enter | KeyCode::Char('l') | KeyCode::Right => self.activate_entry(),
            KeyCode::Char('h') | KeyCode::Left => self.collapse_or_select_parent(),
            KeyCode::Char('s') => self.open_entry_in_split(SplitAxis::Horizontal),
            KeyCode::Char('v') => self.open_entry_in_split(SplitAxis::Vertical),
            KeyCode::Char('r') => self.reload_file_tree(),
            KeyCode::Char('a') => self.start_creating(),
            KeyCode::Char('R') => self.start_renaming(),
            KeyCode::Char('d') => self.confirm_deleting(),
            KeyCode::Char('.') => self.toggle_ignored_entries(),
            KeyCode::Char(']') => self.narrow_to_selection(),
            KeyCode::Char('-') => self.widen_to_parent(),
            KeyCode::Char('>') => self.resize_file_tree(FILE_TREE_WIDTH_STEP),
            KeyCode::Char('<') => self.resize_file_tree(-FILE_TREE_WIDTH_STEP),
            KeyCode::Char('q') => self.close_file_tree(),
            _ => {}
        }
        VimOutcome::Consumed
    }

    fn finish_tree_sequence(&mut self, prefix: Prefix, code: KeyCode) {
        let cell_width = self.file_tree.metrics.cell_width;
        match (prefix, code) {
            (Prefix::G, KeyCode::Char('g')) => self.file_tree.select(0),
            (Prefix::G, KeyCode::Char('t')) => self.switch_tab_from_tree(|ws| ws.cycle_tabs(1)),
            (Prefix::G, KeyCode::Char('T')) => self.switch_tab_from_tree(|ws| ws.cycle_tabs(-1)),
            (Prefix::Z, KeyCode::Char('l')) => self.scroll_file_tree_by(0, cell_width),
            (Prefix::Z, KeyCode::Char('h')) => self.scroll_file_tree_by(0, -cell_width),
            (Prefix::Window, KeyCode::Char('l' | 'w') | KeyCode::Right) => {
                self.focus_editor_from_tree();
            }
            (Prefix::Window, KeyCode::Char('q')) | (Prefix::Leader, KeyCode::Char('e')) => {
                self.close_file_tree();
            }
            (Prefix::Leader, KeyCode::Char('f')) => self.open_picker(super::Overlay::FilePicker),
            (Prefix::Leader, KeyCode::Char('b')) => self.open_picker(super::Overlay::BufferPicker),
            (Prefix::Leader, KeyCode::Char('/')) => self.open_picker(super::Overlay::GrepPicker),
            (Prefix::Leader, KeyCode::Char('g')) => self.open_git_view(),
            (Prefix::Leader, KeyCode::Char('d')) => self.open_diagnostics_picker(),
            (Prefix::Leader, KeyCode::Char('s')) => self.request_document_symbols(),
            (Prefix::Leader, KeyCode::Char('S')) => self.open_workspace_symbol_picker(),
            (Prefix::Leader, KeyCode::Char(' ')) => {
                self.switch_tab_from_tree(Self::switch_to_previous_tab);
            }
            _ => {}
        }
    }

    /// 直前のアクティブペインへフォーカスを戻して、そのタブを切り替える。
    fn switch_tab_from_tree(&mut self, switch: impl FnOnce(&mut Self)) {
        self.focus_editor_from_tree();
        switch(self);
    }

    /// ディレクトリは展開し、ファイルは直前のアクティブペインで開く。
    fn activate_entry(&mut self) {
        let Some(row) = self.file_tree.selected_row().cloned() else {
            return;
        };
        match row.kind {
            FileTreeRowKind::Directory { expanded: true } => {}
            FileTreeRowKind::Directory { expanded: false } => {
                let Some(tree) = &mut self.file_tree.tree else {
                    return;
                };
                let load = tree.expand(&row);
                self.read_directories(load);
                self.file_tree.sync();
            }
            FileTreeRowKind::File => {
                let canceled = self.cancel_waiting_quit();
                self.focus_editor_from_tree();
                self.open_existing(row.path, None);
                if canceled {
                    self.report_canceled_quit();
                }
            }
        }
    }

    fn open_entry_in_split(&mut self, axis: SplitAxis) {
        let Some(row) = self
            .file_tree
            .selected_row()
            .filter(|row| row.kind == FileTreeRowKind::File)
        else {
            return;
        };
        let path = row.path.clone();
        let canceled = self.cancel_waiting_quit();
        self.focus_editor_from_tree();
        self.split_pane(axis, Some(&path));
        self.require_pending_file();
        if canceled {
            self.report_canceled_quit();
        }
    }

    fn collapse_or_select_parent(&mut self) {
        let Some(row) = self.file_tree.selected_row().cloned() else {
            return;
        };
        let Some(tree) = &mut self.file_tree.tree else {
            return;
        };
        if row.kind == (FileTreeRowKind::Directory { expanded: true }) {
            tree.collapse(&row);
            self.file_tree.sync();
        } else if let Some(index) = row.head.parent().and_then(|parent| tree.row_of(parent)) {
            self.file_tree.select(index);
        }
    }

    /// `]`。選択中のディレクトリ（ファイルなら親）を一覧の起点にする。
    fn narrow_to_selection(&mut self) {
        let Some(row) = self.file_tree.selected_row().cloned() else {
            return;
        };
        let top = match row.kind {
            FileTreeRowKind::Directory { .. } => row.path.clone(),
            FileTreeRowKind::File => row.path.parent().map(Path::to_path_buf).unwrap_or_default(),
        };
        let state = &mut self.file_tree;
        let Some(tree) = &mut state.tree else {
            return;
        };
        if top == tree.top() {
            return;
        }
        tree.set_top(top.clone());
        state.index = 0;
        state.scroll_top = 0;
        state.scroll_left = 0.0;
        if row.kind != FileTreeRowKind::File {
            state.selected = None;
        }
        state.reveal = true;
        self.read_directories(vec![top]);
        self.file_tree.sync();
    }

    /// `-`。一覧の起点を1段親にする。`workspace_root` より上には戻らない。
    fn widen_to_parent(&mut self) {
        let state = &mut self.file_tree;
        let Some(tree) = &mut state.tree else {
            return;
        };
        let top = tree.top().to_path_buf();
        let Some(parent) = top.parent().filter(|_| top != tree.root()) else {
            return;
        };
        let parent = parent.to_path_buf();
        tree.set_top(parent.clone());
        // 元の起点は展開したまま選び、どこから戻ったかが分かるようにする。
        state.selected = Some(top);
        state.scroll_left = 0.0;
        state.reveal = true;
        self.read_directories(vec![parent]);
        self.file_tree.sync();
    }

    fn resize_file_tree(&mut self, delta: f32) {
        let state = &mut self.file_tree;
        state.width = state.effective_width() + delta;
        state.width = state.effective_width();
        state.clamp_scroll();
    }

    /// `a`。選択中のディレクトリ（ファイルなら親）を初期入力にする。消すと上の階層に作れる。
    fn start_creating(&mut self) {
        let Some(tree) = &self.file_tree.tree else {
            return;
        };
        let top = tree.top().to_path_buf();
        let base = match self.file_tree.selected_row() {
            Some(row) if row.kind == FileTreeRowKind::File => row.path.parent(),
            Some(row) => Some(row.path.as_path()),
            None => None,
        };
        let base = base.unwrap_or(&top).to_path_buf();
        let prefix = base
            .strip_prefix(&top)
            .ok()
            .filter(|relative| !relative.as_os_str().is_empty())
            .map(|relative| format!("{}/", relative.display()))
            .unwrap_or_default();
        self.command_composition = None;
        self.vim.enter_command_line(CommandLineKind::NewEntry);
        self.vim.push_command_text(&prefix);
        self.file_tree.input = Some(TreeInput::Create { top, base, prefix });
    }

    fn start_renaming(&mut self) {
        let Some(from) = self.file_tree.selected_row().map(|row| row.path.clone()) else {
            return;
        };
        let Some(name) = from
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
        else {
            return;
        };
        self.file_tree.input = Some(TreeInput::Rename { from });
        self.command_composition = None;
        self.vim.enter_command_line(CommandLineKind::Rename);
        self.vim.push_command_text(&name);
    }

    fn confirm_deleting(&mut self) {
        let Some(row) = self.file_tree.selected_row() else {
            return;
        };
        let kind = match row.kind {
            _ if row.symlink => EntryKind::Symlink,
            FileTreeRowKind::Directory { .. } => EntryKind::Directory,
            FileTreeRowKind::File => EntryKind::File,
        };
        let path = row.path.clone();
        match self.unsaved_under(&path) {
            Some(reason) => self.status_message = Some(format!("Not deleted: {reason}")),
            None => self.file_tree.confirm = Some((path, kind)),
        }
    }

    fn delete_entry(&mut self, path: PathBuf, kind: EntryKind) {
        // 確認を待つ間に、保存の開始や外部の変更が起こることがある。
        if let Some(reason) = self.unsaved_under(&path) {
            self.status_message = Some(format!("Not deleted: {reason}"));
            return;
        }
        self.start_file_operation(FileOperation::Delete { path, kind });
    }

    /// コマンド欄で確定した内容で、ファイルを作るかリネームする。
    pub(super) fn confirm_file_tree_input(&mut self, text: &str) {
        let Some(input) = self.file_tree.input.take() else {
            return;
        };
        if text.is_empty() {
            return;
        }
        let relative = Path::new(text);
        let inside = relative
            .components()
            .all(|part| matches!(part, Component::Normal(_) | Component::CurDir));
        if !inside {
            self.status_message = Some(format!(
                "Enter a path without `..` or a leading `/`: {text}"
            ));
            return;
        }
        match input {
            TreeInput::Create { top, base, prefix } => {
                // 初期入力のまま確定した場合は、取りやめる。
                if text == prefix {
                    return;
                }
                // 接頭辞を残した場合は、UTF-8でない名前のディレクトリも指せるように元のパスを使う。
                let path = match text.strip_prefix(&prefix) {
                    Some(rest) => base.join(rest),
                    None => top.join(relative),
                };
                let path: PathBuf = path.components().collect();
                self.start_file_operation(if text.ends_with('/') {
                    FileOperation::CreateDirectory { path }
                } else {
                    FileOperation::CreateFile { path }
                });
            }
            TreeInput::Rename { from } => {
                let Some(parent) = from.parent() else {
                    return;
                };
                let to: PathBuf = parent.join(relative).components().collect();
                // 表示名を変えずに確定した場合は、UTF-8でない名前も置き換えない。
                let unchanged = from
                    .file_name()
                    .is_some_and(|name| name.to_string_lossy() == text);
                if unchanged || to == from {
                    return;
                }
                let refusal = self
                    .unsaved_under(&from)
                    .or_else(|| self.open_elsewhere(&from, &to));
                match refusal {
                    Some(reason) => self.status_message = Some(format!("Not renamed: {reason}")),
                    None => self.start_file_operation(FileOperation::Rename { from, to }),
                }
            }
        }
    }

    fn start_file_operation(&mut self, operation: FileOperation) {
        let Some(tree) = &self.file_tree.tree else {
            return;
        };
        let workspace_root = tree.root().to_path_buf();
        // 一覧を読んだ後にリンク先が変わることがあるため、実行する時点でも照合する。
        let open_paths = self.open_paths();
        let canceled = self.cancel_waiting_quit();
        let request = self.alloc_request_id();
        self.file_operations.insert(request);
        self.effects.push(WorkspaceEffect::FileOperation {
            request,
            operation,
            workspace_root,
            open_paths,
        });
        if canceled {
            self.report_canceled_quit();
        }
    }

    /// 開いている文書のファイルと、実行中の保存の書き込み先。
    fn open_paths(&self) -> Vec<OpenPath> {
        let documents = self.document_ids().into_iter().filter_map(|document| {
            let entry = &self.documents[&document];
            let file = entry.file.as_ref()?;
            Some(OpenPath {
                path: absolute(&file.path),
                canonical_path: file.canonical_path.clone(),
                unsaved: entry.document.is_dirty() || entry.is_saving(),
            })
        });
        // タブを閉じた文書の保存と、無名バッファが名前を取る保存は、文書のファイルに現れない。
        let naming = self
            .documents
            .values()
            .filter_map(|entry| entry.name_being_taken())
            .map(|path| OpenPath {
                path: absolute(path),
                canonical_path: absolute(path),
                unsaved: true,
            });
        documents
            .chain(self.saves_in_flight.values().map(|save| save.open_path()))
            .chain(naming)
            .collect()
    }

    /// ツリーに表示している `path` の、親ディレクトリのリンクを解決した表記。
    fn resolved_in_tree(&self, path: &Path) -> Option<PathBuf> {
        self.file_tree.tree.as_ref()?.canonical(path)
    }

    /// `target` かその配下を開いている文書。
    fn documents_under(&self, target: &Path) -> impl Iterator<Item = DocumentId> {
        let canonical = self.resolved_in_tree(target);
        self.document_ids().into_iter().filter(move |document| {
            self.documents[document].file.as_ref().is_some_and(|file| {
                absolute(&file.path).starts_with(target)
                    || canonical
                        .as_ref()
                        .is_some_and(|canonical| file.canonical_path.starts_with(canonical))
            })
        })
    }

    /// `target` かその配下に、削除やリネームで失う恐れのある内容がある場合の理由。
    fn unsaved_under(&self, target: &Path) -> Option<String> {
        for document in self.documents_under(target) {
            let entry = &self.documents[&document];
            if entry.is_saving() {
                return Some(format!("save in progress in {}", self.title_of(document)));
            }
            if entry.document.is_dirty() {
                return Some(format!("unsaved changes in {}", self.title_of(document)));
            }
        }
        // タブを閉じた文書の保存と、無名バッファが名前を取る保存も含める。
        let canonical = self.resolved_in_tree(target);
        let saving = self
            .saves_in_flight
            .values()
            .any(|save| save.is_under(target, canonical.as_deref()))
            || self.documents.values().any(|entry| {
                entry
                    .name_being_taken()
                    .is_some_and(|path| absolute(path).starts_with(target))
            });
        saving.then(|| "save in progress".to_string())
    }

    /// `from` を `to` へ移すと、別の文書が開いているファイルと重なる場合の理由。
    fn open_elsewhere(&self, from: &Path, to: &Path) -> Option<String> {
        // 大文字と小文字を区別しないファイルシステムでは、移動する文書を `to` の表記で開いて
        // いることがある。
        let moving: Vec<DocumentId> = self.documents_under(from).collect();
        self.documents_under(to)
            .find(|document| !moving.contains(document))
            .map(|document| format!("{} is open", self.title_of(document)))
    }

    pub(super) fn on_file_operation_finished(
        &mut self,
        request: RequestId,
        operation: &FileOperation,
        result: FileOperationResult,
    ) {
        self.file_operations.remove(&request);
        // 失敗した場合は、結果を確認できるように、完了を待っていた終了を取り消す。
        if result.is_err() {
            self.cancel_pending_quit();
        }
        let (verb, done, path) = match operation {
            FileOperation::CreateFile { path } | FileOperation::CreateDirectory { path } => {
                ("create", "Created", path)
            }
            FileOperation::Rename { from, .. } => ("rename", "Renamed", from),
            FileOperation::Delete { path, .. } => ("delete", "Deleted", path),
        };
        let label = self.tree_label(path);
        let mut changed = vec![path.as_path()];
        let mut shown = None;
        match result {
            Ok(renamed) => {
                self.status_message = Some(format!("{done} {label}"));
                match operation {
                    FileOperation::Delete { path, .. } => self.move_pending_opens(path, None),
                    FileOperation::Rename { from, to } => {
                        self.move_pending_opens(from, Some(to));
                        self.retarget_documents(from, to, renamed);
                        self.status_message =
                            Some(format!("{done} {label} to {}", self.tree_label(to)));
                        changed.push(to);
                        shown = Some(to);
                    }
                    FileOperation::CreateFile { path }
                    | FileOperation::CreateDirectory { path } => shown = Some(path),
                }
            }
            Err(FileIoError::Io(err)) if err.kind() == ErrorKind::AlreadyExists => {
                self.status_message = Some(format!("Failed to {verb} {label}: already exists"));
            }
            Err(err) => {
                self.status_message = Some(format!("Failed to {verb} {label}: {err}"));
            }
        }
        // ディレクトリの削除は途中まで実行して失敗することがあるため、結果によらず読み直す。
        if matches!(
            operation,
            FileOperation::Delete { .. } | FileOperation::Rename { .. }
        ) {
            self.reissue_pending_open();
        }
        self.reload_changed(&changed, shown.map(PathBuf::as_path));
        // 削除したファイルのタブは、削除されたことを示す。一覧は上で読み直している。
        self.check_disk_changes();
    }

    /// `changed` を含むディレクトリのうち、読み込んだことのあるものを読み直す。`shown` があれば、
    /// 一覧で展開して選ぶ。
    fn reload_changed(&mut self, changed: &[&Path], shown: Option<&Path>) {
        let state = &mut self.file_tree;
        let Some(tree) = &mut state.tree else {
            return;
        };
        let mut directories: BTreeSet<PathBuf> = tree
            .known_directories()
            .into_iter()
            .filter(|directory| {
                changed
                    .iter()
                    .any(|path| *path != directory && path.starts_with(directory))
            })
            .collect();
        if let Some(shown) = shown.filter(|shown| shown.starts_with(tree.top())) {
            directories.extend(tree.expand_above(shown));
            state.selected = Some(shown.to_path_buf());
            state.reveal = true;
        }
        self.read_directories(directories.into_iter().collect());
        self.file_tree.sync();
    }

    /// リネームしたファイルを開いている文書を、新しいパスに結び付け直す。
    fn retarget_documents(&mut self, from: &Path, to: &Path, renamed: Option<Renamed>) {
        for document in self.document_ids() {
            let Some(file) = &self.documents[&document].file else {
                continue;
            };
            let resolved_rest = renamed.as_ref().and_then(|renamed| {
                let rest = file.canonical_path.strip_prefix(&renamed.from).ok()?;
                Some((rest.to_path_buf(), &renamed.to))
            });
            let spelled = absolute(&file.path);
            let path = match (spelled.strip_prefix(from), &resolved_rest) {
                (Ok(rest), _) => rebase(to, rest),
                (Err(_), Some((rest, _))) => rebase(to, rest),
                (Err(_), None) => continue,
            };
            let relinked = renamed
                .iter()
                .flat_map(|renamed| &renamed.relinked)
                .find(|(old, _)| *old == spelled)
                .map(|(_, canonical)| canonical.clone());
            // 操作の開始後に開いた文書は `relinked` にないため、表記を置き換える。
            let canonical_path = relinked.unwrap_or_else(|| {
                resolved_rest.map_or_else(
                    || file.canonical_path.clone(),
                    |(rest, to)| rebase(to, &rest),
                )
            });
            let file = FileMeta {
                path,
                canonical_path,
                ..file.clone()
            };
            let indent = indent_for(self.settings.config(), Some(&file));
            let entry = self.entry_mut(document);
            entry.file = Some(file);
            entry.indent = indent;
            // 変更前のパスを読んだ結果は反映しない。
            entry.check = None;
            entry.reload = None;
            self.attach_jumps(document);
            self.request_document_diff(document);
        }
    }
}
