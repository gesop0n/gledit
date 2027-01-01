//! ファイルを開く要求と、読み込み結果の反映（ADR-0008、ADR-0009）。

use std::collections::VecDeque;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use super::{PaneFocus, Workspace, absolute};
use crate::effect::{LoadResult, RequestId, WorkspaceEffect};
use crate::file_io::{FileFingerprint, FileFormat, FileIoError, FileMeta};
use crate::file_operation::rebase;
use crate::jump::{JumpDirection, JumpEntry, TargetPosition};
use crate::pane::PaneId;
use crate::selection::Selection;
use crate::vim::VimMode;
use crate::{DocumentId, DocumentRevision, ViewId};

#[derive(Debug)]
pub(super) struct PendingOpen {
    request: RequestId,
    path: PathBuf,
    position: Option<TargetPosition>,
    /// `:e!` の要求時に表示していた文書とバージョン。`path` が別の表記でその文書を指すと
    /// 分かった場合は、後から編集していなければ再読み込みする。
    discard: Option<(DocumentId, DocumentRevision)>,
    /// 要求した後に、利用者がタブを離れたか、別の移動や入力を始めた。
    interrupted: bool,
    /// 読み込み結果を捨てて、保存の完了を待っている。
    waiting: bool,
    /// ファイルがなければ、新しいファイルとして開かずに知らせる。
    must_exist: bool,
    /// 読み込み結果の通知で、保存の失敗の表示を上書きしない。
    keeps_save_error: bool,
    kind: OpenKind,
    /// 要求したペイン。
    pane: PaneId,
    /// 分割したペインが、読み込みを待つ間だけ仮に表示しているビュー。
    placeholder: Option<ViewId>,
    /// [`ExternalOpens`] の先頭の読み込み。
    external: bool,
}

impl PendingOpen {
    fn new(
        request: RequestId,
        path: PathBuf,
        position: Option<TargetPosition>,
        pane: PaneId,
    ) -> Self {
        Self {
            request,
            path,
            position,
            discard: None,
            interrupted: false,
            waiting: false,
            must_exist: false,
            keeps_save_error: false,
            kind: OpenKind::Normal,
            pane,
            placeholder: None,
            external: false,
        }
    }
}

/// OSから指示され、読み込み結果をまだ反映していないファイル。同時に読み込めるのは1件だけの
/// ため、先頭から順に読み込む。
#[derive(Debug, Default)]
pub(super) struct ExternalOpens {
    paths: VecDeque<PathBuf>,
    /// 先頭の読み込みを要求した。
    requested: bool,
    /// 利用者が操作を始めたため、残りは表示を切り替えずに後ろのタブで開く。
    interrupted: bool,
}

/// 読み込みを要求した操作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OpenKind {
    /// ファイルを開く操作。利用者が移った後に読み込みが終われば、後ろのタブで開く。
    Normal,
    /// 移動履歴で、閉じた文書へ戻る操作。利用者が移った後は適用しない。
    History {
        entry: u64,
        direction: JumpDirection,
    },
}

/// 開いている文書の行を指定して移った後、外部の変更の確認が終わるまで保持する移動先。
/// 再読み込みで行が増えていることがあるため、読み込み直した本文へ移り直す。
#[derive(Debug)]
pub(super) struct PendingGoto {
    pane: PaneId,
    view: ViewId,
    position: TargetPosition,
    /// 移った直後の状態。利用者が移動や編集をしていれば、移り直さない。
    selection: Selection,
    revision: DocumentRevision,
    /// 移る前の位置。再読み込みする前の本文では移動先が同じ行に収まり、まだ移動履歴に残して
    /// いない場合に持つ。
    origin: Option<JumpEntry>,
}

impl Workspace {
    /// [`Self::open_at`] を、1始まりの行と表示列で呼ぶ。列の指定がなければ、行の先頭の
    /// 非空白文字へ移る。
    pub fn open_path(&mut self, path: &Path, line: Option<usize>, column: Option<usize>) {
        self.open_at(path, TargetPosition::from_line_column(line, column));
    }

