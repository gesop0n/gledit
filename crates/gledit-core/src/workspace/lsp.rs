//! 開いている文書と言語サーバーの対応（ADR-0020）と、本文の同期（ADR-0022）。
//!
//! 文書ごとにLSPプロジェクトルートを呼び出し側で解決し、言語とルートの組ごとに1つの
//! サーバーを起動する。組を使う文書がなくなると停止する。準備を終えたサーバーには文書を
//! `didOpen` で開き、以後の編集を `didChange` で送る。送る本文は、保存するファイルの内容と
//! 同じになるように末尾の改行を含める。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use serde_json::json;

use super::diagnostics::SelectedDiagnostic;
use super::files::ActiveSave;
use super::{DocumentEntry, Workspace};
use crate::config::LspSpec;
use crate::effect::{ProjectCache, RequestId, WorkspaceEffect};
use crate::file_io::FileFormat;
use crate::language::{LanguageId, language_key_for_path};
use crate::lsp::{
    Availability, EnvironmentSource, LspCommand, LspEvent, LspManager, LspNotice, LspServerId,
    LspServerKey, LspServerState, ReadyServer, ServerCapabilities, ServerGeneration, SyncKind,
    file_uri, language_id,
};
use crate::{ByteOffset, DocumentId, DocumentRevision, TextSnapshot};

const NO_LANGUAGE_SERVER: &str = "No language server for this buffer";
pub(super) const LSP_NOT_READY: &str = "LSP: language server is not ready";

#[derive(Debug, Default)]
pub(super) struct LspState {
    pub(super) manager: LspManager,
    documents: HashMap<DocumentId, LspDocument>,
    /// 診断が届くか消えるたびに増える番号。
    pub(super) diagnostics_revision: u64,
    /// `]d` / `[d` で選んだ診断（ADR-0025）。
    pub(super) selected_diagnostic: Option<SelectedDiagnostic>,
    /// 呼び出し側が知らせた、外部コマンドの基本の環境の取得元。
    environment: Option<EnvironmentSource>,
    /// アプリの終了で停止した後は、起動し直さない。
    shutting_down: bool,
}

/// 言語サーバーを使う文書。
#[derive(Debug)]
struct LspDocument {
    path: PathBuf,
    language: &'static str,
    root: Root,
    /// キャッシュを破棄してルートを解決し直している要求。結果が届くまでは、今のルートを使う。
    re_resolving: Option<RequestId>,
    /// 準備を終えたサーバーと同期している間だけ値を持つ。
    opened: Option<OpenedDocument>,
}

/// サーバーと同期している文書の状態。
#[derive(Debug)]
struct OpenedDocument {
    server: LspServerId,
    generation: ServerGeneration,
    uri: String,
    /// 最後に送った本文のバージョン。`didOpen` が1で、`didChange` ごとに増やす。
    version: i32,
    /// サーバーへ最後に送った本文の、文書のバージョン。本文を送っていない場合は `None`。
    sent: Option<DocumentRevision>,
    /// サーバーが持つ本文の末尾の改行。ない場合は空文字列。
    final_line_break: &'static str,
    /// 待っている [`WorkspaceEffect::ScheduleLspSync`] の要求と、要求した時点の本文のバージョン。
    scheduled: Option<(RequestId, DocumentRevision)>,
}

/// サーバーが持つ本文のバージョン。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SyncedVersion {
    server: LspServerId,
    generation: ServerGeneration,
    version: i32,
}

/// 保存を始めた時点の内容とサーバーの状態。保存の成功後に `didSave` を送るかどうかを決める。
#[derive(Debug)]
pub(super) struct LspSave {
    revision: DocumentRevision,
    snapshot: TextSnapshot,
    format: FileFormat,
    /// 保存する内容を送り終えたバージョン。文書自身のファイルへの保存として始めていないか、
    /// サーバーで開いていなかった場合は `None`。
    synced: Option<SyncedVersion>,
}

#[derive(Debug)]
enum Root {
    /// この要求の結果を待っている。
    Resolving(RequestId),
    Resolved(PathBuf),
}

