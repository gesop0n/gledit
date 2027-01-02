//! 複数の文書とビュー、タブ順、Vimの共有状態をまとめる（ADR-0008）。
//!
//! ファイルI/Oは実行せず、[`WorkspaceEffect`] として呼び出し側へ渡し、結果を
//! [`Workspace::handle_event`] で受け取る（ADR-0009）。

mod completion;
mod config;
mod diagnostics;
mod diagnostics_picker;
mod directory;
mod events;
mod file_tree;
mod files;
mod focus;
mod format;
mod format_diff;
mod git;
mod history_store;
mod ime;
mod jump;
mod lifecycle;
mod location;
mod lsp;
mod lsp_edit;
mod lsp_info;
mod lsp_request;
mod motion;
mod multi_edit;
mod open;
mod panes;
mod picker;
mod popup;
mod project_replace;
mod render;
mod search;
mod substitute;
mod symbols_picker;
mod syntax;
mod tabs;

#[cfg(test)]
mod bracket_tests;
#[cfg(test)]
mod clipboard_tests;
#[cfg(test)]
mod completion_tests;
#[cfg(test)]
mod config_tests;
#[cfg(test)]
mod definition_tests;
#[cfg(test)]
mod diagnostics_picker_tests;
#[cfg(test)]
mod diagnostics_tests;
#[cfg(test)]
mod directory_tests;
#[cfg(test)]
mod document_hunks_tests;
#[cfg(test)]
mod editing_shortcuts_tests;
#[cfg(test)]
mod editing_tests;
#[cfg(test)]
mod exclusion_tests;
#[cfg(test)]
mod external_open_tests;
#[cfg(test)]
mod file_tree_git_tests;
#[cfg(test)]
mod file_tree_tests;
#[cfg(test)]
mod focus_tests;
#[cfg(test)]
mod format_on_save_tests;
#[cfg(test)]
mod format_tests;
#[cfg(test)]
mod git_index_tests;
#[cfg(test)]
mod git_tests;
#[cfg(test)]
mod grep_tests;
#[cfg(test)]
mod history_persistence_tests;
#[cfg(test)]
mod history_tests;
#[cfg(test)]
mod hover_tests;
#[cfg(test)]
mod hunk_navigation_tests;
#[cfg(test)]
mod hunk_revert_tests;
#[cfg(test)]
mod indent_tests;
#[cfg(test)]
mod jump_tests;
#[cfg(test)]
mod lifecycle_tests;
#[cfg(test)]
mod location_tests;
#[cfg(test)]
mod lsp_edit_tests;
#[cfg(test)]
mod lsp_info_tests;
#[cfg(test)]
mod lsp_scope_tests;
#[cfg(test)]
mod lsp_sync_tests;
#[cfg(test)]
mod lsp_tests;
#[cfg(test)]
mod motion_tests;
#[cfg(test)]
mod multi_edit_tests;
#[cfg(test)]
mod pane_tests;
#[cfg(test)]
mod pending_keys_tests;
#[cfg(test)]
mod picker_tests;
#[cfg(test)]
mod project_replace_tests;
#[cfg(test)]
mod race_tests;
#[cfg(test)]
mod render_tests;
#[cfg(test)]
mod scroll_tests;
#[cfg(test)]
mod search_tests;
#[cfg(test)]
mod substitute_tests;
#[cfg(test)]
mod symbols_picker_tests;
#[cfg(test)]
mod syntax_tests;
#[cfg(test)]
mod tab_tests;
#[cfg(test)]
mod workspace_symbols_tests;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::command_history::{CommandHistory, HistoryStep, SearchMode};
use crate::composition::Composition;
use crate::config::Config;
use crate::editor::{Editor, clamp_normal_cursor};
use crate::effect::{LspRequestSlot, RequestId, WorkspaceEffect};
use crate::file_io::{FileFormat, FileMeta, LineEnding};
use crate::history::Splice;
use crate::indent::IndentStyle;
use crate::jump::{JumpDirection, JumpList};
use crate::language::{LanguageDefinition, LanguageRegistry};
use crate::lsp::LspRequestKind;
use crate::pair::Syntax;
use crate::pane::{PaneId, PaneTree};
use crate::project::ProjectScope;
use crate::register::Registers;
use crate::selection::Selection;
use crate::vim::{
    CommandLineKind, EditorCommand, ExCommand, KeyCode, KeyEvent, Motion, Operator, RegisterName,
    VimMode, VimOutcome, VimState,
};
use crate::{DisplayColumn, Document, DocumentId, EditorView, ViewId};

use completion::{CompletionInput, CompletionState};
use config::Settings;
use file_tree::FileTreeState;
use files::{ActiveSave, DiskStatus, PendingReload, SaveKind, SaveRequest, SaveTarget};
use git::{GitState, PendingRevert};
use history_store::HistoryStore;
use lifecycle::{CloseIntent, QUIT_CANCELED, Quit, QuitAfterSave};
use lsp::LspState;
use lsp_edit::LspEditState;
use lsp_request::PendingLspRequest;
use multi_edit::MultiFileEditState;
use open::{ExternalOpens, PendingGoto, PendingOpen};
use panes::Pane;
use picker::Picker;
use popup::PopupState;
use project_replace::ProjectReplaceState;
use render::ComposedLine;
use search::SearchState;
use substitute::SubstituteState;
use syntax::ParseRequest;

pub use completion::{CompletionMenu, CompletionRow};
pub use diagnostics::DiagnosticCounts;
pub use file_tree::{
    FILE_TREE_DEFAULT_WIDTH, FILE_TREE_INDENT, FILE_TREE_MARKER_COLUMNS, FILE_TREE_MIN_WIDTH,
    FILE_TREE_PADDING, FILE_TREE_WIDTH_STEP, FileTreeView,
};
pub use focus::{Focus, LocationPickerKind, Overlay, PaneFocus};
pub use git::{GitConfirmation, GitViewState};
pub use multi_edit::EditReview;
pub use picker::{FILE_LIMIT, PickerDiagnostic, PickerRow, PickerState};
pub use popup::{PopupKind, ReadOnlyPopup};
pub use substitute::SubstitutePrompt;

/// タブ一覧の表示に使う情報。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabSummary {
    pub view: ViewId,
    /// ファイル名。同じ名前のタブがある場合は、区別できる親ディレクトリを付ける。
    pub title: String,
    pub dirty: bool,
    /// ディスクの内容が、文書が最後に読み書きした内容と食い違う。削除された場合を含む。
    pub external_conflict: bool,
    pub deleted: bool,
    pub active: bool,
}

/// ディスクと、文書が最後に読み書きした内容との関係。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum DiskState {
    #[default]
    InSync,
    /// 外部で変更され、未保存の編集などのため自動で反映できない。
    Conflict,
    Deleted,
}

