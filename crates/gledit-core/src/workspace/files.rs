//! 保存、再読み込み、外部変更確認（ADR-0007、ADR-0009、ADR-0049）。

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use super::format::{check_formatted, is_blank};
use super::lsp::LspSave;
use super::{DiskState, DocumentEntry, Workspace, absolute};
use crate::effect::{LoadResult, RequestId, WorkspaceEffect};
use crate::file_io::{ExternalChange, FileFormat, FileIoError, FileMeta};
use crate::file_operation::OpenPath;
use crate::formatter::FormatterSpec;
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
    /// `:wnf` などで、保存前の整形を省略する。
    skip_format: bool,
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

/// 実行中の保存。保存前に整形する場合は、整形を終えてから書き込みへ進む。どちらの段階でも、
/// 保存先は [`SaveTarget`] で予約する（ADR-0049）。
#[derive(Debug)]
pub(super) enum ActiveSave {
    Formatting(FormattingSave),
    Writing(InFlightSave),
}

impl ActiveSave {
    pub(super) fn path(&self) -> &Path {
        match self {
            Self::Formatting(save) => &save.path,
            Self::Writing(save) => &save.path,
        }
    }

    pub(super) fn kind(&self) -> SaveKind {
        match self {
            Self::Formatting(save) => save.kind,
            Self::Writing(save) => save.kind,
        }
    }

    /// 文書自身のファイルへ書き込んでいるか。
    pub(super) fn is_writing_own_file(&self) -> bool {
        matches!(self, Self::Writing(save) if save.kind == SaveKind::Own)
    }
}

/// 整形の結果を待っている保存。
#[derive(Debug)]
pub(super) struct FormattingSave {
    request: RequestId,
    path: PathBuf,
    kind: SaveKind,
    force: bool,
    /// 整形に渡した本文が空白だけだったか。
    blank_input: bool,
}

/// 書き込みの結果を待っている保存。
#[derive(Debug)]
pub(super) struct InFlightSave {
    request: RequestId,
    node: HistoryNodeId,
    path: PathBuf,
    kind: SaveKind,
    lsp: LspSave,
}

/// [`crate::effect::WorkspaceEvent::FileSaved`] の内容。
pub(super) struct FinishedSave {
    pub(super) request: RequestId,
    pub(super) document: DocumentId,
    pub(super) revision: DocumentRevision,
    pub(super) path: PathBuf,
    pub(super) to_own_file: bool,
    pub(super) result: Result<FileMeta, FileIoError>,
    pub(super) target_exists: bool,
}

/// 実行中の保存が書き込むファイル。タブを閉じた文書の保存も、終わるまで残る。
#[derive(Debug)]
pub(super) struct SaveTarget {
    path: PathBuf,
    /// 解決した表記。文書自身のファイルへの保存以外は、完了するまで分からない。
    canonical: Option<PathBuf>,
    /// 複数ファイルの編集の予約。解決先が確定していない保存は、同じファイルへ書き込むかも
    /// しれないため、解放まで待たせる。
    for_edit: bool,
}

impl SaveTarget {
    /// `own` は保存する文書自身のファイル。
    fn new(path: &Path, kind: SaveKind, own: Option<&FileMeta>) -> Self {
        Self {
            path: absolute(path),
            canonical: own
                .filter(|_| kind == SaveKind::Own)
                .map(|file| file.canonical_path.clone()),
            for_edit: false,
        }
    }

    /// 複数ファイルの編集が、解決済みの `path` を置き換えるまでの予約。保存と、そのファイルを
    /// 開く操作を待たせる。
    pub(super) fn reserved_for_edit(path: &Path) -> Self {
        Self {
            path: path.to_path_buf(),
            canonical: Some(path.to_path_buf()),
            for_edit: true,
        }
    }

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
        self.is(&other.path)
            || match other.canonical.as_deref() {
                Some(path) => self.is(path),
                None => self.for_edit,
            }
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

/// 保存を始める前のディスクを読んだ結果は反映せず、保存後に確認し直す。
fn defer_disk_reads(entry: &mut DocumentEntry) {
    let reload = entry.reload.take();
    let check = entry.check.take();
    entry.pending_check |= reload.is_some() || check.is_some();
}

impl Workspace {
    /// アクティブな文書を保存する（`Cmd+S`）。
    pub fn save(&mut self, force: bool) {
        let canceled = self.cancel_waiting_quit();
        self.clear_status();
        self.write_active(None, force, false);
        if canceled {
            self.report_canceled_quit();
        }
    }

