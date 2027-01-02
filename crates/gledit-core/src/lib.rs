mod anchor;
pub mod buffer;
pub mod cli;
mod command_history;
pub mod composition;
pub mod config;
pub mod display;
mod editor;
pub mod effect;
mod exclude;
pub mod file_io;
mod file_operation;
mod file_tree;
mod file_tree_git;
mod file_walk;
pub mod formatter;
mod fuzzy;
pub mod git;
mod grep;
pub mod history;
mod history_io;
pub mod indent;
pub mod jump;
pub mod language;
pub mod lsp;
pub mod multi_edit;
mod pair;
pub mod pane;
mod paragraph;
pub mod position;
pub mod project;
pub mod project_replace;
mod regex_engine;
mod register;
pub mod render;
pub mod search;
pub mod selection;
pub mod substitute;
mod syntax;
pub mod vim;
pub mod virtual_text;
mod word;
pub mod workspace;

use std::collections::BTreeMap;

use history::FormatChange;

pub use buffer::{TextBuffer, TextSnapshot};
pub use cli::{LaunchTarget, parse_launch_args};
pub use command_history::{
    HistoryChanges, HistoryData, SearchHistoryEntry, SearchKind, SearchMode,
};
pub use composition::Composition;
pub use config::{
    CommandOverride, Config, ConfigLoadOutcome, DEFAULT_FILES_EXCLUDE, DEFAULT_FONT_FAMILY,
    EditorConfig, EnvConfig, FileTreeConfig, FilesConfig, HistoryConfig, IndentKind,
    IndentOverride, LanguageConfig, LspSpec, SearchConfig, ThemeColor, ThemeConfig, ThemePreset,
    config_path, parse_config,
};
pub use display::{DisplayCell, DisplayLine, PopupLine, PopupLineKind, fit_end, fit_path};
pub use effect::{
    ConfigFileResult, DirectoryId, LoadResult, LspRequestSlot, ProjectCache, RequestId, TaskSlot,
    WorkspaceEffect, WorkspaceEvent,
};
pub use exclude::{DirectoryFilter, ExclusionSource, SearchExcludes};
pub use file_io::{
    ExternalChange, FileFingerprint, FileFormat, FileIoError, FileMeta, FinalNewline, LineEnding,
    check_external_change, load_utf8_file, normalize_path, save_file_atomic,
};
pub use file_operation::{EntryKind, FileOperation, FileOperationResult, OpenPath, Renamed};
pub use file_tree::{
    FILE_TREE_ICON_GAP, FILE_TREE_ICON_SIZE, FILE_TREE_TAB_WIDTH, FileTreeRow, FileTreeRowKind,
};
pub use file_tree_git::FileTreeGitStatus;
pub use file_walk::{DirectoryEntry, DirectoryEntryKind, DirectoryListing, FileListing};
pub use formatter::{FormatterSpec, formatter_input};
pub use fuzzy::Candidates;
pub use git::{
    DIFF_LINE_LIMIT, DiffRow, DiffRowKind, DocumentDiff, DocumentHunk, FileDiff, GitBranch,
    GitChange, GitDiffKind, GitIndexAction, GitIndexWrite, GitSection, GitStatus, GitStatusEntry,
    GitSubmoduleState, HunkKind, HunkRestoration, HunkRevertError, HunkTarget,
    filter_diff_sections, new_file_diff, new_file_document_diff, parse_document_diff,
    parse_git_status, parse_unified_diff,
};
pub use grep::{GREP_HIT_LIMIT, GrepHit, GrepOverlay, GrepResult};
pub use history::{AppliedEdit, EditHistory, HistoryNodeId, TextEdit};
pub use history_io::{HistoryError, history_path};
pub use indent::IndentStyle;
pub use jump::TargetPosition;
pub use language::{
    HighlightQuery, LanguageDefinition, LanguageId, LanguageRegistry, language_key_for_path,
};
pub use lsp::{
    CodeActionOptions, CompletionOptions, DiagnosticSeverity, DocumentDiagnostic,
    DocumentDiagnostics, EnvironmentSource, FrameDecoder, JsonRpcError, JsonRpcId, JsonRpcMessage,
    LspCommand, LspEvent, LspServerId, LspServerKey, LspServerState, RenameOptions,
    ServerCapabilities, ServerGeneration, ServerLaunch, encode_frame, file_uri, path_from_file_uri,
};
pub use multi_edit::{
    FailedFile, FileEdits, FileSnapshots, MULTI_FILE_EDIT_COUNT_LIMIT, MULTI_FILE_EDIT_FILE_LIMIT,
    MULTI_FILE_EDIT_FILE_SIZE_LIMIT, MULTI_FILE_EDIT_TOTAL_SIZE_LIMIT, MultiFileEditError,
    MultiFileEditOutcome, MultiFileEditPlan, MultiFileEditPreview, MultiFileEditReport,
    PlanRequest, PreviewFile, RangeError, SourceEdits, StagedEdit, Utf16Edit, Utf16Position,
};
pub use pane::{PaneDirection, PaneId, PaneRect, PaneTree, SplitAxis};
pub use position::{ByteOffset, DisplayColumn, Point, Utf16Offset};
pub use project::ProjectScope;
pub use project_replace::{
    ProjectReplaceError, ReplaceExcerpt, ReplacePreview, ReplacePreviewFile, ReplacePreviewId,
    ReplaceSample, ReplaceScan, ReplaceScanRequest,
};
pub use regex_engine::{
    REGEX_LINE_LIMIT, REGEX_PATTERN_LIMIT, RegexError, SUBSTITUTE_EXPANSION_LIMIT,
};
pub use render::{
    BackgroundHighlight, BackgroundKind, CursorDraw, CursorStyle, Decorations, DiagnosticUnderline,
    DiffLineKind, StyledSpan, TextStyleKind, TokenKind, VisibleLine,
};
pub use search::{
    CaseSensitivity, SEARCH_MATCH_LIMIT, SearchDirection, SearchMatches, SearchQuery,
};
pub use selection::{Selection, SelectionGranularity};
pub use substitute::{
    LineAddress, SUBSTITUTE_MATCH_LIMIT, SubstituteCommand, SubstituteError, SubstituteMatch,
    SubstituteMatchResult, SubstituteRange, SubstituteSpec, find_substitute_matches,
    parse_project_replace, parse_substitute,
};
pub use vim::{
    Bracket, CommandLineKind, EditorCommand, ExCommand, InsertPosition, InsertStep, KeyCode,
    KeyEvent, KeyModifiers, LastEdit, LineAlignment, Motion, Operator, OperatorTarget, Quote,
    RegisterName, RepeatableAction, TextObject, VimMode, VimOutcome, VimState, VisualExtent,
};
pub use virtual_text::{Replacement, VirtualText, utf16_offset_to_str_byte};
pub use workspace::{
    CompletionMenu, CompletionRow, DiagnosticCounts, EditReview, FILE_LIMIT,
    FILE_TREE_DEFAULT_WIDTH, FILE_TREE_INDENT, FILE_TREE_MARKER_COLUMNS, FILE_TREE_MIN_WIDTH,
    FILE_TREE_PADDING, FILE_TREE_WIDTH_STEP, FileTreeView, Focus, GitConfirmation, GitViewState,
    LocationPickerKind, Overlay, PaneFocus, PickerDiagnostic, PickerRow, PickerState, PopupKind,
    ReadOnlyPopup, SubstitutePrompt, TabSummary, Workspace,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DocumentId(pub u64);

/// ビューの識別子。単調増加し、再利用しない。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ViewId(pub u64);

/// Monotonically increasing counter incremented on every buffer change, including undo/redo.
///
/// Async background tasks (syntax highlighting, LSP, saving) compare this against the
/// current document revision to discard stale results.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct DocumentRevision(pub u64);

impl DocumentRevision {
    pub fn next(self) -> Self {
        Self(self.0.saturating_add(1))
    }
}

/// Result of an undo or redo operation, including the exact edits applied for incremental sync.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoRedoOutcome {
    pub edits: Vec<TextEdit>,
    pub selection: Selection,
    pub revision: DocumentRevision,
}