#[derive(Debug)]
struct DocumentEntry {
    document: Document,
    file: Option<FileMeta>,
    disk: DiskState,
    /// 実行中の保存（保存前の整形を含む）。1つの文書につき同時に1件だけにする（ADR-0009）。
    save: Option<ActiveSave>,
    /// `save` や、同じファイルへの別の保存を待っている保存。最後の1件だけを残す。
    queued_save: Option<SaveRequest>,
    close_after_save: Option<CloseIntent>,
    /// 最新の再読み込み要求。これより古い結果は破棄する。
    reload: Option<PendingReload>,
    /// 最新の外部変更確認。これより古い結果は破棄する。
    check: Option<RequestId>,
    /// 実行できなかった外部変更確認がある。
    pending_check: bool,
    /// ファイル名と設定で決まるインデント方式。
    indent: IndentStyle,
    /// ファイルがない文書の改行コード。
    unnamed_line_ending: LineEnding,
    /// 最新の `:fmt` の要求。これより古い結果は破棄する。
    format: Option<RequestId>,
    /// ファイル名で決まる構文ハイライトの言語。
    language: Option<Arc<LanguageDefinition>>,
    /// 最新の構文解析の要求。これより古い結果は破棄する。
    parse: Option<ParseRequest>,
    /// 最新の行差分の要求。これより古い結果は破棄する。
    diff_request: Option<RequestId>,
    /// 表示中の行差分を取得した時点の `HEAD` のコミット。
    diff_head: Option<String>,
    /// 応答を待っているハンクの差し戻し。これより古い結果は破棄する。
    revert: Option<PendingRevert>,
}

/// `file` の文書に使うインデント方式。
fn indent_for(config: &Config, file: Option<&FileMeta>) -> IndentStyle {
    file.map_or_else(
        || config.default_indent(),
        |file| config.indent_for_path(&file.path),
    )
}

impl DocumentEntry {
    fn new(mut document: Document, file: Option<FileMeta>, config: &Config) -> Self {
        document.track_splices();
        let indent = indent_for(config, file.as_ref());
        Self {
            document,
            file,
            disk: DiskState::InSync,
            save: None,
            queued_save: None,
            close_after_save: None,
            reload: None,
            check: None,
            pending_check: false,
            indent,
            unnamed_line_ending: LineEnding::default(),
            format: None,
            language: None,
            parse: None,
            diff_request: None,
            diff_head: None,
            revert: None,
        }
    }

    /// 現在の本文を保存する形式。ファイルがない文書では `None`。
    fn file_format(&self) -> Option<FileFormat> {
        let file = self.file.as_ref()?;
        Some(self.document.format_override().unwrap_or(file.format))
    }

    fn line_ending(&self) -> LineEnding {
        self.file_format()
            .map_or(self.unnamed_line_ending, |format| format.line_ending)
    }

    fn syntax(&self) -> Syntax {
        self.file
            .as_ref()
            .map_or_else(Syntax::default, |file| Syntax::for_path(&file.path))
    }

    /// 保存を実行中か、待っているか。
    fn is_saving(&self) -> bool {
        self.save.is_some() || self.queued_save.is_some()
    }

    /// 無名バッファが実行中または待っている保存で名前にするパス。
    fn name_being_taken(&self) -> Option<&Path> {
        match &self.save {
            Some(save) => (save.kind() == SaveKind::TakeName).then_some(save.path()),
            None => self.queued_save.as_ref().and_then(SaveRequest::path),
        }
    }
}

