//! 言語サーバーによるリネーム（`<Space>rn`）とコードアクション（`<Space>ca`）（ADR-0056）。
//!
//! どちらもサーバーが返す `WorkspaceEdit` を、確認画面を経て複数ファイル編集（ADR-0051）で
//! 適用する。

use std::collections::{BTreeSet, HashMap};
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{Map, Value, json};

use super::lsp::current_final_line_break;
use super::lsp_request::Origin;
use super::{DiskState, Overlay, PaneFocus, Workspace};
use crate::effect::{RequestId, WorkspaceEffect};
use crate::lsp::{
    CodeAction, DocumentDiagnostic, LspRequestKind, LspServerId, ServerGeneration, SourcePosition,
    has_command, parse_code_actions, parse_workspace_edit,
};
use crate::multi_edit::{
    FileEdits, FileSnapshots, MULTI_FILE_EDIT_COUNT_LIMIT, MULTI_FILE_EDIT_FILE_LIMIT,
    MultiFileEditError, Requester, ServerCopy, ServerEdit, SourceEdits,
};
use crate::selection::SelectionGranularity;
use crate::vim::{CommandLineKind, VimMode};
use crate::{ByteOffset, DocumentId, DocumentRevision, word};

const SERVER_COMMAND_NOT_SUPPORTED: &str =
    "LSP: code actions that run a server command are not supported";
const NO_EDIT_IN_CODE_ACTION: &str = "LSP: code action has no edit";
const SERVER_RESTARTED: &str = "LSP: the language server restarted";
const SERVER_CHANGED: &str = "LSP: the language server of this file changed";

#[derive(Debug, Default)]
pub(super) struct LspEditState {
    /// 直前に送った要求の前提。応答を `WorkspaceEdit` にするまで保つ。
    basis: Option<EditBasis>,
    /// 新しい名前を入力している間だけ値を持つ。
    rename: Option<RenameInput>,
    /// コードアクションの一覧を開く前に、ファイルの状態の記録を待っている間だけ値を持つ。
    listing: Option<ListedActions>,
}

#[derive(Debug)]
struct ListedActions {
    request: RequestId,
    actions: Vec<CodeAction>,
}

/// 要求を送った時点の状態。応答の置き換えを適用できるかを確認する。
#[derive(Debug)]
struct EditBasis {
    server: LspServerId,
    generation: ServerGeneration,
    /// LSPプロジェクトルート。置き換えるファイルはこの中に限る（ADR-0017）。
    root: PathBuf,
    origin: Origin,
    /// 開いていた文書の本文のバージョン。
    revisions: HashMap<DocumentId, DocumentRevision>,
    /// コードアクションの一覧を受け取った時点の、置き換える対象の開いていないファイル。一覧から
    /// 選んだ置き換えは、この内容の位置を指す。
    snapshots: Option<Arc<FileSnapshots>>,
    /// 確認画面に表示する操作の名前。
    title: String,
}

#[derive(Debug)]
struct RenameInput {
    server: LspServerId,
    generation: ServerGeneration,
    origin: Origin,
    old_name: String,
}

impl Workspace {
    /// `<Space>rn`。サーバーが `prepareRename` に対応すれば、名前を変更できるかを先に尋ねる。
    pub(super) fn start_rename(&mut self) {
        if !self.showing_save_error {
            self.clear_status();
        }
        // 開いた直後の文書も、サーバーの対象にする。
        self.sync_language_servers();
        let (server, _) = match self.lsp_request_server(LspRequestKind::Rename) {
            Ok(target) => target,
            Err(reason) => return self.report_lsp_request(reason),
        };
        if self.active_entry().is_saving() {
            return self
                .report_lsp_request("LSP: rename is not available while saving".to_string());
        }
        if server.capabilities.supports(LspRequestKind::PrepareRename) {
            return self.send_edit_request(LspRequestKind::PrepareRename, Map::new(), "Rename");
        }
        let origin = self.origin();
        match self.word_under(origin.head) {
            Some(name) => {
                self.open_rename_input(server.id, server.generation, origin, &name);
            }
            None => self.report_lsp_request("LSP: no symbol under the cursor".to_string()),
        }
    }