#[derive(Debug)]
pub struct Document {
    id: DocumentId,
    buffer: TextBuffer,
    history: EditHistory,
    revision: DocumentRevision,
    saved_node: HistoryNodeId,
    /// 最新の構文木。編集のたびに位置を追従させる（ADR-0015）。
    syntax_tree: Option<tree_sitter::Tree>,
    /// `HEAD` との行差分（ADR-0016、ADR-0035）。
    line_diff: git::LineDiff,
    /// 移動履歴が指す行（ADR-0017）。
    anchors: anchor::LineAnchors,
    /// 別のビューの位置へ、まだ反映していない置き換え（ADR-0021）。
    splices: Vec<history::Splice>,
    /// `splices` を記録する。取り出さない使い方では記録が増え続けるため、`Workspace` が管理する
    /// 文書だけ有効にする。
    track_splices: bool,
    /// 言語サーバーへまだ送っていない変更（ADR-0022）。`None` は記録しない。
    lsp_changes: Option<lsp::PendingLspChanges>,
    /// 言語サーバーから届いた最新の診断（ADR-0025）。
    diagnostics: Option<DocumentDiagnostics>,
    /// ハンクの差し戻しで変わった、保存に使うファイルの形式（ADR-0047）。
    format_override: Option<FileFormat>,
}

impl Document {
    pub fn new(id: DocumentId) -> Self {
        Self::from_text(id, "")
    }

    pub fn from_text(id: DocumentId, text: &str) -> Self {
        let history = EditHistory::new();
        let saved_node = history.current_node();
        Self {
            id,
            buffer: TextBuffer::from_text(text),
            history,
            revision: DocumentRevision::default(),
            saved_node,
            syntax_tree: None,
            line_diff: git::LineDiff::default(),
            anchors: anchor::LineAnchors::default(),
            splices: Vec::new(),
            track_splices: false,
            lsp_changes: None,
            diagnostics: None,
            format_override: None,
        }
    }

    pub fn id(&self) -> DocumentId {
        self.id
    }

    pub fn buffer(&self) -> &TextBuffer {
        &self.buffer
    }

    pub fn snapshot(&self) -> TextSnapshot {
        self.buffer.snapshot()
    }

    pub fn revision(&self) -> DocumentRevision {
        self.revision
    }

    pub fn history(&self) -> &EditHistory {
        &self.history
    }

    pub fn current_history_node(&self) -> HistoryNodeId {
        self.history.current_node()
    }

    pub fn is_dirty(&self) -> bool {
        self.history.has_uncommitted_edits() || self.history.current_node() != self.saved_node
    }

    pub fn mark_saved(&mut self) {
        self.saved_node = self.history.current_node();
    }

    /// Records that a specific committed history node was persisted to disk.
    ///
    /// Useful for async saves where further edits may occur before the write completes.
    pub fn mark_saved_at(&mut self, node: HistoryNodeId) {
        self.history.split_at(node);
        self.saved_node = node;
    }

    /// 現在のテキストを指すノードIDを返す。保存を始めるときに呼び、保存が成功したら
    /// [`Self::mark_saved_at`] に渡す。
    pub(crate) fn checkpoint(&mut self, selection: Selection) -> HistoryNodeId {
        self.history.checkpoint(selection)
    }

    pub fn matches_revision(&self, id: DocumentId, revision: DocumentRevision) -> bool {
        self.id == id && self.revision == revision
    }

    /// Opens an editing transaction (e.g. when entering Vim Insert mode).
    ///
    /// All subsequent [`Self::apply_edit`] calls are grouped into a single undo unit until
    /// [`Self::commit_transaction`] is called.
    pub fn begin_transaction(&mut self, selection_before: Selection) {
        self.history.begin_transaction(selection_before);
    }

    /// Commits the currently open transaction. Empty transactions are discarded without
    /// creating a history entry.
    pub fn commit_transaction(&mut self, selection_after: Selection) -> bool {
        self.history.commit_transaction(selection_after)
    }

    /// ハンクの差し戻しで変わった、保存に使うファイルの形式（ADR-0047）。末尾改行の有無と
    /// 改行コードは本文に含まれないため、本文の編集と一緒にUndoとRedoで戻る。読み込んだ
    /// ファイルの形式のままなら `None`。
    pub(crate) fn format_override(&self) -> Option<FileFormat> {
        self.format_override
    }