    /// ファイルを開く（`:e <path>`、ファイル名検索）。すでに開いている場合はそのタブへ移る。
    /// `position` の指定があれば、本文を読み込んでからカーソルを移す。別のファイルか別の行へ
    /// 移った場合は、移る前の位置を移動履歴に残す。
    ///
    /// 読み込みが終わる前に利用者がタブを離れたり、大きく移動したり、Normalモードを抜けたり
    /// した場合と、キー入力の途中の場合は、表示を切り替えずに後ろのタブで開く。
    pub fn open_at(&mut self, path: &Path, position: Option<TargetPosition>) {
        let canceled = self.cancel_waiting_quit();
        self.clear_status();
        let path = self.resolve_path(path);
        self.open_resolved(path, position, None);
        if canceled {
            self.report_canceled_quit();
        }
    }

    /// 定義ジャンプの移動先を開く。応答を待った移動は利用者の操作ではないため、保存の失敗の
    /// 表示を消さない。サーバーが知るファイルがなくなっていても、空の新しいファイルとして
    /// 開かない。
    pub(super) fn open_definition(&mut self, path: &Path, position: TargetPosition) {
        if !self.showing_save_error {
            self.clear_status();
        }
        let path = self.resolve_path(path);
        self.open_resolved(path, Some(position), None);
        if let Some(open) = &mut self.pending_open {
            open.must_exist = true;
            open.keeps_save_error = true;
        }
    }

    /// 起動引数で指定されたファイルを開く。その親ディレクトリは、ファイル名検索のルートになる
    /// （ADR-0011）。
    pub fn open_launch_file(&mut self, path: &Path, line: Option<usize>, column: Option<usize>) {
        self.launch_file_directory = absolute(&self.resolve_path(path))
            .parent()
            .map(Path::to_path_buf);
        self.open_path(path, line, column);
    }

    /// Finderや `open` コマンドなど、OSから指示されたディレクトリとファイルを開く。パスは
    /// 絶対パスで渡す。
    ///
    /// `directory` は、作業ディレクトリもファイルもない空の無名バッファだけで、利用者が操作の
    /// 途中でない場合に限って作業ディレクトリにする。それ以外では切り替えず、ステータス
    /// メッセージで知らせる。
    ///
    /// `files` は指定した順に1件ずつ読み込み、それぞれをタブで開く。読み込みを待つ間に利用者が
    /// 操作を始めたか本文を編集した場合は、残りを後ろのタブで開く。
    pub fn open_from_os(&mut self, directory: Option<&Path>, files: Vec<PathBuf>) {
        if directory.is_none() && files.is_empty() {
            return;
        }
        // 起動時の設定の警告は、利用者が操作するまで残す。
        if !self.settings.keep_notice {
            self.clear_status();
        }
        if let Some(directory) = directory {
            if self.is_untouched() {
                self.discard_unapplied_multi_file_edit();
                self.working_directory = Some(directory.to_path_buf());
                self.reset_git_state();
                if files.is_empty() {
                    self.report_after_config_notice(format!("[Directory] {}", directory.display()));
                }
            } else {
                self.report_after_config_notice(format!(
                    "Kept the current workspace; directory not opened: {}",
                    directory.display()
                ));
            }
        }
        let Some(first) = files.first() else {
            return;
        };
        // Finderから起動するとカレントディレクトリが `/` になり、ファイル名検索がディスク全体を
        // 走査するため、`gle <file>` と同じく親ディレクトリをルートにする（ADR-0011）。
        let rootless = self
            .initial_directory
            .as_deref()
            .is_none_or(|directory| directory.parent().is_none());
        if rootless && self.is_untouched() {
            self.discard_unapplied_multi_file_edit();
            self.launch_file_directory = first.parent().map(Path::to_path_buf);
            self.reset_git_state();
        }
        self.cancel_waiting_quit();
        self.cancel_lsp_request();
        self.external_opens.interrupted = false;
        self.external_opens.paths.extend(files);
        self.start_external_open();
    }

