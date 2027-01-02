//! 複数ファイルの編集の計画と適用（ADR-0051）。
//!
//! 適用は次の順に進め、各段階の結果を受け取るたびに適用条件を確認する。
//!
//! 1. 開いていないファイルの置き換え後の内容を、一時ファイルへ書き出す。
//! 2. すべての対象がディスク上で変わっておらず、別の表記で開かれてもいないことを確かめる。
//! 3. 開いている文書を編集し、開いていないファイルを置き換える。
//!
//! 1の前から置き換えを終えるまで、開いていないファイルは保存先と同じように予約し、その
//! ファイルを開く操作と保存を待たせる。

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::files::SaveTarget;
use super::lifecycle::QUIT_CANCELED;
use super::lsp_request::Origin;
use super::{DiskState, PaneFocus, Workspace};
use crate::editor::clamp_normal_cursor;
use crate::effect::{RequestId, WorkspaceEffect};
use crate::file_io::FileMeta;
use crate::history::TextEdit;
use crate::multi_edit::{
    FailedFile, FileEdits, MultiFileEditError, MultiFileEditOutcome, MultiFileEditPlan,
    MultiFileEditPreview, MultiFileEditReport, OpenDocument, PlanInput, PlanRequest, PlannedTarget,
    Requester, ServerCopy, ServerEdit, StagedEdit,
};
use crate::selection::Selection;
use crate::vim::{KeyCode, KeyEvent, VimMode, VimOutcome};
use crate::{DocumentId, ViewId};

/// 同時に扱う編集は1件だけ。
#[derive(Debug, Default)]
pub(super) struct MultiFileEditState {
    phase: Phase,
    /// 直前の要求の結末。次の要求で消す。
    outcome: Option<MultiFileEditOutcome>,
    /// 一時ファイルの削除を終えていない要求。準備中に破棄した要求は、結果が届くまで含む。
    cleanups: HashSet<RequestId>,
    /// 計画ができたら確認画面を開く要求（ADR-0056）。適用か取り消しで消す。
    review: Option<Review>,
    /// 直前の要求が言語サーバーの置き換えの場合の要求元。適用を終えるまで確かめる。
    requester: Option<Requester>,
}

#[derive(Debug)]
struct Review {
    title: String,
    /// 確認を要求した時点の表示。
    origin: Origin,
    /// 選択中のファイルの行。
    selected: usize,
}

/// 適用の確認を待っている編集の表示内容。
#[derive(Debug, Clone, Copy)]
pub struct EditReview<'a> {
    /// 編集を指示した操作の名前。
    pub title: &'a str,
    /// ファイルのパスを相対表示する基準のディレクトリ。
    pub root: &'a Path,
    pub preview: &'a MultiFileEditPreview,
    /// 選択中のファイルの行。
    pub selected: usize,
}

impl MultiFileEditState {
    /// 開いていないファイルを置き換えているか。
    pub(super) fn is_replacing(&self) -> bool {
        matches!(self.phase, Phase::Committing { .. })
    }

    /// 途中で終了すると、一時ファイルが残るか。
    pub(super) fn is_cleaning_up(&self) -> bool {
        !self.cleanups.is_empty()
    }

    /// 適用を始めた編集があるか。この間は、新しい計画を受け付けない。
    pub(super) fn is_applying(&self) -> bool {
        matches!(
            self.phase,
            Phase::Staging { .. } | Phase::Verifying { .. } | Phase::Committing { .. }
        )
    }

    /// 作成中か、適用を待っている計画の要求。別の要求が計画を置き換えたかを判定する。
    pub(super) fn plan_request(&self) -> Option<RequestId> {
        match self.phase {
            Phase::Planning(request) | Phase::Planned { request, .. } => Some(request),
            _ => None,
        }
    }

    /// 適用を待っている計画。
    pub(super) fn planned(&self) -> Option<(&MultiFileEditPlan, &MultiFileEditPreview)> {
        match &self.phase {
            Phase::Planned { plan, preview, .. } => Some((plan, preview)),
            _ => None,
        }
    }
}

