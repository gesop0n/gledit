//! 保存、再読み込み、外部変更確認（ADR-0007、ADR-0009）。

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use super::lsp::LspSave;
use super::{DiskState, Workspace, absolute};
use crate::effect::{LoadResult, RequestId, WorkspaceEffect, WorkspaceEvent};
use crate::file_io::{ExternalChange, FileFormat, FileIoError, FileMeta};
use crate::file_operation::OpenPath;
use crate::history::HistoryNodeId;
use crate::selection::Selection;
use crate::vim::VimMode;
use crate::{DocumentId, DocumentRevision, Point, ViewId, editor};

const CHANGED_ON_DISK: &str = "File changed on disk (:e! to reload, :w! to overwrite)";
const DELETED_ON_DISK: &str = "File deleted on disk (:w! to recreate, :bd! to close)";

/// 表示中の、ディスクとの食い違いに関するメッセージ。状態が変わったときに作り直すために
/// 保持する。
#[derive(Debug)]
pub(super) struct DiskStatus {
    kind: DiskStatusKind,
    /// 表示した文。`status_message` がこれと一致する間だけ作り直す。
    message: String,
}

#[derive(Debug, Clone, Copy)]
pub(super) enum DiskStatusKind {
    /// 表示中のタブの案内と、ほかのタブの通知。
    Notice {
        /// 通知の前に付けた文。
        prefix: Option<&'static str>,
        /// ほかのタブの通知で、優先して名前を挙げる文書。
        about: Option<DocumentId>,
    },
    /// ディスクとの食い違いで保存を中止した文書。
    SaveAborted(DocumentId),
    /// ファイルが削除されたために、タブを閉じる操作や終了を断った文書。
    Refused(DocumentId),
}

#[derive(Debug)]
pub(super) struct SaveRequest {
    /// `None` は文書自身のパス。
    path: Option<PathBuf>,
    force: bool,
}

impl SaveRequest {
    pub(super) fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SaveKind {
    /// 文書自身のファイルへ保存する。
    Own,
    /// 無名バッファが保存先を自分の名前にする。
    TakeName,
    /// 名前のある文書の内容を別のファイルへ書き出す。
    Copy,
}

#[derive(Debug)]
pub(super) struct InFlightSave {
    request: RequestId,
    node: HistoryNodeId,
    pub(super) path: PathBuf,
    pub(super) kind: SaveKind,
    lsp: LspSave,
}

/// 実行中の保存が書き込むファイル。タブを閉じた文書の保存も、終わるまで残る。
#[derive(Debug)]
pub(super) struct SaveTarget {
    path: PathBuf,
    /// 解決した表記。文書自身のファイルへの保存以外は、完了するまで分からない。
    canonical: Option<PathBuf>,
}

impl SaveTarget {
    /// `path` への書き込みだと分かるか。
    pub(super) fn is(&self, path: &Path) -> bool {
        self.path == path || self.canonical.as_deref() == Some(path)
    }

    /// 読み込んだファイルを書き換える可能性があるか。解決した表記が分からない保存は、
    /// 別の表記で同じファイルを指しているかもしれない。
    pub(super) fn may_write(&self, path: &Path, canonical_path: &Path) -> bool {
        self.canonical.is_none() || self.is(path) || self.is(canonical_path)
    }

    /// `directory` かその配下への書き込みだと分かるか。
    pub(super) fn is_under(&self, directory: &Path, canonical: Option<&Path>) -> bool {
        absolute(&self.path).starts_with(directory)
            || self
                .canonical
                .as_ref()
                .zip(canonical)
                .is_some_and(|(own, canonical)| own.starts_with(canonical))
    }

    /// ファイル操作の実行時に照合する書き込み先。
    pub(super) fn open_path(&self) -> OpenPath {
        let path = absolute(&self.path);
        OpenPath {
            canonical_path: self.canonical.clone().unwrap_or_else(|| path.clone()),
            path,
            unsaved: true,
        }
    }