    /// 本文を表示するNormalモードで、入力途中の操作がないか。
    pub(super) fn is_idle(&self) -> bool {
        self.vim.mode() == VimMode::Normal
            && !self.vim.has_pending()
            && self.overlay().is_none()
            && self.pane_focus == PaneFocus::Editor
            && self.composition().is_none()
            && !self.is_confirming_substitute()
    }

    /// 作業ディレクトリもファイルを開く要求もなく、空の無名バッファだけがあるか。操作の途中で
    /// ルートを変えると、入力中の相対パスの基準や表示中の候補が変わるため、途中も `false`。
    fn is_untouched(&self) -> bool {
        let entry = self.active_entry();
        self.is_idle()
            && self.working_directory.is_none()
            && self.launch_file_directory.is_none()
            && self.pending_open.is_none()
            && self.external_opens.paths.is_empty()
            && self.documents.len() == 1
            && entry.file.is_none()
            && !entry.is_saving()
            && !entry.document.is_dirty()
            && entry.document.buffer().is_empty()
    }

    /// 読み込み中の要求がなければ、OSから指示されたファイルの先頭を読み込む。
    pub(super) fn start_external_open(&mut self) {
        if self.pending_open.is_some() {
            return;
        }
        let Some(path) = self.external_opens.paths.front().cloned() else {
            return;
        };
        // 要求済みなのに読み込み中でなければ、利用者の別の操作が要求を置き換えている。
        self.external_opens.interrupted |= self.external_opens.requested;
        self.external_opens.requested = true;
        let request = self.alloc_request_id();
        self.pending_open = Some(PendingOpen {
            interrupted: self.external_opens.interrupted,
            external: true,
            ..PendingOpen::new(request, path, None, self.active_pane)
        });
        self.request_load();
    }

    /// OSから指示されたファイルの読み込み結果を反映するときに呼び、次のファイルへ進めるようにする。
    fn finish_external_open(&mut self, open: &PendingOpen) {
        if open.external {
            self.external_opens.paths.pop_front();
            self.external_opens.requested = false;
        }
    }

    /// 利用者が本文を編集したときに呼び、OSから指示されたファイルを後ろのタブで開くようにする。
    pub(super) fn interrupt_external_open(&mut self) {
        self.external_opens.interrupted = true;
        if let Some(open) = self.pending_open.as_mut().filter(|open| open.external) {
            open.interrupted = true;
        }
    }

    pub(super) fn edit_path(&mut self, path: &Path, force: bool) {
        let path = self.resolve_path(path);
        let active = self.view().document_id();
        if self.find_document(&path) == Some(active) {
            self.pending_open = None;
            if force {
                self.reload(true);
            } else {
                self.check_document(active);
            }
            return;
        }
        let discard = force.then(|| (active, self.document().revision()));
        self.open_resolved(path, None, discard);
    }

    fn open_resolved(
        &mut self,
        path: PathBuf,
        position: Option<TargetPosition>,
        discard: Option<(DocumentId, DocumentRevision)>,
    ) {
        // 後から開いたファイルを優先するため、読み込み中の要求とLSPの要求は破棄する。
        self.cancel_lsp_request();
        self.pending_open = None;
        if let Some(document) = self.find_document(&path) {
            let from = self.current_place();
            self.show_document(document, position);
            let origin = self.record_jump(from);
            self.hold_goto(position, origin);
            return;
        }
        let request = self.alloc_request_id();
        self.pending_open = Some(PendingOpen {
            discard,
            ..PendingOpen::new(request, path, position, self.active_pane)
        });
        self.request_load();
    }

    /// 移動履歴の件が指す、閉じた文書を開き直す。
    pub(super) fn reopen_for_jump(
        &mut self,
        path: PathBuf,
        position: TargetPosition,
        entry: u64,
        direction: JumpDirection,
    ) {
        let request = self.alloc_request_id();
        self.pending_open = Some(PendingOpen {
            kind: OpenKind::History { entry, direction },
            ..PendingOpen::new(request, path, Some(position), self.active_pane)
        });
        self.request_load();
    }

