//! プロジェクト横断置換の条件の入力、全件走査、確認、適用（ADR-0058）。
//!
//! 走査の結果を受け取ると複数ファイルの編集の計画（ADR-0051）を作り、確認後に適用する。走査と
//! 計画の結果を待つ間と、プレビューの表示中は、すべてのキーを置換が受け取る。

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::Workspace;
use crate::command_history::SearchMode;
use crate::effect::{RequestId, WorkspaceEffect};
use crate::exclude::SearchExcludes;
use crate::multi_edit::{FileEdits, SourceEdits};
use crate::project_replace::{
    ProjectReplaceError, ReplacePreview, ReplacePreviewFile, ReplacePreviewId, ReplaceScan,
    ReplaceScanRequest, ScanDocument, ScannedFile,
};
use crate::regex_engine;
use crate::search::CaseSensitivity;
use crate::substitute::{SubstituteError, SubstituteSpec};
use crate::vim::{CommandLineKind, KeyCode, KeyEvent, VimMode, VimOutcome};
use crate::{DocumentId, DocumentRevision};

const CANCELED: &str = "Replace canceled, nothing changed";

#[derive(Debug, Default)]
pub(super) struct ProjectReplaceState {
    /// プロジェクトGrepから引き継いだ検索語と、正規表現の照合か。置換後の文字列の入力中だけ使う。
    input: Option<(String, bool)>,
    phase: Phase,
}

impl ProjectReplaceState {
    pub(super) fn discard_input(&mut self) {
        self.input = None;
    }
}

fn confirms_preview(code: KeyCode) -> bool {
    matches!(code, KeyCode::Char('y') | KeyCode::Enter)
}

/// ファイルのある文書の本文のバージョン。走査の後に変わった文書があれば、置き換えの漏れや
/// 位置のずれが起こる。
type Revisions = Vec<(DocumentId, DocumentRevision)>;

#[derive(Debug, Default)]
enum Phase {
    #[default]
    Idle,
    Scanning {
        request: RequestId,
        spec: SubstituteSpec,
        documents: Revisions,
        _cancel: CancelOnDrop,
    },
    /// 編集の計画の結果を待っている。
    Planning {
        request: RequestId,
        spec: SubstituteSpec,
        documents: Revisions,
        files: Vec<ScannedFile>,
    },
    Previewing {
        preview: ReplacePreview,
        documents: Revisions,
        /// プレビューで先頭に表示する行。
        scroll: usize,
        /// 直近の描画でプレビューに収まった行数。
        page: usize,
    },
}