    /// Replaces the whole content with text read from disk, discarding the history.
    ///
    /// The revision keeps increasing so that results computed for the old content stay stale.
    pub fn reload_from_text(&mut self, text: &str) {
        self.buffer = TextBuffer::from_text(text);
        self.anchors.revert_to_saved(&self.history, self.saved_node);
        self.history.reset();
        self.anchors.rebase(self.history.current_node());
        self.saved_node = self.history.current_node();
        self.revision = self.revision.next();
        self.syntax_tree = None;
        self.line_diff = git::LineDiff::default();
        // 読み込み直した本文では、ビューの位置を行と列で戻す。
        self.splices.clear();
        self.diagnostics = None;
        self.format_override = None;
        if let Some(changes) = &mut self.lsp_changes {
            changes.replace_all();
        }
    }

    /// 以後の置き換えを、別のビューへ反映するために記録する。
    pub(crate) fn track_splices(&mut self) {
        self.track_splices = true;
    }

    /// まだ別のビューへ反映していない置き換えを、適用した順に取り出す。
    pub(crate) fn take_splices(&mut self) -> Vec<history::Splice> {
        std::mem::take(&mut self.splices)
    }

    fn record_splice(&mut self, applied: &AppliedEdit, inverted: bool) {
        if !self.track_splices {
            return;
        }
        let line = self.buffer.byte_to_point(applied.range.start).line;
        let splice = history::Splice::new(applied, line, inverted);
        self.splices.push(splice);
        if let Some(changes) = &mut self.lsp_changes {
            changes.follow(splice);
        }
        if let Some(diagnostics) = &mut self.diagnostics {
            diagnostics.follow(&splice);
        }
    }

    /// 本文の行（0始まり）ごとの `HEAD` との差分の印。保存済みの内容に対する差分で、未保存の
    /// 編集では行の追加と削除に合わせて移動する。
    pub fn line_diffs(&self) -> &BTreeMap<usize, DiffLineKind> {
        self.line_diff.marks()
    }

    /// `HEAD` との差分のハンク。行の順に並ぶ。[`Self::line_diffs`] と同じく保存済みの内容に対する
    /// 差分で、対象の行は現在の本文の行に対応する。
    pub fn hunks(&self) -> &[DocumentHunk] {
        self.line_diff.hunks()
    }

    /// 保存済みの内容に対して取得した行差分を反映する。
    pub(crate) fn set_line_diff(&mut self, diff: DocumentDiff) {
        self.line_diff.set(diff, self.saved_node, &self.history);
    }

    /// 現在の本文の `line` 行目を指し、編集に追従する位置を追加する。
    pub(crate) fn add_line_anchor(&mut self, line: usize) -> anchor::AnchorId {
        self.anchors.add(line, &self.history)
    }

    pub(crate) fn anchored_line(&self, id: anchor::AnchorId) -> Option<usize> {
        self.anchors.line(id, &self.history)
    }

    /// 保存済みの本文での行。
    pub(crate) fn anchored_saved_line(&self, id: anchor::AnchorId) -> Option<usize> {
        self.anchors.saved_line(id, &self.history, self.saved_node)
    }

    pub(crate) fn retain_line_anchors(&mut self, keep: impl Fn(anchor::AnchorId) -> bool) {
        self.anchors.retain(keep);
    }

    pub(crate) fn syntax_tree(&self) -> Option<&tree_sitter::Tree> {
        self.syntax_tree.as_ref()
    }

    /// `tree` は、現在の本文を解析した構文木。
    pub(crate) fn set_syntax_tree(&mut self, tree: Option<tree_sitter::Tree>) {
        self.syntax_tree = tree;
    }

    /// 言語サーバーへ送る変更の記録を始める。記録済みの変更は捨てる。
    pub(crate) fn start_change_tracking(&mut self) {
        self.lsp_changes = Some(lsp::PendingLspChanges::default());
    }

    pub(crate) fn stop_change_tracking(&mut self) {
        self.lsp_changes = None;
    }

    pub(crate) fn has_pending_changes(&self) -> bool {
        self.lsp_changes
            .as_ref()
            .is_some_and(|changes| !changes.is_empty())
    }

    /// 記録した変更を取り出し、記録は続ける。変更がなければ `None`。
    pub(crate) fn take_pending_changes(&mut self) -> Option<lsp::PendingLspChanges> {
        if !self.has_pending_changes() {
            return None;
        }
        self.lsp_changes.replace(lsp::PendingLspChanges::default())
    }

    /// 言語サーバーから届いた診断。届いていない間と、破棄した後は `None`。
    pub fn diagnostics(&self) -> Option<&DocumentDiagnostics> {
        self.diagnostics.as_ref()
    }

    /// 言語サーバーが持つ本文の位置で届いた診断を保持する。本文の全体を置き換えて未送信の間は、
    /// 位置を対応付けられないため保持せず、`false` を返す。
    pub(crate) fn set_diagnostics(
        &mut self,
        server: LspServerId,
        generation: ServerGeneration,
        published: &lsp::PublishedDiagnostics,
    ) -> bool {
        let (text, splices) = match &self.lsp_changes {
            Some(changes) => match changes.server_text(&self.buffer) {
                Some(server_text) => server_text,
                None => return false,
            },
            None => (&self.buffer, [].as_slice()),
        };
        self.diagnostics = Some(DocumentDiagnostics::new(
            server, generation, published, text, splices,
        ));
        true
    }

    /// 診断を破棄し、破棄した場合は `true` を返す。
    pub(crate) fn clear_diagnostics(&mut self) -> bool {
        self.diagnostics.take().is_some()
    }

    /// 本文を置き換え、言語サーバーへ送る変更を記録し、構文木があれば同じ編集を反映する。
    ///
    /// 編集、Undo、Redoはすべてここを通る。
    fn replace_text(&mut self, edit: TextEdit) -> AppliedEdit {
        // LSPの位置は編集する直前の本文で表すため、置き換える前に作る。
        let change = self
            .lsp_changes
            .as_mut()
            .filter(|changes| !changes.is_full())
            .map(|changes| {
                changes.keep_server_text(&self.buffer);
                let start = self.buffer.floor_char_boundary(edit.range.start);
                let end = self.buffer.floor_char_boundary(edit.range.end).max(start);
                lsp::LspContentChange::new(&self.buffer, start..end, &edit.new_text)
            });
        let applied = self.replace_buffer_text(edit);
        if let (Some(changes), Some(change)) = (&mut self.lsp_changes, change)
            && applied.old_text != applied.new_text
        {
            changes.push(change);
        }
        applied
    }