    /// 分割したペインで `path` を開く。`placeholder` は、分割元と同じ文書を表示している仮の
    /// ビュー。
    pub(super) fn open_in_split(&mut self, path: &Path, placeholder: ViewId) {
        let path = self.resolve_path(path);
        let current = self.view().document_id();
        let Some(document) = self.find_document(&path) else {
            self.open_resolved(path, None, None);
            if let Some(open) = &mut self.pending_open {
                open.placeholder = Some(placeholder);
            }
            return;
        };
        self.pending_open = None;
        if document != current {
            let from = self.current_place();
            let view = self.view_of(document).expect("a document has a view");
            let view = self.copy_view(view);
            self.replace_tab(self.active_pane, placeholder, view);
            self.record_jump(from);
        }
        self.check_document(document);
        self.show_disk_guidance();
    }

    /// 閉じる `pane` で要求した読み込みは、表示する先がなくなるため捨てる。
    pub(super) fn drop_pending_open(&mut self, pane: PaneId) {
        self.pending_open.take_if(|open| open.pane == pane);
    }

    /// ファイルツリーで `from` を `to` へリネームしたか、削除した（`to` が `None`）ときに呼ぶ。
    /// `from` とその配下を開く要求は、新しいパスに変更するか取り消す。
    pub(super) fn move_pending_opens(&mut self, from: &Path, to: Option<&Path>) {
        let under = |path: &Path| {
            let rest = absolute(path).strip_prefix(from).ok()?.to_path_buf();
            Some(rest)
        };
        let paths = &mut self.external_opens.paths;
        match to {
            Some(to) => {
                for path in paths {
                    if let Some(rest) = under(path) {
                        *path = rebase(to, &rest);
                    }
                }
            }
            None => {
                // 先頭を取り除く場合は、次のファイルをまだ要求していない状態にする。
                if paths.front().is_some_and(|path| under(path).is_some()) {
                    self.external_opens.requested = false;
                }
                paths.retain(|path| under(path).is_none());
            }
        }
        let Some(open) = &mut self.pending_open else {
            return;
        };
        if let Some(rest) = under(&open.path) {
            match to {
                Some(to) => open.path = rebase(to, &rest),
                None => self.pending_open = None,
            }
        }
    }

    /// ディスクの名前を変えるか消す操作の後に呼ぶ。操作の前に読んだ内容を開かないように、読み込みを
    /// 出し直す。別の表記で同じファイルを指す要求があるため、パスによらず出し直す。
    pub(super) fn reissue_pending_open(&mut self) {
        // 保存の完了を待つ要求は、完了した時点で出し直す。
        if self.pending_open.as_ref().is_some_and(|open| !open.waiting) {
            self.request_load();
        }
    }

    /// 読み込みを待っている移動履歴の開き直しを取り消す。
    pub(super) fn cancel_history_open(&mut self) {
        self.pending_open
            .take_if(|open| matches!(open.kind, OpenKind::History { .. }));
    }

    /// 読み込みを待つ間に、利用者が別の表示や操作へ移ったときに呼ぶ。移動履歴の開き直しは
    /// 取り消し、通常の要求は後ろのタブで開く（ADR-0017）。
    pub(super) fn interrupt_pending_open(&mut self) {
        self.cancel_history_open();
        if let Some(open) = &mut self.pending_open {
            open.interrupted = true;
            self.external_opens.interrupted |= open.external;
        }
    }

    /// Gitの変更一覧、差分ビュー、Grepの結果から、ディスクか開いている文書にあるファイルを開く。
    /// ファイルがなくなっていた場合は、新しいファイルとして開かない。
    pub(super) fn open_existing(&mut self, path: PathBuf, position: Option<TargetPosition>) {
        let active = self.view().document_id();
        let existing = self.find_document(&path);
        if existing != Some(active) {
            self.leave_active_view();
        } else {
            // 移る前に外部の変更の確認を始め、移動先を保持させる。
            self.check_document(active);
        }
        self.open_resolved(path, position, None);
        self.require_pending_file();
    }

