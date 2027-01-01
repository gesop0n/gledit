//! リポジトリの状態の保持、Gitの変更一覧と差分ビューの操作、本文のハンクの移動とプレビュー、
//! `git` を使う要求と結果の反映（ADR-0016、ADR-0031、ADR-0037）。ハンクの差し戻しは
//! [`revert`]、ステージングとアンステージは [`index`] が扱う。
//!
//! `git` の実行は、[`WorkspaceEffect`] で呼び出し側に任せる（ADR-0009）。

mod index;
mod revert;

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use super::{DiskState, Overlay, PaneFocus, Workspace};
use crate::DocumentId;
use crate::display::{PopupLineKind, PopupRows, display_width};
use crate::editor::clamp_normal_cursor;
use crate::effect::{RequestId, WorkspaceEffect};
use crate::git::{
    DiffRow, DiffRowKind, DocumentDiff, DocumentHunk, FileDiff, GitChange, GitIndexAction,
    GitSection, GitStatus, HunkKind, HunkTarget,
};
use crate::jump::TargetPosition;
use crate::selection::Selection;
use crate::vim::{KeyCode, KeyEvent, VimOutcome};

use index::{IndexPlan, PendingWrite};

pub use index::GitConfirmation;
pub(super) use revert::PendingRevert;

/// 差分ビューの大きさを呼び出し側が渡す前に使う、表示行数と表示列数。
const DEFAULT_VIEWPORT: (usize, usize) = (20, 80);

/// Gitのペインで入力している、複数キーの操作の先頭。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Prefix {
    /// `<Space>`。
    Leader,
    /// `g`。`gg`、`gt`、`gT`。
    G,
    /// `]`。
    NextHunk,
    /// `[`。
    PreviousHunk,
    /// `z`。横スクロール。
    Z,
}

impl Prefix {
    const fn label(self) -> &'static str {
        match self {
            Self::Leader => "Space",
            Self::G => "g",
            Self::NextHunk => "]",
            Self::PreviousHunk => "[",
            Self::Z => "z",
        }
    }
}

/// リポジトリの状態と、Gitビューの状態。Gitビューを閉じた後も、ステータスバーの表示と、次に
/// 開いたときに選択位置を保つために残す。
#[derive(Debug, Default)]
pub(super) struct GitState {
    /// 最後に取得できたリポジトリの状態。取得に失敗すると `None` に戻す。
    status: Option<GitStatus>,
    /// `status` から作った変更一覧の行。
    changes: Vec<GitChange>,
    selected: usize,
    /// 最新の変更一覧の要求。これより古い結果は破棄する。
    status_request: Option<RequestId>,
    error: Option<String>,
    diff: DiffPane,
    pending: Option<Prefix>,
    viewport: Option<(usize, usize)>,
    /// `s` / `u` の確認待ち。
    confirmation: Option<IndexPlan>,
    /// 実行中のインデックスの書き込み。`.git/index.lock` を取り合わないように、リポジトリごとに
    /// 1件だけにする（ADR-0048）。
    writes: HashMap<PathBuf, PendingWrite>,
}

impl GitState {
    pub(super) fn repository(&self) -> Option<&Path> {
        self.status.as_ref().map(|status| status.root.as_path())
    }

    /// リポジトリのルートと、選択中の行。
    fn selection(&self) -> Option<(&Path, &GitChange)> {
        let root = self.repository()?;
        Some((root, self.changes.get(self.selected)?))
    }

    pub(super) fn pending_keys(&self) -> Option<&'static str> {
        self.pending.map(Prefix::label)
    }

    /// 入力途中のキー列と、`s` / `u` の確認を取り消す。入力先が移るときに呼ぶ。
    pub(super) fn drop_pending(&mut self) {
        self.pending = None;
        self.confirmation = None;
    }
}

/// 差分ビューの表示対象と位置。
#[derive(Debug, Default)]
struct DiffPane {
    /// 表示する、または取得している行。
    key: Option<DiffKey>,
    /// 最新の差分の要求。これより古い結果は破棄する。
    request: Option<RequestId>,
    content: Option<Result<FileDiff, String>>,
    cursor: usize,
    scroll_top: usize,
    scroll_left: usize,
}