    /// 本文を置き換え、構文木があれば同じ編集を反映する。
    fn replace_buffer_text(&mut self, edit: TextEdit) -> AppliedEdit {
        let Some(tree) = &mut self.syntax_tree else {
            return history::apply_text_edit(&mut self.buffer, edit);
        };
        let start = self.buffer.floor_char_boundary(edit.range.start);
        let end = self.buffer.floor_char_boundary(edit.range.end).max(start);
        let before = syntax::EditStart::measure(&self.buffer, &(start..end));
        let applied = history::apply_text_edit(&mut self.buffer, edit);
        if applied.old_text != applied.new_text {
            before.apply(tree, &self.buffer, applied.new_text.len());
        }
        applied
    }

    /// Applies a single [`TextEdit`] to the document, recording it in the active transaction
    /// (or as a standalone history entry if no transaction is open) and advancing revision.
    ///
    /// An edit that leaves the text unchanged is neither recorded nor counted as a revision.
    ///
    /// Returns the applied delta for downstream incremental consumers (tree-sitter, LSP).
    pub fn apply_edit(
        &mut self,
        edit: TextEdit,
        selection_before: Selection,
        selection_after: Selection,
    ) -> AppliedEdit {
        let applied = self.apply_without_marks(edit, selection_before, selection_after);
        self.follow_line_diff(std::slice::from_ref(&applied));
        applied
    }

    /// `edits` を順に [`Self::apply_edit`] と同じように適用する。
    pub(crate) fn apply_edits(
        &mut self,
        edits: impl IntoIterator<Item = TextEdit>,
        selection_before: Selection,
        selection_after: Selection,
    ) -> Vec<AppliedEdit> {
        let applied: Vec<AppliedEdit> = edits
            .into_iter()
            .map(|edit| self.apply_without_marks(edit, selection_before, selection_after))
            .collect();
        self.follow_line_diff(&applied);
        applied
    }

    /// [`Self::apply_edit`] から、行の差分の印を移す処理を除いたもの。呼び出し側は、適用した
    /// 編集をまとめて [`Self::follow_line_diff`] に渡す。印は編集ごとに移すより、まとめて移す
    /// 方が速い。
    pub(crate) fn apply_without_marks(
        &mut self,
        edit: TextEdit,
        selection_before: Selection,
        selection_after: Selection,
    ) -> AppliedEdit {
        let applied = self.replace_text(edit);
        if applied.old_text == applied.new_text {
            return applied;
        }
        self.line_diff.rebase_before_edit(&self.history);
        self.anchors
            .rebase_before_edit(&self.history, self.saved_node);
        self.record_splice(&applied, false);
        self.history
            .record_applied_edit(applied.clone(), selection_before, selection_after);
        self.revision = self.revision.next();
        applied
    }

    /// 適用した順に並ぶ `applied` に合わせて、行の差分の印を移す。
    pub(crate) fn follow_line_diff(&mut self, applied: &[AppliedEdit]) {
        self.line_diff
            .follow_edits(applied.iter().map(|edit| (edit, false)));
    }

    /// Applies a batch of sequential edits as a single committed transaction.
    pub fn apply_transaction(
        &mut self,
        edits: impl IntoIterator<Item = TextEdit>,
        selection_before: Selection,
        selection_after: Selection,
    ) -> Vec<AppliedEdit> {
        let already_open = self.history.has_open_transaction();
        if !already_open {
            self.begin_transaction(selection_before);
        }

        let applied_edits = self.apply_edits(edits, selection_before, selection_after);

        if !already_open {
            self.commit_transaction(selection_after);
        }
        applied_edits
    }

    /// ハンクの差し戻し（ADR-0047）を1回のUndo単位で適用する。`format` は、保存に使う形式が
    /// 変わる場合の変更。カーソルは、置き換えた後の本文から `selection_after` で決める。
    /// 本文も形式も変わらない場合は、何も記録せず `None` を返す。
    pub(crate) fn apply_restoration(
        &mut self,
        edit: TextEdit,
        format: Option<FormatChange>,
        selection_before: Selection,
        selection_after: impl FnOnce(&TextBuffer) -> Selection,
    ) -> Option<Selection> {
        self.begin_transaction(selection_before);
        self.apply_edits([edit], selection_before, selection_before);
        if let Some(change) = format {
            self.change_format(change);
        }
        let selection = selection_after(&self.buffer);
        self.commit_transaction(selection).then_some(selection)
    }

    /// 開いているトランザクションで、保存に使う形式を変更する。
    fn change_format(&mut self, change: FormatChange) {
        self.line_diff.rebase_before_edit(&self.history);
        self.anchors
            .rebase_before_edit(&self.history, self.saved_node);
        self.history.record_format_change(change);
        self.restore_format(change.after);
        // 本文が変わらない場合も、保存する内容が変わったことをバージョンで区別する。
        self.revision = self.revision.next();
    }

    fn restore_format(&mut self, format: Option<FileFormat>) {
        self.format_override = format;
        // 末尾の改行は編集の範囲で表せないため、言語サーバーへは全文を送り直す。
        if let Some(changes) = &mut self.lsp_changes {
            changes.replace_all();
        }
    }

    pub fn undo(&mut self) -> Option<UndoRedoOutcome> {
        let entry = self.history.pop_undo()?;
        if let Some(change) = entry.format {
            self.restore_format(change.before);
        }
        let mut applied_edits = Vec::with_capacity(entry.edits.len());
        for edit in entry.edits.iter().rev() {
            let inverse = edit.inverse_edit();
            self.replace_text(inverse.clone());
            self.record_splice(edit, true);
            applied_edits.push(inverse);
        }
        self.line_diff
            .follow_edits(entry.edits.iter().rev().map(|edit| (edit, true)));
        self.line_diff.replay(&self.history);
        self.revision = self.revision.next();
        Some(UndoRedoOutcome {
            edits: applied_edits,
            selection: entry.selection_before.clamp(self.buffer.byte_len()),
            revision: self.revision,
        })
    }