    /// `:w [path]`。保存を始めるか予約できた場合は `true` を返す。
    pub(super) fn write_active(
        &mut self,
        path: Option<&str>,
        force: bool,
        skip_format: bool,
    ) -> bool {
        let path = path.map(|path| self.resolve_path(Path::new(path)));
        let document = self.view().document_id();
        let save = SaveRequest {
            path,
            force,
            skip_format,
        };
        self.request_save(document, save)
    }

    /// `:wa`。名前のない未保存バッファがある場合は、どの文書も保存しない。
    pub(super) fn write_all(&mut self, force: bool, skip_format: bool) -> bool {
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
                let save = SaveRequest {
                    path: None,
                    force,
                    skip_format,
                };
                accepted &= self.request_save(document, save);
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

    /// 保存を始めるか、同じファイルへの保存の完了を待つ場合は `true` を返す。保存できない場合は、
    /// 理由を表示して `false` を返す。
    fn start_save(&mut self, document: DocumentId, save: SaveRequest) -> bool {
        let Some((path, kind)) = self.resolve_save_destination(document, save.path()) else {
            return false;
        };
        let target = SaveTarget::new(&path, kind, self.documents[&document].file.as_ref());
        // 同じファイルへ同時に書き込むと古い内容が後に残るため、実行中の保存を待つ。
        if self
            .saves_in_flight
            .values()
            .any(|running| running.overlaps(&target))
        {
            self.entry_mut(document).queued_save = Some(save);
            return true;
        }
        match self.save_formatter(&path).filter(|_| !save.skip_format) {
            Some(formatter) => {
                self.dispatch_format(document, path, kind, target, save.force, formatter)
            }
            None => self.dispatch_save(document, path, kind, target, save.force),
        }
        true
    }

    /// `path` へ保存する前に実行するフォーマッタ。保存前に整形しない場合は `None`。言語は、
    /// 書き込むファイルの名前で決める。
    fn save_formatter(&self, path: &Path) -> Option<FormatterSpec> {
        let config = self.settings.config();
        config
            .format_on_save_for_path(path)
            .then(|| config.formatter_for_path(path))
            .flatten()
    }

    /// 保存先を予約して、書き込む前の整形を要求する。
    fn dispatch_format(
        &mut self,
        document: DocumentId,
        path: PathBuf,
        kind: SaveKind,
        target: SaveTarget,
        force: bool,
        formatter: FormatterSpec,
    ) {
        let request = self.alloc_request_id();
        let entry = self.entry_mut(document);
        // 手動の `:fmt` の結果を整形中に反映すると、本文が変わって保存を中止することになる。
        entry.format = None;
        let revision = entry.document.revision();
        let snapshot = entry.document.snapshot();
        let formatted_path = absolute(&path);
        entry.save = Some(ActiveSave::Formatting(FormattingSave {
            request,
            path,
            kind,
            force,
            blank_input: is_blank(&snapshot),
        }));
        defer_disk_reads(entry);

        self.saves_in_flight.insert(request, target);
        self.effects.push(WorkspaceEffect::FormatDocument {
            request,
            document,
            revision,
            snapshot,
            formatter,
            path: formatted_path,
            for_save: true,
        });
    }

    /// `request` の整形の結果を待っている保存を取り出す。
    pub(super) fn take_formatting_save(
        &mut self,
        document: DocumentId,
        request: RequestId,
    ) -> Option<FormattingSave> {
        let entry = self.documents.get_mut(&document)?;
        match entry.save.take()? {
            ActiveSave::Formatting(save) if save.request == request => Some(save),
            other => {
                entry.save = Some(other);
                None
            }
        }
    }

    /// `request` の書き込みの結果を待っている保存を取り出す。
    fn take_writing_save(
        &mut self,
        document: DocumentId,
        request: RequestId,
    ) -> Option<InFlightSave> {
        let entry = self.documents.get_mut(&document)?;
        match entry.save.take()? {
            ActiveSave::Writing(save) if save.request == request => Some(save),
            other => {
                entry.save = Some(other);
                None
            }
        }
    }

    /// 保存前の整形の結果を反映する。整形した本文を書き込み、整形できなければ本文を変更せずに
    /// 保存と予約した終了を中止する。
    pub(super) fn on_formatted_for_save(
        &mut self,
        document: DocumentId,
        save: FormattingSave,
        revision: DocumentRevision,
        result: Result<String, String>,
    ) {
        let target = self
            .saves_in_flight
            .remove(&save.request)
            .expect("a formatting save reserves its destination");
        let accepted = result.and_then(|formatted| {
            check_formatted(&formatted, save.blank_input)?;
            Ok(formatted)
        });
        match accepted {
            // 整形できない本文は、編集後でも整形し直さず、理由を知らせて中止する。
            Err(err) => {
                let message = format!("Save canceled: {err} (:wnf to save without formatting)");
                self.abort_formatting_save(document, &message);
            }
            // 変換中の文字列は文書の外にあるため、本文を変更すると差し込む位置がずれる。
            Ok(_) if self.is_composing(document) => {
                self.abort_formatting_save(document, "Save canceled while composing text");
            }
            Ok(_) if self.documents[&document].document.revision() != revision => {
                self.replace_stale_save(document, save);
            }
            Ok(formatted) => {
                self.apply_formatted(document, &formatted);
                self.follow_formatting(document, revision);
                self.dispatch_save(document, save.path, save.kind, target, save.force);
                return;
            }
        }
        self.resume_after_released_save();
    }

    /// 整形中に本文が変わった保存は書き込まない。後から指示された保存があれば、最新の本文で
    /// 実行する。
    fn replace_stale_save(&mut self, document: DocumentId, stale: FormattingSave) {
        let entry = self.entry_mut(document);
        let Some(mut queued) = entry.queued_save.take() else {
            let message = "Save canceled: the buffer changed while formatting";
            self.abort_formatting_save(document, message);
            return;
        };
        // 無名バッファに付ける予定の名前は引き継ぐ。強制上書きは、後の保存の指定に従う。
        if entry.file.is_none() && queued.path.is_none() {
            queued.path = Some(stale.path.clone());
        }
        let own = entry.file.as_ref().map(|file| &file.path);
        let destination = queued.path.as_ref().or(own);
        // 後の保存が別のファイルへ書き込む場合、古い保存先はどの保存でも書き込まれない。
        if destination.is_none_or(|path| absolute(path) != absolute(&stale.path)) {
            let message = format!(
                "Save to {} canceled: the buffer changed while formatting",
                stale.path.display()
            );
            // 警告を読む前に閉じないように、予定していた終了とタブを閉じる操作も取り消す。
            self.abandon_pending_close(document);
            self.report_save_error(document, &message);
        }
        self.start_queued_save(document, queued);
    }

    /// 整形できなかった保存と、その保存を待っていた保存と終了を取りやめる。
    fn abort_formatting_save(&mut self, document: DocumentId, message: &str) {
        self.entry_mut(document).queued_save = None;
        self.abandon_pending_close(document);
        self.report_save_error(document, message);
    }

    /// 整形中に閉じた文書は、整形した本文を書き込めないため保存を取りやめる。
    pub(super) fn cancel_save_of_closed_document(&mut self, save: FormattingSave) {
        self.saves_in_flight.remove(&save.request);
        self.cancel_pending_quit();
        self.status_message = Some(format!(
            "Save canceled: closed while formatting {}",
            save.path.display()
        ));
        self.showing_save_error = true;
        self.resume_after_released_save();
    }

    /// 書き込まずに保存先の予約を解放した後に、解放を待っていた保存とファイルを開く操作を進める。
    pub(super) fn resume_after_released_save(&mut self) {
        self.start_waiting_saves();
        self.keep_save_error_through_pending_open();
        self.retry_pending_open(true);
    }

    /// 保存要求の書き込み先を決める。保存できない場合は、理由を表示して `None` を返す。
    fn resolve_save_destination(
        &mut self,
        document: DocumentId,
        requested: Option<&Path>,
    ) -> Option<(PathBuf, SaveKind)> {
        let (path, kind) = match (requested, &self.documents[&document].file) {
            (None, Some(file)) => (file.path.clone(), SaveKind::Own),
            (None, None) => {
                // 名前を付ける保存が失敗した場合は、そのエラーの表示を残す。
                if !self.showing_save_error {
                    self.report_save_error(document, "No file name");
                }
                return None;
            }
            // 違う表記は指定どおりに書き込む。同じファイルを指すかは、保存の時点で解決して
            // 判断する。
            (Some(path), Some(file)) if absolute(path) == absolute(&file.path) => {
                (file.path.clone(), SaveKind::Own)
            }
            (Some(path), Some(_)) => (path.to_path_buf(), SaveKind::Copy),
            (Some(path), None) => (path.to_path_buf(), SaveKind::TakeName),
        };
        // 同じファイルを2つの文書が持つと、自分の編集どうしで競合する。
        if kind != SaveKind::Own
            && self
                .find_document(&path)
                .is_some_and(|other| other != document)
        {
            let message = format!("{} is open in another tab", path.display());
            self.report_save_error(document, &message);
            return None;
        }
        Some((path, kind))
    }

    /// 保存を実行する要求を出し、完了するまで `target` を予約する。
    fn dispatch_save(
        &mut self,
        document: DocumentId,
        path: PathBuf,
        kind: SaveKind,
        target: SaveTarget,
        force: bool,
    ) {
        let own = self.documents[&document].file.clone();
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
        entry.save = Some(ActiveSave::Writing(InFlightSave {
            request,
            node,
            path: path.clone(),
            kind,
            lsp,
        }));
        defer_disk_reads(entry);

        self.saves_in_flight.insert(request, target);
        self.effects.push(WorkspaceEffect::SaveFile {
            request,
            document,
            revision,
            path,
            snapshot,
            format,
            expected,
            force,
            own: own_for_copy,
            others,
        });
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
            self.start_queued_save(document, save);
        }
    }