impl LspDocument {
    fn key(&self) -> Option<LspServerKey> {
        match &self.root {
            Root::Resolving(_) => None,
            Root::Resolved(root) => Some(LspServerKey {
                language: self.language.to_string(),
                root: root.clone(),
            }),
        }
    }
}

/// `:lsp-info` に表示する、アクティブな文書の登録内容。
pub(super) struct Registration<'a> {
    /// 解決を待っている間は `None`。
    pub(super) root: Option<&'a Path>,
    pub(super) server: Option<LspServerKey>,
}

impl Workspace {
    /// `document` が使う言語サーバーの状態。サーバーを使わない文書と、ルートの解決を待っている
    /// 文書は `None`。
    pub fn language_server_state(&self, document: DocumentId) -> Option<LspServerState> {
        self.lsp
            .manager
            .state(&self.lsp.documents.get(&document)?.key()?)
    }

    /// `document` の言語サーバーが対応する機能。サーバーを使わない文書と、準備を終えていない
    /// サーバーでは `None`。
    pub fn language_server_capabilities(
        &self,
        document: DocumentId,
    ) -> Option<&ServerCapabilities> {
        self.lsp
            .manager
            .capabilities(&self.lsp.documents.get(&document)?.key()?)
    }

    /// 言語サーバーを使う文書の登録。言語サーバーを使わない文書は `None`。
    pub(super) fn lsp_registration(&self, document: DocumentId) -> Option<Registration<'_>> {
        let registered = self.lsp.documents.get(&document)?;
        let root = match &registered.root {
            Root::Resolving(_) => None,
            Root::Resolved(root) => Some(root.as_path()),
        };
        Some(Registration {
            root,
            server: registered.key(),
        })
    }

    pub(super) fn command_environment(&self) -> Option<EnvironmentSource> {
        self.lsp.environment
    }

    pub(super) fn on_command_environment_ready(&mut self, source: EnvironmentSource) {
        self.lsp.environment = Some(source);
    }

    /// 呼び出し側のキャッシュを破棄させてから、Rustの文書のルートを解決し直す（ADR-0062）。
    pub(super) fn invalidate_project_cache(&mut self, cache: ProjectCache) {
        self.effects
            .push(WorkspaceEffect::InvalidateProjectCache(cache));
        self.resolve_rust_roots_again();
    }

    /// `Cargo.toml` の内容が変わると、クレートが属するワークスペースが変わり得る。リンク経由で
    /// 書き換えるファイルは、指定した表記とリンクを解決したパスの両方を渡す。
    pub(super) fn invalidate_cache_for_changed_files<'a>(
        &mut self,
        paths: impl IntoIterator<Item = &'a Path>,
    ) {
        if paths
            .into_iter()
            .any(|path| path.file_name() == Some(OsStr::new("Cargo.toml")))
        {
            self.invalidate_project_cache(ProjectCache::WorkspaceRoots);
        }
    }

    fn resolve_rust_roots_again(&mut self) {
        let mut documents: Vec<DocumentId> = self
            .lsp
            .documents
            .iter()
            .filter(|(_, registered)| registered.language == "rust")
            .map(|(&document, _)| document)
            .collect();
        documents.sort_by_key(|document| document.0);
        for document in documents {
            let request = self.alloc_request_id();
            let workspace_root = self.workspace_root();
            let Some(registered) = self.lsp.documents.get_mut(&document) else {
                continue;
            };
            match &mut registered.root {
                Root::Resolving(current) => *current = request,
                Root::Resolved(_) => registered.re_resolving = Some(request),
            }
            let path = registered.path.clone();
            let language = LanguageId::new(registered.language);
            self.effects.push(WorkspaceEffect::ResolveLspRoot {
                request,
                document,
                language,
                path,
                workspace_root,
            });
        }
    }

    /// アプリを終了する前に呼び、すべての言語サーバーへ終了を指示する。以後は起動し直さない。
    ///
    /// 呼び出し側は返した指示を実行し、[`Self::has_running_language_servers`] が `false` に
    /// なるまで、イベントの反映と指示の実行を続ける。
    pub fn shutdown_language_servers(&mut self) -> Vec<LspCommand> {
        self.lsp.shutting_down = true;
        // 以後は文書の開閉を反映しないため、ここで診断を破棄する。
        for entry in self.documents.values_mut() {
            if entry.document.clear_diagnostics() {
                self.lsp.diagnostics_revision += 1;
            }
        }
        self.lsp.manager.sync(&BTreeMap::new());
        self.lsp.manager.take_commands()
    }

    /// 終了を待っているものを含めて、言語サーバーのプロセスが残っているか。
    pub fn has_running_language_servers(&self) -> bool {
        self.lsp.manager.has_running()
    }

    /// 開いている文書に合わせて、ルートの解決、サーバーの起動と停止、文書の開閉を要求する。
    pub(super) fn sync_language_servers(&mut self) {
        // 終了を指示した後は、`shutdown` の応答に続く `exit` などを取り出すだけにする。
        if !self.lsp.shutting_down {
            let wanted = self.wanted_language_servers();
            self.lsp.manager.sync(&wanted);
            self.open_language_documents();
            self.schedule_lsp_syncs();
        }
        self.emit_lsp_commands();
    }

    /// 言語サーバーの状態機械にたまった指示を、呼び出し側へ渡す要求にする。
    pub(super) fn emit_lsp_commands(&mut self) {
        let commands = self.lsp.manager.take_commands();
        self.effects
            .extend(commands.into_iter().map(WorkspaceEffect::Lsp));
    }

    /// 開いている文書が使うサーバー。ルートが分からない文書は、解決を要求する。
    fn wanted_language_servers(&mut self) -> BTreeMap<LspServerKey, LspSpec> {
        let config = self.settings.config();
        let targets: Vec<_> = self
            .document_ids()
            .into_iter()
            .filter_map(|document| {
                let file = self.documents[&document].file.as_ref()?;
                // 言語は開いた名前で判定する。ルートは、同じディレクトリが別のサーバーに
                // ならないように、リンクや `..` を解決したパスから探す。
                let language = language_key_for_path(&file.path)?;
                let spec = config.lsp_for_language(language)?;
                Some((document, file.canonical_path.clone(), language, spec))
            })
            .collect();
        let mut stale: Vec<DocumentId> = self
            .lsp
            .documents
            .iter()
            .filter(|(id, registered)| {
                !targets.iter().any(|(document, path, language, _)| {
                    document == *id && *path == registered.path && *language == registered.language
                })
            })
            .map(|(&id, _)| id)
            .collect();
        stale.sort_by_key(|document| document.0);
        // 使う文書がなくなったサーバーを停止する前に、文書を閉じる。
        for document in stale {
            self.close_language_document(document);
        }

        // リンク先の変更で、2つの文書が同じファイルになることがある。同じURIを重ねて開かない
        // ように、登録済みの文書を残し、ほかの文書はそれを閉じるまで登録しない。
        let mut registered_paths: HashSet<PathBuf> = self
            .lsp
            .documents
            .values()
            .map(|registered| registered.path.clone())
            .collect();
        let mut wanted = BTreeMap::new();
        for (document, path, language, spec) in targets {
            if let Some(registered) = self.lsp.documents.get(&document) {
                if let Some(key) = registered.key() {
                    wanted.insert(key, spec);
                }
                continue;
            }
            if !registered_paths.insert(path.clone()) {
                continue;
            }
            let request = self.alloc_request_id();
            self.lsp.documents.insert(
                document,
                LspDocument {
                    path: path.clone(),
                    language,
                    root: Root::Resolving(request),
                    re_resolving: None,
                    opened: None,
                },
            );
            self.effects.push(WorkspaceEffect::ResolveLspRoot {
                request,
                document,
                language: LanguageId::new(language),
                path,
                workspace_root: self.workspace_root(),
            });
        }
        wanted
    }

    /// 準備を終えたサーバーに、まだ開いていない文書を現在の本文で開く。再起動したサーバーも
    /// 同じで、それまでの未送信の変更は捨てる。準備を終えた状態ではなくなったサーバーの文書は、
    /// 開いていないものとして扱う。
    fn open_language_documents(&mut self) {
        for document in self.document_ids() {
            let Some(registered) = self.lsp.documents.get_mut(&document) else {
                continue;
            };
            let ready = registered
                .key()
                .and_then(|key| self.lsp.manager.ready_server(&key));
            let current = registered
                .opened
                .as_ref()
                .map(|opened| (opened.server, opened.generation));
            if ready.as_ref().map(|server| (server.id, server.generation)) == current {
                continue;
            }
            let entry = self
                .documents
                .get_mut(&document)
                .expect("the document is open");
            // 入れ替わる前のサーバーの診断は残さない。
            if entry.document.clear_diagnostics() {
                self.lsp.diagnostics_revision += 1;
            }
            let Some(server) = ready else {
                registered.opened = None;
                entry.document.stop_change_tracking();
                continue;
            };
            if server.capabilities.sync.change == SyncKind::None {
                entry.document.stop_change_tracking();
            } else {
                entry.document.start_change_tracking();
            }
            let uri = file_uri(&registered.path);
            let final_line_break = current_final_line_break(entry);
            if server.capabilities.sync.open_close {
                let params = json!({"textDocument": {
                    "uri": uri,
                    "languageId": language_id(registered.language, &registered.path),
                    "version": 1,
                    "text": text_of(entry),
                }});
                self.lsp.manager.notify(
                    server.id,
                    server.generation,
                    "textDocument/didOpen",
                    params,
                );
            }
            registered.opened = Some(OpenedDocument {
                server: server.id,
                generation: server.generation,
                uri,
                version: 1,
                sent: server
                    .capabilities
                    .sync
                    .open_close
                    .then(|| entry.document.revision()),
                final_line_break,
                scheduled: None,
            });
        }
    }

    /// 文書を閉じたか、パスや言語が変わった文書を、サーバーで閉じて登録を取り消す。
    fn close_language_document(&mut self, document: DocumentId) {
        // 未送信の変更は送らずに捨てる。パスが変わった文書の本文は、閉じるURIの内容ではない。
        let Some(registered) = self.lsp.documents.remove(&document) else {
            return;
        };
        self.close_in_server(document, registered.opened);
    }

    /// ルートが変わった文書を今のサーバーで閉じる。次の同期で、新しいルートのサーバーに開く。
    fn move_language_document(&mut self, document: DocumentId, root: PathBuf) {
        let Some(registered) = self.lsp.documents.get_mut(&document) else {
            return;
        };
        registered.root = Root::Resolved(root);
        let opened = registered.opened.take();
        self.close_in_server(document, opened);
    }

    fn close_in_server(&mut self, document: DocumentId, opened: Option<OpenedDocument>) {
        if let Some(entry) = self.documents.get_mut(&document) {
            entry.document.stop_change_tracking();
            if entry.document.clear_diagnostics() {
                self.lsp.diagnostics_revision += 1;
            }
        }
        let Some(opened) = opened else {
            return;
        };
        let sync = self
            .lsp
            .manager
            .sync_options(opened.server, opened.generation);
        if sync.is_some_and(|sync| sync.open_close) {
            let params = json!({"textDocument": {"uri": opened.uri}});
            self.lsp.manager.notify(
                opened.server,
                opened.generation,
                "textDocument/didClose",
                params,
            );
        }
    }

    /// 未送信の変更がある文書に、送信の時期を知らせるように要求する。本文が変わるたびに要求し
    /// 直すため、連続する入力の間は送らない。文書自身のファイルへ書き込んでいる間は要求せず、
    /// 書き込み中の変更を `didSave` より後に送る。保存前の整形中はまだ書き込んでいないため、
    /// 要求する。
    fn schedule_lsp_syncs(&mut self) {
        let unscheduled: Vec<(DocumentId, DocumentRevision)> = self
            .document_ids()
            .into_iter()
            .filter_map(|document| {
                let entry = &self.documents[&document];
                if entry
                    .save
                    .as_ref()
                    .is_some_and(ActiveSave::is_writing_own_file)
                {
                    return None;
                }
                let current = &entry.document;
                let opened = self.lsp.documents.get(&document)?.opened.as_ref()?;
                let revision = current.revision();
                let waiting = opened.scheduled.is_some_and(|(_, at)| at == revision);
                (current.has_pending_changes() && !waiting).then_some((document, revision))
            })
            .collect();
        for (document, revision) in unscheduled {
            let request = self.alloc_request_id();
            if let Some(opened) = self
                .lsp
                .documents
                .get_mut(&document)
                .and_then(|registered| registered.opened.as_mut())
            {
                opened.scheduled = Some((request, revision));
            }
            self.effects
                .push(WorkspaceEffect::ScheduleLspSync { request, document });
        }
    }

    /// 最新の要求の待ち時間が過ぎた場合に、未送信の変更を送る。
    pub(super) fn on_lsp_sync_due(&mut self, request: RequestId, document: DocumentId) {
        let latest = self
            .lsp
            .documents
            .get(&document)
            .and_then(|registered| registered.opened.as_ref())
            .and_then(|opened| opened.scheduled)
            .is_some_and(|(current, _)| current == request);
        if latest {
            self.flush_lsp_changes(document);
        }
    }

    /// `document` の未送信の変更を、待たずに `textDocument/didChange` で送る指示を追加する
    /// （ADR-0022）。定義ジャンプのように、サーバーの本文が最新である必要がある要求の直前に呼ぶ。
    /// 指示は次の [`Self::take_effects`] が返す。
    ///
    /// 保存中に呼んで変更を送ると、サーバーの本文が保存する内容より新しくなるため、その保存の
    /// `didSave` は送らない。
    pub fn flush_lsp_changes(&mut self, document: DocumentId) {
        let Some(opened) = self
            .lsp
            .documents
            .get_mut(&document)
            .and_then(|registered| registered.opened.as_mut())
        else {
            return;
        };
        let Some(entry) = self.documents.get_mut(&document) else {
            return;
        };
        let Some(mut changes) = entry.document.take_pending_changes() else {
            return;
        };
        opened.scheduled = None;
        let Some(sync) = self
            .lsp
            .manager
            .sync_options(opened.server, opened.generation)
        else {
            return;
        };
        // 末尾の改行はバッファの外にあり、編集の範囲で表せないため、有無が変わる場合は全文を送る。
        // 本文を一度も送っていないサーバーの内容には差分を重ねられないため、この場合も全文を送る。
        let final_line_break = current_final_line_break(entry);
        if opened.sent.is_none() || opened.final_line_break != final_line_break {
            changes.replace_all();
            opened.final_line_break = final_line_break;
        }
        opened.version = opened.version.saturating_add(1);
        let params = json!({
            "textDocument": {"uri": opened.uri, "version": opened.version},
            "contentChanges": changes.content_changes(sync.change, || text_of(entry)),
        });
        self.lsp.manager.notify(
            opened.server,
            opened.generation,
            "textDocument/didChange",
            params,
        );
        opened.sent = Some(entry.document.revision());
    }

    /// 保存を始めるときに呼ぶ。文書自身のファイルへの保存（`own`）では、未送信の変更を先に送り、
    /// サーバーの本文を保存する内容にそろえる。
    pub(super) fn prepare_lsp_save(
        &mut self,
        document: DocumentId,
        own: bool,
        snapshot: TextSnapshot,
        format: FileFormat,
    ) -> LspSave {
        if own {
            self.flush_lsp_changes(document);
        }
        let entry = &self.documents[&document];
        LspSave {
            revision: entry.document.revision(),
            snapshot,
            // 差し戻しで変わった形式は、保存の要求にも後から反映する（ADR-0047）。
            format: entry.document.format_override().unwrap_or(format),
            synced: own.then(|| self.synced_version(document)).flatten(),
        }
    }

    fn synced_version(&self, document: DocumentId) -> Option<SyncedVersion> {
        let opened = self.lsp.documents.get(&document)?.opened.as_ref()?;
        Some(SyncedVersion {
            server: opened.server,
            generation: opened.generation,
            version: opened.version,
        })
    }

    /// `server` で開いている、すべての文書の未送信の変更を [`Self::flush_lsp_changes`] で送る。
    /// 応答がどの文書の位置も指し得る要求の直前に呼ぶ。
    pub(super) fn flush_server_lsp_changes(&mut self, server: LspServerId) {
        for document in self.document_ids() {
            let opened_here = self
                .lsp
                .documents
                .get(&document)
                .and_then(|registered| registered.opened.as_ref())
                .is_some_and(|opened| opened.server == server);
            if opened_here {
                self.flush_lsp_changes(document);
            }
        }
    }

    /// 文書自身のファイルへの保存が成功した後に呼ぶ。サーバーの本文が保存した内容と同じ場合に
    /// `didSave` を送る。解決したパスが変わった文書は、次の同期で閉じて開き直すため、何もしない。
    pub(super) fn on_lsp_document_saved(&mut self, document: DocumentId, save: &LspSave) {
        let saved = self.documents[&document]
            .file
            .as_ref()
            .map(|file| &file.canonical_path);
        let registered = self.lsp.documents.get(&document);
        if registered.map(|registered| &registered.path) != saved {
            return;
        }
        match save.synced {
            // 保存中に送った変更があるか、サーバーが入れ替わった。
            Some(synced) if self.synced_version(document) != Some(synced) => return,
            Some(_) => {}
            // 保存を始めてから編集していなければ、未送信の変更は保存した内容に含まれる。
            None if self.documents[&document].document.revision() == save.revision => {
                self.flush_lsp_changes(document);
            }
            None => return,
        }
        let Some(opened) = self
            .lsp
            .documents
            .get(&document)
            .and_then(|registered| registered.opened.as_ref())
        else {
            return;
        };
        let Some(options) = self
            .lsp
            .manager
            .sync_options(opened.server, opened.generation)
            .and_then(|sync| sync.save)
        else {
            return;
        };
        let (server, generation) = (opened.server, opened.generation);
        let mut params = json!({"textDocument": {"uri": opened.uri}});
        if options.include_text {
            let text = save
                .snapshot
                .slice_to_string(ByteOffset::ZERO..save.snapshot.byte_len());
            params["text"] = with_final_line_break(text, save.format).into();
        }
        self.lsp
            .manager
            .notify(server, generation, "textDocument/didSave", params);
        // 全文を送った場合は、サーバーの本文が保存した内容になる。保存中に編集していれば、
        // 現在の本文とは異なるままになる。
        if options.include_text
            && let Some(opened) = self
                .lsp
                .documents
                .get_mut(&document)
                .and_then(|registered| registered.opened.as_mut())
        {
            opened.sent = Some(save.revision);
        }
    }

    pub(super) fn on_lsp_root_resolved(
        &mut self,
        request: RequestId,
        document: DocumentId,
        root: PathBuf,
    ) {
        let Some(registered) = self.lsp.documents.get_mut(&document) else {
            return;
        };
        match &registered.root {
            Root::Resolving(current) if *current == request => {
                registered.root = Root::Resolved(root);
            }
            Root::Resolved(current) if registered.re_resolving == Some(request) => {
                let changed = *current != root;
                registered.re_resolving = None;
                if changed {
                    self.move_language_document(document, root);
                }
            }
            _ => {}
        }
    }

    pub(super) fn on_lsp_event(&mut self, event: LspEvent) {
        match self.lsp.manager.handle_event(event) {
            Some(LspNotice::Status(message)) => {
                if !self.showing_save_error {
                    self.report_after_config_notice(message);
                }
            }
            Some(LspNotice::Diagnostics {
                server,
                generation,
                params,
            }) => self.receive_diagnostics(server, generation, &params),
            Some(LspNotice::Response {
                server,
                generation,
                request,
                result,
            }) => self.on_lsp_response(server, generation, request, result),
            None => {}
        }
    }

    /// `document` についてのリクエストを送るサーバーと、文書のURI。送れない場合は、ステータス
    /// バーに表示する理由を返す。
    pub(super) fn lsp_request_target(
        &self,
        document: DocumentId,
    ) -> Result<(ReadyServer, String), String> {
        let Some(registered) = self.lsp.documents.get(&document) else {
            return Err(NO_LANGUAGE_SERVER.to_string());
        };
        match registered
            .key()
            .map(|key| self.lsp.manager.availability(&key))
        {
            Some(Availability::Ready(server)) => registered
                .opened
                .as_ref()
                .map(|opened| (server, opened.uri.clone()))
                .ok_or_else(|| LSP_NOT_READY.to_string()),
            Some(Availability::Failed(reason)) => Err(reason),
            Some(Availability::Starting) | None => Err(LSP_NOT_READY.to_string()),
        }
    }

    /// `document` の要求と置き換えを、今も `server` の `generation` が担当しているか。サーバーは
    /// LSPプロジェクトルートごとに別のため、再起動だけでなくルートの変更でも `false` になる。
    pub(super) fn is_serving(
        &self,
        document: DocumentId,
        server: LspServerId,
        generation: ServerGeneration,
    ) -> bool {
        self.lsp_request_target(document)
            .is_ok_and(|(current, _)| (current.id, current.generation) == (server, generation))
    }

    /// `document` のルートを解決し直している間は、置き換えを許可する範囲が定まらない。
    pub(super) fn is_resolving_root_again(&self, document: DocumentId) -> bool {
        self.lsp
            .documents
            .get(&document)
            .is_some_and(|registered| registered.re_resolving.is_some())
    }

    /// `server` の `generation` のプロセスへ `document` の本文を送っていれば、最後に送った
    /// バージョンと、それが現在の本文かどうか。変更を受け取らないサーバーは、編集した後の本文を
    /// 持たない。
    pub(super) fn lsp_sent_text(
        &self,
        server: LspServerId,
        generation: ServerGeneration,
        document: DocumentId,
    ) -> Option<(i32, bool)> {
        self.lsp.manager.sync_options(server, generation)?;
        let opened = self
            .lsp
            .documents
            .get(&document)?
            .opened
            .as_ref()
            .filter(|opened| opened.server == server && opened.generation == generation)?;
        let current = self.documents.get(&document)?.document.revision();
        opened.sent.map(|sent| (opened.version, sent == current))
    }

    /// `server` の `generation` のプロセスで `path` を開いている文書と、最後に送ったバージョン。
    pub(super) fn synced_document(
        &self,
        server: LspServerId,
        generation: ServerGeneration,
        path: &Path,
    ) -> Option<(DocumentId, i32)> {
        self.lsp.manager.sync_options(server, generation)?;
        self.lsp
            .documents
            .iter()
            .find_map(|(&document, registered)| {
                let opened = registered.opened.as_ref()?;
                (registered.path == path
                    && opened.server == server
                    && opened.generation == generation)
                    .then_some((document, opened.version))
            })
    }

    /// `:lsp-restart`。
    pub(super) fn restart_language_server(&mut self) {
        // 開いた直後の文書も対象にできるように、登録を最新にする。
        self.sync_language_servers();
        // 起動し直すサーバーは、`direnv` の環境とルートを解決し直して使う。
        self.invalidate_project_cache(ProjectCache::All);
        let document = self.view().document_id();
        let message = match self.lsp.documents.get(&document) {
            None => NO_LANGUAGE_SERVER.to_string(),
            Some(registered) => match registered
                .key()
                .and_then(|key| self.lsp.manager.restart(&key))
            {
                Some(program) => format!("LSP: restarting {program}"),
                None => "LSP: still finding the project root".to_string(),
            },
        };
        self.status_message = Some(message);
    }
}

/// 言語サーバーを使う文書はファイルを持つ。
fn format_of(entry: &DocumentEntry) -> FileFormat {
    entry.file_format().unwrap_or_default()
}

/// 現在の本文を保存するときに、後ろに付ける改行。
pub(super) fn current_final_line_break(entry: &DocumentEntry) -> &'static str {
    format_of(entry).final_line_break(entry.document.buffer().is_empty())
}

/// 言語サーバーへ送る現在の本文の全体。
fn text_of(entry: &DocumentEntry) -> String {
    let buffer = entry.document.buffer();
    let text = buffer.slice_to_string(ByteOffset::ZERO..buffer.byte_len());
    with_final_line_break(text, format_of(entry))
}

/// バッファの内容 `text` を、`format` で保存するファイルと同じように改行で終える。
fn with_final_line_break(mut text: String, format: FileFormat) -> String {
    text.push_str(format.final_line_break(text.is_empty()));
    text
}