    pub fn redo(&mut self) -> Option<UndoRedoOutcome> {
        let entry = self.history.pop_redo()?;
        if let Some(change) = entry.format {
            self.restore_format(change.after);
        }
        let mut applied_edits = Vec::with_capacity(entry.edits.len());
        for edit in &entry.edits {
            let forward = edit.forward_edit();
            self.replace_text(forward.clone());
            self.record_splice(edit, false);
            applied_edits.push(forward);
        }
        self.follow_line_diff(&entry.edits);
        self.line_diff.replay(&self.history);
        self.revision = self.revision.next();
        Some(UndoRedoOutcome {
            edits: applied_edits,
            selection: entry.selection_after.clamp(self.buffer.byte_len()),
            revision: self.revision,
        })
    }
}

/// 横スクロールの追従でカーソルの左右に残す表示列数。
const HORIZONTAL_SCROLL_MARGIN: usize = 5;

/// 狭い表示範囲では、カーソルが範囲内に収まるように余白を縮める。
fn horizontal_margin(viewport_columns: usize, cursor_width: usize) -> usize {
    HORIZONTAL_SCROLL_MARGIN.min(viewport_columns.saturating_sub(cursor_width) / 2)
}

/// `content_width` 列の行末と余白が表示範囲の右端に来る横スクロール位置。
fn max_scroll_left(content_width: usize, viewport_columns: usize) -> usize {
    let margin = horizontal_margin(viewport_columns, 1);
    (content_width + 1 + margin).saturating_sub(viewport_columns.max(1))
}

#[derive(Debug)]
pub struct EditorView {
    document_id: DocumentId,
    selection: Selection,
    granularity: SelectionGranularity,
    goal_column: Option<DisplayColumn>,
    composition: Option<Composition>,
    scroll_top_line: usize,
    scroll_left_column: DisplayColumn,
    /// 利用者が最後に見たカーソルの `(行, 表示列, 表示列数)`。現在の位置と違う場合と `None` の
    /// 場合は、次の追従でカーソルを表示範囲に入れる。
    seen_cursor: Option<(usize, usize, usize)>,
    /// 最後に追従したときの表示範囲の `(行数, 表示列数)`。追従していない場合と、表示していない
    /// 間にホイールで動かした場合は `None`。
    seen_viewport: Option<(usize, usize)>,
    /// 横スクロール位置が内容の幅に収まることを確かめた時点の、文書のバージョンと表示範囲の
    /// `(行数, 表示列数)`。まだ確かめていない場合と、タブ幅か文字の大きさが変わった場合は
    /// `None`。
    clamped_for: Option<(DocumentRevision, usize, usize)>,
}

impl EditorView {
    pub fn new(document_id: DocumentId) -> Self {
        Self {
            document_id,
            selection: Selection::cursor(ByteOffset::ZERO),
            granularity: SelectionGranularity::Char,
            goal_column: None,
            composition: None,
            scroll_top_line: 0,
            scroll_left_column: DisplayColumn::ZERO,
            seen_cursor: None,
            seen_viewport: None,
            clamped_for: None,
        }
    }

    /// First logical line shown in the viewport.
    pub fn scroll_top_line(&self) -> usize {
        self.scroll_top_line
    }

    /// Keeps the scroll position inside a document of `line_count` lines.
    pub fn clamp_scroll(&mut self, line_count: usize) {
        self.scroll_top_line = self.scroll_top_line.min(line_count.saturating_sub(1));
    }

    /// Scrolls the viewport without moving the cursor (negative `delta` scrolls up).
    pub fn scroll_by_lines(&mut self, delta: isize, line_count: usize) {
        self.scroll_top_line = self.scroll_top_line.saturating_add_signed(delta);
        self.clamp_scroll(line_count);
    }

    /// Scrolls the least amount needed to show `line` in a viewport of `capacity` lines.
    pub fn ensure_line_visible(&mut self, line: usize, capacity: usize, line_count: usize) {
        self.clamp_scroll(line_count);
        let capacity = capacity.max(1);
        if line < self.scroll_top_line {
            self.scroll_top_line = line;
        } else if line >= self.scroll_top_line + capacity {
            self.scroll_top_line = line + 1 - capacity;
        }
    }

    /// 最後に追従したときの大きさの表示範囲に、`(行, 左端の表示列, 表示列数)` のカーソルが
    /// 一部でも入るか。
    fn shows(&self, (line, column, width): (usize, usize, usize)) -> bool {
        self.seen_viewport.is_some_and(|(lines, columns)| {
            let top = self.scroll_top_line;
            let left = self.scroll_left_column.0;
            (top..top + lines).contains(&line) && column < left + columns && column + width > left
        })
    }

    /// 本文の表示範囲の左端の表示列。
    pub fn scroll_left_column(&self) -> DisplayColumn {
        self.scroll_left_column
    }

    /// 横スクロール位置を、`content_width` 列の行末と余白が表示範囲の右端に来る位置より右にしない。
    pub fn clamp_scroll_left(&mut self, content_width: usize, viewport_columns: usize) {
        let limit = max_scroll_left(content_width, viewport_columns);
        self.scroll_left_column.0 = self.scroll_left_column.0.min(limit);
    }

    /// カーソルを動かさずに横へスクロールする（負の `delta` は左）。右へは、`content_width` 列の
    /// 行末と余白が表示範囲の右端に来る位置までしか進まない。
    pub fn scroll_by_columns(
        &mut self,
        delta: isize,
        content_width: usize,
        viewport_columns: usize,
    ) {
        let left = self.scroll_left_column.0;
        let target = left.saturating_add_signed(delta);
        self.scroll_left_column.0 = if delta > 0 {
            // 上限より右にある場合に、右への操作で左へ戻さない。
            target
                .min(max_scroll_left(content_width, viewport_columns))
                .max(left)
        } else {
            target
        };
    }

    /// `column` から `width` 列のカーソルが左右の余白を保って表示されるように、最小の移動をする。
    pub fn ensure_columns_visible(
        &mut self,
        column: DisplayColumn,
        width: usize,
        viewport_columns: usize,
    ) {
        let capacity = viewport_columns.max(1);
        let width = width.max(1);
        let margin = horizontal_margin(capacity, width);
        let left = self.scroll_left_column.0;
        if column.0 < left + margin {
            self.scroll_left_column.0 = column.0.saturating_sub(margin);
        } else if column.0 + width + margin > left + capacity {
            self.scroll_left_column.0 = (column.0 + width + margin - capacity).min(column.0);
        }
    }