    /// `prepareRename` の応答から初期値を決めて、新しい名前の入力欄を開く。
    pub(super) fn on_prepare_rename(&mut self, result: &Value) {
        let Some(basis) = self.lsp_edit.basis.take() else {
            return;
        };
        let name = match self.prepared_name(result, basis.origin.head) {
            Ok(name) => name,
            Err(reason) => return self.report_lsp_request(reason.to_string()),
        };
        // 続きのキーが名前の入力欄へ渡らないように、入力の途中では開かない。
        if self.pending_keys().is_some() {
            return;
        }
        self.open_rename_input(basis.server, basis.generation, basis.origin, &name);
    }

    /// 応答の3つの形式（範囲、範囲と初期値、`defaultBehavior`）から初期値を求める。
    fn prepared_name(&self, result: &Value, head: ByteOffset) -> Result<String, &'static str> {
        const CANNOT_RENAME: &str = "LSP: this symbol cannot be renamed";
        const INVALID: &str = "LSP: the server returned an invalid rename range";
        if result.is_null() {
            return Err(CANNOT_RENAME);
        }
        if let Some(default) = result.get("defaultBehavior") {
            return match default.as_bool() {
                Some(true) => self.word_under(head).ok_or(CANNOT_RENAME),
                _ => Err(CANNOT_RENAME),
            };
        }
        if let Some(placeholder) = result.get("placeholder") {
            return placeholder.as_str().map(str::to_string).ok_or(INVALID);
        }
        let buffer = self.document().buffer();
        let offset = |name| {
            let position = result.get(name)?;
            let number = |field| usize::try_from(position.get(field)?.as_u64()?).ok();
            buffer.line_utf16_to_byte(number("line")?, number("character")?)
        };
        match (offset("start"), offset("end")) {
            (Some(start), Some(end)) if start < end => Ok(buffer.slice_to_string(start..end)),
            _ => Err(INVALID),
        }
    }

    fn word_under(&self, head: ByteOffset) -> Option<String> {
        let buffer = self.document().buffer();
        word::word_at(buffer, head).map(|range| buffer.slice_to_string(range))
    }

    fn open_rename_input(
        &mut self,
        server: LspServerId,
        generation: ServerGeneration,
        origin: Origin,
        name: &str,
    ) {
        self.interrupt_pending_open();
        self.vim.enter_command_line(CommandLineKind::RenameSymbol);
        self.vim.push_command_text(name);
        self.command_composition = None;
        self.history.stop_browsing();
        self.lsp_edit.rename = Some(RenameInput {
            server,
            generation,
            origin,
            old_name: self.vim.command_buffer().to_string(),
        });
    }

    /// 入力欄を開いた後に、本文、表示、フォーカスが変わった場合と、保存を始めた場合や
    /// サーバーが入れ替わった場合は、入力欄を閉じる。
    pub(super) fn discard_stale_rename_input(&mut self) {
        let Some(input) = &self.lsp_edit.rename else {
            return;
        };
        if !self.is_entering_symbol_name() {
            // `Esc` などで閉じた入力欄。
            self.lsp_edit.rename = None;
            return;
        }
        let stale = !self.shows(input.origin)
            || self.pane_focus != PaneFocus::Editor
            || self.active_entry().is_saving()
            || !self.is_serving(input.origin.document(), input.server, input.generation);
        if stale {
            self.close_rename_input();
        }
    }

    pub(super) fn close_rename_input(&mut self) {
        if self.lsp_edit.rename.take().is_some() && self.is_entering_symbol_name() {
            self.cancel_command_line();
        }
    }

    fn is_entering_symbol_name(&self) -> bool {
        self.vim.mode() == VimMode::Command
            && self.vim.command_line_kind() == CommandLineKind::RenameSymbol
    }

    /// 新しい名前の確定。空か、変更前と同じ名前の場合は何もしない。
    pub(super) fn confirm_rename(&mut self, name: &str) {
        let Some(input) = self.lsp_edit.rename.take() else {
            return;
        };
        if name.is_empty() || name == input.old_name || !self.shows(input.origin) {
            return;
        }
        if !self.showing_save_error {
            self.clear_status();
        }
        let (line, character) = self
            .document()
            .buffer()
            .byte_to_line_utf16(input.origin.head);
        let arguments = Map::from_iter([
            (
                "position".to_string(),
                json!({"line": line, "character": character}),
            ),
            ("newName".to_string(), json!(name)),
        ]);
        let title = format!("Rename {} to {name}", input.old_name);
        self.send_edit_request(LspRequestKind::Rename, arguments, &title);
    }

    pub(super) fn on_rename(&mut self, result: &Value) {
        self.apply_workspace_edit(result);
    }

    /// `<Space>ca`。カーソル位置か選択範囲と、そこに重なる診断を送る。
    pub(super) fn request_code_actions(&mut self) {
        if !self.showing_save_error {
            self.clear_status();
        }
        self.sync_language_servers();
        let server = match self.lsp_request_server(LspRequestKind::CodeAction) {
            Ok((server, _)) => server,
            Err(reason) => return self.report_lsp_request(reason),
        };
        if self.active_entry().is_saving() {
            return self
                .report_lsp_request("LSP: code action is not available while saving".to_string());
        }
        let range = match self.vim.mode() {
            VimMode::Visual { granularity } => {
                let range = self.selected_range(granularity);
                self.vim.leave_visual();
                self.editor().exit_visual();
                range
            }
            _ => {
                let head = self.view().selection().head;
                head..head
            }
        };
        let diagnostics: Vec<Value> = self
            .document()
            .diagnostics()
            .filter(|diagnostics| {
                diagnostics.server == server.id && diagnostics.generation == server.generation
            })
            .into_iter()
            .flat_map(|diagnostics| &diagnostics.items)
            .filter(|diagnostic| overlaps(&diagnostic.range, &range))
            .map(|diagnostic| self.published_diagnostic(diagnostic))
            .collect();
        let arguments = Map::from_iter([
            ("range".to_string(), self.lsp_range(range)),
            (
                "context".to_string(),
                // `1` は利用者の操作による要求（`CodeActionTriggerKind.Invoked`）。
                json!({"diagnostics": diagnostics, "triggerKind": 1}),
            ),
        ]);
        self.send_edit_request(LspRequestKind::CodeAction, arguments, "Code action");
    }

    fn selected_range(&self, granularity: SelectionGranularity) -> Range<ByteOffset> {
        let selection = self.view().selection();
        let buffer = self.document().buffer();
        match granularity {
            SelectionGranularity::Char => {
                selection.start()..buffer.next_grapheme_boundary(selection.end())
            }
            SelectionGranularity::Line => {
                let line = |at| buffer.byte_to_point(at).line;
                let start = buffer.line_start_byte(line(selection.start()));
                let end = buffer.line_end_byte(line(selection.end()));
                start.unwrap_or(selection.start())..end.unwrap_or(selection.end())
            }
        }
    }

    /// 通知の要素のまま送り返すと、サーバーは対応する修正を照合できる。位置が変わった場合は、
    /// サーバーが指した範囲の現在の位置にする。
    fn published_diagnostic(&self, diagnostic: &DocumentDiagnostic) -> Value {
        let mut published = diagnostic.published.clone();
        if diagnostic.moved {
            let source = &diagnostic.source;
            published["range"] = json!({
                "start": self.source_position(source.start),
                "end": self.source_position(source.end),
            });
        }
        published
    }

    fn source_position(&self, position: SourcePosition) -> Value {
        let entry = self.active_entry();
        let buffer = entry.document.buffer();
        match position {
            SourcePosition::Byte(at) => self.lsp_position(at),
            SourcePosition::AfterFinalNewline if current_final_line_break(entry).is_empty() => {
                self.lsp_position(buffer.byte_len())
            }
            SourcePosition::AfterFinalNewline => {
                json!({"line": buffer.line_count(), "character": 0})
            }
        }
    }

    fn lsp_range(&self, range: Range<ByteOffset>) -> Value {
        json!({
            "start": self.lsp_position(range.start),
            "end": self.lsp_position(range.end),
        })
    }

    fn lsp_position(&self, at: ByteOffset) -> Value {
        let (line, character) = self.document().buffer().byte_to_line_utf16(at);
        json!({"line": line, "character": character})
    }

    /// `codeAction` の応答を一覧にする。置き換える対象があれば、状態を記録してから開く。
    pub(super) fn show_code_actions(&mut self, result: &Value) {
        let actions = parse_code_actions(result);
        if actions.is_empty() {
            return self.report_lsp_request("No code actions available".to_string());
        }
        // 続きのキーが一覧の検索欄へ渡らないように、入力の途中では開かない。
        if self.pending_keys().is_some() {
            return;
        }
        let targets = self.edit_targets(&actions);
        if targets.is_empty() {
            return self.open_code_actions(actions, FileSnapshots::default());
        }
        let Some(basis) = &self.lsp_edit.basis else {
            return;
        };
        let root = self.resolve_path(&basis.root);
        let open = self.open_file_paths(&targets);
        let request = self.alloc_request_id();
        self.lsp_edit.listing = Some(ListedActions { request, actions });
        self.effects.push(WorkspaceEffect::SnapshotFiles {
            request,
            root,
            targets,
            open,
        });
    }

    /// 適用できる可能性がある候補の、置き換える対象。
    fn edit_targets(&self, actions: &[CodeAction]) -> Vec<PathBuf> {
        let targets: BTreeSet<PathBuf> = actions
            .iter()
            // コマンドを持つ候補は実行できないため、対象を読み込まない。
            .filter(|action| !has_command(&action.value))
            .filter_map(|action| action.value.get("edit"))
            // 解釈できない置き換えと、上限を超える置き換えは、選んだときに拒否する。
            .filter_map(|edit| parse_workspace_edit(edit).ok())
            .filter(|documents| {
                let edits: usize = documents.iter().map(|document| document.edits.len()).sum();
                documents.len() <= MULTI_FILE_EDIT_FILE_LIMIT
                    && edits <= MULTI_FILE_EDIT_COUNT_LIMIT
            })
            .flatten()
            .map(|document| document.path)
            .collect();
        targets
            .into_iter()
            .map(|path| self.resolve_path(&path))
            .collect()
    }

    /// 開いている文書のファイルのパス。別の表記かどうかは、ファイルシステムを参照する側で
    /// 調べる。保存すると `targets` を名前にする文書の分も含める。
    fn open_file_paths(&self, targets: &[PathBuf]) -> Vec<PathBuf> {
        let naming = targets
            .iter()
            .filter(|path| self.find_document(path).is_some())
            .cloned();
        self.documents
            .values()
            .filter_map(|entry| entry.file.as_ref())
            .flat_map(|file| [file.path.clone(), file.canonical_path.clone()])
            .chain(naming)
            .collect()
    }

    pub(super) fn on_files_snapshotted(&mut self, request: RequestId, snapshots: FileSnapshots) {
        let Some(listed) = self
            .lsp_edit
            .listing
            .take_if(|listed| listed.request == request)
        else {
            return;
        };
        // 記録を待つ間に、ほかの操作を始めていれば開かない。
        let current = self.lsp_edit.basis.as_ref().is_some_and(|basis| {
            self.shows(basis.origin)
                && self.is_serving(basis.origin.document(), basis.server, basis.generation)
        });
        if current && self.is_idle() && !self.active_entry().is_saving() {
            self.open_code_actions(listed.actions, snapshots);
        }
    }

    fn open_code_actions(&mut self, actions: Vec<CodeAction>, snapshots: FileSnapshots) {
        if let Some(basis) = &mut self.lsp_edit.basis {
            basis.snapshots = Some(Arc::new(snapshots));
        }
        self.open_code_action_picker(actions);
    }

    /// 一覧の準備を取りやめる。
    pub(super) fn drop_code_action_listing(&mut self) {
        self.lsp_edit.listing = None;
    }

    /// 対象の表示が変わった場合は一覧の準備を取りやめ、サーバーが停止か再起動した場合は、
    /// 開いている一覧も閉じる。
    pub(super) fn discard_stale_code_actions(&mut self) {
        let listed = self.overlay() == Some(Overlay::CodeActionPicker);
        if self.lsp_edit.listing.is_none() && !listed {
            return;
        }
        let Some(basis) = &self.lsp_edit.basis else {
            return;
        };
        if !self.is_serving(basis.origin.document(), basis.server, basis.generation) {
            // プロセスが残っていれば、再起動ではなくルートの変更で担当が変わっている。
            let message = match self
                .lsp
                .manager
                .sync_options(basis.server, basis.generation)
            {
                Some(_) => SERVER_CHANGED,
                None => SERVER_RESTARTED,
            };
            self.lsp_edit.listing = None;
            if listed {
                self.close_picker();
                // サーバーの失敗を知らせるメッセージがあれば残す。
                self.status_message
                    .get_or_insert_with(|| message.to_string());
            }
        } else if !listed
            && (!self.shows(basis.origin)
                || self.pane_focus != PaneFocus::Editor
                || self.vim.mode() != VimMode::Normal
                || self.overlay().is_some()
                || self.active_entry().is_saving())
        {
            self.lsp_edit.listing = None;
        }
    }

    /// 一覧で選んだ候補を適用する。編集の内容がなければ、`codeAction/resolve` で取得する。
    pub(super) fn run_code_action(&mut self, action: &Value) {
        let Some(basis) = &mut self.lsp_edit.basis else {
            return;
        };
        if let Some(title) = action.get("title").and_then(Value::as_str) {
            basis.title = crate::lsp::single_line(title);
        }
        let (server, generation, origin) = (basis.server, basis.generation, basis.origin);
        if !self.shows(origin) {
            return self.report_lsp_request("LSP: code action canceled".to_string());
        }
        // 再起動したサーバーへは送れず、前のサーバーの置き換えは古い内容を指すことがある。
        let current = match self.lsp_request_target(self.view().document_id()) {
            Ok((current, _)) => current,
            Err(reason) => return self.report_lsp_request(reason),
        };
        if (current.id, current.generation) != (server, generation) {
            return self.report_lsp_request(SERVER_RESTARTED.to_string());
        }
        // コマンドはサーバー側で任意の処理を実行するため、実行しない。
        if has_command(action) {
            return self.report_lsp_request(SERVER_COMMAND_NOT_SUPPORTED.to_string());
        }
        if self.active_entry().is_saving() {
            return self
                .report_lsp_request("LSP: code action is not available while saving".to_string());
        }
        if let Some(edit) = action.get("edit").filter(|edit| !edit.is_null()) {
            return self.apply_workspace_edit(edit);
        }
        if !current
            .capabilities
            .supports(LspRequestKind::CodeActionResolve)
        {
            return self.report_lsp_request(NO_EDIT_IN_CODE_ACTION.to_string());
        }
        // 解決した置き換えは解決した時点の内容を指すため、一覧を受け取った時点とは照合しない。
        if let Some(basis) = &mut self.lsp_edit.basis {
            basis.snapshots = None;
        }
        let arguments = action.as_object().cloned().unwrap_or_default();
        self.send_lsp_request_with(LspRequestKind::CodeActionResolve, arguments);
    }

    pub(super) fn on_code_action_resolved(&mut self, result: &Value) {
        if has_command(result) {
            return self.report_lsp_request(SERVER_COMMAND_NOT_SUPPORTED.to_string());
        }
        match result.get("edit").filter(|edit| !edit.is_null()) {
            Some(edit) => self.apply_workspace_edit(edit),
            None => self.report_lsp_request(NO_EDIT_IN_CODE_ACTION.to_string()),
        }
    }

    /// 要求を送り、応答の置き換えを確認するための状態を控える。
    fn send_edit_request(
        &mut self,
        kind: LspRequestKind,
        arguments: Map<String, Value>,
        title: &str,
    ) {
        let origin = self.origin();
        let Some(server) = self.send_lsp_request_with(kind, arguments) else {
            return;
        };
        let revisions = self
            .documents
            .iter()
            .map(|(&id, entry)| (id, entry.document.revision()))
            .collect();
        self.lsp_edit.listing = None;
        self.lsp_edit.basis = Some(EditBasis {
            server: server.id,
            generation: server.generation,
            root: server.root,
            origin,
            revisions,
            snapshots: None,
            title: title.to_string(),
        });
    }

    /// `edit` の適用の確認画面を開く。適用できない内容が1件でもあれば、全体を中止する。
    fn apply_workspace_edit(&mut self, edit: &Value) {
        let Some(basis) = self.lsp_edit.basis.take() else {
            return;
        };
        let document = self.view().document_id();
        // 別のルートのサーバーが返した置き換えは、許可する範囲が今の文書と異なる。
        if !self.is_serving(document, basis.server, basis.generation)
            || self.is_resolving_root_again(document)
        {
            return self.report_lsp_request(format!(
                "{} canceled, nothing changed: {}",
                basis.title,
                MultiFileEditError::ServerChanged(PathBuf::new()).reason()
            ));
        }
        // 応答や選択を待つ間に、要求元がディスクと食い違うことがある。
        if let Some(reason) = self.unsynced_origin(basis.server, basis.generation, document) {
            return self.report_lsp_request(format!(
                "{} canceled, nothing changed: {reason}",
                basis.title
            ));
        }
        let documents = match parse_workspace_edit(edit) {
            Ok(documents) => documents,
            Err(error) => {
                return self.report_lsp_request(format!(
                    "{} canceled, nothing changed: {}",
                    basis.title,
                    error.reason()
                ));
            }
        };
        if documents.is_empty() {
            return self.report_lsp_request(format!("{}: no changes", basis.title));
        }
        let server = ServerEdit {
            versions: documents
                .iter()
                .filter_map(|document| Some((document.path.clone(), document.version?)))
                .collect(),
            documents: self.server_copies(&basis),
            requester: self.requester(&basis),
            snapshots: basis.snapshots,
        };
        let files = documents
            .into_iter()
            .map(|document| FileEdits {
                path: document.path,
                edits: SourceEdits::Utf16(document.edits),
            })
            .collect();
        self.review_multi_file_edit(basis.title, &basis.root, files, Some(server));
    }

    /// `server` が `document` の現在の本文を持たない場合は、その理由を返す。置き換えの対象で
    /// ない要求元も、その本文をもとに置き換えを決められるため、要求する前に確かめる。
    pub(super) fn unsynced_origin(
        &self,
        server: LspServerId,
        generation: ServerGeneration,
        document: DocumentId,
    ) -> Option<String> {
        // 理由の文言はパスを含まないため、パスは空にする。
        let error = match self.server_copy(server, generation, document) {
            ServerCopy::Diverged => MultiFileEditError::ExternalChange(PathBuf::new()),
            ServerCopy::Unsaved => MultiFileEditError::UnsavedChanges(PathBuf::new()),
            ServerCopy::Outdated => MultiFileEditError::OutdatedServerText(PathBuf::new()),
            _ => return None,
        };
        Some(error.reason())
    }

    pub(super) fn server_copy(
        &self,
        server: LspServerId,
        generation: ServerGeneration,
        document: DocumentId,
    ) -> ServerCopy {
        let entry = &self.documents[&document];
        match self.lsp_sent_text(server, generation, document) {
            Some((version, true)) => ServerCopy::Current { version },
            _ if entry.document.is_dirty() => ServerCopy::Unsaved,
            Some((_, false)) => ServerCopy::Outdated,
            // 元に戻すで未保存の変更がなくなっても、ディスクの内容とは食い違ったままになる。
            None if entry.disk != DiskState::InSync || entry.reload.is_some() => {
                ServerCopy::Diverged
            }
            None => ServerCopy::Disk,
        }
    }

    /// 応答を受け付けるのは要求元を表示している間だけのため、アクティブな文書を要求元にする。
    fn requester(&self, basis: &EditBasis) -> Option<Requester> {
        let entry = self.active_entry();
        Some(Requester {
            server: basis.server,
            generation: basis.generation,
            document: self.view().document_id(),
            revision: entry.document.revision(),
            path: entry.file.as_ref()?.canonical_path.clone(),
        })
    }

    /// 開いている文書ごとに、本文がサーバーが置き換えの位置を決めた内容かを調べる。
    fn server_copies(&self, basis: &EditBasis) -> HashMap<DocumentId, ServerCopy> {
        self.documents
            .iter()
            .map(|(&id, entry)| {
                let copy = if basis.revisions.get(&id) != Some(&entry.document.revision()) {
                    ServerCopy::ChangedSinceRequest
                } else {
                    self.server_copy(basis.server, basis.generation, id)
                };
                (id, copy)
            })
            .collect()
    }
}

/// 診断が、カーソル位置（空の `target`）か選択範囲に重なるか。
fn overlaps(diagnostic: &Range<ByteOffset>, target: &Range<ByteOffset>) -> bool {
    if target.is_empty() {
        diagnostic.start == target.start || diagnostic.contains(&target.start)
    } else if diagnostic.is_empty() {
        target.contains(&diagnostic.start)
    } else {
        diagnostic.start < target.end && target.start < diagnostic.end
    }
}