#[derive(Debug, Default)]
enum Phase {
    #[default]
    Idle,
    Planning(RequestId),
    /// 利用者の確認を待っている。
    Planned {
        /// 計画を作った要求。
        request: RequestId,
        plan: Arc<MultiFileEditPlan>,
        preview: MultiFileEditPreview,
    },
    Staging {
        request: RequestId,
        plan: Arc<MultiFileEditPlan>,
        reservations: Vec<RequestId>,
    },
    Verifying {
        request: RequestId,
        plan: Arc<MultiFileEditPlan>,
        reservations: Vec<RequestId>,
        staged: StagedEdit,
        /// 確かめる対象にした、開いている文書の解決した表記。
        open: Vec<PathBuf>,
    },
    Committing {
        request: RequestId,
        root: PathBuf,
        reservations: Vec<RequestId>,
        edited: Vec<PathBuf>,
        /// 開いている文書を編集するために、予約していた終了を取り消した。
        quit_canceled: bool,
    },
}

impl Workspace {
    /// `files` の編集の計画を作る。`root` の外のファイルを含む計画は中止する。呼び出し側は、
    /// 用途に合うルート（ワークスペースルートかLSPプロジェクトルート）を指定する（ADR-0017）。
    /// 相対パスは作業ディレクトリから解決する。
    ///
    /// 結果は [`Self::multi_file_edit_preview`] か [`Self::multi_file_edit_outcome`] で確かめる。
    /// 適用していない計画は置き換える。適用中は受け付けずに `false` を返す。
    pub fn plan_multi_file_edit(&mut self, root: &Path, files: Vec<FileEdits>) -> bool {
        self.request_plan(root, files, None)
    }

    /// `server` は、置き換えが言語サーバーの返した内容の場合の前提（ADR-0056）。
    fn request_plan(
        &mut self,
        root: &Path,
        files: Vec<FileEdits>,
        server: Option<ServerEdit>,
    ) -> bool {
        if self.multi_edit.is_applying() {
            self.report_failure("Another edit is being applied".to_string());
            return false;
        }
        let files = files
            .into_iter()
            .map(|file| PlanInput {
                path: self.resolve_path(&file.path),
                spelling: file.path.into_os_string(),
                edits: file.edits,
            })
            .collect();
        let open = self
            .document_ids()
            .into_iter()
            .filter_map(|id| {
                let entry = &self.documents[&id];
                Some(OpenDocument {
                    id,
                    revision: entry.document.revision(),
                    file: entry.file.clone()?,
                    snapshot: entry.document.snapshot(),
                })
            })
            .collect();
        let request = self.alloc_request_id();
        self.multi_edit.phase = Phase::Planning(request);
        self.multi_edit.outcome = None;
        self.multi_edit.review = None;
        self.multi_edit.requester = server.as_ref().and_then(|server| server.requester.clone());
        let root = self.resolve_path(root);
        self.effects.push(WorkspaceEffect::PlanMultiFileEdit {
            request,
            job: PlanRequest {
                root,
                files,
                open,
                server,
            },
        });
        true
    }

    /// [`Self::plan_multi_file_edit`] の計画ができたら、`title` の操作の確認画面を開く。
    /// 確認画面では `y` か `Enter` で適用し、`n` か `Esc` で取り消す。`server` は、言語サーバーが
    /// 返した置き換えの前提。
    pub(super) fn review_multi_file_edit(
        &mut self,
        title: String,
        root: &Path,
        files: Vec<FileEdits>,
        server: Option<ServerEdit>,
    ) {
        let origin = self.origin();
        if self.request_plan(root, files, server) {
            self.multi_edit.review = Some(Review {
                title,
                origin,
                selected: 0,
            });
        }
    }