    fn overlaps(&self, other: &Self) -> bool {
        self.is(&other.path) || other.canonical.as_deref().is_some_and(|path| self.is(path))
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct PendingReload {
    request: RequestId,
    /// `:e!` による、未保存の変更を破棄する再読み込み。
    force: bool,
    /// 外部変更確認の結果から始めた自動の再読み込み。
    after_check: bool,
}

impl Workspace {
    /// アクティブな文書を保存する（`Cmd+S`）。
    pub fn save(&mut self, force: bool) {
        let canceled = self.cancel_waiting_quit();
        self.clear_status();
        self.write_active(None, force);
        if canceled {
            self.report_canceled_quit();
        }
    }

    /// `:w [path]`。保存を始めるか予約できた場合は `true` を返す。
    pub(super) fn write_active(&mut self, path: Option<&str>, force: bool) -> bool {
        let path = path.map(|path| self.resolve_path(Path::new(path)));
        let document = self.view().document_id();
        self.request_save(document, SaveRequest { path, force })
    }

    /// `:wa`。名前のない未保存バッファがある場合は、どの文書も保存しない。
    pub(super) fn write_all(&mut self, force: bool) -> bool {
        let needs_name = |document: DocumentId| {
            let entry = &self.documents[&document];
            entry.document.is_dirty() && entry.file.is_none() && !entry.is_saving()
        };
        // タブ番号はペインごとのため、表示中のペインにある場合に示す。
        let tab = self
            .tabs()
            .iter()
            .position(|view| needs_name(self.views[view].document_id()));
        let message = match tab {
            Some(index) => Some(format!(
                "No file name for tab {} (:w <path> there first)",
                index + 1
            )),
            None => self.document_ids().into_iter().any(needs_name).then(|| {
                "No file name for a tab in another pane (:w <path> there first)".to_string()
            }),
        };
        if let Some(message) = message {
            self.status_message = Some(message);
            // 後から届く結果のメッセージで、この警告を置き換えない。
            self.showing_save_error = true;
            return false;
        }

        let mut accepted = true;
        for document in self.document_ids() {
            if self.documents[&document].document.is_dirty() {
                accepted &= self.request_save(document, SaveRequest { path: None, force });
            }
        }
        accepted
    }

    fn request_save(&mut self, document: DocumentId, mut save: SaveRequest) -> bool {
        let entry = self.entry_mut(document);
        if entry.save.is_some() {
            entry.queued_save = Some(save);
            return true;
        }
        // 別の保存を待っている要求は置き換える。無名バッファに付ける予定の名前は引き継ぐ。
        let waiting = entry.queued_save.take();
        if entry.file.is_none() && save.path.is_none() {
            save.path = waiting.and_then(|waiting| waiting.path);
        }
        self.start_save(document, save)
    }

    fn start_save(&mut self, document: DocumentId, save: SaveRequest) -> bool {
        let own = self.documents[&document].file.clone();
        let (path, kind) = match (&save.path, &own) {
            (None, Some(file)) => (file.path.clone(), SaveKind::Own),
            (None, None) => {
                // 名前を付ける保存が失敗した場合は、そのエラーの表示を残す。
                if !self.showing_save_error {
                    self.report_save_error(document, "No file name");
                }
                return false;
            }
            // 違う表記は指定どおりに書き込む。同じファイルを指すかは、保存の時点で解決して
            // 判断する。
            (Some(path), Some(file)) if absolute(path) == absolute(&file.path) => {
                (file.path.clone(), SaveKind::Own)
            }
            (Some(path), Some(_)) => (path.clone(), SaveKind::Copy),
            (Some(path), None) => (path.clone(), SaveKind::TakeName),
        };
        // 同じファイルを2つの文書が持つと、自分の編集どうしで競合する。
        if kind != SaveKind::Own
            && self
                .find_document(&path)
                .is_some_and(|other| other != document)
        {
            let message = format!("{} is open in another tab", path.display());
            self.report_save_error(document, &message);
            return false;
        }

        let target = SaveTarget {
            path: absolute(&path),
            canonical: own
                .as_ref()
                .filter(|_| kind == SaveKind::Own)
                .map(|file| file.canonical_path.clone()),
        };
        // 同じファイルへ同時に書き込むと古い内容が後に残るため、実行中の保存を待つ。
        if self
            .saves_in_flight
            .values()
            .any(|running| running.overlaps(&target))
        {
            self.entry_mut(document).queued_save = Some(save);
            return true;
        }

        // 無名バッファを初めて保存する場合は、本文の改行コードを引き継ぐ。
        let format = own.as_ref().map_or_else(
            || FileFormat {
                line_ending: self.documents[&document].line_ending(),
                ..FileFormat::default()
            },
            |file| file.format,
        );
        let fingerprint_of =
            |file: &FileMeta| file.existed_on_disk.then(|| file.fingerprint.clone());
        let expected = own
            .as_ref()
            .filter(|_| kind == SaveKind::Own)
            .and_then(fingerprint_of);
        let own_for_copy = own
            .as_ref()
            .filter(|_| kind == SaveKind::Copy)
            .map(|file| (file.path.clone(), fingerprint_of(file)));
        let others = if kind == SaveKind::Own {
            Vec::new()
        } else {
            self.documents
                .iter()
                .filter(|&(&id, _)| id != document)
                .filter_map(|(_, entry)| Some(entry.file.as_ref()?.canonical_path.clone()))
                .collect()
        };
        let selection = self.selection_of(document);
        let request = self.alloc_request_id();

        let entry = self.entry_mut(document);
        let node = entry.document.checkpoint(selection);
        let revision = entry.document.revision();
        let snapshot = entry.document.snapshot();
        let lsp = self.prepare_lsp_save(document, kind == SaveKind::Own, snapshot.clone(), format);

        let entry = self.entry_mut(document);
        entry.save = Some(InFlightSave {
            request,
            node,
            path: path.clone(),
            kind,
            lsp,
        });
        // 保存前のディスクを読んだ結果は反映せず、保存後に確認し直す。
        let reload = entry.reload.take();
        let check = entry.check.take();
        entry.pending_check |= reload.is_some() || check.is_some();

        self.saves_in_flight.insert(request, target);
        self.effects.push(WorkspaceEffect::SaveFile {
            request,
            document,
            revision,
            path,
            snapshot,
            format,
            expected,
            force: save.force,
            own: own_for_copy,
            others,
        });
        true
    }

    fn selection_of(&self, document: DocumentId) -> Selection {
        let view = if self.view().document_id() == document {
            self.active_view_id()
        } else {
            self.view_of(document).expect("a document has a view")
        };
        self.views[&view].selection()
    }

    /// 別の保存の完了を待っていた保存を始める。
    fn start_waiting_saves(&mut self) {
        for document in self.document_ids() {
            let entry = self.entry_mut(document);
            if entry.save.is_some() {
                continue;
            }
            let Some(save) = entry.queued_save.take() else {
                continue;
            };
            if !self.start_save(document, save) {
                self.abandon_pending_close(document);
            }
        }
    }

    /// `:e` / `:e!`。
    pub(super) fn reload(&mut self, force: bool) {
        let document = self.view().document_id();
        let entry = &self.documents[&document];
        let refusal = if entry.file.is_none() {
            "No file associated with buffer"
        } else if !force && entry.document.is_dirty() {
            "Unsaved changes exist (use :e! to discard and reload)"
        } else if entry.is_saving() {
            "Save in progress; reload after it finishes"
        } else {
            self.request_reload(document, force, false);
            return;
        };
        self.status_message = Some(refusal.to_string());
    }

    fn request_reload(&mut self, document: DocumentId, force: bool, after_check: bool) {
        let request = self.alloc_request_id();
        let entry = self.entry_mut(document);
        let Some(path) = entry.file.as_ref().map(|file| file.path.clone()) else {
            return;
        };
        let revision = entry.document.revision();
        entry.reload = Some(PendingReload {
            request,
            force,
            after_check,
        });
        entry.check = None;
        self.effects.push(WorkspaceEffect::ReloadFile {
            request,
            document,
            revision,
            path,
        });
    }

    /// Checks for external disk changes (called on window focus gain, ADR-0007).
    /// 別のアプリでの変更やブランチの切り替えを反映するため、Gitの状態も取得し直し（ADR-0031）、
    /// 開いているファイルツリーの一覧を読み直す（ADR-0033）。
    pub fn check_external_changes(&mut self) {
        self.check_disk_changes();
        self.refresh_file_tree();
    }

    /// 開いている文書、Gitの状態、Grepの結果を、ディスクの現在の内容に合わせる。
    pub(super) fn check_disk_changes(&mut self) {
        for document in self.document_ids() {
            self.check_document(document);
        }
        self.refresh_git_status();
        // 開いていないファイルも変更されている可能性があるため、本文の変化を待たずに検索し直す。
        self.rerun_grep();
    }

    pub(super) fn check_document(&mut self, document: DocumentId) {
        let entry = &self.documents[&document];
        // 保存中と再読み込み中の確認結果は、どの時点のディスクを指すか決まらないため、
        // 完了後に確認する。
        if entry.is_saving() || entry.reload.is_some() {
            self.entry_mut(document).pending_check = true;
            return;
        }
        let Some(file) = &entry.file else {
            return;
        };
        let path = file.path.clone();
        let fingerprint = file.fingerprint.clone();
        let request = self.alloc_request_id();
        self.entry_mut(document).check = Some(request);
        self.effects.push(WorkspaceEffect::CheckExternalChange {
            request,
            document,
            path,
            fingerprint,
        });
    }

    /// 保存、再読み込み、IMEの変換中に保留した外部変更確認を、実行できる文書から始める。
    pub(super) fn start_pending_checks(&mut self) {
        for document in self.document_ids() {
            let entry = &self.documents[&document];
            if !entry.pending_check
                || entry.is_saving()
                || entry.reload.is_some()
                || self.is_composing(document)
            {
                continue;
            }
            self.entry_mut(document).pending_check = false;
            self.check_document(document);
        }
    }

    /// [`WorkspaceEffect`] の実行結果を反映する。古い要求の結果と、閉じた文書の結果は
    /// 反映しない。
    pub fn handle_event(&mut self, event: WorkspaceEvent) {
        match event {
            WorkspaceEvent::ConfigLoaded { request, result } => {
                self.on_config_loaded(request, result);
                // タブやディスクの状態は変わらない。
                return;
            }
            WorkspaceEvent::LspRootResolved {
                request,
                document,
                root,
            } => {
                self.on_lsp_root_resolved(request, document, root);
                return;
            }
            WorkspaceEvent::Lsp(event) => {
                self.on_lsp_event(event);
                return;
            }
            WorkspaceEvent::LspSyncDue { request, document } => {
                self.on_lsp_sync_due(request, document);
                return;
            }
            WorkspaceEvent::LspRequestTimedOut { request } => {
                self.on_lsp_request_timed_out(request);
                return;
            }
            WorkspaceEvent::SearchCompleted {
                request,
                document,
                revision,
                matches,
            } => {
                self.on_search_completed(request, document, revision, matches);
                // タブやディスクの状態は変わらない。
                return;
            }
            WorkspaceEvent::SubstituteMatchesFound {
                request,
                document,
                revision,
                result,
            } => self.on_substitute_matches_found(request, document, revision, result),
            WorkspaceEvent::SyntaxParsed {
                request,
                document,
                revision,
                language,
                tree,
            } => {
                self.on_syntax_parsed(request, document, revision, &language, tree);
                return;
            }
            WorkspaceEvent::DocumentFormatted {
                request,
                document,
                revision,
                result,
            } => self.on_document_formatted(request, document, revision, result),
            WorkspaceEvent::GitStatusLoaded { request, result } => {
                self.on_git_status_loaded(request, result);
                self.sync_file_tree_git_marks();
                return;
            }
            WorkspaceEvent::GitDiffLoaded { request, result } => {
                self.on_git_diff_loaded(request, result);
                return;
            }
            WorkspaceEvent::DirectoryLoaded {
                request,
                path,
                result,
            } => {
                self.on_directory_loaded(request, &path, result);
                return;
            }
            WorkspaceEvent::FileOperationFinished {
                request,
                operation,
                result,
            } => self.on_file_operation_finished(request, &operation, result),
            WorkspaceEvent::DocumentDiffLoaded {
                request,
                document,
                path,
                result,
            } => {
                self.on_document_diff_loaded(request, document, &path, result);
                return;
            }
            WorkspaceEvent::FilesListed { request, result } => {
                self.on_files_listed(request, result);
            }
            WorkspaceEvent::FilesFiltered { request, matches } => {
                self.on_files_filtered(request, matches);
            }
            WorkspaceEvent::ProjectGrepped { request, result } => {
                self.on_project_grepped(request, result);
            }
            WorkspaceEvent::FileLoaded {
                request,
                canonical_path,
                result,
            } => {
                self.on_file_loaded(request, canonical_path, result);
                self.keep_startup_config_notice();
            }
            WorkspaceEvent::FileReloaded {
                request,
                document,
                revision,
                result,
            } => self.on_file_reloaded(request, document, revision, result),
            WorkspaceEvent::ExternalChangeChecked {
                request,
                document,
                result,
            } => self.on_external_change_checked(request, document, result),
            WorkspaceEvent::FileSaved {
                request,
                document,
                revision,
                path,
                to_own_file,
                result,
                target_exists,
            } => {
                self.saves_in_flight.remove(&request);
                let saved = result.is_ok();
                if saved {
                    self.refresh_tree_for_saved_file(&path);
                }
                let save = self
                    .documents
                    .get_mut(&document)
                    .and_then(|entry| entry.save.take_if(|save| save.request == request));
                let written_by_open_document = save
                    .as_ref()
                    .is_some_and(|save| save.kind != SaveKind::Copy);
                match save {
                    Some(mut save) => {
                        // 別の表記で指定した保存先が、文書自身のファイルだった。
                        if to_own_file {
                            save.kind = SaveKind::Own;
                        }
                        self.on_file_saved(document, save, revision, result, target_exists);
                    }
                    None => self.on_closed_document_saved(&path, result),
                }
                self.start_waiting_saves();
                self.retry_pending_open(written_by_open_document);
                self.quit_if_all_saved();
                // 失敗した保存では変更一覧が変わらないため、Gitビューの表示中だけ取得する。
                if saved {
                    self.refresh_git_status();
                } else {
                    self.refresh_git_view();
                }
            }
        }
        // 再読み込みや整形で本文が変わった場合は、置換の確認をすぐに終える。
        self.discard_stale_substitution();
        // 読み込みや保存で、タブの追加・削除や名前の変更が起こる。
        self.refresh_buffer_picker();
        self.refresh_disk_status();
    }

    fn on_file_reloaded(
        &mut self,
        request: RequestId,
        document: DocumentId,
        revision: DocumentRevision,
        result: LoadResult,
    ) {
        let composing = self.is_composing(document);
        let Some(entry) = self.documents.get_mut(&document) else {
            return;
        };
        let Some(reload) = entry.reload.take_if(|reload| reload.request == request) else {
            return;
        };
        let (text, file) = match result {
            Ok(loaded) => loaded,
            Err(err) => {
                let deleted = matches!(&err, FileIoError::Io(err) if err.kind() == ErrorKind::NotFound)
                    && entry.file.as_ref().is_some_and(|file| file.existed_on_disk);
                if deleted || reload.after_check {
                    entry.disk = if deleted {
                        DiskState::Deleted
                    } else {
                        DiskState::Conflict
                    };
                    self.cancel_substitute_for(document);
                }
                self.cancel_goto(document);
                let message = format!("Reload failed: {err}");
                if reload.after_check {
                    self.report_unless_save_failed(document, &message);
                } else {
                    self.report(document, &message);
                }
                return;
            }
        };
        // `:e!` は要求した後の入力を、それ以外は未保存の入力すべてを残す。IMEの変換中の
        // 文字列も入力として扱う。
        let safe = !composing
            && if reload.force {
                entry.document.revision() == revision
            } else {
                !entry.document.is_dirty()
            };
        if safe {
            self.apply_reload(document, &text, file, reload.after_check);
            return;
        }
        if composing && !reload.force && !entry.document.is_dirty() {
            // 変換中の文字列は文書の外にあるため、変換が終わってから確認し直す。
            entry.pending_check = true;
            return;
        }
        let disk_changed = entry
            .file
            .as_ref()
            .is_none_or(|own| own.fingerprint.content_hash != file.fingerprint.content_hash);
        if disk_changed {
            entry.disk = DiskState::Conflict;
            self.cancel_substitute_for(document);
            self.report_disk_state(document);
        } else {
            self.report(document, "Reload canceled because the buffer was edited");
        }
        self.cancel_goto(document);
    }

    fn apply_reload(
        &mut self,
        document: DocumentId,
        text: &str,
        file: FileMeta,
        after_check: bool,
    ) {
        // 再読み込みで位置が変わる前に、移った後に利用者が操作していないかを確かめる。
        let goto = self.take_goto(document);
        let buffer = self.documents[&document].document.buffer();
        let positions: Vec<(ViewId, Point)> = self
            .views
            .iter()
            .filter(|(_, view)| view.document_id() == document)
            .map(|(&id, view)| (id, buffer.byte_to_point(view.selection().head)))
            .collect();
        let mode = self.vim.mode();
        let active_view = self.active_view_id();
        let path = file.path.clone();

        let entry = self
            .documents
            .get_mut(&document)
            .expect("the document is open");
        // 再読み込みは診断を破棄するため、描画し直せるように番号を進める。
        if entry.document.diagnostics().is_some() {
            self.lsp.diagnostics_revision += 1;
        }
        entry.document.reload_from_text(text);
        // 再読み込みした本文は、待たずに全体を解析し直す。
        entry.parse = None;
        entry.file = Some(file);
        entry.disk = DiskState::InSync;

        let buffer = entry.document.buffer();
        for (id, point) in positions {
            let view = self.views.get_mut(&id).expect("the view exists");
            let restored = buffer.point_to_byte(point);
            let typing = id == active_view && matches!(mode, VimMode::Insert | VimMode::Command);
            let head = if typing {
                buffer.clamp_to_grapheme_boundary(restored)
            } else {
                editor::clamp_normal_cursor(buffer, restored)
            };
            view.set_selection(Selection::cursor(head));
            view.clamp_scroll(buffer.line_count());
        }
        if let Some(goto) = goto {
            self.resume_goto(goto);
        }
        // Insert mode continues, so keep grouping what is typed into one undo unit.
        if mode == VimMode::Insert && self.view().document_id() == document {
            let selection = self.view().selection();
            self.entry_mut(document)
                .document
                .begin_transaction(selection);
        }
        // 解消した保存の中止の警告が残っていると、再読み込みの通知を表示できない。
        self.refresh_disk_status();
        self.request_document_diff(document);
        self.refresh_git_view();

        if after_check {
            // 非表示タブの自動の再読み込みは、表示中の作業を妨げないように通知しない。
            if document == self.view().document_id() {
                // 先に届いた他のタブの通知を、この結果で消さない。
                self.show_disk_message(Some("Reloaded from disk"), None);
            }
        } else {
            self.report_unless_save_failed(document, &format!("Reloaded {}", path.display()));
        }
    }

    fn on_external_change_checked(
        &mut self,
        request: RequestId,
        document: DocumentId,
        result: Result<ExternalChange, FileIoError>,
    ) {
        let Some(entry) = self.documents.get_mut(&document) else {
            return;
        };
        if entry.check.take_if(|check| *check == request).is_none() {
            return;
        }
        let checked = result.is_ok();
        match result {
            Ok(ExternalChange::Unchanged) => entry.disk = DiskState::InSync,
            Ok(ExternalChange::MetadataOnly(fingerprint)) => {
                if let Some(file) = &mut entry.file {
                    file.fingerprint = fingerprint;
                    file.existed_on_disk = true;
                }
                entry.disk = DiskState::InSync;
            }
            Ok(ExternalChange::ContentChanged(_)) => {
                let dirty = entry.document.is_dirty();
                self.cancel_substitute_for(document);
                if dirty {
                    self.entry_mut(document).disk = DiskState::Conflict;
                    self.report_disk_state(document);
                } else {
                    self.request_reload(document, false, true);
                }
            }
            Ok(ExternalChange::Missing) => {
                if entry.file.as_ref().is_some_and(|file| file.existed_on_disk) {
                    entry.disk = DiskState::Deleted;
                    self.cancel_substitute_for(document);
                    self.report_disk_state(document);
                } else {
                    // このバッファがまだ作っていないファイルは、なくなれば食い違いもない。
                    entry.disk = DiskState::InSync;
                }
            }
            Err(err) => {
                self.report_unless_save_failed(document, &format!("External check failed: {err}"))
            }
        }
        // 再読み込みをしない結果では、移り直す本文がない。
        let entry = &self.documents[&document];
        let reloading = entry.reload.is_some();
        if !reloading && !entry.pending_check {
            self.cancel_goto(document);
        }
        // 古い本文にディスクの行差分を重ねないように、確認した後に取得する。再読み込みする
        // 場合は、反映した後に取得する。
        if checked && !reloading && document == self.view().document_id() {
            self.request_document_diff(document);
        }
    }

    /// `document` の外部の変更や削除を知らせる。表示中のタブの案内と、ほかのタブの通知は
    /// どちらも残す。
    fn report_disk_state(&mut self, document: DocumentId) {
        let hidden = document != self.view().document_id();
        self.show_disk_message(None, hidden.then_some(document));
    }

    /// アクティブな文書の外部の変更や削除について、選べる操作を表示する。
    pub(super) fn show_disk_guidance(&mut self) {
        if self.active_entry().disk != DiskState::InSync {
            self.show_disk_message(None, None);
        }
    }

    /// 非表示のタブの `document` が、外部で変更または削除されたことを知らせる文。
    fn disk_notice(&self, document: DocumentId) -> Option<String> {
        let kind = match self.documents.get(&document)?.disk {
            DiskState::InSync => return None,
            DiskState::Conflict => "Conflict",
            DiskState::Deleted => "Deleted on disk",
        };
        Some(format!(
            "{kind} in another tab: {}",
            self.title_of(document)
        ))
    }

    /// `prefix`、表示中のタブの案内、ほかのタブの通知を並べた文。
    fn disk_message(&self, prefix: Option<&str>, about: Option<DocumentId>) -> Option<String> {
        let active = self.view().document_id();
        let guidance = match self.active_entry().disk {
            DiskState::InSync => None,
            DiskState::Conflict => Some(CHANGED_ON_DISK),
            DiskState::Deleted => Some(DELETED_ON_DISK),
        };
        let other = about
            .into_iter()
            .chain(self.document_ids())
            .filter(|&document| document != active)
            .find_map(|document| self.disk_notice(document));
        let parts: Vec<&str> = [prefix, guidance, other.as_deref()]
            .into_iter()
            .flatten()
            .collect();
        (!parts.is_empty()).then(|| parts.join(". "))
    }

    fn show_disk_message(&mut self, prefix: Option<&'static str>, about: Option<DocumentId>) {
        if self.showing_save_error {
            return;
        }
        if let Some(message) = self.disk_message(prefix, about) {
            self.status_message = Some(message);
            self.track_disk_status(DiskStatusKind::Notice { prefix, about });
        }
    }

    /// 表示中のメッセージを、ディスクの状態が変わったときに作り直せるように覚える。
    pub(super) fn track_disk_status(&mut self, kind: DiskStatusKind) {
        self.disk_status = self
            .status_message
            .clone()
            .map(|message| DiskStatus { kind, message });
    }

    /// ディスクとの食い違いで `document` の保存を中止したことを知らせる文。食い違いが
    /// なければ `None`。
    fn save_aborted_message(&self, document: DocumentId) -> Option<&'static str> {
        // `:w!` や `:e!` は表示中のタブを対象にするため、ほかのタブは切り替えを案内する。
        let hidden = document != self.view().document_id();
        Some(match (self.documents.get(&document)?.disk, hidden) {
            (DiskState::InSync, _) => return None,
            (DiskState::Deleted, false) => "File deleted on disk; save aborted (:w! to recreate)",
            (DiskState::Deleted, true) => {
                "File deleted on disk; save aborted (switch to that tab, then :w! to recreate)"
            }
            (DiskState::Conflict, false) => {
                "File changed on disk; save aborted (:w! to overwrite, :e! to reload)"
            }
            (DiskState::Conflict, true) => {
                "File changed on disk; save aborted (switch to that tab to overwrite or reload)"
            }
        })
    }

    /// ディスクの状態が変わった後に、表示中の通知を現在の状態に合わせる。ほかのメッセージに
    /// 置き換わっていれば何もしない。
    fn refresh_disk_status(&mut self) {
        let Some(shown) = self.disk_status.take() else {
            return;
        };
        if self.status_message.as_deref() != Some(shown.message.as_str()) {
            return;
        }
        match shown.kind {
            DiskStatusKind::Notice { prefix, about } => {
                self.status_message = None;
                self.show_disk_message(prefix, about);
            }
            DiskStatusKind::SaveAborted(document) => match self.save_aborted_message(document) {
                Some(message) => {
                    self.report(document, message);
                    self.track_disk_status(shown.kind);
                }
                None => self.dismiss_resolved_warning(),
            },
            DiskStatusKind::Refused(document) => {
                let still_deleted = self
                    .documents
                    .get(&document)
                    .is_some_and(|entry| entry.disk == DiskState::Deleted);
                if still_deleted {
                    self.disk_status = Some(shown);
                } else {
                    self.dismiss_resolved_warning();
                }
            }
        }
    }

    /// 原因がなくなった警告を消し、その表示で隠れていた通知を出す。
    fn dismiss_resolved_warning(&mut self) {
        self.status_message = None;
        // 表示しているのは消す警告なので、残すべき保存の失敗はない。
        self.showing_save_error = false;
        self.show_disk_message(None, None);
    }

    /// 後から届いた確認や再読み込みの結果を表示する。保存の失敗を表示している場合は、
    /// その表示を残す。
    pub(super) fn report_unless_save_failed(&mut self, document: DocumentId, message: &str) {
        if !self.showing_save_error {
            self.report(document, message);
        }
    }

    fn on_file_saved(
        &mut self,
        document: DocumentId,
        save: InFlightSave,
        revision: DocumentRevision,
        result: Result<FileMeta, FileIoError>,
        target_exists: bool,
    ) {
        match result {
            Ok(file) => self.finish_save(document, &save, revision, file),
            Err(err) => {
                self.report_save_failure(document, &save, err, target_exists);
                // この保存を待っていた操作は、後続の保存が成功しても実行しない。
                self.abandon_pending_close(document);
            }
        }
        if let Some(queued) = self.entry_mut(document).queued_save.take() {
            if self.start_save(document, queued) {
                return;
            }
            self.abandon_pending_close(document);
        }
        self.close_saved_document(document);
    }

    /// タブを閉じた後に終わった保存。失敗した場合だけ知らせる。
    fn on_closed_document_saved(&mut self, path: &Path, result: Result<FileMeta, FileIoError>) {
        if let Err(err) = result {
            self.status_message = Some(format!("Save failed: {}: {err}", path.display()));
            self.showing_save_error = true;
            self.cancel_pending_quit();
        }
    }

    fn finish_save(
        &mut self,
        document: DocumentId,
        save: &InFlightSave,
        revision: DocumentRevision,
        file: FileMeta,
    ) {
        let written = format!("Written {}", save.path.display());
        let message = if save.kind == SaveKind::Copy {
            format!("{written} (still editing {})", self.label(document))
        } else {
            let entry = self
                .documents
                .get_mut(&document)
                .expect("the document is open");
            entry.document.mark_saved_at(save.node);
            // 別の表記で保存しても、文書のパスは変えない。
            entry.file = Some(match entry.file.take() {
                Some(own) => FileMeta {
                    path: own.path,
                    ..file
                },
                None => file,
            });
            // 無名バッファは、名前が付いた時点でインデント方式が決まる。
            if let Some(file) = &entry.file {
                entry.indent = self.settings.config().indent_for_path(&file.path);
            }
            entry.disk = DiskState::InSync;
            let message = if entry.document.revision() != revision && entry.document.is_dirty() {
                format!("{written} (newer changes are not saved)")
            } else {
                written
            };
            self.on_lsp_document_saved(document, &save.lsp);
            self.request_document_diff(document);
            message
        };
        if save.kind == SaveKind::TakeName {
            self.attach_jumps(document);
        }
        if !self.showing_save_error {
            self.status_message = Some(message);
        }
    }

    fn report_save_failure(
        &mut self,
        document: DocumentId,
        save: &InFlightSave,
        err: FileIoError,
        target_exists: bool,
    ) {
        let message = match err {
            FileIoError::ExternalConflict if save.kind == SaveKind::Own => {
                return self.report_save_aborted(document, target_exists);
            }
            FileIoError::ExternalConflict => {
                format!("{} exists (add ! to overwrite)", save.path.display())
            }
            FileIoError::OpenElsewhere => {
                format!("{} is open in another tab", save.path.display())
            }
            err => format!("Save failed: {err}"),
        };
        self.report_save_error(document, &message);
    }

    /// 文書自身のファイルが、読み込んだ後に外部で変更または削除されていた。
    fn report_save_aborted(&mut self, document: DocumentId, target_exists: bool) {
        let entry = self.entry_mut(document);
        let existed = entry.file.as_ref().is_some_and(|file| file.existed_on_disk);
        entry.disk = if existed && !target_exists {
            DiskState::Deleted
        } else {
            DiskState::Conflict
        };
        self.cancel_substitute_for(document);
        if let Some(message) = self.save_aborted_message(document) {
            self.report_save_error(document, message);
            self.track_disk_status(DiskStatusKind::SaveAborted(document));
        }
    }

    fn report_save_error(&mut self, document: DocumentId, message: &str) {
        self.report(document, message);
        self.showing_save_error = true;
    }
}