/// ファイルシステムを参照せずに絶対パスにする。
fn absolute(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

/// 開いている文書とビューの所有者。どの文書にも、それを表示するタブが1つ以上ある。どのビューも、
/// いずれか1つのペインのタブである。
#[derive(Debug)]
pub struct Workspace {
    documents: HashMap<DocumentId, DocumentEntry>,
    views: HashMap<ViewId, EditorView>,
    panes: HashMap<PaneId, Pane>,
    pane_tree: PaneTree,
    active_pane: PaneId,
    vim: VimState,
    registers: Registers,
    search: SearchState,
    substitute: SubstituteState,
    languages: Arc<LanguageRegistry>,
    settings: Settings,
    /// IME preedit of the command line. The document's preedit lives on [`EditorView`].
    command_composition: Option<Composition>,
    /// Exコマンドと検索の履歴（ADR-0046）。
    history: CommandHistory,
    /// 履歴ファイルの読み書き（ADR-0050）。
    history_store: HistoryStore,
    /// 検索欄に入力中の検索の条件。履歴から呼び出すと、その項目の条件になる。
    search_mode: SearchMode,
    pane_focus: PaneFocus,
    picker: Option<Picker>,
    git: GitState,
    file_tree: FileTreeState,
    lsp: LspState,
    /// コマンドラインで指定されたディレクトリ。
    working_directory: Option<PathBuf>,
    /// 起動引数で指定されたファイルの親ディレクトリ。
    launch_file_directory: Option<PathBuf>,
    initial_directory: Option<PathBuf>,
    status_message: Option<String>,
    /// 表示中の保存の失敗を、後から届く結果のメッセージで上書きしないために使う。
    showing_save_error: bool,
    /// 最後に表示した、何も変更せずに終えた操作の理由。表示した内容と、理由より前の部分の長さ。
    attempt_failure: Option<(String, usize)>,
    /// コマンドラインの入力を始めた時点で表示していた、保存の失敗。
    save_error_before_command: Option<String>,
    /// ディスクとの食い違いに関するメッセージを表示している場合の、その内容。
    disk_status: Option<DiskStatus>,
    quit: Quit,
    pending_open: Option<PendingOpen>,
    external_opens: ExternalOpens,
    pending_goto: Option<PendingGoto>,
    /// 応答を待っているLSPのリクエスト（ADR-0028、ADR-0052）。
    lsp_requests: BTreeMap<LspRequestSlot, PendingLspRequest>,
    /// ピッカーを開くか検索語が変わるたびに増える番号。古い検索語の応答を捨てる（ADR-0052）。
    picker_generation: u64,
    /// 表示中の読み取り専用ポップアップ（ADR-0032）。
    popup: Option<PopupState>,
    /// Insertモードの補完（ADR-0057）。
    completion: Option<CompletionState>,
    /// 応答で補完の候補を置き換えるたびに増える番号。
    completion_revision: u64,
    /// 実行中の保存。タブを閉じた文書の保存も、終わるまで残る。
    saves_in_flight: HashMap<RequestId, SaveTarget>,
    /// 実行中のファイル操作。
    file_operations: HashSet<RequestId>,
    /// 複数ファイルの編集の計画と適用（ADR-0051）。
    multi_edit: MultiFileEditState,
    /// プロジェクト横断置換（ADR-0058）。
    project_replace: ProjectReplaceState,
    /// 言語サーバーによるリネームとコードアクション（ADR-0056）。
    lsp_edit: LspEditState,
    /// `:wqa` の実行中だけ値を持つ。
    quit_after_save: Option<QuitAfterSave>,
    effects: Vec<WorkspaceEffect>,
    next_document_id: u64,
    next_view_id: u64,
    next_pane_id: u64,
    next_request_id: u64,
}

impl Default for Workspace {
    fn default() -> Self {
        Self::new()
    }
}

impl Workspace {
    /// 空の無名バッファを1つ持つ状態で作る。
    pub fn new() -> Self {
        Self::from_text("")
    }

    pub fn from_text(text: &str) -> Self {
        let document = DocumentId(1);
        let view = ViewId(1);
        let pane = PaneId(1);
        let settings = Settings::default();
        let mut entry =
            DocumentEntry::new(Document::from_text(document, text), None, settings.config());
        entry.unnamed_line_ending = LineEnding::detect(text);
        Self {
            documents: HashMap::from([(document, entry)]),
            views: HashMap::from([(view, EditorView::new(document))]),
            panes: HashMap::from([(pane, Pane::new(view, JumpList::default()))]),
            pane_tree: PaneTree::Leaf(pane),
            active_pane: pane,
            vim: VimState::new(),
            registers: Registers::default(),
            search: SearchState::default(),
            substitute: SubstituteState::default(),
            languages: LanguageRegistry::builtin(),
            settings,
            command_composition: None,
            history: CommandHistory::default(),
            history_store: HistoryStore::default(),
            search_mode: SearchMode::default(),
            pane_focus: PaneFocus::default(),
            picker: None,
            git: GitState::default(),
            file_tree: FileTreeState::default(),
            lsp: LspState::default(),
            working_directory: None,
            launch_file_directory: None,
            initial_directory: None,
            status_message: None,
            showing_save_error: false,
            attempt_failure: None,
            save_error_before_command: None,
            disk_status: None,
            quit: Quit::default(),
            pending_open: None,
            external_opens: ExternalOpens::default(),
            pending_goto: None,
            lsp_requests: BTreeMap::new(),
            picker_generation: 0,
            popup: None,
            completion: None,
            completion_revision: 0,
            saves_in_flight: HashMap::new(),
            file_operations: HashSet::new(),
            multi_edit: MultiFileEditState::default(),
            project_replace: ProjectReplaceState::default(),
            lsp_edit: LspEditState::default(),
            quit_after_save: None,
            effects: Vec::new(),
            next_document_id: 2,
            next_view_id: 2,
            next_pane_id: 2,
            next_request_id: 1,
        }
    }

    /// Creates an empty buffer for `gle <directory>`.
    pub fn new_in_directory(directory: &Path) -> Self {
        let mut workspace = Self::new();
        workspace.working_directory = Some(directory.to_path_buf());
        workspace.status_message = Some(format!("[Directory] {}", directory.display()));
        workspace
    }

    /// 用途別のプロジェクトルート（ADR-0017）。
    pub fn project_scope(&self) -> ProjectScope {
        ProjectScope {
            workspace_root: self.workspace_root(),
            git_root: self.git.repository().map(Path::to_path_buf),
        }
    }

    /// ファイル名検索などのルート。起動時に決まり、後から開くファイルでは変わらない
    /// （ADR-0011）。`gle <directory>` のディレクトリ、`gle <file>` のファイルの親、起動時の
    /// カレントディレクトリの順に選ぶ。
    fn workspace_root(&self) -> PathBuf {
        self.working_directory
            .as_deref()
            .map(absolute)
            .or_else(|| self.launch_file_directory.clone())
            .or_else(|| self.initial_directory.clone())
            .unwrap_or_else(|| PathBuf::from("."))
    }

    /// アクティブなタブの文書。
    pub fn document(&self) -> &Document {
        &self.active_entry().document
    }

    /// 開いている `document`。閉じた文書では `None`。
    pub fn document_by_id(&self, document: DocumentId) -> Option<&Document> {
        self.documents.get(&document).map(|entry| &entry.document)
    }

    /// アクティブなタブのビュー。
    pub fn view(&self) -> &EditorView {
        &self.views[&self.active_view_id()]
    }

    /// アクティブな文書のファイル情報。無名バッファでは `None`。
    pub fn file(&self) -> Option<&FileMeta> {
        self.active_entry().file.as_ref()
    }

    /// アクティブな文書を保存する形式。無名バッファでは `None`。ハンクを差し戻した後は、保存する
    /// まで [`FileMeta::format`] と異なる場合がある（ADR-0047）。
    pub fn file_format(&self) -> Option<FileFormat> {
        self.active_entry().file_format()
    }

    /// アクティブな文書で、ディスクの内容との食い違いを解消していないか。
    pub fn has_external_conflict(&self) -> bool {
        self.active_entry().disk != DiskState::InSync
    }

    /// アクティブな文書のファイルが、外部で削除されたか。
    pub fn is_deleted_on_disk(&self) -> bool {
        self.active_entry().disk == DiskState::Deleted
    }

    /// アクティブペインの、タブの並び順のビューID。
    pub fn tabs(&self) -> &[ViewId] {
        &self.pane().tabs
    }

    pub fn active_view_id(&self) -> ViewId {
        self.pane().active_view
    }

    pub fn view_by_id(&self, view: ViewId) -> Option<&EditorView> {
        self.views.get(&view)
    }

    /// アクティブペインのタブ一覧。
    pub fn tab_summaries(&self) -> Vec<TabSummary> {
        self.pane_tab_summaries(self.active_pane)
            .expect("the active pane exists")
    }

    pub fn vim(&self) -> &VimState {
        &self.vim
    }

    pub fn working_directory(&self) -> Option<&Path> {
        self.working_directory.as_deref()
    }

    pub fn status_message(&self) -> Option<&str> {
        self.status_message.as_deref()
    }

    /// アクティブな文書のタブの表示幅。
    pub fn tab_width(&self) -> usize {
        self.active_entry().indent.width()
    }

    /// `view` の文書のタブの表示幅。閉じたビューでは `None`。
    pub fn tab_width_for_view(&self, view: ViewId) -> Option<usize> {
        let document = self.views.get(&view)?.document_id();
        Some(self.documents[&document].indent.width())
    }

    /// 呼び出し側がプロセスを終了してよいか。強制終了でも、実行中の保存、ファイル操作、
    /// 一時ファイルの削除が終わるまでは `false` を返す。
    pub fn should_quit(&self) -> bool {
        match self.quit {
            Quit::No => false,
            Quit::AfterWrites => !self.is_writing(),
            Quit::Now => true,
        }
    }

    /// まだ呼び出し側へ渡していない外部処理を取り出す。入力や結果を反映するたびに呼ぶ。
    pub fn take_effects(&mut self) -> Vec<WorkspaceEffect> {
        // 前の読み込みがどの経路で終わっても、ここで次のファイルへ進む。
        self.start_external_open();
        // OSから開いたディレクトリなどでルートが変わった場合は、ここでツリーを作り直す。
        self.sync_file_tree();
        // IMEの変換の終了など、どの操作で条件がそろっても、ここで保留中の確認を始める。
        self.start_pending_checks();
        // 編集、再読み込み、タブの切り替えのどれで表示中の本文が変わっても、ここで検索し直す。
        self.refresh_search();
        // Grepの結果も、開いている文書の本文が変わればここで検索し直す。
        self.refresh_grep();
        // ワークスペースシンボルの検索も同じく検索し直し、IMEの変換で保留した分はここで始める。
        self.restart_stale_symbol_search();
        self.resume_held_symbol_search();
        // 同じく、本文や言語が変わった文書の解析をここで要求する。
        self.refresh_syntax();
        self.sync_language_servers();
        // 診断の受け取りや破棄、本文や開いている文書の変化を、診断の一覧へ反映する。
        self.refresh_diagnostics_picker();
        // 再読み込みや整形で本文が変わった文書のシンボルの一覧は閉じる。
        self.close_stale_symbol_picker();
        // 名前の入力欄と編集の確認画面も、対象の本文や表示が変われば閉じる。
        self.discard_stale_rename_input();
        self.discard_stale_code_actions();
        self.discard_stale_edit_review();
        // ピッカーを開く操作や、保存の完了でタブを閉じる処理の後も、確認を残さない。
        self.discard_stale_substitution();
        // プレビューの後に本文が変わるか、ほかの操作が編集の計画を置き換えた置換を閉じる。
        self.discard_stale_project_replace();
        // どの操作でカーソルが動いても、選んでいた検索の一致を忘れる。
        self.discard_left_search_match();
        // 保存の開始や再読み込みで対象の文書が変わった確認は、取り消す。
        self.discard_stale_index_confirmation();
        // クリックや再読み込みで本文かカーソルが変わった場合は、補完の候補を閉じる。
        self.dismiss_stale_completion();
        // キー以外の操作、読み込みの結果、サーバーの停止で条件が変わった場合も取り消す。
        self.cancel_stale_lsp_requests();
        // 取り消しの通知は、次の呼び出しまで持ち越さない。
        self.emit_lsp_commands();
        self.dismiss_stale_popup();
        self.forget_stale_diagnostic();
        if let Some(text) = self.registers.take_clipboard_write() {
            self.effects.push(WorkspaceEffect::WriteClipboard(text));
        }
        self.apply_format_overrides();
        std::mem::take(&mut self.effects)
    }

    /// 保存の要求は読み込んだファイルの形式で作るため、差し戻しで変わった形式に置き換える
    /// （ADR-0047）。保存の完了で読み込んだ形式が古くなっても、後続の保存に反映する。
    fn apply_format_overrides(&mut self) {
        for effect in &mut self.effects {
            if let WorkspaceEffect::SaveFile {
                document, format, ..
            } = effect
                && let Some(entry) = self.documents.get(document)
                && let Some(changed) = entry.document.format_override()
            {
                *format = changed;
            }
        }
    }

    /// システムクリップボードの現在の内容を渡す。起動時、ウィンドウがフォーカスを得たとき、
    /// 貼り付けるキー（`p`、`P`、`.`）を処理する前に呼ぶ。`Cmd+V` で読んだ内容も渡す。
    /// テキストがない場合は `None`。
    pub fn sync_system_clipboard(&mut self, text: Option<&str>) {
        self.registers.sync_clipboard(text);
    }

    /// Visualモードの選択範囲をコピーして、Normalモードへ戻る（`Cmd+C`）。選択がなければ
    /// 何もしない。
    pub fn copy_selection(&mut self) {
        if self.picker.is_some() || !self.vim.leave_visual() {
            return;
        }
        self.vim.on_focus_lost();
        let canceled = self.cancel_waiting_quit();
        self.execute_command(EditorCommand::ApplyVisualOperator {
            operator: Operator::Yank,
            register: RegisterName::Unnamed,
        });
        if canceled {
            self.report_canceled_quit();
        }
    }

    /// 文書が開いているか。呼び出し側が、閉じた文書の外部処理を取り消すために使う。
    pub fn is_open(&self, document: DocumentId) -> bool {
        self.documents.contains_key(&document)
    }

    /// ウィンドウがフォーカスを失ったときに呼ぶ。入力途中のキー列と、Gitの `s` / `u` の確認を
    /// 破棄し、オーバーレイ、Gitビュー、Insertモード、ファイルツリーの削除の確認は保つ。
    pub fn on_focus_lost(&mut self) {
        self.vim.on_focus_lost();
        self.git.drop_pending();
        self.file_tree.drop_pending_keys();
    }

    /// キー入力を受け取るペインの、入力途中のキー列の表示（例: `2d`、`Space h`、`Ctrl+w`）。
    /// 入力途中でない場合と、ピッカー、置換の確認、コマンドライン、ファイルの削除の確認が
    /// キー入力を受け取る間は `None`。
    pub fn pending_keys(&self) -> Option<String> {
        match self.active_focus() {
            Focus::Overlay(_) | Focus::ConfirmSubstitute | Focus::CommandLine => None,
            Focus::Pane(PaneFocus::Editor) => self.vim.pending_keys(),
            Focus::Pane(PaneFocus::GitChanges | PaneFocus::DiffView) => {
                self.git.pending_keys().map(str::to_string)
            }
            Focus::Pane(PaneFocus::FileTree) => self.file_tree.pending_keys().map(str::to_string),
        }
    }

    /// Scrolls the viewport without moving the cursor (ADR-0006).
    pub fn scroll_by_lines(&mut self, delta: isize) {
        self.scroll_view_by_lines(self.active_view_id(), delta);
    }

    /// カーソルを動かさずに本文を横へスクロールする（ADR-0006）。右へは、表示中の
    /// `viewport_lines` 行のうち最も長い行の行末までしか進まない。`viewport_columns` は本文に
    /// 収まる表示列数。
    pub fn scroll_horizontally_by(
        &mut self,
        delta_columns: isize,
        viewport_lines: usize,
        viewport_columns: usize,
    ) {
        self.scroll_view_by_columns(
            self.active_view_id(),
            delta_columns,
            viewport_lines,
            viewport_columns,
        );
    }

    /// `view` の表示位置だけを縦へスクロールする。フォーカスとカーソルは変えない（ADR-0006、
    /// ADR-0023）。閉じたビューでは何もしない。
    pub fn scroll_view_by_lines(&mut self, view: ViewId, delta: isize) {
        let Some(document) = self.views.get(&view).map(EditorView::document_id) else {
            return;
        };
        let line_count = self.documents[&document].document.buffer().line_count();
        self.scroll_view(view, |view| view.scroll_by_lines(delta, line_count));
    }

    /// [`Self::scroll_horizontally_by`] を `view` に適用する。`viewport_lines` と
    /// `viewport_columns` は、`view` を表示する領域の大きさ。閉じたビューでは何もしない。
    pub fn scroll_view_by_columns(
        &mut self,
        view: ViewId,
        delta_columns: isize,
        viewport_lines: usize,
        viewport_columns: usize,
    ) {
        if !self.views.contains_key(&view) {
            return;
        }
        let content_width = if delta_columns > 0 {
            self.visible_width(view, viewport_lines)
        } else {
            0
        };
        self.scroll_view(view, |view| {
            view.scroll_by_columns(delta_columns, content_width, viewport_columns);
        });
    }

    /// `view` の内容か表示する領域の大きさが最後に確かめた後に変わっていれば、横スクロール位置を
    /// 表示する行の幅に収める。カーソルは追従せず、フォーカスも変えない（ADR-0023）。
    /// `viewport_lines` は下端で一部だけ見える行を含む行数、`viewport_columns` は本文に収まる
    /// 表示列数。閉じたビューでは何もしない。
    pub fn clamp_view_scroll_left(
        &mut self,
        view: ViewId,
        viewport_lines: usize,
        viewport_columns: usize,
    ) {
        let Some(shown) = self.views.get_mut(&view) else {
            return;
        };
        let document = &self.documents[&shown.document_id()].document;
        let checked = (document.revision(), viewport_lines, viewport_columns);
        if shown.clamped_for.replace(checked) == Some(checked) {
            return;
        }
        // ほかのビューの編集で行が減ると、先頭の行が文書の外に残る。
        shown.clamp_scroll(document.buffer().line_count());
        if shown.scroll_left_column() == DisplayColumn::ZERO {
            return;
        }
        let content_width = self.visible_width(view, viewport_lines);
        self.views
            .get_mut(&view)
            .expect("the view exists")
            .clamp_scroll_left(content_width, viewport_columns);
    }

    fn scroll_view(&mut self, id: ViewId, scroll: impl FnOnce(&mut EditorView)) {
        self.dismiss_popup();
        let active = id == self.active_view_id();
        let view = self.views.get_mut(&id).expect("the view exists");
        let before = (view.scroll_top_line, view.scroll_left_column);
        scroll(view);
        // 表示していないビューで読む位置を選んだ後は、移った先の表示範囲が狭くても、カーソルが
        // 見えていた位置とみなしてスクロールし直さない。
        if !active && before != (view.scroll_top_line, view.scroll_left_column) {
            view.seen_viewport = None;
        }
    }

    /// 操作や処理結果を反映するたび、および表示範囲の大きさが変わるたびに呼ぶ。次の場合に、
    /// カーソル（変換中は変換中の文字列内のカーソル）が `viewport_lines` 行と
    /// `viewport_columns` 表示列の表示範囲に入るようにスクロールする。それ以外では、ホイールで
    /// 読んでいる位置とタブごとの位置を保つ。
    ///
    /// - 表示中のビューで、移動や編集の操作をした。
    /// - 行を指定して移動した、またはファイルを開いた。
    /// - このビューで最後に追従した後や離れた後に、カーソルの行か表示列が変わった。
    /// - 表示範囲が縮み、縮む前の範囲にはカーソルが入っていた（ADR-0023）。
    pub fn follow_cursor(&mut self, viewport_lines: usize, viewport_columns: usize) {
        self.follow_cursor_with_drawn_lines(viewport_lines, viewport_lines, viewport_columns);
    }

    /// [`Self::follow_cursor`] のうち、横スクロール位置を、下端で一部だけ見える行を含む
    /// `drawn_lines` 行の幅に収めるもの。[`Self::clamp_view_scroll_left`] に同じ行数と列数を
    /// 渡すと、フォーカスを移しただけでは横スクロール位置が変わらない。
    pub fn follow_cursor_with_drawn_lines(
        &mut self,
        viewport_lines: usize,
        drawn_lines: usize,
        viewport_columns: usize,
    ) {
        // 置換の確認中は、カーソルの代わりに確認中の一致を表示範囲に入れる。
        let cursor = self
            .substitute_candidate_columns()
            .unwrap_or_else(|| self.cursor_columns());
        let (line, column, width) = cursor;
        let line_count = self.document().buffer().line_count();
        let view = self.active_view_mut();
        let shrunk = view
            .seen_viewport
            .is_some_and(|(lines, columns)| viewport_lines < lines || viewport_columns < columns)
            && view.shows(cursor);
        let follows = view.seen_cursor.replace(cursor) != Some(cursor) || shrunk;
        view.seen_viewport = Some((viewport_lines, viewport_columns));
        if follows {
            view.ensure_line_visible(line, viewport_lines, line_count);
        }
        // 編集、再読み込み、表示範囲の大きさ、タブ幅、文字の大きさの変更で内容の幅が合わなく
        // なった場合は、表示する行の幅に収める。
        self.clamp_view_scroll_left(self.active_view_id(), drawn_lines, viewport_columns);
        if follows {
            self.active_view_mut().ensure_columns_visible(
                DisplayColumn(column),
                width,
                viewport_columns,
            );
        }
    }

    /// `view` が表示する行のうち、最も長い行の表示列数。大きな文書でも操作が止まらないように、
    /// ほかの行は数えない。
    fn visible_width(&self, view: ViewId, viewport_lines: usize) -> usize {
        let view = &self.views[&view];
        let entry = &self.documents[&view.document_id()];
        let buffer = entry.document.buffer();
        let top = view.scroll_top_line();
        let end = top.saturating_add(viewport_lines).min(buffer.line_count());
        // 変換中の文字列は文書の外にあるため、差し込んだ行を数える。
        (top..end)
            .map(|line| {
                ComposedLine::new(buffer, line, view.composition(), entry.indent.width())
                    .display
                    .width()
            })
            .max()
            .unwrap_or(0)
    }

    /// キー入力を、オーバーレイ、置換の確認、コマンドライン、ペインの順に優先して処理する
    /// （ADR-0010、ADR-0038）。
    ///
    /// 読み取り専用ポップアップはキーで閉じる。`Esc` は閉じるだけに使い、ほかのキーは閉じた後に
    /// そのまま処理する（ADR-0032）。
    pub fn handle_key(&mut self, key: KeyEvent) -> VimOutcome {
        // 表示できなくなったポップアップが残っていても、`Esc` を消費させない。
        self.dismiss_stale_popup();
        self.dismiss_stale_completion();
        // 準備を待つ一覧は、`Esc` の後には開かない。
        if key.code == KeyCode::Escape && self.vim.mode() == VimMode::Normal {
            self.drop_code_action_listing();
        }
        if self.popup.take().is_some() && key.code == KeyCode::Escape {
            return VimOutcome::Consumed;
        }
        self.discard_stale_substitution();
        self.discard_stale_rename_input();
        self.discard_stale_code_actions();
        self.discard_stale_edit_review();
        if self.picker.is_some() {
            return self.handle_picker_key(key);
        }
        if self.is_project_replace_active() {
            return self.handle_project_replace_key(key);
        }
        if self.edit_review().is_some() {
            return self.handle_edit_review_key(key);
        }
        if self.is_confirming_substitute() {
            return self.handle_substitute_key(key);
        }
        if self.vim.mode() != VimMode::Command {
            if self.is_git_view_open() {
                if let Some(outcome) = self.handle_git_symbol_search_key(key) {
                    return outcome;
                }
                return self.handle_git_key(key);
            }
            if self.pane_focus == PaneFocus::FileTree {
                return self.handle_file_tree_key(key);
            }
        }
        // 利用者が本文を操作した後は、再読み込みで行を指定し直さない。
        self.pending_goto = None;
        if let Some(outcome) = self.handle_completion_key(key) {
            return outcome;
        }
        let has_comp = self.composition().is_some();
        let in_command_line = self.vim.mode() == VimMode::Command;
        let in_visual = matches!(self.vim.mode(), VimMode::Visual { .. });
        // 入力途中のキー列を取り消すEscでは、検索の強調を残す。
        let idle_escape = key.code == KeyCode::Escape
            && self.vim.mode() == VimMode::Normal
            && !self.vim.has_pending();
        let outcome = self.handle_vim_key(key, has_comp);
        if idle_escape {
            self.clear_search_highlight();
        }
        let interrupts_quit = match &outcome {
            VimOutcome::Command(cmd) => !self.keeps_waiting_to_quit(cmd),
            VimOutcome::Pending => !in_command_line,
            _ => false,
        };
        let canceled = interrupts_quit && self.cancel_waiting_quit();
        let had_selection = !self.view().selection().is_empty();
        if let VimOutcome::Command(cmd) = &outcome {
            self.execute_command(cmd.clone());
        }
        if matches!(outcome, VimOutcome::Command(EditorCommand::InsertBackspace)) {
            self.update_completion_after_input(if had_selection {
                CompletionInput::Replace
            } else {
                CompletionInput::Backspace
            });
        }
        // VisualからCommandモードへ移るキーは `:` だけ。
        if in_visual && self.vim.mode() == VimMode::Command {
            self.retain_visual_lines();
        }
        if matches!(self.vim.mode(), VimMode::Insert | VimMode::Visual { .. }) {
            self.interrupt_pending_open();
        }
        self.sync_search_input();
        if canceled {
            self.report_canceled_quit();
        }
        // 移動して戻る操作でも取り消せるように、キーごとに確かめる。
        self.dismiss_stale_completion();
        self.cancel_stale_lsp_requests();
        outcome
    }

    /// Vimへキーを渡し、コマンドラインの操作を履歴へ反映する（ADR-0046）。検索欄の `Ctrl+r` は、
    /// 正規表現の検索を切り替える（ADR-0054）。
    fn handle_vim_key(&mut self, key: KeyEvent, has_composition: bool) -> VimOutcome {
        if self.vim.mode() != VimMode::Command {
            return self.vim.handle_key(key, has_composition);
        }
        // 確定するとコマンドラインが空になるため、先に内容を控える。
        let submitted = (!has_composition && key.code == KeyCode::Enter)
            .then(|| self.vim.command_buffer().to_string());
        let outcome = self.vim.handle_key(key, has_composition);
        match outcome {
            VimOutcome::Command(_) => {
                if let Some(line) = submitted {
                    self.history
                        .record(self.vim.command_line_kind(), &line, self.search_mode);
                }
            }
            VimOutcome::Pending if key.code == KeyCode::Backspace => self.history.stop_browsing(),
            // 変換中のキーは `PassToIme` になるため、履歴の呼び出しも検索の切り替えもしない。
            VimOutcome::Ignored => {
                if let Some(step) = HistoryStep::from_key(key) {
                    self.recall_history(step);
                    return VimOutcome::Consumed;
                }
                if key == KeyEvent::ctrl_char('r')
                    && matches!(self.vim.command_line_kind(), CommandLineKind::Search(_))
                {
                    self.toggle_search_regex();
                    return VimOutcome::Consumed;
                }
            }
            _ => {}
        }
        outcome
    }

    fn recall_history(&mut self, step: HistoryStep) {
        let current = self.vim.command_buffer();
        let end = current.len();
        let kind = self.vim.command_line_kind();
        if let Some((line, mode)) = self.history.recall(kind, step, current, self.search_mode) {
            self.vim.replace_command_text(0..end, &line);
            self.search_mode = mode;
            self.sync_search_mode_from_history();
        }
    }

    /// 保存待ちの強制終了を取り消さないコマンドか。コマンド欄の開閉と、強制終了の繰り返しが
    /// 当たる。
    fn keeps_waiting_to_quit(&self, cmd: &EditorCommand) -> bool {
        match cmd {
            EditorCommand::EnterCommand | EditorCommand::ExitCommand => true,
            EditorCommand::ExecuteExCommand(ExCommand::QuitAll { force }) => *force,
            EditorCommand::ExecuteExCommand(ExCommand::Quit { force }) => {
                *force && self.is_single_tab()
            }
            _ => false,
        }
    }

    /// 終了の取り消しを知らせる。取り消した操作がメッセージを出した場合は、そちらを残す。
    fn report_canceled_quit(&mut self) {
        self.status_message
            .get_or_insert_with(|| QUIT_CANCELED.to_string());
    }

    fn execute_command(&mut self, cmd: EditorCommand) {
        // 診断とシンボルの一覧、ハンクの操作、置換は、保存の失敗の表示を残す場合があるため、
        // 各処理で消す。コマンドラインは、入力を始めた時点では何をするか決まらないため残す。
        let keep_save_error = self.showing_save_error
            && matches!(
                cmd,
                EditorCommand::EnterCommand
                    | EditorCommand::ExecuteExCommand(
                        ExCommand::Substitute(_) | ExCommand::Replace(_)
                    )
                    | EditorCommand::ConfirmProjectReplacement(_)
            );
        if !keep_save_error
            && !matches!(
                cmd,
                EditorCommand::OpenDiagnosticsPicker
                    | EditorCommand::GoToHunk { .. }
                    | EditorCommand::PreviewHunk
                    | EditorCommand::RevertHunk
                    | EditorCommand::OpenSymbolPicker
                    | EditorCommand::OpenWorkspaceSymbolPicker
                    | EditorCommand::RenameSymbol
                    | EditorCommand::ConfirmRenameSymbol(_)
                    | EditorCommand::CodeAction
            )
        {
            self.clear_status();
        }
        // 結果を待っている移動は、後の操作を追い越さないように取り消す。
        let waiting_jump = self.take_search_jump();
        match cmd {
            EditorCommand::EnterCommand => {
                self.dismiss_attempt_failure();
                self.save_error_before_command = self
                    .status_message
                    .clone()
                    .filter(|_| self.showing_save_error);
                self.command_composition = None;
                self.history.stop_browsing();
            }
            EditorCommand::ExitCommand => {
                self.command_composition = None;
                self.project_replace.discard_input();
                self.discard_visual_lines();
                self.cancel_search_input();
            }
            EditorCommand::EnterSearch { direction, count } => {
                self.command_composition = None;
                self.history.stop_browsing();
                self.search_mode = SearchMode::default();
                self.begin_search(direction, count);
            }
            EditorCommand::ConfirmSearch { direction, pattern } => {
                self.interrupt_pending_open();
                self.command_composition = None;
                self.confirm_search(direction, &pattern);
            }
            EditorCommand::SearchNext { reverse, count } => {
                // 検索結果を待つ間はカーソルが動かず、表示の照合では要求を取り消せない。
                self.cancel_cursor_lsp_request();
                self.interrupt_pending_open();
                self.search_next(reverse, count, waiting_jump);
            }
            EditorCommand::SearchWord { direction, count } => {
                self.cancel_cursor_lsp_request();
                self.interrupt_pending_open();
                self.search_word(direction, count);
            }
            EditorCommand::JumpBack => self.navigate_jumps(JumpDirection::Older),
            EditorCommand::JumpForward => self.navigate_jumps(JumpDirection::Newer),
            EditorCommand::MoveToPane(direction) => self.move_to_pane(direction),
            EditorCommand::NextPane => self.cycle_panes(),
            EditorCommand::GoToDefinition => self.send_lsp_request(LspRequestKind::Definition),
            EditorCommand::GoToReferences => self.send_lsp_request(LspRequestKind::References),
            EditorCommand::GoToTypeDefinition => {
                self.send_lsp_request(LspRequestKind::TypeDefinition);
            }
            EditorCommand::GoToImplementation => {
                self.send_lsp_request(LspRequestKind::Implementation);
            }
            EditorCommand::Hover => self.send_lsp_request(LspRequestKind::Hover),
            EditorCommand::TriggerCompletion => self.trigger_completion_manually(),
            EditorCommand::GoToDiagnostic { forward } => self.jump_to_diagnostic(forward),
            EditorCommand::GoToHunk { forward } => self.jump_to_hunk(forward),
            EditorCommand::PreviewHunk => self.preview_hunk(),
            EditorCommand::RevertHunk => self.request_hunk_revert(),
            EditorCommand::ScrollHalfPage { down, count } => self.scroll_half_page(down, count),
            EditorCommand::AlignCursorLine(alignment) => self.align_cursor_line(alignment),
            EditorCommand::ExecuteExCommand(ex) => {
                self.command_composition = None;
                let visual_lines = self.take_visual_lines();
                self.execute_ex_command(ex, visual_lines);
            }
            EditorCommand::AlternateTab => self.switch_to_previous_tab(),
            EditorCommand::OpenFilePicker => self.open_picker(Overlay::FilePicker),
            EditorCommand::OpenBufferPicker => self.open_picker(Overlay::BufferPicker),
            EditorCommand::OpenGitView => self.open_git_view(),
            EditorCommand::OpenFileTree => self.open_file_tree(),
            EditorCommand::ConfirmFileTreeInput(text) => {
                self.command_composition = None;
                self.confirm_file_tree_input(&text);
            }
            EditorCommand::OpenGrepPicker => self.open_picker(Overlay::GrepPicker),
            EditorCommand::ConfirmProjectReplacement(replacement) => {
                self.command_composition = None;
                self.confirm_replacement_input(replacement);
            }
            EditorCommand::OpenDiagnosticsPicker => self.open_diagnostics_picker(),
            EditorCommand::OpenSymbolPicker => self.request_document_symbols(),
            EditorCommand::OpenWorkspaceSymbolPicker => self.open_workspace_symbol_picker(),
            EditorCommand::RenameSymbol => self.start_rename(),
            EditorCommand::ConfirmRenameSymbol(name) => {
                self.command_composition = None;
                self.confirm_rename(&name);
            }
            EditorCommand::CodeAction => self.request_code_actions(),
            EditorCommand::NextTab { index: None } => self.cycle_tabs(1),
            EditorCommand::NextTab { index: Some(index) } => self.go_to_tab(index),
            EditorCommand::PreviousTab { count } => self.cycle_tabs(-(count as isize)),
            // `{` / `}` は、Visualモードの移動を履歴に残さない（ADR-0043）。
            EditorCommand::Move {
                motion: Motion::ParagraphBackward | Motion::ParagraphForward,
                ..
            } if self.vim.mode() != VimMode::Normal => self.execute_on_document(cmd),
            EditorCommand::Move { motion, .. } if motion.is_jump() => {
                self.interrupt_pending_open();
                self.record_jump_by(|ws| ws.execute_on_document(cmd));
            }
            cmd => self.execute_on_document(cmd),
        }
    }

    fn execute_on_document(&mut self, cmd: EditorCommand) {
        // カーソルが動かない場合も、移動や編集の操作ではカーソルの位置へ戻る。
        self.active_view_mut().seen_cursor = None;
        let revision = self.document().revision();
        self.editor().execute(cmd);
        self.sync_views(self.view().document_id());
        // 本文を編集した利用者の表示は、移動履歴で開き直すファイルやOSから指示されたファイルに
        // 切り替えない。
        if self.document().revision() != revision {
            self.cancel_history_open();
            self.interrupt_external_open();
        }
    }

    /// `visual_lines` は、`'<,'>` が指す行。
    fn execute_ex_command(&mut self, ex: ExCommand, visual_lines: Option<Range<usize>>) {
        match ex {
            ExCommand::Write {
                force,
                path,
                skip_format,
            } => {
                self.write_active(path.as_deref(), force, skip_format);
            }
            ExCommand::WriteAll { force, skip_format } => {
                self.write_all(force, skip_format);
            }
            ExCommand::Quit { force } => self.quit_tab(force),
            ExCommand::QuitAll { force } => self.quit_all(force),
            ExCommand::CloseTab { force } => self.close_tab(force),
            ExCommand::Split { axis, path } => {
                self.split_pane(axis, path.as_deref().map(Path::new))
            }
            ExCommand::Only { force } => self.close_other_panes(force),
            ExCommand::WriteAndQuit {
                force,
                path,
                skip_format,
            } => self.write_and_close(path.as_deref(), force, skip_format),
            ExCommand::WriteAllAndQuit { force } => self.write_all_and_quit(force),
            ExCommand::Reload { force } => self.reload(force),
            ExCommand::Edit { force, path } => self.edit_path(Path::new(&path), force),
            ExCommand::NextTab => self.cycle_tabs(1),
            ExCommand::PreviousTab => self.cycle_tabs(-1),
            ExCommand::AlternateTab => self.switch_to_previous_tab(),
            ExCommand::NoHighlight => self.clear_search_highlight(),
            ExCommand::Format => self.format_document(),
            ExCommand::ReloadConfig => self.reload_config(),
            ExCommand::ClearHistory => self.clear_history(),
            ExCommand::LspRestart => self.restart_language_server(),
            ExCommand::LspInfo => self.show_lsp_info(),
            ExCommand::Substitute(parsed) => self.run_substitute(parsed, visual_lines),
            ExCommand::Replace(parsed) => self.run_project_replace(parsed),
            ExCommand::Unknown(cmd) => {
                self.status_message = Some(format!("Unknown command: :{cmd}"));
            }
        }
    }

    fn active_entry(&self) -> &DocumentEntry {
        &self.documents[&self.view().document_id()]
    }

    /// `document` を表示するタブ。アクティブペインにあればそのタブ、なければ左上のペインから
    /// 順に探す。
    fn view_of(&self, document: DocumentId) -> Option<ViewId> {
        self.panes_from_active()
            .flat_map(|pane| &pane.tabs)
            .copied()
            .find(|view| self.views[view].document_id() == document)
    }

    /// `document` を表示するビューに、IMEの変換中の文字列があるか。
    fn is_composing(&self, document: DocumentId) -> bool {
        self.views
            .values()
            .any(|view| view.document_id() == document && view.composition().is_some())
    }

    fn active_view_mut(&mut self) -> &mut EditorView {
        let view = self.active_view_id();
        self.views.get_mut(&view).expect("the active view exists")
    }

    fn entry_mut(&mut self, document: DocumentId) -> &mut DocumentEntry {
        self.documents
            .get_mut(&document)
            .expect("the document is open")
    }

    fn editor(&mut self) -> Editor<'_> {
        let view = self.active_view_id();
        let view = self.views.get_mut(&view).expect("the active view exists");
        let entry = self
            .documents
            .get_mut(&view.document_id())
            .expect("a view refers to an open document");
        let line_ending = entry.line_ending();
        let syntax = entry.syntax();
        let comment_prefix = entry
            .file
            .as_ref()
            .and_then(|file| self.settings.config().comment_prefix_for_path(&file.path));
        Editor {
            line_ending,
            syntax,
            comment_prefix,
            document: &mut entry.document,
            view,
            vim: &mut self.vim,
            registers: &mut self.registers,
            status_message: &mut self.status_message,
            indent: entry.indent,
        }
    }

    /// 編集の後に、同じ文書を表示するすべてのビューの位置を文書内に収める。アクティブでない
    /// ビューは、編集前と同じ文字と行を指すように移す（ADR-0021）。
    fn sync_views(&mut self, document: DocumentId) {
        let Some(entry) = self.documents.get_mut(&document) else {
            return;
        };
        let splices = entry.document.take_splices();
        if splices.is_empty() {
            return;
        }
        let active = self.active_view_id();
        for id in self.views_of(document) {
            let buffer = self.documents[&document].document.buffer();
            // アクティブなビューのカーソルは、編集処理が決めた位置を使う。
            if id == active {
                let line_count = buffer.line_count();
                self.active_view_mut().clamp_scroll(line_count);
                continue;
            }
            let place = |at| {
                let at = splices.iter().fold(at, |at, splice| splice.offset(at));
                clamp_normal_cursor(buffer, at)
            };
            let selection = self.views[&id].selection();
            let selection = Selection::new(place(selection.anchor), place(selection.head));
            self.follow_edit(id, selection, &splices);
        }
    }

    /// アクティブでないビュー `id` のカーソルを `selection` へ移し、先頭に表示する行を `splices`
    /// の行の増減に合わせる。
    fn follow_edit(&mut self, id: ViewId, selection: Selection, splices: &[Splice]) {
        let view = self.views.get_mut(&id).expect("the view exists");
        let line_count = self.documents[&view.document_id()]
            .document
            .buffer()
            .line_count();
        view.clear_composition();
        if view.selection() != selection {
            view.set_goal_column(None);
            view.set_selection(selection);
        }
        let old_top = view.scroll_top_line;
        view.scroll_top_line = splices
            .iter()
            .fold(old_top, |top, splice| splice.top_line(top));
        view.clamp_scroll(line_count);

        // カーソルが表示範囲内の同じ位置に残る場合は、利用者が見た位置として扱う。戻ったときの
        // 追従で、ホイールで読んでいた位置を動かさない。
        let new_top = view.scroll_top_line;
        let Some((line, column, width)) = view.seen_cursor else {
            return;
        };
        let cursor = self.cursor_columns_of(id);
        if (cursor.1, cursor.2) == (column, width)
            && cursor.0 as isize - line as isize == new_top as isize - old_top as isize
        {
            self.views
                .get_mut(&id)
                .expect("the view exists")
                .seen_cursor = Some(cursor);
        }
    }

    fn views_of(&self, document: DocumentId) -> Vec<ViewId> {
        self.views
            .iter()
            .filter(|(_, view)| view.document_id() == document)
            .map(|(&id, _)| id)
            .collect()
    }

    /// コマンドラインを閉じる。検索欄では、入力中の検索を取り消して開始前の位置へ戻る。
    fn cancel_command_line(&mut self) {
        self.command_composition = None;
        self.project_replace.discard_input();
        self.discard_visual_lines();
        self.take_search_jump();
        self.cancel_search_input();
        self.vim.cancel_command_line();
    }

    /// 開いている文書を、ペインとタブの順に重複なく並べる。
    fn document_ids(&self) -> Vec<DocumentId> {
        let mut ids = Vec::with_capacity(self.documents.len());
        for pane in self.pane_tree.panes() {
            for view in &self.panes[&pane].tabs {
                let id = self.views[view].document_id();
                if !ids.contains(&id) {
                    ids.push(id);
                }
            }
        }
        ids
    }

    fn label(&self, document: DocumentId) -> String {
        self.documents
            .get(&document)
            .and_then(|entry| entry.file.as_ref())
            .map_or_else(
                || "[No Name]".to_string(),
                |file| file.path.display().to_string(),
            )
    }

    /// `document` についてのメッセージを表示する。表示中ではない文書は名前を添える。
    fn report(&mut self, document: DocumentId, message: &str) {
        self.status_message = Some(if document == self.view().document_id() {
            message.to_string()
        } else {
            format!("{}: {message}", self.label(document))
        });
    }

    /// 操作を中止した理由や失敗を表示する。保存の失敗などの表示中のエラーは残し、後ろに並べる。
    fn report_failure(&mut self, message: String) {
        self.status_message = Some(match self.status_message.take() {
            Some(error) if self.showing_save_error => format!("{error}; {message}"),
            _ => message,
        });
    }

    /// 何も変更せずに終えた操作の理由を表示する。利用者が次のコマンドを入力し始めると消す。
    fn report_attempt_failure(&mut self, message: String) {
        let kept = match &self.status_message {
            Some(error) if self.showing_save_error => error.len(),
            _ => 0,
        };
        self.report_failure(message);
        self.attempt_failure = self.status_message.clone().map(|shown| (shown, kept));
    }

    /// 利用者が確認した、前の操作を中止した理由を消す。保存の失敗の表示は残す。
    fn dismiss_attempt_failure(&mut self) {
        let Some((shown, kept)) = self.attempt_failure.take() else {
            return;
        };
        // 後から別のメッセージを表示した場合は、そのまま残す。
        if self.status_message.as_ref() != Some(&shown) {
            return;
        }
        if kept == 0 {
            self.clear_status();
        } else if let Some(status) = &mut self.status_message {
            status.truncate(kept);
        }
    }

    fn clear_status(&mut self) {
        // 利用者が操作した後は、起動時の設定の警告を出し直さない。
        self.settings.keep_notice = false;
        self.history_store.forget_notice();
        self.status_message = None;
        self.showing_save_error = false;
        self.disk_status = None;
    }

    fn alloc_document_id(&mut self) -> DocumentId {
        let id = DocumentId(self.next_document_id);
        self.next_document_id += 1;
        id
    }

    fn alloc_view(&mut self, document: DocumentId) -> ViewId {
        let id = ViewId(self.next_view_id);
        self.next_view_id += 1;
        self.views.insert(id, EditorView::new(document));
        id
    }

    fn alloc_request_id(&mut self) -> RequestId {
        let id = RequestId(self.next_request_id);
        self.next_request_id += 1;
        id
    }

    fn insert_document(&mut self, text: &str, file: Option<FileMeta>) -> DocumentId {
        let id = self.alloc_document_id();
        let document = Document::from_text(id, text);
        let entry = DocumentEntry::new(document, file, self.settings.config());
        self.documents.insert(id, entry);
        self.attach_jumps(id);
        id
    }
}