    /// 読み込み中の要求を、ファイルがない場合に新しいファイルとして開かないものにする。
    pub(super) fn require_pending_file(&mut self) {
        if let Some(open) = &mut self.pending_open {
            open.must_exist = true;
        }
    }

    /// 表示中の文書へ位置を指定して移った後に呼ぶ。外部の変更の確認や再読み込みの結果を
    /// 待っていれば、移動先を保持する。
    pub(super) fn hold_goto(
        &mut self,
        position: Option<TargetPosition>,
        origin: Option<JumpEntry>,
    ) {
        let entry = self.active_entry();
        let waiting = entry.check.is_some() || entry.pending_check || entry.reload.is_some();
        self.pending_goto = position.filter(|_| waiting).map(|position| PendingGoto {
            pane: self.active_pane,
            view: self.active_view_id(),
            position,
            selection: self.view().selection(),
            revision: self.document().revision(),
            origin,
        });
    }

    /// `document` の移動先を取り出す。移った後に利用者が操作していれば `None`。再読み込みが
    /// 位置を変える前に呼ぶ。
    pub(super) fn take_goto(&mut self, document: DocumentId) -> Option<PendingGoto> {
        let goto = self.pending_goto.take_if(|goto| {
            self.views
                .get(&goto.view)
                .is_some_and(|view| view.document_id() == document)
        })?;
        let untouched = goto.pane == self.active_pane
            && goto.view == self.active_view_id()
            && self.view().selection() == goto.selection
            && self.document().revision() == goto.revision;
        untouched.then_some(goto)
    }

    /// 再読み込みした本文で、移動先へ移り直す。次の確認を保留していれば、保持し続ける。
    pub(super) fn resume_goto(&mut self, goto: PendingGoto) {
        self.jump_to(goto.view, Some(goto.position));
        let origin = goto.origin.and_then(|origin| self.record_jump(origin));
        self.hold_goto(Some(goto.position), origin);
    }

    /// `document` の移動先を破棄する。
    pub(super) fn cancel_goto(&mut self, document: DocumentId) {
        self.pending_goto.take_if(|goto| {
            self.views
                .get(&goto.view)
                .is_none_or(|view| view.document_id() == document)
        });
    }

    /// 開く要求の読み込みを始める。
    fn request_load(&mut self) {
        let request = self.alloc_request_id();
        let Some(open) = &mut self.pending_open else {
            return;
        };
        // 前の要求の結果は、この番号と一致しないため反映されない。
        open.request = request;
        open.waiting = false;
        self.effects.push(WorkspaceEffect::LoadFile {
            request,
            path: open.path.clone(),
        });
    }

    /// 読み込み中のファイルを開いた後も、保存の失敗の表示を残す。
    pub(super) fn keep_save_error_through_pending_open(&mut self) {
        if let Some(open) = &mut self.pending_open {
            open.keeps_save_error = true;
        }
    }

    /// 保存の完了後に、保存を待っている要求や、保存前の内容を読んだ可能性のある要求を
    /// 出し直す。保存先を開いている文書があれば、読み込み結果は使わないため出し直さない。
    pub(super) fn retry_pending_open(&mut self, written_by_open_document: bool) {
        if self
            .pending_open
            .as_ref()
            .is_some_and(|open| open.waiting || !written_by_open_document)
        {
            self.request_load();
        }
    }

    pub(super) fn on_file_loaded(
        &mut self,
        request: RequestId,
        canonical_path: PathBuf,
        result: LoadResult,
    ) {
        let Some(open) = self.pending_open.take_if(|open| open.request == request) else {
            return;
        };
        let save_error =
            (open.keeps_save_error && self.showing_save_error).then(|| self.status_message.clone());
        self.apply_loaded(open, canonical_path, result);
        if let Some(message) = save_error {
            self.status_message = message;
        }
    }