impl DiffPane {
    fn rows(&self) -> &[DiffRow] {
        self.content
            .as_ref()
            .and_then(|content| content.as_ref().ok())
            .map_or(&[], FileDiff::rows)
    }
}

/// 差分の対象を区別する値。同じパスでも、区分と未追跡かどうかで内容が異なる。
type DiffKey = (PathBuf, GitSection, bool);

fn diff_key(change: &GitChange) -> DiffKey {
    let entry = &change.entry;
    (entry.path.clone(), change.section, entry.is_untracked())
}

/// ハンクの種類と、`HEAD` と保存済みの内容の行数。
fn change_summary(hunk: &DocumentHunk) -> String {
    let kind = match hunk.kind {
        HunkKind::Added => "Added",
        HunkKind::Modified => "Modified",
        HunkKind::Deleted => "Deleted",
    };
    format!("{kind} -{} +{}", hunk.old_len, hunk.new_len)
}

/// Gitビューの表示に使う状態。
#[derive(Debug, Clone, Copy)]
pub struct GitViewState<'a> {
    /// [`PaneFocus::GitChanges`] か [`PaneFocus::DiffView`]。
    pub focus: PaneFocus,
    /// 変更一覧を取得できたリポジトリの作業ツリーのルート。
    pub repository: Option<&'a Path>,
    /// 未ステージ、ステージ済みの順に並ぶ変更一覧の行（ADR-0048）。
    pub changes: &'a [GitChange],
    /// 選択中の行。一覧が空なら `None`。
    pub selected: Option<usize>,
    /// 変更一覧の結果を待っている。
    pub loading: bool,
    /// 変更一覧を取得できなかった理由。
    pub error: Option<&'a str>,
    /// 選択中のファイルの差分か、取得できなかった理由。取得中か選択がなければ `None`。
    pub diff: Option<Result<&'a FileDiff, &'a str>>,
    /// 差分ビューのカーソルの行。
    pub cursor: usize,
    pub scroll_top: usize,
    pub scroll_left: usize,
    /// 差分の本文のタブの表示幅。
    pub tab_width: usize,
    /// `s` / `u` の実行前の確認。
    pub confirmation: Option<GitConfirmation<'a>>,
    /// インデックスの書き込みの結果を待っている。
    pub updating: bool,
}

impl Workspace {
    /// 最後に取得できたリポジトリのブランチと変更の一覧。Gitビューの開閉に関係なく保持する
    /// （ADR-0031）。リポジトリの外、取得前、取得に失敗した後は `None`。
    pub fn git_status(&self) -> Option<&GitStatus> {
        self.git.status.as_ref()
    }

    /// 現在のブランチの表示名。detached HEADは `HEAD@<7桁>`。分からなければ `None`。
    ///
    /// アクティブな文書の親ディレクトリから見つけたリポジトリは、その配下の文書かGitビューを
    /// 表示している間だけ返す。別のリポジトリや無名バッファへ移った後、次に取得するまで前の
    /// ブランチを表示しないため。
    pub fn git_branch_label(&self) -> Option<String> {
        let status = self.git_status()?;
        let on_screen = status.contains_workspace_root
            || self.is_git_view_open()
            || self
                .file()
                .is_some_and(|file| file.canonical_path.starts_with(&status.root));
        Some(status.branch.as_ref().filter(|_| on_screen)?.label())
    }

    /// 起動時に呼ぶ。作業ディレクトリ、起動引数のファイル、起動時のカレントディレクトリの
    /// いずれかが決まっていれば、リポジトリの状態を取得する。
    pub fn load_startup_git_status(&mut self) {
        let rooted = self.working_directory.is_some()
            || self.launch_file_directory.is_some()
            || self.initial_directory.is_some();
        if rooted {
            self.refresh_git_status();
        }
    }