    pub fn document_id(&self) -> DocumentId {
        self.document_id
    }

    pub fn selection(&self) -> Selection {
        self.selection
    }

    pub fn set_selection(&mut self, selection: Selection) {
        self.selection = selection;
    }

    pub fn granularity(&self) -> SelectionGranularity {
        self.granularity
    }

    pub fn set_granularity(&mut self, granularity: SelectionGranularity) {
        self.granularity = granularity;
    }

    pub fn goal_column(&self) -> Option<DisplayColumn> {
        self.goal_column
    }

    pub fn set_goal_column(&mut self, goal_column: Option<DisplayColumn>) {
        self.goal_column = goal_column;
    }

    pub fn composition(&self) -> Option<&Composition> {
        self.composition.as_ref()
    }

    pub fn set_composition(&mut self, composition: Composition) {
        self.composition = Some(composition);
    }

    pub fn clear_composition(&mut self) -> Option<Composition> {
        self.composition.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_document_starts_clean_at_initial_revision() {
        let doc = Document::new(DocumentId(1));
        assert_eq!(doc.id(), DocumentId(1));
        assert_eq!(doc.revision(), DocumentRevision(0));
        assert!(!doc.is_dirty());
        assert!(doc.matches_revision(DocumentId(1), DocumentRevision(0)));
        assert!(!doc.matches_revision(DocumentId(1), DocumentRevision(1)));
        assert_eq!(doc.buffer().line_count(), 1);
        assert_eq!(doc.buffer().line_text(0).as_deref(), Some(""));
    }

    #[test]
    fn grouped_transaction_undoes_and_redoes_as_single_vim_unit() {
        // Simulate: `ciw` on "hello" -> type "日" -> type "本語" -> Esc
        let mut doc = Document::from_text(DocumentId(1), "hello world");
        let snap_before = doc.snapshot();
        let sel_before = Selection::cursor(ByteOffset(0));
        let sel_after = Selection::cursor(ByteOffset("日本語".len()));

        doc.begin_transaction(sel_before);
        doc.apply_edit(
            TextEdit::delete(ByteOffset(0)..ByteOffset(5)),
            sel_before,
            sel_before,
        );
        doc.apply_edit(
            TextEdit::insert(ByteOffset(0), "日"),
            sel_before,
            sel_before,
        );
        doc.apply_edit(
            TextEdit::insert(ByteOffset("日".len()), "本語"),
            sel_before,
            sel_after,
        );
        assert!(doc.commit_transaction(sel_after));

        assert_eq!(doc.buffer().line_text(0).as_deref(), Some("日本語 world"));
        assert_eq!(snap_before.line_text(0).as_deref(), Some("hello world"));
        assert!(doc.is_dirty());
        let rev_after_edit = doc.revision();

        // Single undo restores the original word and clean dirty state, while advancing revision.
        let undo = doc.undo().expect("undo should succeed");
        assert_eq!(doc.buffer().line_text(0).as_deref(), Some("hello world"));
        assert_eq!(undo.selection, sel_before);
        assert_eq!(undo.edits.len(), 3);
        assert!(!doc.is_dirty());
        assert!(doc.revision() > rev_after_edit);
        assert!(doc.undo().is_none());

        // Single redo reapplies the whole transaction.
        let redo = doc.redo().expect("redo should succeed");
        assert_eq!(doc.buffer().line_text(0).as_deref(), Some("日本語 world"));
        assert_eq!(redo.selection, sel_after);
        assert_eq!(redo.edits.len(), 3);
        assert!(doc.is_dirty());
        assert!(doc.revision() > undo.revision);
        assert!(doc.redo().is_none());
    }

    #[test]
    fn empty_transaction_does_not_create_history_or_dirty_state() {
        let mut doc = Document::from_text(DocumentId(1), "abc");
        let sel = Selection::cursor(ByteOffset(1));

        doc.begin_transaction(sel);
        assert!(!doc.is_dirty());
        assert!(!doc.commit_transaction(sel));
        assert!(!doc.is_dirty());
        assert_eq!(doc.revision(), DocumentRevision(0));
        assert!(!doc.history().can_undo());
    }

    #[test]
    fn new_edit_after_undo_clears_redo_and_keeps_saved_node_accurate() {
        let mut doc = Document::from_text(DocumentId(1), "a");
        let sel0 = Selection::cursor(ByteOffset(1));
        let sel1 = Selection::cursor(ByteOffset(2));

        doc.apply_edit(TextEdit::insert(ByteOffset(1), "b"), sel0, sel1);
        doc.mark_saved();
        assert!(!doc.is_dirty());

        // Undo moves away from saved node -> dirty.
        doc.undo().expect("undo to initial");
        assert!(doc.is_dirty());

        // Redo returns to saved node -> clean again.
        doc.redo().expect("redo to saved");
        assert!(!doc.is_dirty());

        // Undo then branch with a new edit -> redo cleared, saved node no longer current -> dirty.
        doc.undo().expect("undo again");
        doc.apply_edit(TextEdit::insert(ByteOffset(1), "c"), sel0, sel1);
        assert_eq!(doc.buffer().line_text(0).as_deref(), Some("ac"));
        assert!(!doc.history().can_redo());
        assert!(doc.is_dirty());
    }

    #[test]
    fn composition_stays_outside_document_until_committed() {
        let mut doc = Document::from_text(DocumentId(1), "hello");
        let mut view = EditorView::new(doc.id());
        let cursor = Selection::cursor(ByteOffset(5));
        view.set_selection(cursor);

        // IME preedit updates live on EditorView without touching Document.
        view.set_composition(
            Composition::new(ByteOffset(5)..ByteOffset(5), "にほんご").with_selected_range(0..12),
        );
        assert_eq!(
            view.composition().map(|c| c.text.as_str()),
            Some("にほんご")
        );
        assert_eq!(doc.buffer().line_text(0).as_deref(), Some("hello"));
        assert_eq!(doc.revision(), DocumentRevision(0));
        assert!(!doc.is_dirty());
        assert!(!doc.history().can_undo());

        // Canceling IME leaves Document completely untouched.
        let canceled = view.clear_composition();
        assert!(canceled.is_some());
        assert!(view.composition().is_none());
        assert_eq!(doc.revision(), DocumentRevision(0));
        assert!(!doc.is_dirty());

        // Committing confirmed IME text writes once through Document's transaction API.
        view.set_composition(Composition::new(ByteOffset(5)..ByteOffset(5), "日本語"));
        let comp = view.clear_composition().expect("composition present");
        let end = ByteOffset(comp.replace_range.start.0 + comp.text.len());
        doc.apply_edit(
            TextEdit::new(comp.replace_range, comp.text),
            cursor,
            Selection::cursor(end),
        );
        assert_eq!(doc.buffer().line_text(0).as_deref(), Some("hello日本語"));
        assert!(doc.is_dirty());
        assert!(doc.history().can_undo());
    }

    #[test]
    fn apply_transaction_batches_multiple_edits_into_one_undo_entry() {
        let mut doc = Document::from_text(DocumentId(1), "foo bar");
        let sel_before = Selection::cursor(ByteOffset(0));
        let sel_after = Selection::cursor(ByteOffset(3));

        let applied = doc.apply_transaction(
            [
                TextEdit::new(ByteOffset(0)..ByteOffset(3), "FOO"),
                TextEdit::new(ByteOffset(4)..ByteOffset(7), "BAR"),
            ],
            sel_before,
            sel_after,
        );
        assert_eq!(applied.len(), 2);
        assert_eq!(doc.buffer().line_text(0).as_deref(), Some("FOO BAR"));

        doc.undo().expect("undo batch");
        assert_eq!(doc.buffer().line_text(0).as_deref(), Some("foo bar"));
        assert!(!doc.is_dirty());
    }

    #[test]
    fn async_save_records_only_the_saved_history_node() {
        let mut doc = Document::from_text(DocumentId(1), "v0");
        let sel = Selection::cursor(ByteOffset(2));

        doc.apply_edit(TextEdit::insert(ByteOffset(2), " v1"), sel, sel);
        let node_v1 = doc.current_history_node();

        // User edits further before the async write for v1 finishes.
        doc.apply_edit(TextEdit::insert(ByteOffset(5), " v2"), sel, sel);
        doc.mark_saved_at(node_v1);

        // Document is still dirty because current state is v2, not v1.
        assert!(doc.is_dirty());

        // Undoing back to v1 makes the document clean again.
        doc.undo().expect("undo v2");
        assert_eq!(doc.buffer().line_text(0).as_deref(), Some("v0 v1"));
        assert!(!doc.is_dirty());
    }

    #[test]
    fn line_count_and_boundaries_handle_empty_and_trailing_newlines() {
        let empty = TextBuffer::new();
        assert_eq!(empty.line_count(), 1);
        assert_eq!(empty.line_start_byte(0), Some(ByteOffset(0)));
        assert_eq!(empty.line_end_byte(0), Some(ByteOffset(0)));
        assert_eq!(empty.line_text(0).as_deref(), Some(""));
        assert_eq!(empty.line_text(1), None);

        let trailing_lf = TextBuffer::from_text("a\n");
        assert_eq!(trailing_lf.line_count(), 2);
        assert_eq!(trailing_lf.line_text(0).as_deref(), Some("a"));
        assert_eq!(trailing_lf.line_text(1).as_deref(), Some(""));
        assert_eq!(trailing_lf.line_start_byte(1), Some(ByteOffset(2)));
        assert_eq!(trailing_lf.line_end_byte(1), Some(ByteOffset(2)));

        let crlf = TextBuffer::from_text("foo\r\nbar\r\n");
        assert_eq!(crlf.line_count(), 3);
        assert_eq!(crlf.line_text(0).as_deref(), Some("foo"));
        assert_eq!(crlf.line_text(1).as_deref(), Some("bar"));
        assert_eq!(crlf.line_text(2).as_deref(), Some(""));
        assert_eq!(crlf.line_end_byte(0), Some(ByteOffset(3)));
        assert_eq!(crlf.line_start_byte(1), Some(ByteOffset(5)));
    }

    #[test]
    fn utf16_and_lsp_conversions_handle_japanese_and_zwj_emoji() {
        let text = "a\t日本👨‍👩‍👧‍👦\n次";
        let buf = TextBuffer::from_text(text);

        assert_eq!(buf.byte_to_utf16(ByteOffset(0)), Utf16Offset(0));
        assert_eq!(buf.byte_to_utf16(ByteOffset(2)), Utf16Offset(2));
        assert_eq!(buf.byte_to_utf16(ByteOffset(8)), Utf16Offset(4));
        assert_eq!(buf.byte_to_utf16(ByteOffset(33)), Utf16Offset(15));
        assert_eq!(buf.byte_to_utf16(ByteOffset(34)), Utf16Offset(16));
        assert_eq!(buf.byte_to_utf16(ByteOffset(37)), Utf16Offset(17));

        assert_eq!(buf.utf16_to_byte(Utf16Offset(4)), ByteOffset(8));
        assert_eq!(buf.utf16_to_byte(Utf16Offset(15)), ByteOffset(33));
        assert_eq!(buf.utf16_to_byte(Utf16Offset(5)), ByteOffset(8));
        assert_eq!(buf.utf16_to_byte(Utf16Offset(999)), buf.byte_len());

        assert_eq!(buf.byte_to_line_utf16(ByteOffset(34)), (1, 0));
        assert_eq!(buf.byte_to_line_utf16(ByteOffset(37)), (1, 1));
        assert_eq!(buf.line_utf16_to_byte(1, 1), Some(ByteOffset(37)));
        assert_eq!(buf.line_utf16_to_byte(1, 99), Some(ByteOffset(37)));
        assert_eq!(buf.line_utf16_to_byte(2, 0), None);
    }

    #[test]
    fn grapheme_navigation_respects_zwj_emoji_and_crlf() {
        let buf = TextBuffer::from_text("a日👨‍👩‍👧‍👦\r\nb");

        assert_eq!(buf.next_grapheme_boundary(ByteOffset(0)), ByteOffset(1));
        assert_eq!(buf.next_grapheme_boundary(ByteOffset(1)), ByteOffset(4));
        assert_eq!(buf.next_grapheme_boundary(ByteOffset(4)), ByteOffset(29));
        assert_eq!(buf.next_grapheme_boundary(ByteOffset(29)), ByteOffset(31));
        assert_eq!(buf.next_grapheme_boundary(ByteOffset(31)), ByteOffset(32));

        assert_eq!(buf.prev_grapheme_boundary(ByteOffset(32)), ByteOffset(31));
        assert_eq!(buf.prev_grapheme_boundary(ByteOffset(31)), ByteOffset(29));
        assert_eq!(buf.prev_grapheme_boundary(ByteOffset(29)), ByteOffset(4));
        assert_eq!(buf.prev_grapheme_boundary(ByteOffset(4)), ByteOffset(1));
        assert_eq!(buf.prev_grapheme_boundary(ByteOffset(1)), ByteOffset(0));
        assert_eq!(buf.prev_grapheme_boundary(ByteOffset(0)), ByteOffset(0));
    }

    #[test]
    fn display_column_handles_tabs_and_wide_chars() {
        let buf = TextBuffer::from_text("a\t日本\nabcdefgh");
        assert_eq!(
            buf.byte_to_display_column(ByteOffset(0), 4),
            DisplayColumn(0)
        );
        assert_eq!(
            buf.byte_to_display_column(ByteOffset(1), 4),
            DisplayColumn(1)
        );
        assert_eq!(
            buf.byte_to_display_column(ByteOffset(2), 4),
            DisplayColumn(4)
        );
        assert_eq!(
            buf.byte_to_display_column(ByteOffset(5), 4),
            DisplayColumn(6)
        );
        assert_eq!(
            buf.byte_to_display_column(ByteOffset(8), 4),
            DisplayColumn(8)
        );

        assert_eq!(
            buf.display_column_to_byte(0, DisplayColumn(0), 4),
            ByteOffset(0)
        );
        assert_eq!(
            buf.display_column_to_byte(0, DisplayColumn(2), 4),
            ByteOffset(1)
        );
        assert_eq!(
            buf.display_column_to_byte(0, DisplayColumn(4), 4),
            ByteOffset(2)
        );
        assert_eq!(
            buf.display_column_to_byte(0, DisplayColumn(5), 4),
            ByteOffset(2)
        );
        assert_eq!(
            buf.display_column_to_byte(0, DisplayColumn(6), 4),
            ByteOffset(5)
        );
        assert_eq!(
            buf.display_column_to_byte(0, DisplayColumn(99), 4),
            ByteOffset(8)
        );
    }

    #[test]
    fn point_conversion_clamps_out_of_bounds_safely() {
        let buf = TextBuffer::from_text("日本\nab");
        assert_eq!(buf.byte_to_point(ByteOffset(3)), Point::new(0, 3));
        assert_eq!(buf.byte_to_point(ByteOffset(7)), Point::new(1, 0));
        assert_eq!(buf.point_to_byte(Point::new(0, 4)), ByteOffset(3));
        assert_eq!(buf.point_to_byte(Point::new(0, 99)), ByteOffset(6));
        assert_eq!(buf.point_to_byte(Point::new(99, 99)), ByteOffset(9));
    }

    #[test]
    fn selection_and_editor_view_track_direction_granularity_and_goal_column() {
        let sel = Selection::new(ByteOffset(10), ByteOffset(3));
        assert!(!sel.is_empty());
        assert!(sel.is_reversed());
        assert_eq!(sel.start(), ByteOffset(3));
        assert_eq!(sel.end(), ByteOffset(10));
        assert_eq!(sel.byte_range(), ByteOffset(3)..ByteOffset(10));
        assert_eq!(
            sel.clamp(ByteOffset(6)),
            Selection::new(ByteOffset(6), ByteOffset(3))
        );

        let mut view = EditorView::new(DocumentId(42));
        assert_eq!(view.document_id(), DocumentId(42));
        assert!(view.selection().is_empty());
        assert_eq!(view.granularity(), SelectionGranularity::Char);
        assert_eq!(view.goal_column(), None);

        view.set_selection(sel);
        view.set_granularity(SelectionGranularity::Line);
        view.set_goal_column(Some(DisplayColumn(12)));
        assert_eq!(view.selection(), sel);
        assert_eq!(view.granularity(), SelectionGranularity::Line);
        assert_eq!(view.goal_column(), Some(DisplayColumn(12)));
    }

    #[test]
    fn reload_resets_history_but_keeps_the_revision_increasing() {
        let mut doc = Document::from_text(DocumentId(1), "a");
        let sel = Selection::cursor(ByteOffset(0));
        doc.apply_edit(TextEdit::insert(ByteOffset(0), "b"), sel, sel);
        let revision = doc.revision();
        let node = doc.current_history_node();

        doc.reload_from_text("from disk");

        assert_eq!(doc.revision(), revision.next());
        assert!(!doc.is_dirty());
        assert!(!doc.history().can_undo());
        assert_ne!(doc.current_history_node(), node);
    }

    #[test]
    fn a_document_used_on_its_own_does_not_accumulate_view_updates() {
        let mut doc = Document::from_text(DocumentId(1), "a");
        let sel = Selection::cursor(ByteOffset(0));

        doc.apply_edit(TextEdit::insert(ByteOffset(0), "b\n"), sel, sel);
        doc.undo();
        doc.redo();

        assert!(doc.take_splices().is_empty());
    }

    #[test]
    fn view_scroll_is_logical_and_clamped_to_the_document() {
        let mut view = EditorView::new(DocumentId(1));
        view.scroll_by_lines(5, 10);
        assert_eq!(view.scroll_top_line(), 5);
        view.scroll_by_lines(100, 10);
        assert_eq!(view.scroll_top_line(), 9);
        view.scroll_by_lines(-100, 10);
        assert_eq!(view.scroll_top_line(), 0);

        view.ensure_line_visible(20, 5, 30);
        assert_eq!(view.scroll_top_line(), 16);
        view.ensure_line_visible(3, 5, 30);
        assert_eq!(view.scroll_top_line(), 3);
        view.clamp_scroll(2);
        assert_eq!(view.scroll_top_line(), 1);
    }
}