    /// 開いている確認画面の内容。
    pub fn edit_review(&self) -> Option<EditReview<'_>> {
        let review = self.multi_edit.review.as_ref()?;
        match &self.multi_edit.phase {
            Phase::Planned { plan, preview, .. } => Some(EditReview {
                title: &review.title,
                root: &plan.root,
                preview,
                selected: review.selected,
            }),
            _ => None,
        }
    }

    pub(super) fn handle_edit_review_key(&mut self, key: KeyEvent) -> VimOutcome {
        let modifiers = key.modifiers;
        if modifiers.meta {
            return VimOutcome::Consumed;
        }
        match key.code {
            KeyCode::Enter => {
                self.apply_multi_file_edit();
            }
            KeyCode::Char('y') if !modifiers.ctrl => {
                self.apply_multi_file_edit();
            }
            KeyCode::Escape => self.cancel_multi_file_edit(),
            KeyCode::Char('n') if !modifiers.ctrl => self.cancel_multi_file_edit(),
            KeyCode::Down | KeyCode::Char('j') => self.move_edit_review_selection(1),
            KeyCode::Up | KeyCode::Char('k') => self.move_edit_review_selection(-1),
            KeyCode::Char('n') => self.move_edit_review_selection(1),
            KeyCode::Char('p') if modifiers.ctrl => self.move_edit_review_selection(-1),
            _ => {}
        }
        VimOutcome::Consumed
    }

    fn move_edit_review_selection(&mut self, offset: isize) {
        let Some(count) = self.edit_review().map(|review| review.preview.files.len()) else {
            return;
        };
        if let Some(review) = &mut self.multi_edit.review {
            review.selected = review
                .selected
                .saturating_add_signed(offset)
                .min(count.saturating_sub(1));
        }
    }

    /// 確認画面を開く要求があれば、取り消す。
    pub(super) fn close_edit_review(&mut self) {
        if self.multi_edit.review.is_some() {
            self.cancel_multi_file_edit();
        }
    }

    /// 確認画面を開いた後に、対象の表示かフォーカスが変わった場合と、要求元が適用できない状態に
    /// なった場合は閉じる。
    pub(super) fn discard_stale_edit_review(&mut self) {
        let Some(EditReview { title, root, .. }) = self.edit_review() else {
            return;
        };
        let Some(review) = &self.multi_edit.review else {
            return;
        };
        let message = match self.check_requester() {
            Err(error) => format!(
                "{title} canceled, nothing changed: {}",
                described(&error, root)
            ),
            Ok(())
                if self.shows(review.origin)
                    && self.pane_focus == PaneFocus::Editor
                    && self.vim.mode() == VimMode::Normal =>
            {
                return;
            }
            Ok(()) => format!("{title} canceled, nothing changed"),
        };
        self.cancel_multi_file_edit();
        self.report_lsp_request(message);
    }

    /// 適用を待っている計画の内容。
    pub fn multi_file_edit_preview(&self) -> Option<&MultiFileEditPreview> {
        match &self.multi_edit.phase {
            Phase::Planned { preview, .. } => Some(preview),
            _ => None,
        }
    }

    /// 直前の要求を中止した理由か、適用の結果。
    pub fn multi_file_edit_outcome(&self) -> Option<&MultiFileEditOutcome> {
        self.multi_edit.outcome.as_ref()
    }

    /// 確認した計画の適用を始める。計画がない場合と、適用条件を満たさずに中止した場合は
    /// `false`。プロジェクト横断置換のプレビューの表示中は何もせず `false`。その計画は
    /// [`Self::apply_project_replace`] で識別子を照合して適用する。
    pub fn apply_multi_file_edit(&mut self) -> bool {
        self.replace_preview().is_none() && self.apply_planned_multi_file_edit()
    }

    pub(super) fn apply_planned_multi_file_edit(&mut self) -> bool {
        let plan = match std::mem::take(&mut self.multi_edit.phase) {
            Phase::Planned { plan, .. } => plan,
            other => {
                self.multi_edit.phase = other;
                return false;
            }
        };
        self.multi_edit.review = None;
        let canceled = self.cancel_waiting_quit();
        if !self.showing_save_error {
            self.clear_status();
        }
        let applying = match self.check_multi_file_edit(&plan, &[]) {
            Ok(()) => {
                self.stage_multi_file_edit(plan);
                true
            }
            Err(error) => {
                self.cancel_multi_file_edit_with(error, &plan.root);
                false
            }
        };
        if canceled {
            self.report_canceled_quit();
        }
        applying
    }

    /// 文書とファイルを変更する前の編集を破棄する。置き換えを始めた後は何もしない。
    pub fn cancel_multi_file_edit(&mut self) {
        self.multi_edit.review = None;
        match std::mem::take(&mut self.multi_edit.phase) {
            // 一時ファイルは、準備の結果が届いてから削除する。
            Phase::Staging {
                request,
                reservations,
                ..
            } => {
                self.multi_edit.cleanups.insert(request);
                self.release_multi_file_reservations(reservations, false);
            }
            Phase::Verifying {
                reservations,
                staged,
                ..
            } => {
                self.discard_staged_edit(staged);
                self.release_multi_file_reservations(reservations, false);
            }
            committing @ Phase::Committing { .. } => self.multi_edit.phase = committing,
            Phase::Idle | Phase::Planning(_) | Phase::Planned { .. } => {}
        }
    }

    /// フォルダを切り替えたときに、以前のルートで作った適用前の計画を破棄する。置き換えを
    /// 始めた編集は最後まで実行する。
    pub(super) fn discard_unapplied_multi_file_edit(&mut self) {
        self.abandon_project_replace();
        let applying = match &self.multi_edit.phase {
            Phase::Idle | Phase::Committing { .. } => return,
            Phase::Planning(_) | Phase::Planned { .. } => false,
            Phase::Staging { .. } | Phase::Verifying { .. } => true,
        };
        self.cancel_multi_file_edit();
        let error = MultiFileEditError::ProjectChanged;
        if applying {
            // 利用者が適用を指示した編集は、中止したことを表示する。
            self.cancel_multi_file_edit_with(error, Path::new(""));
        } else {
            self.multi_edit.phase = Phase::Idle;
            self.multi_edit.outcome = Some(MultiFileEditOutcome::Canceled(error));
        }
    }

    fn stage_multi_file_edit(&mut self, plan: Arc<MultiFileEditPlan>) {
        let unopened: Vec<SaveTarget> = plan
            .files
            .iter()
            .filter(|file| matches!(file.target, PlannedTarget::Unopened { .. }))
            .map(|file| SaveTarget::reserved_for_edit(&file.path))
            .collect();
        let reservations = unopened
            .into_iter()
            .map(|target| {
                let id = self.alloc_request_id();
                self.saves_in_flight.insert(id, target);
                id
            })
            .collect();
        let request = self.alloc_request_id();
        self.effects.push(WorkspaceEffect::StageMultiFileEdit {
            request,
            plan: Arc::clone(&plan),
            requester: self.requester_file(),
        });
        self.multi_edit.phase = Phase::Staging {
            request,
            plan,
            reservations,
        };
    }

    fn discard_staged_edit(&mut self, staged: StagedEdit) {
        if staged.is_empty() {
            return;
        }
        let request = self.alloc_request_id();
        self.multi_edit.cleanups.insert(request);
        self.effects
            .push(WorkspaceEffect::DiscardStagedEdit { request, staged });
    }

    /// `plan` を適用できる状態かを確認する。`own` は、この編集の予約。
    fn check_multi_file_edit(
        &self,
        plan: &MultiFileEditPlan,
        own: &[RequestId],
    ) -> Result<(), MultiFileEditError> {
        // ファイルツリーの操作は、対象のパスを変更することがある。
        if !self.file_operations.is_empty() {
            return Err(MultiFileEditError::FileOperationInProgress);
        }
        self.check_requester()?;
        // ルートが変わり得る間は、置き換えを許可する範囲が定まらない。
        if let Some(requester) = &self.multi_edit.requester
            && self.is_resolving_root_again(requester.document)
        {
            return Err(MultiFileEditError::ServerChanged(requester.path.clone()));
        }
        // 保存中の要求元は、ディスクの内容が定まらない。確認画面は、保存しても閉じない。
        if let Some(requester) = &self.multi_edit.requester
            && self
                .documents
                .get(&requester.document)
                .is_some_and(|entry| entry.is_saving())
        {
            return Err(MultiFileEditError::Saving(requester.path.clone()));
        }
        // この編集の予約はファイルの数だけあるため、先に除いておく。
        let own: HashSet<&RequestId> = own.iter().collect();
        let saves: Vec<&SaveTarget> = self
            .saves_in_flight
            .iter()
            .filter(|(id, _)| !own.contains(id))
            .map(|(_, save)| save)
            .collect();
        for file in &plan.files {
            let path = &file.path;
            let reserved = saves.iter().any(|save| save.may_write(path, path));
            match &file.target {
                PlannedTarget::Open {
                    document,
                    revision,
                    file: planned,
                    ..
                } => {
                    let entry = self
                        .documents
                        .get(document)
                        .filter(|entry| {
                            entry.file.as_ref().is_some_and(|current| {
                                current.canonical_path == planned.canonical_path
                            })
                        })
                        .ok_or_else(|| MultiFileEditError::OpenStateChanged(path.clone()))?;
                    if reserved || entry.is_saving() {
                        return Err(MultiFileEditError::Saving(path.clone()));
                    }
                    if entry.document.revision() != *revision {
                        return Err(MultiFileEditError::DocumentChanged(path.clone()));
                    }
                    if entry.disk != DiskState::InSync || entry.reload.is_some() {
                        return Err(MultiFileEditError::ExternalChange(path.clone()));
                    }
                    if self.is_composing(*document) {
                        return Err(MultiFileEditError::Composing(path.clone()));
                    }
                }
                PlannedTarget::Unopened { .. } => {
                    if self.find_document(path).is_some() {
                        return Err(MultiFileEditError::OpenStateChanged(path.clone()));
                    }
                    if reserved {
                        return Err(MultiFileEditError::Saving(path.clone()));
                    }
                }
            }
        }
        Ok(())
    }

    /// 要求元のファイルについて、文書が現在認識しているディスクの内容。ディスクが変わって
    /// いないことは、ファイルを参照する側で確かめる。
    fn requester_file(&self) -> Option<Box<FileMeta>> {
        let requester = self.multi_edit.requester.as_ref()?;
        let file = self.documents.get(&requester.document)?.file.clone()?;
        Some(Box::new(file))
    }

    /// 言語サーバーの置き換えは、対象に含まない要求元の内容からも決まるため、要求元を確かめる。
    fn check_requester(&self) -> Result<(), MultiFileEditError> {
        let Some(requester) = &self.multi_edit.requester else {
            return Ok(());
        };
        let path = || requester.path.clone();
        let entry = self
            .documents
            .get(&requester.document)
            .filter(|entry| {
                entry
                    .file
                    .as_ref()
                    .is_some_and(|file| file.canonical_path == requester.path)
            })
            .ok_or_else(|| MultiFileEditError::OpenStateChanged(path()))?;
        // 再読み込みで本文が変わった場合も、理由はディスクの変更として知らせる。
        if entry.disk != DiskState::InSync || entry.reload.is_some() {
            return Err(MultiFileEditError::ExternalChange(path()));
        }
        if entry.document.revision() != requester.revision {
            return Err(MultiFileEditError::DocumentChanged(path()));
        }
        if !self.is_serving(requester.document, requester.server, requester.generation) {
            return Err(MultiFileEditError::ServerChanged(path()));
        }
        match self.server_copy(requester.server, requester.generation, requester.document) {
            ServerCopy::Unsaved => Err(MultiFileEditError::UnsavedChanges(path())),
            ServerCopy::Outdated => Err(MultiFileEditError::OutdatedServerText(path())),
            _ => Ok(()),
        }
    }

    pub(super) fn on_multi_file_edit_planned(
        &mut self,
        request: RequestId,
        root: PathBuf,
        result: Result<MultiFileEditPlan, MultiFileEditError>,
    ) {
        if !matches!(self.multi_edit.phase, Phase::Planning(current) if current == request) {
            return;
        }
        match result {
            Ok(plan) => {
                let preview = plan.preview();
                if let Some(review) = &self.multi_edit.review {
                    let interrupted = !self.is_idle() || !self.shows(review.origin);
                    let message = if preview.files.is_empty() {
                        Some(format!("{}: no changes", review.title))
                    } else {
                        interrupted.then(|| format!("{} canceled, nothing changed", review.title))
                    };
                    if let Some(message) = message {
                        self.multi_edit.review = None;
                        self.multi_edit.phase = Phase::Idle;
                        self.report_lsp_request(message);
                        return;
                    }
                }
                self.multi_edit.phase = Phase::Planned {
                    request,
                    plan: Arc::new(plan),
                    preview,
                };
            }
            Err(error) => {
                self.multi_edit.phase = Phase::Idle;
                match self.multi_edit.review.take() {
                    // 確認画面を開く前の中止は、指示した操作の名前で知らせる。
                    Some(review) => {
                        self.cancel_pending_closes();
                        self.report_lsp_request(format!(
                            "{} canceled, nothing changed: {}",
                            review.title,
                            described(&error, &root)
                        ));
                        self.multi_edit.outcome = Some(MultiFileEditOutcome::Canceled(error));
                    }
                    None => self.cancel_multi_file_edit_with(error, &root),
                }
            }
        }
    }

    pub(super) fn on_multi_file_edit_staged(
        &mut self,
        request: RequestId,
        result: Result<StagedEdit, MultiFileEditError>,
        leftover: Vec<FailedFile>,
    ) {
        let (plan, reservations) = match std::mem::take(&mut self.multi_edit.phase) {
            Phase::Staging {
                request: current,
                plan,
                reservations,
            } if current == request => (plan, reservations),
            other => {
                // 破棄した編集の一時ファイル。
                self.multi_edit.phase = other;
                self.multi_edit.cleanups.remove(&request);
                if let Ok(staged) = result {
                    self.discard_staged_edit(staged);
                }
                self.report_leftover(&leftover);
                return;
            }
        };
        // 準備の間に利用者が編集や保存を始めていることがあるため、もう一度確認する。
        let checked =
            result.and_then(
                |staged| match self.check_multi_file_edit(&plan, &reservations) {
                    Ok(()) => Ok(staged),
                    Err(error) => {
                        self.discard_staged_edit(staged);
                        Err(error)
                    }
                },
            );
        match checked {
            Ok(staged) => self.verify_multi_file_edit(plan, reservations, staged),
            Err(error) => {
                self.cancel_multi_file_edit_with(error, &plan.root);
                self.report_leftover(&leftover);
                self.release_multi_file_reservations(reservations, false);
            }
        }
    }

    /// 別の表記で開いているかはファイルを調べないと分からないため、開いている文書のパスを
    /// 渡して確かめる。
    fn verify_multi_file_edit(
        &mut self,
        plan: Arc<MultiFileEditPlan>,
        reservations: Vec<RequestId>,
        staged: StagedEdit,
    ) {
        let open: Vec<PathBuf> = self.open_canonical_paths().cloned().collect();
        let request = self.alloc_request_id();
        self.effects.push(WorkspaceEffect::VerifyMultiFileEdit {
            request,
            plan: Arc::clone(&plan),
            open: open.clone(),
            requester: self.requester_file(),
        });
        self.multi_edit.phase = Phase::Verifying {
            request,
            plan,
            reservations,
            staged,
            open,
        };
    }

    fn open_canonical_paths(&self) -> impl Iterator<Item = &PathBuf> {
        self.documents
            .values()
            .filter_map(|entry| Some(&entry.file.as_ref()?.canonical_path))
    }

    pub(super) fn on_multi_file_edit_verified(
        &mut self,
        request: RequestId,
        result: Result<(), MultiFileEditError>,
    ) {
        let (plan, reservations, mut staged, checked) =
            match std::mem::take(&mut self.multi_edit.phase) {
                Phase::Verifying {
                    request: current,
                    plan,
                    reservations,
                    staged,
                    open,
                } if current == request => (plan, reservations, staged, open),
                other => {
                    self.multi_edit.phase = other;
                    return;
                }
            };
        if let Err(error) = result.and_then(|()| self.check_multi_file_edit(&plan, &reservations)) {
            self.cancel_multi_file_edit_with(error, &plan.root);
            self.discard_staged_edit(staged);
            self.release_multi_file_reservations(reservations, false);
            return;
        }
        // 確かめている間に開いた文書が、対象を別の表記で開いていることがある。
        if self
            .open_canonical_paths()
            .any(|path| !checked.contains(path))
        {
            self.verify_multi_file_edit(plan, reservations, staged);
            return;
        }

        let open: Vec<_> = plan
            .files
            .iter()
            .filter_map(|file| match &file.target {
                PlannedTarget::Open {
                    document, edits, ..
                } => Some((*document, edits, &file.path)),
                PlannedTarget::Unopened { .. } => None,
            })
            .collect();
        // 予約した終了やタブを閉じる操作は、ここで増える未保存の変更を失うため取り消す。
        let quit_canceled = !open.is_empty() && self.cancel_pending_closes();
        let mut edited = Vec::with_capacity(open.len());
        for (document, edits, path) in open {
            self.apply_planned_edits(document, edits.clone());
            edited.push(path.clone());
        }

        if staged.is_empty() {
            let report = MultiFileEditReport {
                edited,
                ..MultiFileEditReport::default()
            };
            self.finish_multi_file_edit(report, &plan.root, quit_canceled);
            self.release_multi_file_reservations(reservations, false);
            return;
        }
        staged.require(self.requester_file());
        let request = self.alloc_request_id();
        self.effects
            .push(WorkspaceEffect::CommitMultiFileEdit { request, staged });
        self.multi_edit.phase = Phase::Committing {
            request,
            root: plan.root.clone(),
            reservations,
            edited,
            quit_canceled,
        };
    }

    pub(super) fn on_multi_file_edit_committed(
        &mut self,
        request: RequestId,
        mut report: MultiFileEditReport,
    ) {
        let (root, reservations, edited, quit_canceled) =
            match std::mem::take(&mut self.multi_edit.phase) {
                Phase::Committing {
                    request: current,
                    root,
                    reservations,
                    edited,
                    quit_canceled,
                } if current == request => (root, reservations, edited, quit_canceled),
                other => {
                    self.multi_edit.phase = other;
                    return;
                }
            };
        report.edited = edited;
        for path in &report.saved {
            self.refresh_tree_for_saved_file(path);
        }
        self.invalidate_cache_for_changed_files(report.saved.iter().map(PathBuf::as_path));
        // 予約の解放で `:wqa` の終了を判定するため、失敗を先に反映する。
        self.finish_multi_file_edit(report, &root, quit_canceled);
        self.release_multi_file_reservations(reservations, true);
        self.refresh_git_status();
        self.rerun_grep();
    }

    pub(super) fn on_staged_edit_discarded(
        &mut self,
        request: RequestId,
        leftover: Vec<FailedFile>,
    ) {
        self.multi_edit.cleanups.remove(&request);
        self.report_leftover(&leftover);
    }

    /// 削除できなかった一時ファイルを知らせる。
    fn report_leftover(&mut self, leftover: &[FailedFile]) {
        let Some(first) = leftover.first() else {
            return;
        };
        let mut message = format!(
            "Temporary file left: {}: {}",
            first.path.display(),
            first.message
        );
        if leftover.len() > 1 {
            message = format!("{message} (+{} more)", leftover.len() - 1);
        }
        self.report_failure(message);
        self.showing_save_error = true;
        self.cancel_pending_closes();
    }

    fn release_multi_file_reservations(&mut self, reservations: Vec<RequestId>, replaced: bool) {
        for id in reservations {
            self.saves_in_flight.remove(&id);
        }
        // 置き換える前に始めた読み込みは古い内容を返すことがあるため、読み直す。
        if replaced {
            self.retry_pending_open(false);
        }
        self.resume_after_released_save();
        self.quit_if_all_saved();
    }

    /// 開いている文書を、1回のUndoで戻せる編集にする。保存はしない。`edits` は開始順に並ぶ。
    fn apply_planned_edits(&mut self, document: DocumentId, edits: Vec<TextEdit>) {
        let active = self.active_view_id();
        let primary: ViewId = if self.view().document_id() == document {
            active
        } else {
            self.view_of(document).expect("a document has a view")
        };
        let selection = self.views[&primary].selection();
        // 入力中の文書では、入力と編集を別のUndoの単位にする。
        let inserting = self.vim.mode() == VimMode::Insert && primary == active;

        let entry = self.entry_mut(document);
        if inserting {
            entry.document.commit_transaction(selection);
        }
        entry.document.begin_transaction(selection);
        // 後ろから適用すると残りの置き換えの位置がずれず、同じ位置への挿入は指定した順に並ぶ。
        entry
            .document
            .apply_edits(edits.into_iter().rev(), selection, selection);
        let splices = entry.document.take_splices();

        let mut selection_after = selection;
        for id in self.views_of(document) {
            let buffer = self.documents[&document].document.buffer();
            let place = |at| {
                let at = splices.iter().fold(at, |at, splice| splice.offset(at));
                if inserting && id == primary {
                    buffer.clamp_to_grapheme_boundary(at)
                } else {
                    clamp_normal_cursor(buffer, at)
                }
            };
            let current = self.views[&id].selection();
            let mapped = Selection::new(place(current.anchor), place(current.head));
            let line_count = buffer.line_count();
            if id == primary {
                selection_after = mapped;
            }
            if id == active {
                let view = self.active_view_mut();
                view.set_selection(mapped);
                view.set_goal_column(None);
                view.clamp_scroll(line_count);
            } else {
                self.follow_edit(id, mapped, &splices);
            }
        }

        let entry = self.entry_mut(document);
        entry.document.commit_transaction(selection_after);
        if inserting {
            entry.document.begin_transaction(selection_after);
        }
        if document == self.view().document_id() {
            self.cancel_history_open();
            self.interrupt_external_open();
        }
    }

    fn cancel_multi_file_edit_with(&mut self, error: MultiFileEditError, root: &Path) {
        // 保存の完了後に終了するかタブを閉じると、中止したことを利用者が確認できない。
        self.cancel_pending_closes();
        let reason = described(&error, root);
        self.report_attempt_failure(format!("Edit canceled, nothing changed: {reason}"));
        self.showing_save_error = true;
        self.multi_edit.outcome = Some(MultiFileEditOutcome::Canceled(error));
    }

    fn finish_multi_file_edit(
        &mut self,
        report: MultiFileEditReport,
        root: &Path,
        quit_canceled: bool,
    ) {
        let mut message = report_message(&report, root);
        if quit_canceled {
            message = format!("{message}; {QUIT_CANCELED}");
        }
        if report.failed.is_some() {
            self.report_failure(message);
            self.showing_save_error = true;
            self.cancel_pending_closes();
        } else if !self.showing_save_error {
            self.status_message = Some(message);
        }
        self.multi_edit.outcome = Some(MultiFileEditOutcome::Applied(report));
    }
}