/// 破棄すると走査を打ち切らせる。
#[derive(Debug)]
struct CancelOnDrop(Arc<AtomicBool>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

impl Workspace {
    /// 適用前の確認を待っているプロジェクト横断置換。
    pub fn replace_preview(&self) -> Option<&ReplacePreview> {
        match &self.project_replace.phase {
            Phase::Previewing { preview, .. } => Some(preview),
            _ => None,
        }
    }

    /// 走査中か、編集の計画中か、プレビューの表示中か。
    pub(super) fn is_project_replace_active(&self) -> bool {
        !matches!(self.project_replace.phase, Phase::Idle)
    }

    /// プロジェクトGrepから移って置換後の文字列を入力している場合の、検索語と正規表現の照合か。
    pub fn project_replacement_target(&self) -> Option<(&str, bool)> {
        let typing = self.vim.mode() == VimMode::Command
            && self.vim.command_line_kind() == CommandLineKind::ProjectReplacement;
        let (pattern, regex) = self.project_replace.input.as_ref().filter(|_| typing)?;
        Some((pattern, *regex))
    }

    /// プロジェクトGrepの `Ctrl+h`。検索語と正規表現の切り替えを引き継いで、置換後の文字列の
    /// 入力へ移る。検索語が空か、正規表現が誤っている場合は、ピッカーを開いたままにする。
    pub(super) fn start_replacement_input(&mut self) {
        let Some(picker) = &self.picker else {
            return;
        };
        let (pattern, regex) = (picker.query.clone(), picker.regex);
        let error = if pattern.is_empty() {
            Some("Type a search pattern before Ctrl+h".to_string())
        } else if regex {
            regex_engine::compile(&pattern, CaseSensitivity::Smart)
                .err()
                .map(|error| error.to_string())
        } else {
            None
        };
        if let Some(error) = error {
            self.report_attempt_failure(error);
            return;
        }
        self.close_picker();
        if !self.showing_save_error {
            self.clear_status();
        }
        self.command_composition = None;
        self.history.stop_browsing();
        self.search_mode = SearchMode::default();
        self.vim
            .enter_command_line(CommandLineKind::ProjectReplacement);
        self.project_replace.input = Some((pattern, regex));
    }

    /// `Ctrl+h` で移った置換後の文字列の確定。区切り文字はないため、入力をそのまま使う。
    pub(super) fn confirm_replacement_input(&mut self, replacement: String) {
        let Some((pattern, regex)) = self.project_replace.input.take() else {
            return;
        };
        self.start_project_replace(SubstituteSpec {
            pattern,
            replacement,
            global: true,
            confirm: false,
            case: CaseSensitivity::Smart,
            regex,
        });
    }

    /// `:replace`。
    pub(super) fn run_project_replace(&mut self, parsed: Result<SubstituteSpec, SubstituteError>) {
        match parsed {
            Ok(spec) => self.start_project_replace(spec),
            Err(error) => self.report_attempt_failure(error.to_string()),
        }
    }

    fn start_project_replace(&mut self, spec: SubstituteSpec) {
        self.abandon_project_replace();
        if self.multi_edit.is_applying() {
            self.report_failure("Another edit is being applied".to_string());
            return;
        }
        // 走査を始める前に分かる誤りは、すぐに知らせる。
        if spec.regex
            && let Err(error) = regex_engine::compile(&spec.pattern, spec.case)
        {
            self.report_replace_failure(&error.to_string());
            return;
        }
        // 一部の指定を無視して走査すると、除外するはずのファイルも置き換える。
        let config = self.config();
        if let Some(problem) = config
            .files
            .invalid
            .first()
            .or(config.search.invalid.first())
        {
            let reason = format!("invalid exclude setting in config: {problem}");
            self.report_replace_failure(&reason);
            return;
        }
        let excludes = SearchExcludes::new(config);
        let documents = self
            .document_ids()
            .into_iter()
            .filter_map(|id| {
                let entry = &self.documents[&id];
                let file = entry.file.as_ref()?;
                Some(ScanDocument {
                    id,
                    revision: entry.document.revision(),
                    canonical_path: file.canonical_path.clone(),
                    snapshot: entry.document.snapshot(),
                    format: file.format,
                })
            })
            .collect();
        let request = self.alloc_request_id();
        let cancel = Arc::new(AtomicBool::new(false));
        self.effects.push(WorkspaceEffect::ScanProjectReplace {
            request,
            job: ReplaceScanRequest {
                root: self.workspace_root(),
                spec: spec.clone(),
                documents,
                excludes,
            },
            cancel: cancel.clone(),
        });
        self.project_replace.phase = Phase::Scanning {
            request,
            spec,
            documents: self.file_revisions(),
            _cancel: CancelOnDrop(cancel),
        };
        self.report_replace("Searching for replacements (Esc to cancel)");
    }

    pub(super) fn on_project_replace_scanned(
        &mut self,
        request: RequestId,
        result: Result<ReplaceScan, ProjectReplaceError>,
    ) {
        if !matches!(self.project_replace.phase, Phase::Scanning { request: current, .. } if current == request)
        {
            return;
        }
        let Phase::Scanning {
            spec, documents, ..
        } = std::mem::take(&mut self.project_replace.phase)
        else {
            return;
        };
        let mut scan = match result {
            Ok(scan) => scan,
            Err(ProjectReplaceError::Canceled) => return,
            Err(error) => {
                self.report_replace_failure(&error.to_string());
                return;
            }
        };
        if documents != self.file_revisions() {
            self.report_replace_failure("buffers changed during the search");
            return;
        }
        if scan.files.is_empty() {
            let message = if scan.matched {
                "Nothing to change: the replacement equals every match".to_string()
            } else {
                format!("No matches for {}", spec.pattern)
            };
            self.report_attempt_failure(message);
            return;
        }
        let edits = scan
            .files
            .iter_mut()
            .map(|file| FileEdits {
                path: file.path.clone(),
                edits: SourceEdits::Bytes(std::mem::take(&mut file.edits)),
            })
            .collect();
        let root = self.workspace_root();
        if !self.plan_multi_file_edit(&root, edits) {
            return;
        }
        let Some(request) = self.multi_edit.plan_request() else {
            return;
        };
        self.project_replace.phase = Phase::Planning {
            request,
            spec,
            documents,
            files: scan.files,
        };
    }

    /// 編集の計画の結果を反映した後に呼ぶ。
    pub(super) fn on_project_replace_planned(&mut self, request: RequestId) {
        if !matches!(self.project_replace.phase, Phase::Planning { request: current, .. } if current == request)
        {
            return;
        }
        let Phase::Planning {
            spec,
            documents,
            files,
            ..
        } = std::mem::take(&mut self.project_replace.phase)
        else {
            return;
        };
        // 計画を作れなかった理由は、編集の計画の側で表示している。
        if self.multi_edit.plan_request() != Some(request) {
            return;
        }
        let Some((plan, planned)) = self.multi_edit.planned() else {
            return;
        };
        let sources = files
            .iter()
            .map(|file| (file.canonical_path.clone(), file.source))
            .collect();
        // 走査の後に変わったファイルは、走査で求めた位置に置き換えると内容が壊れる。
        if !plan.matches_sources(&sources) || documents != self.file_revisions() {
            self.cancel_multi_file_edit();
            self.report_replace_failure("files changed during the search");
            return;
        }
        let mut scanned: HashMap<_, _> = files
            .into_iter()
            .map(|file| (file.canonical_path.clone(), file))
            .collect();
        let preview = ReplacePreview {
            id: ReplacePreviewId(request.0),
            pattern: spec.pattern,
            replacement: spec.replacement,
            regex: spec.regex,
            warning: planned.warning(),
            files: planned
                .files
                .iter()
                .filter_map(|planned| {
                    let file = scanned.remove(&planned.path)?;
                    Some(ReplacePreviewFile {
                        label: file.label(),
                        changes: planned.changes,
                        open: planned.open,
                        samples: file.samples,
                    })
                })
                .collect(),
        };
        self.open_replace_preview(preview, documents);
    }

    fn open_replace_preview(&mut self, preview: ReplacePreview, documents: Revisions) {
        // 直前の入力先の未確定文字列と、入力途中の操作は持ち越さない（ADR-0010）。
        self.active_view_mut().clear_composition();
        self.cancel_command_line();
        self.vim.on_focus_lost();
        self.git.drop_pending();
        self.file_tree.drop_pending();
        self.cancel_substitute();
        self.dismiss_popup();
        if !self.showing_save_error {
            self.clear_status();
        }
        self.project_replace.phase = Phase::Previewing {
            preview,
            documents,
            scroll: 0,
            page: 0,
        };
    }

    /// キーを押し続けて繰り返し届いたキー。置換のプレビューを確定するキーは、表示の直前から
    /// 押し続けていても適用しないように無視する。ほかは [`Self::handle_key`] と同じ。
    pub fn handle_repeated_key(&mut self, key: KeyEvent) -> VimOutcome {
        if (self.replace_preview().is_some() || self.edit_review().is_some())
            && confirms_preview(key.code)
        {
            return VimOutcome::Consumed;
        }
        self.handle_key(key)
    }

    /// 走査中、計画中、プレビューの表示中のキー。
    pub(super) fn handle_project_replace_key(&mut self, key: KeyEvent) -> VimOutcome {
        let Phase::Previewing { preview, page, .. } = &self.project_replace.phase else {
            if key.code == KeyCode::Escape {
                self.cancel_project_replace();
            }
            return VimOutcome::Consumed;
        };
        let (id, half_page) = (preview.id, (page / 2).max(1) as isize);
        let ctrl = key.modifiers.ctrl;
        match key.code {
            KeyCode::Escape => {
                self.cancel_project_replace();
            }
            KeyCode::Char('n' | 'j') if ctrl => self.scroll_replace_preview(1),
            KeyCode::Char('p' | 'k') if ctrl => self.scroll_replace_preview(-1),
            KeyCode::Char('d') if ctrl => self.scroll_replace_preview(half_page),
            KeyCode::Char('u') if ctrl => self.scroll_replace_preview(-half_page),
            _ if ctrl || key.modifiers.meta => {}
            code if confirms_preview(code) => {
                self.apply_project_replace(id);
            }
            KeyCode::Char('n' | 'q') => {
                self.cancel_project_replace();
            }
            KeyCode::Char('j') | KeyCode::Down => self.scroll_replace_preview(1),
            KeyCode::Char('k') | KeyCode::Up => self.scroll_replace_preview(-1),
            _ => {}
        }
        VimOutcome::Consumed
    }

    /// プレビューを `delta` 行スクロールする。末尾を超える分は、描画のときに
    /// [`Self::fit_replace_preview`] が収める。
    pub fn scroll_replace_preview(&mut self, delta: isize) {
        if let Phase::Previewing { scroll, .. } = &mut self.project_replace.phase {
            *scroll = scroll.saturating_add_signed(delta);
        }
    }

    /// 全体が `rows` 行のプレビューを `visible` 行の領域に表示するときの、先頭の行。
    pub fn fit_replace_preview(&mut self, rows: usize, visible: usize) -> usize {
        let Phase::Previewing { scroll, page, .. } = &mut self.project_replace.phase else {
            return 0;
        };
        *page = visible;
        *scroll = (*scroll).min(rows.saturating_sub(visible));
        *scroll
    }

    /// `id` のプレビューで確認した計画を適用する。表示中のプレビューが `id` でない場合と、
    /// 確認の後に条件が変わった場合は適用せずに `false`。
    pub fn apply_project_replace(&mut self, id: ReplacePreviewId) -> bool {
        if self
            .replace_preview()
            .is_none_or(|preview| preview.id != id)
        {
            return false;
        }
        self.discard_stale_project_replace();
        if self.replace_preview().is_none() {
            return false;
        }
        self.project_replace.phase = Phase::Idle;
        self.apply_planned_multi_file_edit()
    }

    /// 走査中か確認中のプロジェクト横断置換を中止する。置き換えを始めた後は何もせず `false`。
    pub fn cancel_project_replace(&mut self) -> bool {
        let canceled = self.abandon_project_replace();
        if canceled {
            if !self.showing_save_error {
                self.clear_status();
            }
            self.report_replace(CANCELED);
        }
        canceled
    }

    /// 走査中か確認中の置換を、表示を変えずに破棄する。破棄するものがなければ `false`。
    pub(super) fn abandon_project_replace(&mut self) -> bool {
        let request = match std::mem::take(&mut self.project_replace.phase) {
            Phase::Idle => return false,
            Phase::Scanning { .. } => return true,
            Phase::Planning { request, .. } => request,
            Phase::Previewing { preview, .. } => RequestId(preview.id.0),
        };
        if self.multi_edit.plan_request() == Some(request) {
            self.cancel_multi_file_edit();
        }
        true
    }

    /// ほかの操作が編集の計画を置き換えた置換と、確認の後に文書が変わった置換を破棄する。
    pub(super) fn discard_stale_project_replace(&mut self) {
        let (request, documents) = match &self.project_replace.phase {
            Phase::Idle | Phase::Scanning { .. } => return,
            Phase::Planning { request, .. } => (*request, None),
            Phase::Previewing {
                preview, documents, ..
            } => (RequestId(preview.id.0), Some(documents)),
        };
        if self.multi_edit.plan_request() != Some(request) {
            self.project_replace.phase = Phase::Idle;
        } else if documents.is_some_and(|documents| *documents != self.file_revisions()) {
            self.abandon_project_replace();
            self.report_replace_failure("buffers changed");
        }
    }

    fn file_revisions(&self) -> Revisions {
        let mut revisions: Revisions = self
            .documents
            .iter()
            .filter(|(_, entry)| entry.file.is_some())
            .map(|(&id, entry)| (id, entry.document.revision()))
            .collect();
        revisions.sort_by_key(|&(id, _)| id.0);
        revisions
    }

    /// 保存の失敗の表示中は、置換の経過や結果のメッセージで上書きしない。
    fn report_replace(&mut self, message: &str) {
        if !self.showing_save_error {
            self.status_message = Some(message.to_string());
        }
    }

    /// 置換を中止したことは、保存の失敗の表示中でも知らせる。
    fn report_replace_failure(&mut self, reason: &str) {
        self.report_attempt_failure(format!("{CANCELED}: {reason}"));
    }
}
