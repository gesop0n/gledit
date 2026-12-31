//! 開いている文書と言語サーバーの対応（ADR-0020）。
//!
//! 文書ごとにLSPプロジェクトルートを呼び出し側で解決し、言語とルートの組ごとに1つの
//! サーバーを起動する。組を使う文書がなくなると停止する。

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

use serde_json::Value;

use super::Workspace;
use crate::DocumentId;
use crate::config::LspSpec;
use crate::effect::{RequestId, WorkspaceEffect};
use crate::language::{LanguageId, language_key_for_path};
use crate::lsp::{LspCommand, LspEvent, LspManager, LspNotice, LspServerKey, LspServerState};

#[derive(Debug, Default)]
pub(super) struct LspState {
    pub(super) manager: LspManager,
    documents: HashMap<DocumentId, LspDocument>,
    /// アプリの終了で停止した後は、起動し直さない。
    shutting_down: bool,
}

/// 言語サーバーを使う文書。
#[derive(Debug)]
struct LspDocument {
    path: PathBuf,
    language: &'static str,
    root: Root,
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

impl Workspace {
    /// `document` が使う言語サーバーの状態。サーバーを使わない文書と、ルートの解決を待っている
    /// 文書は `None`。
    pub fn language_server_state(&self, document: DocumentId) -> Option<LspServerState> {
        self.lsp
            .manager
            .state(&self.lsp.documents.get(&document)?.key()?)
    }

    /// アプリを終了する前に呼び、すべての言語サーバーへ終了を指示する。以後は起動し直さない。
    ///
    /// 呼び出し側は返した指示を実行し、[`Self::has_running_language_servers`] が `false` に
    /// なるまで、イベントの反映と指示の実行を続ける。
    pub fn shutdown_language_servers(&mut self) -> Vec<LspCommand> {
        self.lsp.shutting_down = true;
        self.lsp.manager.sync(&BTreeMap::new());
        self.lsp.manager.take_commands()
    }

    /// 終了を待っているものを含めて、言語サーバーのプロセスが残っているか。
    pub fn has_running_language_servers(&self) -> bool {
        self.lsp.manager.has_running()
    }

    /// 開いている文書に合わせて、ルートの解決と、サーバーの起動と停止を要求する。
    pub(super) fn sync_language_servers(&mut self) {
        // 終了を指示した後は、`shutdown` の応答に続く `exit` などを取り出すだけにする。
        if !self.lsp.shutting_down {
            let wanted = self.wanted_language_servers();
            self.lsp.manager.sync(&wanted);
        }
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
        self.lsp.documents.retain(|id, registered| {
            targets.iter().any(|(document, path, language, _)| {
                document == id && *path == registered.path && *language == registered.language
            })
        });

        let mut wanted = BTreeMap::new();
        for (document, path, language, spec) in targets {
            if let Some(registered) = self.lsp.documents.get(&document) {
                if let Some(key) = registered.key() {
                    wanted.insert(key, spec);
                }
                continue;
            }
            let request = self.alloc_request_id();
            self.lsp.documents.insert(
                document,
                LspDocument {
                    path: path.clone(),
                    language,
                    root: Root::Resolving(request),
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

    pub(super) fn on_lsp_root_resolved(
        &mut self,
        request: RequestId,
        document: DocumentId,
        root: PathBuf,
    ) {
        if let Some(registered) = self.lsp.documents.get_mut(&document)
            && matches!(registered.root, Root::Resolving(current) if current == request)
        {
            registered.root = Root::Resolved(root);
        }
    }

    pub(super) fn on_lsp_event(&mut self, event: LspEvent) {
        match self.lsp.manager.handle_event(event) {
            Some(LspNotice::Status(message)) => {
                if !self.showing_save_error {
                    self.report_after_config_notice(message);
                }
            }
            Some(LspNotice::Diagnostics(params)) => self.receive_diagnostics(params),
            None => {}
        }
    }

    /// `textDocument/publishDiagnostics` の内容を受け取る。診断の保持と表示は後続のIssueで
    /// 追加するため、今は受け取るだけにする。
    fn receive_diagnostics(&mut self, _params: Value) {}

    /// `:lsp-restart`。
    pub(super) fn restart_language_server(&mut self) {
        // 開いた直後の文書も対象にできるように、登録を最新にする。
        self.sync_language_servers();
        let document = self.view().document_id();
        let message = match self.lsp.documents.get(&document) {
            None => "No language server for this buffer".to_string(),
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