/// ステータスメッセージに表示する、中止した理由。
fn described(error: &MultiFileEditError, root: &Path) -> String {
    match error.path() {
        Some(path) => format!("{}: {}", shown(path, root), error.reason()),
        None => error.reason(),
    }
}

/// ステータスメッセージに表示するパス。
fn shown(path: &Path, root: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .display()
        .to_string()
}

fn report_message(report: &MultiFileEditReport, root: &Path) -> String {
    let Some(failed) = &report.failed else {
        let (saved, edited) = (report.saved.len(), report.edited.len());
        let files = if saved + edited == 1 { "file" } else { "files" };
        return format!(
            "Edited {} {files} ({saved} saved, {edited} unsaved)",
            saved + edited
        );
    };
    let list = |label: &str, paths: &[PathBuf]| {
        let names: Vec<String> = paths.iter().map(|path| shown(path, root)).collect();
        (!names.is_empty()).then(|| format!("{label} {} ({})", names.len(), names.join(", ")))
    };
    let parts = [
        list("saved", &report.saved),
        Some(format!(
            "failed 1 ({}: {})",
            shown(&failed.path, root),
            failed.message
        )),
        list("not saved", &report.not_saved),
        list("edited but unsaved", &report.edited),
        report.leftover.first().map(|left| {
            format!(
                "temporary files left {} ({}: {})",
                report.leftover.len(),
                shown(&left.path, root),
                left.message
            )
        }),
    ];
    format!(
        "Edit failed: {}",
        parts.into_iter().flatten().collect::<Vec<_>>().join("; ")
    )
}