    /// `open` の読み込み結果を反映する。
    fn apply_loaded(&mut self, open: PendingOpen, canonical_path: PathBuf, result: LoadResult) {
        // 切り替えると入力途中のキー列は破棄され、残りのキーが別の文書を操作する。ピッカーや
        // Gitビューを開いている間も、背後の表示は切り替えない。要求したペインから移っていれば、
        // そのペインの後ろのタブで開く。
        let take_focus = !open.interrupted && open.pane == self.active_pane && self.is_idle();
        if !take_focus && matches!(open.kind, OpenKind::History { .. }) {
            return;
        }
        // 別の表記で開いていた文書や、読み込み中に `:w <path>` などで作った文書がある。
        if let Some(document) = self
            .find_document(&canonical_path)
            .or_else(|| self.find_document(&open.path))
        {
            self.finish_external_open(&open);
            match open.kind {
                OpenKind::History { entry, .. } => {
                    self.arrive_at_jump(entry, document, open.position);
                }
                OpenKind::Normal => self.show_already_open(document, &open, take_focus),
            }
            return;
        }
        // 書き込み中のファイルを読んだ可能性があるため、結果を捨てて保存の完了後に読み直す。
        // 複数ファイルの置き換え中は、別の表記で対象を指していてもパスからは分からないため、
        // どのファイルの結果も捨てる。
        let spelled = absolute(&open.path);
        if self.multi_edit.is_replacing()
            || self
                .saves_in_flight
                .values()
                .any(|save| save.may_write(&spelled, &canonical_path))
        {
            self.pending_open = Some(PendingOpen {
                waiting: true,
                ..open
            });
            self.status_message = Some("Opening after the save finishes".to_string());
            return;
        }
        self.finish_external_open(&open);

        let (text, file) = match result {
            Ok(loaded) => loaded,
            Err(FileIoError::Io(err)) if err.kind() == ErrorKind::NotFound => {
                if let OpenKind::History { direction, .. } = open.kind {
                    self.skip_missing_jump(&open.path, direction);
                    return;
                }
                if open.must_exist {
                    self.status_message = Some(format!("File not found: {}", open.path.display()));
                    return;
                }
                (
                    String::new(),
                    new_file_meta(open.path.clone(), canonical_path),
                )
            }
            Err(err) => {
                self.status_message =
                    Some(format!("Failed to open {}: {err}", open.path.display()));
                return;
            }
        };
        let new_file =
            (!file.existed_on_disk).then(|| format!("[New File] {}", file.path.display()));
        if take_focus {
            if new_file.is_some() {
                self.status_message = new_file;
            }
            let present = |ws: &mut Self| {
                ws.present_new_document(&text, file, open.placeholder);
                ws.jump_to(ws.active_view_id(), open.position);
            };
            match open.kind {
                OpenKind::History { entry, .. } => {
                    self.step_jumps(entry);
                    present(self);
                }
                OpenKind::Normal => self.record_jump_by(present),
            }
        } else if let Some(placeholder) = self.hidden_placeholder(&open) {
            if new_file.is_some() {
                self.status_message = new_file;
            }
            let view = self.insert_loaded(&text, file);
            self.replace_tab(open.pane, placeholder, view);
            self.jump_to(view, open.position);
        } else {
            let opened = new_file.unwrap_or_else(|| file.path.display().to_string());
            let view = self.insert_loaded(&text, file);
            self.add_tab(open.pane, view);
            self.jump_to(view, open.position);
            self.status_message = Some(format!("{opened} opened in a background tab"));
        }
        self.refresh_git_view();
    }

    /// 要求したペインが表示されておらず、置き換えられる仮のビューだけを持つ場合の、そのビュー。
    /// 利用者はこのペインに開くことを指示したため、後ろのタブにせず置き換える。
    fn hidden_placeholder(&self, open: &PendingOpen) -> Option<ViewId> {
        self.replaceable_placeholder(open.pane, open.placeholder)
            .filter(|_| open.pane != self.active_pane)
    }