    /// Gitビューを表示している間の状態。
    pub fn git_view(&self) -> Option<GitViewState<'_>> {
        if !self.is_git_view_open() {
            return None;
        }
        let git = &self.git;
        Some(GitViewState {
            focus: self.pane_focus,
            repository: git.repository(),
            changes: &git.changes,
            selected: (!git.changes.is_empty()).then_some(git.selected),
            loading: git.status_request.is_some(),
            error: git.error.as_deref(),
            diff: git.diff.content.as_ref().map(|content| match content {
                Ok(diff) => Ok(diff),
                Err(message) => Err(message.as_str()),
            }),
            cursor: git.diff.cursor,
            scroll_top: git.diff.scroll_top,
            scroll_left: git.diff.scroll_left,
            tab_width: self.diff_tab_width(),
            confirmation: git.confirmation.as_ref().map(IndexPlan::confirmation),
            updating: git
                .repository()
                .is_some_and(|root| git.writes.contains_key(root)),
        })
    }

    /// 差分ビューに収まる行数と表示列数を渡す。`Ctrl+d` の移動量と、カーソルの追従や横スクロール
    /// の範囲に使う。
    pub fn set_git_viewport(&mut self, rows: usize, columns: usize) {
        self.git.viewport = Some((rows.max(1), columns.max(1)));
    }

    /// カーソルを動かさずに差分ビューをスクロールする（ADR-0006）。
    pub fn scroll_git_diff_by(&mut self, rows: isize, columns: isize) {
        let last = self.git.diff.rows().len().saturating_sub(1);
        self.git.diff.scroll_top = self
            .git
            .diff
            .scroll_top
            .saturating_add_signed(rows)
            .min(last);
        self.scroll_diff_columns(columns);
    }

    pub(super) fn is_git_view_open(&self) -> bool {
        matches!(self.pane_focus, PaneFocus::GitChanges | PaneFocus::DiffView)
    }

    /// `<Space>g`。
    pub(super) fn open_git_view(&mut self) {
        // 直前の入力先の未確定文字列と、入力途中のキー列は持ち越さない（ADR-0010）。
        self.active_view_mut().clear_composition();
        self.cancel_command_line();
        self.vim.on_focus_lost();
        self.git.drop_pending();
        self.file_tree.drop_pending();
        self.pane_focus = PaneFocus::GitChanges;
        // 前の取得の失敗は、結果が届くまで表示しない。
        self.git.error = None;
        self.refresh_git_status();
        self.check_document(self.view().document_id());
    }

    fn close_git_view(&mut self) {
        self.git.drop_pending();
        self.pane_focus = PaneFocus::Editor;
    }

    /// リポジトリを探すディレクトリ。ワークスペースルートがリポジトリになければ、アクティブな文書の
    /// 親ディレクトリを使う。
    fn git_start_directories(&self) -> (PathBuf, Option<PathBuf>) {
        let root = self.workspace_root();
        let fallback = self
            .file()
            .and_then(|file| file.canonical_path.parent())
            .filter(|&parent| parent != root)
            .map(Path::to_path_buf);
        (root, fallback)
    }

    fn request_git_status(&mut self, root: PathBuf, fallback: Option<PathBuf>) {
        let request = self.alloc_request_id();
        self.git.status_request = Some(request);
        self.effects.push(WorkspaceEffect::LoadGitStatus {
            request,
            root,
            fallback,
        });
    }

    /// 作業ディレクトリや検索のルートが変わった後に呼ぶ。前のディレクトリで取得した状態を捨て、
    /// 実行中の要求の結果も反映せず、新しいルートから取得し直す。
    pub(super) fn reset_git_state(&mut self) {
        self.git = GitState {
            viewport: self.git.viewport,
            // 切り替えて戻った場合も、実行中の書き込みと重ならないようにする。
            writes: std::mem::take(&mut self.git.writes),
            ..GitState::default()
        };
        if self.is_git_view_open() {
            self.pane_focus = PaneFocus::GitChanges;
        }
        self.refresh_git_status();
    }

    /// Gitビューの開閉に関係なく、ブランチと変更一覧を取得し直す。アクティブな文書が別の
    /// リポジトリへ移った場合に追従するため、探すディレクトリは毎回決め直す。
    pub(super) fn refresh_git_status(&mut self) {
        let (root, fallback) = self.git_start_directories();
        self.request_git_status(root, fallback);
    }

    /// Gitビューを表示していれば、変更一覧を取得し直す。結果が届くと差分も取得し直す。
    pub(super) fn refresh_git_view(&mut self) {
        if self.is_git_view_open() {
            self.refresh_git_status();
        }
    }

    /// 本文の行差分を取得し直す。ディスクにないファイルでは取得しない。ディスクと食い違う
    /// 文書の結果は、古いハンクと印を消す場合だけ反映する。
    pub(super) fn request_document_diff(&mut self, document: DocumentId) {
        let Some(entry) = self.documents.get(&document) else {
            return;
        };
        let Some(file) = entry
            .file
            .as_ref()
            .filter(|file| file.existed_on_disk && entry.disk != DiskState::Deleted)
        else {
            return;
        };
        let path = file.canonical_path.clone();
        let Some(root) = path.parent().map(Path::to_path_buf) else {
            return;
        };
        let request = self.alloc_request_id();
        self.entry_mut(document).diff_request = Some(request);
        self.effects.push(WorkspaceEffect::LoadDocumentDiff {
            request,
            document,
            root,
            path,
        });
    }

    pub(super) fn on_document_diff_loaded(
        &mut self,
        request: RequestId,
        document: DocumentId,
        path: &Path,
        result: Result<DocumentDiff, String>,
        head: Option<String>,
    ) {
        let Some(entry) = self.documents.get_mut(&document) else {
            return;
        };
        if entry
            .diff_request
            .take_if(|current| *current == request)
            .is_none()
        {
            return;
        }
        let same_file = entry
            .file
            .as_ref()
            .is_some_and(|file| file.canonical_path == path);
        if !same_file {
            return;
        }
        match entry.disk {
            // 失敗は編集を妨げないように知らせず、ハンクと印を消す。
            DiskState::InSync => {
                entry.diff_head = head;
                entry.document.set_line_diff(result.unwrap_or_default());
            }
            // ディスクの行は本文の行と対応しないため、ディスクに `HEAD` との差分がない場合に
            // 古いハンクと印を消すだけにする。省略した差分は、差分がないとは限らない。
            DiskState::Conflict if result == Ok(DocumentDiff::default()) => {
                entry.document.set_line_diff(DocumentDiff::default());
            }
            DiskState::Conflict | DiskState::Deleted => {}
        }
        if document == self.view().document_id() {
            self.dismiss_hunk_preview();
        }
    }

    pub(super) fn on_git_status_loaded(
        &mut self,
        request: RequestId,
        result: Result<GitStatus, String>,
    ) {
        if self
            .git
            .status_request
            .take_if(|current| *current == request)
            .is_none()
        {
            return;
        }
        // 確認した内容は、取得し直す前の一覧のもの。
        if let Some(plan) = self.git.confirmation.take()
            && !self.showing_save_error
        {
            let key = match plan.confirmation().action {
                GitIndexAction::Stage => 's',
                GitIndexAction::Unstage => 'u',
            };
            self.status_message = Some(format!("Git status was reloaded; press {key} again"));
        }
        let git = &mut self.git;
        match result {
            Ok(status) => {
                let same_repository = git.repository() == Some(status.root.as_path());
                // 同じ区分の同じファイル、別の区分の同じファイルの順に選び直し、どちらもなければ
                // 同じ位置の行を選ぶ。ステージングで区分が移っても、同じファイルを追う。
                let previous = git.changes.get(git.selected).filter(|_| same_repository);
                let changes = status.changes();
                let selected = previous
                    .and_then(|previous| {
                        let same_path =
                            |change: &GitChange| change.entry.path == previous.entry.path;
                        changes
                            .iter()
                            .position(|change| {
                                same_path(change) && change.section == previous.section
                            })
                            .or_else(|| changes.iter().position(same_path))
                    })
                    .unwrap_or(if same_repository { git.selected } else { 0 });
                git.selected = selected.min(changes.len().saturating_sub(1));
                if !same_repository {
                    git.diff = DiffPane::default();
                }
                git.changes = changes;
                git.status = Some(status);
                git.error = None;
                // 閉じている間に選択が変わると差分を取得し直さないため、別のファイルの差分は
                // ここで捨てる。
                let selected_key = git.changes.get(git.selected).map(diff_key);
                if git.diff.key != selected_key {
                    git.diff = DiffPane::default();
                }
                if self.is_git_view_open() {
                    self.request_git_diff();
                }
            }
            Err(message) => {
                git.status = None;
                git.changes.clear();
                git.selected = 0;
                git.diff = DiffPane::default();
                git.error = Some(message.clone());
                // Gitビューを閉じている間の失敗は、編集中の表示を妨げないように知らせない。
                if self.is_git_view_open() && !self.showing_save_error {
                    self.status_message = Some(message);
                }
            }
        }
    }

    /// 本文のハンクの `]c`（`forward`）と `[c`。停止行を順に移り、端まで進んだら反対の端へ
    /// 折り返す（ADR-0037）。同じ停止行に並ぶハンクは、1回の移動でまとめて扱う。
    pub(super) fn jump_to_hunk(&mut self, forward: bool) {
        self.interrupt_pending_open();
        let current = self.cursor_line();
        let stops = self.hunk_stop_lines();
        let count = stops.len();
        if count == 0 {
            return self.report_hunk(Some("No git changes".to_string()));
        }
        let (target, wrapped) = if forward {
            match stops.get(stops.partition_point(|&line| line <= current)) {
                Some(&line) => (line, false),
                None => (stops[0], true),
            }
        } else {
            match stops.partition_point(|&line| line < current).checked_sub(1) {
                Some(index) => (stops[index], false),
                None => (stops[count - 1], true),
            }
        };
        let first = stops.partition_point(|&line| line < target) + 1;
        let last = stops.partition_point(|&line| line <= target);
        let mut message = if first == last {
            format!("Hunk {first}/{count}")
        } else {
            format!("Hunk {first}-{last}/{count}")
        };
        if wrapped {
            message.push_str(" (wrapped)");
        }

        let buffer = self.document().buffer();
        let at = clamp_normal_cursor(buffer, buffer.first_non_blank(target));
        self.record_jump_by(|ws| {
            let view = ws.active_view_mut();
            view.set_selection(Selection::cursor(at));
            view.set_goal_column(None);
            view.seen_cursor = None;
        });
        self.report_hunk(Some(message));
    }

    /// `<Space>hp`。カーソル行のハンクの変更前の内容をポップアップに表示する（ADR-0037）。同じ行を
    /// 対象にするハンクが複数ある場合は、順に並べる。
    pub(super) fn preview_hunk(&mut self) {
        let current = self.cursor_line();
        let tab_width = self.tab_width();
        let stops = self.hunk_stop_lines();
        let document = self.document();
        // 差分は保存した内容が基準のため、未保存の編集があれば見出しに注意書きを添える。
        let (saved, warning) = if document.is_dirty() {
            ("", Some("saved; unsaved edits"))
        } else {
            (" [saved]", None)
        };
        let mut rows = PopupRows::default();
        for (index, (hunk, stop)) in document.hunks().iter().zip(&stops).enumerate() {
            let inside = matches!(
                hunk.target,
                HunkTarget::Lines { start, count } if (start..start + count).contains(&current)
            );
            if *stop != current && !inside {
                continue;
            }
            let heading = format!(
                "Hunk {}/{} ({}){saved}",
                index + 1,
                stops.len(),
                change_summary(hunk),
            );
            rows.push_header(&heading, warning, tab_width);
            if hunk.removed_lines.is_empty() {
                let note = "(Added lines; no previous content in HEAD)";
                rows.push(PopupLineKind::Note, "", note, tab_width);
            }
            for removed in &hunk.removed_lines {
                rows.push(PopupLineKind::Removed, "- ", removed, tab_width);
            }
        }
        if rows.count() == 0 {
            return self.report_hunk(Some("No git hunk at cursor".to_string()));
        }
        self.report_hunk(None);
        self.show_hunk_preview(rows);
    }

    fn cursor_line(&self) -> usize {
        let head = self.view().selection().head;
        self.document().buffer().byte_to_point(head).line
    }

    /// アクティブな文書のハンクごとの停止行。追加・変更ハンクは先頭の行。ハンクと同じく行の順に
    /// 並ぶ。
    fn hunk_stop_lines(&self) -> Vec<usize> {
        let document = self.document();
        // 外部で行が増えたファイルの差分を再読み込みの前に受け取ると、本文より後ろの行を指す。
        let last = document.buffer().line_count() - 1;
        document
            .hunks()
            .iter()
            .map(|hunk| hunk.target.line().min(last))
            .collect()
    }

    /// ハンクの操作の結果を表示する。表示中の保存の失敗は上書きしない。
    fn report_hunk(&mut self, message: Option<String>) {
        if !self.showing_save_error {
            self.clear_status();
            self.status_message = message;
        }
    }

    /// 選択中のファイルの差分を要求する。同じファイルを取得し直す間は、直前の内容を表示する。
    fn request_git_diff(&mut self) {
        let Some((root, change)) = self.git.selection() else {
            self.git.diff = DiffPane::default();
            return;
        };
        let root = root.to_path_buf();
        let path = change.entry.path.clone();
        let key = diff_key(change);
        let kind = change.diff_kind();
        let request = self.alloc_request_id();
        if self.git.diff.key.as_ref() != Some(&key) {
            self.git.diff = DiffPane {
                key: Some(key),
                ..DiffPane::default()
            };
        }
        self.git.diff.request = Some(request);
        self.effects.push(WorkspaceEffect::LoadGitDiff {
            request,
            root,
            path,
            kind,
        });
    }

    pub(super) fn on_git_diff_loaded(
        &mut self,
        request: RequestId,
        result: Result<FileDiff, String>,
    ) {
        let diff = &mut self.git.diff;
        if diff
            .request
            .take_if(|current| *current == request)
            .is_none()
        {
            return;
        }
        let changed = diff.content.as_ref() != Some(&result);
        diff.content = Some(result);
        let last = diff.rows().len().saturating_sub(1);
        diff.cursor = diff.cursor.min(last);
        diff.scroll_top = diff.scroll_top.min(last);
        // 内容が同じ再取得では位置を変えない。
        if changed {
            self.clamp_diff_scroll_left();
        }
    }

    /// 行が短くなった差分で、本文がすべて表示範囲の左に出ないように、横スクロール位置を戻す。
    pub(super) fn clamp_diff_scroll_left(&mut self) {
        if self.git.diff.scroll_left == 0 {
            return;
        }
        let (rows, columns) = self.git_viewport();
        let widest = self.widest_diff_row(self.git.diff.scroll_top, rows);
        let diff = &mut self.git.diff;
        diff.scroll_left = diff.scroll_left.min(widest.saturating_sub(columns));
    }

    /// Gitのペインにフォーカスがある場合のキー入力（ADR-0010）。
    pub(super) fn handle_git_key(&mut self, key: KeyEvent) -> VimOutcome {
        if key.modifiers.meta {
            return VimOutcome::Ignored;
        }
        if self.answer_index_confirmation(key) {
            return VimOutcome::Consumed;
        }
        let prefix = self.git.pending.take();
        if key.code == KeyCode::Escape {
            // 入力途中のキー列がある場合は、それだけを取り消す。
            if prefix.is_none() {
                self.clear_status();
                self.close_git_view();
            }
            return VimOutcome::Consumed;
        }
        let ctrl = key.modifiers.ctrl;
        if let Some(prefix) = prefix {
            if let KeyCode::Char(ch) = key.code
                && !ctrl
            {
                self.finish_git_sequence(prefix, ch);
            }
            return VimOutcome::Consumed;
        }
        let diff_view = self.pane_focus == PaneFocus::DiffView;
        let next_prefix = match key.code {
            KeyCode::Char(' ') if !ctrl => Some(Prefix::Leader),
            KeyCode::Char('g') if !ctrl => Some(Prefix::G),
            KeyCode::Char(']') if !ctrl && diff_view => Some(Prefix::NextHunk),
            KeyCode::Char('[') if !ctrl && diff_view => Some(Prefix::PreviousHunk),
            KeyCode::Char('z') if !ctrl && diff_view => Some(Prefix::Z),
            _ => None,
        };
        if next_prefix.is_some() {
            self.git.pending = next_prefix;
            return VimOutcome::Pending;
        }
        self.clear_status();
        match key.code {
            KeyCode::Char('6' | '^') if ctrl => {
                self.switch_tab_from_git(Self::switch_to_previous_tab)
            }
            KeyCode::Char('d') if ctrl && diff_view => self.scroll_diff_half_page(1),
            KeyCode::Char('u') if ctrl && diff_view => self.scroll_diff_half_page(-1),
            _ if ctrl => {}
            KeyCode::Char('q') => self.close_git_view(),
            KeyCode::Char('r') => {
                self.refresh_git_view();
                self.check_document(self.view().document_id());
            }
            KeyCode::Char('s') if !diff_view => self.request_index_write(GitIndexAction::Stage),
            KeyCode::Char('u') if !diff_view => self.request_index_write(GitIndexAction::Unstage),
            KeyCode::Char('j') | KeyCode::Down => self.move_git_cursor(1),
            KeyCode::Char('k') | KeyCode::Up => self.move_git_cursor(-1),
            KeyCode::Char('G') => self.move_git_cursor_to(usize::MAX),
            KeyCode::Char('h') | KeyCode::Left | KeyCode::Tab if diff_view => {
                self.pane_focus = PaneFocus::GitChanges;
            }
            KeyCode::Char('l') | KeyCode::Right | KeyCode::Tab if !diff_view => {
                self.pane_focus = PaneFocus::DiffView;
            }
            KeyCode::Char('0') if diff_view => self.git.diff.scroll_left = 0,
            KeyCode::Char('$') if diff_view => self.scroll_diff_columns(isize::MAX),
            KeyCode::Enter => {
                // 差分ビューではカーソルの行へ、一覧では開いたときの位置を保つ。
                let row = diff_view
                    .then(|| self.git.diff.rows().get(self.git.diff.cursor))
                    .flatten();
                let line = row.and_then(|row| row.target_line);
                let unmapped = row.is_some() && line.is_none();
                self.open_git_entry(line, unmapped);
            }
            _ => {}
        }
        VimOutcome::Consumed
    }

    fn finish_git_sequence(&mut self, prefix: Prefix, ch: char) {
        // 診断とシンボルの一覧は、開かない場合に保存の失敗の表示を残すため、各処理で消す。
        if !matches!((prefix, ch), (Prefix::Leader, 'd' | 's')) {
            self.clear_status();
        }
        let half_width = (self.git_viewport().1 / 2).max(1) as isize;
        match (prefix, ch) {
            (Prefix::Leader, 'f') => self.open_picker(Overlay::FilePicker),
            (Prefix::Leader, 'b') => self.open_picker(Overlay::BufferPicker),
            (Prefix::Leader, 'g') => self.open_git_view(),
            (Prefix::Leader, '/') => self.open_picker(Overlay::GrepPicker),
            (Prefix::Leader, 'd') => self.open_diagnostics_picker(),
            (Prefix::Leader, 's') => self.request_document_symbols(),
            (Prefix::Leader, ' ') => self.switch_tab_from_git(Self::switch_to_previous_tab),
            (Prefix::G, 'g') => self.move_git_cursor_to(0),
            (Prefix::G, 't') => self.switch_tab_from_git(|ws| ws.cycle_tabs(1)),
            (Prefix::G, 'T') => self.switch_tab_from_git(|ws| ws.cycle_tabs(-1)),
            (Prefix::NextHunk, 'c') => self.move_to_hunk(true),
            (Prefix::PreviousHunk, 'c') => self.move_to_hunk(false),
            (Prefix::Z, 'l') => self.scroll_diff_columns(1),
            (Prefix::Z, 'h') => self.scroll_diff_columns(-1),
            (Prefix::Z, 'L') => self.scroll_diff_columns(half_width),
            (Prefix::Z, 'H') => self.scroll_diff_columns(-half_width),
            _ => {}
        }
    }

    /// タブを切り替える操作。切り替わった場合は、そのタブの本文を表示する。
    fn switch_tab_from_git(&mut self, switch: impl FnOnce(&mut Self)) {
        let before = self.active_view_id();
        switch(self);
        if self.active_view_id() != before {
            self.close_git_view();
        }
    }

    fn move_git_cursor(&mut self, offset: isize) {
        let current = if self.pane_focus == PaneFocus::DiffView {
            self.git.diff.cursor
        } else {
            self.git.selected
        };
        self.move_git_cursor_to(current.saturating_add_signed(offset));
    }

    /// フォーカスのあるペインで、`index` 行目へ移る。末尾より後ろは末尾になる。
    fn move_git_cursor_to(&mut self, index: usize) {
        if self.pane_focus == PaneFocus::DiffView {
            let last = self.git.diff.rows().len().saturating_sub(1);
            self.git.diff.cursor = index.min(last);
            self.show_diff_cursor();
            return;
        }
        let index = index.min(self.git.changes.len().saturating_sub(1));
        if index != self.git.selected {
            self.git.selected = index;
            self.request_git_diff();
        }
    }

    /// `]c` / `[c`。次か前のハンク見出しへ移る。なければ動かさない。
    fn move_to_hunk(&mut self, forward: bool) {
        let cursor = self.git.diff.cursor;
        let mut headers = self
            .git
            .diff
            .rows()
            .iter()
            .enumerate()
            .filter(|(_, row)| row.kind == DiffRowKind::HunkHeader)
            .map(|(index, _)| index);
        let target = if forward {
            headers.find(|&index| index > cursor)
        } else {
            headers.take_while(|&index| index < cursor).last()
        };
        if let Some(index) = target {
            self.move_git_cursor_to(index);
        }
    }

    fn git_viewport(&self) -> (usize, usize) {
        self.git.viewport.unwrap_or(DEFAULT_VIEWPORT)
    }

    fn show_diff_cursor(&mut self) {
        let rows = self.git_viewport().0;
        let diff = &mut self.git.diff;
        let lowest = (diff.cursor + 1).saturating_sub(rows);
        diff.scroll_top = diff.scroll_top.clamp(lowest, diff.cursor);
    }

    /// `Ctrl+d` / `Ctrl+u`。表示とカーソルを半画面分ずらす。
    fn scroll_diff_half_page(&mut self, direction: isize) {
        let rows = self.git_viewport().0;
        let delta = direction * (rows / 2).max(1) as isize;
        let last = self.git.diff.rows().len().saturating_sub(1);
        let diff = &mut self.git.diff;
        diff.scroll_top = diff
            .scroll_top
            .saturating_add_signed(delta)
            .min((last + 1).saturating_sub(rows));
        diff.cursor = diff.cursor.saturating_add_signed(delta).min(last);
        self.show_diff_cursor();
    }

    pub(super) fn diff_tab_width(&self) -> usize {
        let config = self.settings.config();
        self.git
            .diff
            .key
            .as_ref()
            .map_or_else(
                || config.default_indent(),
                |(path, ..)| config.indent_for_path(path),
            )
            .width()
    }

    /// 表示中の行のうち最も長い行の末尾まで、横へスクロールする。
    fn scroll_diff_columns(&mut self, delta: isize) {
        let left = self.git.diff.scroll_left;
        let moved = left.saturating_add_signed(delta);
        if delta <= 0 {
            self.git.diff.scroll_left = moved;
            return;
        }
        let (rows, columns) = self.git_viewport();
        let widest = self.widest_diff_row(self.git.diff.scroll_top, rows);
        // 長い行が画面外へ出た後も、右へ送る操作で左へ戻らないようにする。
        self.git.diff.scroll_left = moved.min(widest.saturating_sub(columns).max(left));
    }

    /// `first` 行目から `count` 行のうち、横にスクロールする行の最大の表示幅。
    fn widest_diff_row(&self, first: usize, count: usize) -> usize {
        let tab_width = self.diff_tab_width();
        self.git
            .diff
            .rows()
            .iter()
            .skip(first)
            .take(count)
            // 見出しと改行の注記は、横にスクロールせずに表示する。
            .filter(|row| !matches!(row.kind, DiffRowKind::HunkHeader | DiffRowKind::NoNewline))
            .map(|row| display_width(&row.text, tab_width))
            .max()
            .unwrap_or(0)
    }

    /// 選択中のファイルを本文のタブで開く。`line` は1始まり。`unmapped` は、選んだ行の移動先が
    /// 分からないことを表す。
    fn open_git_entry(&mut self, line: Option<usize>, unmapped: bool) {
        let Some((root, change)) = self.git.selection() else {
            return;
        };
        let entry = &change.entry;
        let refusal = if entry.is_deleted() {
            Some("Deleted file cannot be opened")
        } else if entry.directory {
            Some("Directory cannot be opened")
        } else {
            None
        };
        if let Some(refusal) = refusal {
            self.status_message = Some(format!("{refusal}: {}", entry.display_path()));
            return;
        }
        let path = root.join(&entry.path);
        let canceled = self.cancel_waiting_quit();
        self.close_git_view();
        self.open_existing(path, line.map(|line| TargetPosition::Line { line }));
        if canceled {
            self.report_canceled_quit();
        } else if unmapped && !self.showing_save_error {
            self.status_message =
                Some("Unstaged diff is too large; did not jump to the line".to_string());
        }
    }
}