    fn start_queued_save(&mut self, document: DocumentId, save: SaveRequest) -> bool {
        let started = self.start_save(document, save);
        if !started {
            self.abandon_pending_close(document);
        }
        started
    }

    /// 保存の結果を反映する。予約した保存先を解放してから結果を反映し、その後で完了を待っていた
    /// 保存、ファイルを開く操作、終了を再開する。
    pub(super) fn on_file_saved(&mut self, finished: FinishedSave) {
        let FinishedSave {
            request,
            document,
            revision,
            path,
            to_own_file,
            result,
            target_exists,
        } = finished;
        self.saves_in_flight.remove(&request);
        let saved = result.is_ok();
        if let Ok(file) = &result {
            self.refresh_tree_for_saved_file(&path);
            self.invalidate_cache_for_changed_files([path.as_path(), &file.canonical_path]);
        }
        let save = self.take_writing_save(document, request);
        let written_by_open_document = save
            .as_ref()
            .is_some_and(|save| save.kind != SaveKind::Copy);
        match save {
            Some(mut save) => {
                // 別の表記で指定した保存先が、文書自身のファイルだった。
                if to_own_file {
                    save.kind = SaveKind::Own;
                }
                self.on_open_document_saved(document, save, revision, result, target_exists);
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

    fn on_open_document_saved(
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
        self.start_next_save_or_close(document);
    }

    fn start_next_save_or_close(&mut self, document: DocumentId) {
        if let Some(queued) = self.entry_mut(document).queued_save.take()
            && self.start_queued_save(document, queued)
        {
            return;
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

    pub(super) fn on_file_reloaded(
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
        let canonical_path = file.canonical_path.clone();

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
        self.invalidate_cache_for_changed_files([path.as_path(), &canonical_path]);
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

    pub(super) fn on_external_change_checked(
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
    pub(super) fn refresh_disk_status(&mut self) {
        let Some(shown) = self.disk_status.take() else {
            return;
        };
        // 通知の後ろには、操作を中止した理由が並んでいることがある。通知だけを作り直す。
        let Some(reasons) = self
            .status_message
            .as_deref()
            .and_then(|status| status.strip_prefix(shown.message.as_str()))
        else {
            return;
        };
        let reasons = match reasons.strip_prefix("; ") {
            Some(reasons) => Some(reasons.to_string()),
            None if reasons.is_empty() => None,
            None => return,
        };
        // 通知の直後にある理由だけが、次のコマンドの入力で消すものか。
        let dismissible = self.attempt_failure.as_ref().is_some_and(|(failed, kept)| {
            self.status_message.as_ref() == Some(failed) && *kept == shown.message.len()
        });
        match shown.kind {
            DiskStatusKind::Notice { prefix, about } => {
                self.status_message = None;
                // 後ろの理由を保護していても、通知は作り直す。保護は理由を並べ直すときに戻す。
                self.showing_save_error = false;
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
                    return;
                }
                self.dismiss_resolved_warning();
            }
        }
        if let Some(reasons) = reasons {
            self.restore_reasons(reasons, dismissible);
        }
    }

    /// 作り直した通知の後ろに、操作を中止した理由を並べ直す。`dismissible` は、次のコマンドを
    /// 入力し始めたときに消す理由かどうか。
    fn restore_reasons(&mut self, reasons: String, dismissible: bool) {
        let notice = self.status_message.take();
        let kept = notice.as_ref().map_or(0, String::len);
        // 保存の失敗などの理由は、通知が残っていても、後から届くメッセージや操作で消さない。
        if !dismissible {
            self.showing_save_error = true;
        }
        self.status_message = Some(match notice {
            Some(notice) => format!("{notice}; {reasons}"),
            None => reasons,
        });
        if dismissible {
            self.attempt_failure = self.status_message.clone().map(|shown| (shown, kept));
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
}