    /// `pane` のタブが仮のビュー `placeholder` だけで、破棄しても内容を失わない場合の、その
    /// ビュー。読み込みを待つ間に分割元のビューが閉じられることがあるため、置き換える直前に呼ぶ。
    pub(super) fn replaceable_placeholder(
        &self,
        pane: PaneId,
        placeholder: Option<ViewId>,
    ) -> Option<ViewId> {
        let tabs = self.pane_tabs(pane)?;
        placeholder.filter(|&view| tabs == [view] && self.loss_by_closing(view).is_none())
    }

    /// 読み込んだファイルを、すでに文書が開いていた場合の処理。
    fn show_already_open(&mut self, document: DocumentId, open: &PendingOpen, take_focus: bool) {
        let active = self.view().document_id() == document;
        if !take_focus {
            if !(active && open.pane == self.active_pane) {
                self.add_to_pane_behind(document, open);
            }
            return;
        }
        let from = self.current_place();
        match self.replaceable_placeholder(open.pane, open.placeholder) {
            Some(placeholder) if !active => {
                self.leave_active_view();
                let view = self.view_of(document).expect("a document has a view");
                let view = self.copy_view(view);
                self.replace_tab(open.pane, placeholder, view);
                self.jump_to(view, open.position);
            }
            _ => self.show_document(document, open.position),
        }
        let origin = self.record_jump(from);
        if active {
            match open.discard {
                Some((_, revision)) if self.document().revision() == revision => self.reload(true),
                Some(_) => {
                    self.status_message =
                        Some("Reload canceled because the buffer was edited".to_string());
                }
                None => self.check_document(document),
            }
        }
        self.hold_goto(open.position, origin);
    }

    /// 要求したペインの表示を切り替えずに、開いている `document` のタブを用意する。
    fn add_to_pane_behind(&mut self, document: DocumentId, open: &PendingOpen) {
        let Some(tabs) = self.pane_tabs(open.pane) else {
            return;
        };
        let existing = tabs
            .iter()
            .copied()
            .find(|view| self.views[view].document_id() == document);
        let label = self.label(document);
        let view = if let Some(view) = existing {
            self.status_message = Some(format!("{label} is already open in another tab"));
            view
        } else {
            let source = self.view_of(document).expect("a document has a view");
            let view = self.copy_view(source);
            if let Some(placeholder) = self.hidden_placeholder(open) {
                self.replace_tab(open.pane, placeholder, view);
            } else {
                self.add_tab(open.pane, view);
                self.status_message = Some(format!("{label} opened in a background tab"));
            }
            view
        };
        self.jump_to(view, open.position);
    }

    pub(super) fn resolve_path(&self, path: &Path) -> PathBuf {
        // `join` keeps an absolute `path` as it is.
        match &self.working_directory {
            Some(directory) => directory.join(path),
            None => path.to_path_buf(),
        }
    }

    /// `path` を開いている文書、または保存が終わると `path` を名前にする文書を探す。
    ///
    /// UIスレッドを止めないようにファイルシステムは参照せず、パスの表記と、読み込みや保存で
    /// 解決した表記を比べる。シンボリックリンクなどの別の表記は、読み込みの結果で判定する。
    pub(super) fn find_document(&self, path: &Path) -> Option<DocumentId> {
        let spelled = absolute(path);
        self.document_ids().into_iter().find(|id| {
            let entry = &self.documents[id];
            match &entry.file {
                Some(file) => absolute(&file.path) == spelled || file.canonical_path == spelled,
                None => entry
                    .name_being_taken()
                    .is_some_and(|name| absolute(name) == spelled),
            }
        })
    }
}

/// まだ存在しないパスへ結び付けるファイル情報。
fn new_file_meta(path: PathBuf, canonical_path: PathBuf) -> FileMeta {
    FileMeta {
        path,
        canonical_path,
        format: FileFormat::default(),
        fingerprint: FileFingerprint::from_bytes(&[], None),
        existed_on_disk: false,
    }
}
