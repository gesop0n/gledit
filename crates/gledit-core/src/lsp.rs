//! 常駐する言語サーバーとの接続を管理する、純同期の状態機械（ADR-0020）と、文書同期の
//! 通知（ADR-0022）、位置の応答の解釈（ADR-0024、ADR-0030）、サーバーの対応機能（ADR-0028）、
//! ホバーの応答の解釈（ADR-0032）、ドキュメント内シンボルの応答の解釈（ADR-0045）、要求の
//! 取り消し（ADR-0052）、ワークスペースシンボルの応答の解釈（ADR-0053）、コードアクションと
//! `WorkspaceEdit` の応答の解釈（ADR-0056）、補完の応答の解釈（ADR-0057）。
//!
//! このクレートはプロセスを起動しない。状態機械は [`LspCommand`] で起動、送信、停止を指示し、
//! 呼び出し側がその結果を [`LspEvent`] として返す。

mod capabilities;
mod code_action;
mod completion;
mod diagnostics;
mod hover;
mod launch;
mod location;
mod rpc;
mod symbols;
mod sync;
mod uri;
mod workspace_edit;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

pub(crate) use capabilities::LspRequestKind;
pub use capabilities::{CodeActionOptions, CompletionOptions, RenameOptions, ServerCapabilities};
pub(crate) use code_action::{CodeAction, has_command, parse_code_actions};
pub(crate) use completion::{
    AdditionalEdits, CompletionEntry, MAX_INSERT_BYTES, parse_additional_edits, parse_completion,
};
pub(crate) use diagnostics::SourcePosition;
pub use diagnostics::{DiagnosticSeverity, DocumentDiagnostic, DocumentDiagnostics};
pub(crate) use diagnostics::{PublishedDiagnostics, parse_publish_diagnostics};
pub(crate) use hover::parse_hover;
pub use launch::{EnvironmentSource, ServerLaunch};
pub(crate) use location::{LocationTarget, Locations, parse_locations};
pub use rpc::{FrameDecoder, JsonRpcError, JsonRpcId, JsonRpcMessage, encode_frame};
pub(crate) use symbols::{
    DocumentSymbols, WorkspaceSymbols, parse_document_symbols, parse_workspace_symbols,
};
pub(crate) use sync::{
    LspContentChange, PendingLspChanges, SyncKind, TextDocumentSync, language_id,
};
pub use uri::{file_uri, path_from_file_uri};
pub(crate) use workspace_edit::parse_workspace_edit;

use crate::config::{Config, LspSpec};
use crate::effect::RequestId;

/// この時間内の自動再起動が [`RESTART_LIMIT`] 回を超えたサーバーは、再起動しない。
const RESTART_WINDOW: Duration = Duration::from_secs(60);
const RESTART_LIMIT: usize = 3;
/// `window/showMessage` の `MessageType` のうち、表示する `Error` と `Warning`。
const SHOWN_MESSAGE_TYPES: [u64; 2] = [1, 2];

/// サーバーを起動する単位。同じ言語でも、プロジェクトルートが違えば別のサーバーにする。
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct LspServerKey {
    /// [`language_key_for_path`](crate::language_key_for_path) の言語キー。
    pub language: String,
    /// LSPプロジェクトルート。
    pub root: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct LspServerId(pub u64);

/// プロセスを起動するたびに増える番号。古いプロセスのイベントを捨てるために使う。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ServerGeneration(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LspServerState {
    /// プロセスの起動を待っている。
    Starting,
    /// `initialize` の応答を待っている。
    Initializing,
    Ready,
    /// 終了を待っている。
    Stopping,
    Stopped,
    /// 起動できないか、繰り返し終了した。`:lsp-restart` か設定の変更まで起動しない。
    Failed,
}

/// 呼び出し側が実行する、サーバーのプロセスへの操作。
#[derive(Debug, Clone, PartialEq)]
pub enum LspCommand {
    /// `root` をカレントディレクトリにして起動し、[`LspEvent::Started`] か
    /// [`LspEvent::StartFailed`] を返す。
    StartServer {
        server: LspServerId,
        generation: ServerGeneration,
        program: String,
        args: Vec<String>,
        root: PathBuf,
    },
    /// 指示した順に標準入力へ書く。起動の完了前に指示されることがある。
    SendMessage {
        server: LspServerId,
        generation: ServerGeneration,
        message: JsonRpcMessage,
    },
    /// プロセスを停止する。呼び出し側は猶予時間の間、後続の [`Self::SendMessage`]（`exit`通知）
    /// を送って終了を待ち、終了しなければ強制終了する。どちらの場合も [`LspEvent::Exited`] を
    /// 返す。
    StopServer {
        server: LspServerId,
        generation: ServerGeneration,
    },
    /// プロセスを起動するルートの環境を評価し直し、起動した時点と変わっていれば
    /// [`LspEvent::EnvironmentChanged`] を返す（ADR-0063）。
    CheckEnvironment {
        server: LspServerId,
        generation: ServerGeneration,
    },
}

/// サーバーのプロセスで起きたこと。
#[derive(Debug, Clone, PartialEq)]
pub enum LspEvent {
    /// 起動するプロセスの実行ファイルと環境。[`Self::Started`] か [`Self::StartFailed`] より前に
    /// 知らせる（ADR-0061）。
    Launching {
        server: LspServerId,
        generation: ServerGeneration,
        launch: ServerLaunch,
    },
    Started {
        server: LspServerId,
        generation: ServerGeneration,
    },
    Message {
        server: LspServerId,
        generation: ServerGeneration,
        message: JsonRpcMessage,
    },
    /// JSON-RPC 2.0のメッセージとして解釈できない本文が届いた。
    InvalidMessage {
        server: LspServerId,
        generation: ServerGeneration,
        error: String,
    },
    Exited {
        server: LspServerId,
        generation: ServerGeneration,
        /// 終了コード。シグナルで終了した場合は `None`。
        code: Option<i32>,
        /// 終了を検知した時刻。短時間の再起動の繰り返しを数える。
        at: Instant,
    },
    StartFailed {
        server: LspServerId,
        generation: ServerGeneration,
        /// ステータスバーに表示する説明。
        error: String,
    },
    /// [`LspCommand::CheckEnvironment`] の結果、プロセスの環境が古くなっていた。
    EnvironmentChanged {
        server: LspServerId,
        generation: ServerGeneration,
    },
}

impl LspEvent {
    fn source(&self) -> (LspServerId, ServerGeneration) {
        match *self {
            Self::Started { server, generation }
            | Self::Launching {
                server, generation, ..
            }
            | Self::Message {
                server, generation, ..
            }
            | Self::InvalidMessage {
                server, generation, ..
            }
            | Self::Exited {
                server, generation, ..
            }
            | Self::StartFailed {
                server, generation, ..
            }
            | Self::EnvironmentChanged { server, generation } => (server, generation),
        }
    }
}

/// 応答を待つのをやめた要求を、サーバーへも取り消すか（ADR-0052）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Cancellation {
    /// クライアントで応答を捨てるだけにする。
    Local,
    /// サーバーへ `$/cancelRequest` を送る。
    Notify,
}

/// 設定の反映で、言語サーバーを起動する環境がどう変わるか。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EnvironmentUpdate {
    /// `direnv` を使わないまま。
    Unchanged,
    /// `direnv` を使うかどうかが変わった。
    Toggled,
    /// `direnv` を使い続けるため、評価し直した結果が変わり得る。
    Reevaluate,
}

/// 状態機械がWorkspaceへ知らせること。
pub(crate) enum LspNotice {
    /// ステータスバーに表示する説明。
    Status(String),
    /// `textDocument/publishDiagnostics` の内容と、送ったサーバーのプロセス。
    Diagnostics {
        server: LspServerId,
        generation: ServerGeneration,
        params: Value,
    },
    /// [`LspManager::request`] で送ったリクエストへの応答と、送ったサーバーのプロセス。
    Response {
        server: LspServerId,
        generation: ServerGeneration,
        request: RequestId,
        result: Result<Value, JsonRpcError>,
    },
}

/// サーバーごとの状態と、呼び出し側へ渡していない指示。
#[derive(Debug, Default)]
pub(crate) struct LspManager {
    servers: BTreeMap<LspServerId, Server>,
    next_server: u64,
    next_generation: u64,
    commands: Vec<LspCommand>,
}

#[derive(Debug)]
struct Server {
    id: LspServerId,
    key: LspServerKey,
    spec: LspSpec,
    generation: ServerGeneration,
    state: LspServerState,
    /// このサーバーを使う文書が開いている。
    referenced: bool,
    next_request: i64,
    /// 応答を待っている `initialize` か `shutdown` のリクエスト。
    awaiting: Option<i64>,
    /// 応答を待っている、ほかのリクエスト。JSON-RPCの識別子ごとに、呼び出し元の要求を持つ。
    pending: BTreeMap<i64, (RequestId, Cancellation)>,
    /// 直近の自動再起動の時刻。
    restarts: Vec<Instant>,
    /// 終了を確かめた後は、起動し直さずに `Failed` にする。
    fails_after_exit: bool,
    /// `initialize` の応答で決まる対応機能。
    capabilities: ServerCapabilities,
    /// 起動できなかったか、繰り返し終了した場合に表示した説明。
    failure: Option<String>,
    /// `:lsp-info` に表示する、直近の失敗の理由。自動の再起動では消さない。
    last_failure: Option<String>,
    /// 今のプロセスの起動に使った実行ファイルと環境。
    launch: Option<ServerLaunch>,
    /// 今のプロセスから診断が届いた。
    published_diagnostics: bool,
}

/// `:lsp-info` が表示する、サーバーの状態。
pub(crate) struct ServerReport<'a> {
    pub(crate) state: LspServerState,
    /// `initialize` に失敗して、終了を待っている。
    pub(crate) failing: bool,
    pub(crate) program: &'a str,
    pub(crate) args: &'a [String],
    pub(crate) launch: Option<&'a ServerLaunch>,
    pub(crate) last_failure: Option<&'a str>,
    pub(crate) capabilities: &'a ServerCapabilities,
    pub(crate) published_diagnostics: bool,
    /// 準備を終えたサーバーのプロセス。
    pub(crate) ready: Option<(LspServerId, ServerGeneration)>,
}

/// 準備を終えたサーバー。
#[derive(Debug, Clone)]
pub(crate) struct ReadyServer {
    pub(crate) id: LspServerId,
    pub(crate) generation: ServerGeneration,
    pub(crate) capabilities: ServerCapabilities,
    /// LSPプロジェクトルート。
    pub(crate) root: PathBuf,
}

/// サーバーへリクエストを送れるかの判定。
pub(crate) enum Availability {
    Ready(ReadyServer),
    /// 起動中か、再起動中。
    Starting,
    /// 起動できないか、繰り返し終了した。ステータスバーに表示する説明を持つ。
    Failed(String),
}

impl LspManager {
    pub(crate) fn take_commands(&mut self) -> Vec<LspCommand> {
        std::mem::take(&mut self.commands)
    }

    pub(crate) fn state(&self, key: &LspServerKey) -> Option<LspServerState> {
        self.servers
            .values()
            .find(|server| server.key == *key)
            .map(|server| server.state)
    }

    pub(crate) fn report(&self, key: &LspServerKey) -> Option<ServerReport<'_>> {
        let server = self.servers.values().find(|server| server.key == *key)?;
        Some(ServerReport {
            state: server.state,
            failing: server.fails_after_exit,
            program: &server.spec.program,
            args: &server.spec.args,
            launch: server.launch.as_ref(),
            last_failure: server.last_failure.as_deref(),
            capabilities: &server.capabilities,
            published_diagnostics: server.published_diagnostics,
            ready: (server.state == LspServerState::Ready)
                .then_some((server.id, server.generation)),
        })
    }

    /// 準備を終えた `key` のサーバー。
    pub(crate) fn ready_server(&self, key: &LspServerKey) -> Option<ReadyServer> {
        match self.availability(key) {
            Availability::Ready(server) => Some(server),
            Availability::Starting | Availability::Failed(_) => None,
        }
    }

    /// `key` のサーバーへリクエストを送れるか。まだ起動を指示していないサーバーは起動中として
    /// 扱う。
    pub(crate) fn availability(&self, key: &LspServerKey) -> Availability {
        let Some(server) = self.servers.values().find(|server| server.key == *key) else {
            return Availability::Starting;
        };
        match server.state {
            LspServerState::Ready => Availability::Ready(ReadyServer {
                id: server.id,
                generation: server.generation,
                capabilities: server.capabilities.clone(),
                root: server.key.root.clone(),
            }),
            // `initialize` に失敗したサーバーは、終了を待つ間も失敗として扱う。
            LspServerState::Stopping if !server.fails_after_exit => Availability::Starting,
            LspServerState::Stopping | LspServerState::Failed => {
                Availability::Failed(server.failure.clone().unwrap_or_default())
            }
            LspServerState::Starting | LspServerState::Initializing | LspServerState::Stopped => {
                Availability::Starting
            }
        }
    }

    /// 準備を終えた `key` のサーバーの対応機能。
    pub(crate) fn capabilities(&self, key: &LspServerKey) -> Option<&ServerCapabilities> {
        self.servers
            .values()
            .find(|server| server.key == *key && server.state == LspServerState::Ready)
            .map(|server| &server.capabilities)
    }

    /// `generation` のプロセスが準備を終えている場合の、文書同期の方式。
    pub(crate) fn sync_options(
        &self,
        server: LspServerId,
        generation: ServerGeneration,
    ) -> Option<TextDocumentSync> {
        self.servers
            .get(&server)
            .filter(|server| server.generation == generation)
            .filter(|server| server.state == LspServerState::Ready)
            .map(|server| server.capabilities.sync)
    }

    /// `generation` のプロセスが準備を終えていれば、リクエストを送る指示を追加する。応答は
    /// `request` を付けた [`LspNotice::Response`] で知らせる。応答の前にサーバーを停止するか、
    /// サーバーが終了するか、[`Self::cancel_request`] を呼んだ場合は、知らせない。
    pub(crate) fn request(
        &mut self,
        server: LspServerId,
        generation: ServerGeneration,
        method: &str,
        params: Value,
        request: RequestId,
        cancellation: Cancellation,
    ) {
        if self.sync_options(server, generation).is_some()
            && let Some(server) = self.servers.get_mut(&server)
        {
            let id = server.request(method, Some(params), &mut self.commands);
            server.pending.insert(id, (request, cancellation));
        }
    }

    /// `request` の応答を待つのをやめる。後から応答が届いても知らせない。[`Cancellation::Notify`]
    /// で送った要求は、サーバーへ取り消しを送る指示を追加する。応答を受け取った要求と、サーバーを
    /// 停止した要求には何も送らない。
    pub(crate) fn cancel_request(&mut self, request: RequestId) {
        for server in self.servers.values_mut() {
            let Some((&id, &(_, cancellation))) = server
                .pending
                .iter()
                .find(|(_, (pending, _))| *pending == request)
            else {
                continue;
            };
            server.pending.remove(&id);
            if cancellation == Cancellation::Notify {
                server.notify_cancel(id, &mut self.commands);
            }
        }
    }

    /// `generation` のプロセスが準備を終えていれば、通知を送る指示を追加する。
    pub(crate) fn notify(
        &mut self,
        server: LspServerId,
        generation: ServerGeneration,
        method: &str,
        params: Value,
    ) {
        if self.sync_options(server, generation).is_some()
            && let Some(server) = self.servers.get(&server)
        {
            server.notify(method, Some(params), &mut self.commands);
        }
    }

    /// 開いている文書が使うサーバーに合わせて、起動と停止を指示する。起動に失敗したサーバーは
    /// 起動し直さない。
    pub(crate) fn sync(&mut self, wanted: &BTreeMap<LspServerKey, LspSpec>) {
        for server in self.servers.values_mut() {
            server.referenced = wanted.contains_key(&server.key);
            if !server.referenced {
                server.stop(&mut self.commands);
            }
        }
        for (key, spec) in wanted {
            let server = self.servers.values_mut().find(|server| server.key == *key);
            match server {
                Some(server) if server.state == LspServerState::Stopped => {
                    server.spec = spec.clone();
                    server.start(&mut self.next_generation, &mut self.commands);
                }
                Some(_) => {}
                None => {
                    self.next_server += 1;
                    let id = LspServerId(self.next_server);
                    let mut server = Server {
                        id,
                        key: key.clone(),
                        spec: spec.clone(),
                        generation: ServerGeneration(0),
                        state: LspServerState::Stopped,
                        referenced: true,
                        next_request: 0,
                        awaiting: None,
                        pending: BTreeMap::new(),
                        restarts: Vec::new(),
                        fails_after_exit: false,
                        capabilities: ServerCapabilities::default(),
                        failure: None,
                        last_failure: None,
                        launch: None,
                        published_diagnostics: false,
                    };
                    server.start(&mut self.next_generation, &mut self.commands);
                    self.servers.insert(id, server);
                }
            }
        }
    }

    /// 設定の反映で起動コマンドが変わったサーバーは、起動の失敗による抑止を解除し、起動中なら
    /// 停止して新しいコマンドで起動し直す。`direnv` の有無が変わった場合は、すべてのサーバーを
    /// 同じように扱う。`direnv` を使い続ける場合は、起動に失敗したサーバーを再試行し、プロセスが
    /// あるサーバーには環境が変わったかを確認させる。無効にした言語のサーバーは、次の
    /// [`Self::sync`] で停止する。
    pub(crate) fn reconfigure(&mut self, config: &Config, environment: EnvironmentUpdate) {
        for server in self.servers.values_mut() {
            let spec = config.lsp_for_language(&server.key.language);
            let restart =
                spec.as_ref() != Some(&server.spec) || environment == EnvironmentUpdate::Toggled;
            let failed = server.fails_after_exit || server.state == LspServerState::Failed;
            let reevaluate = environment == EnvironmentUpdate::Reevaluate;
            if !restart && !(reevaluate && failed) {
                let running = matches!(
                    server.state,
                    LspServerState::Starting | LspServerState::Initializing | LspServerState::Ready
                );
                if reevaluate && running {
                    self.commands.push(LspCommand::CheckEnvironment {
                        server: server.id,
                        generation: server.generation,
                    });
                }
                continue;
            }
            server.restarts.clear();
            server.last_failure = None;
            server.fails_after_exit = false;
            if server.state == LspServerState::Failed {
                server.state = LspServerState::Stopped;
            }
            if let Some(spec) = spec {
                server.spec = spec;
                server.stop(&mut self.commands);
            }
        }
    }

    /// `key` のサーバーを、起動の失敗による抑止を解除して起動し直す。起動するコマンドの
    /// プログラム名を返す。
    pub(crate) fn restart(&mut self, key: &LspServerKey) -> Option<String> {
        let server = self
            .servers
            .values_mut()
            .find(|server| server.key == *key)?;
        server.restarts.clear();
        server.last_failure = None;
        server.fails_after_exit = false;
        match server.state {
            LspServerState::Failed | LspServerState::Stopped => {
                server.start(&mut self.next_generation, &mut self.commands);
            }
            // 使う文書があれば、終了の通知を受けてから起動し直す。
            _ => server.stop(&mut self.commands),
        }
        Some(server.spec.program.clone())
    }

    /// 終了を待っているものを含めて、プロセスが残っているサーバーがあるか。
    pub(crate) fn has_running(&self) -> bool {
        self.servers.values().any(|server| {
            !matches!(
                server.state,
                LspServerState::Stopped | LspServerState::Failed
            )
        })
    }

    /// 呼び出し側の結果を反映する。今のプロセスより古いものは捨てる。
    pub(crate) fn handle_event(&mut self, event: LspEvent) -> Option<LspNotice> {
        let (id, generation) = event.source();
        let server = self
            .servers
            .get_mut(&id)
            .filter(|server| server.generation == generation)?;
        let next_generation = &mut self.next_generation;
        let commands = &mut self.commands;
        match event {
            LspEvent::Launching { launch, .. } => {
                server.launch = Some(launch);
                None
            }
            LspEvent::EnvironmentChanged { .. } => {
                server.environment_changed(next_generation, commands)
            }
            LspEvent::Started { .. } => {
                if server.state == LspServerState::Starting {
                    let params = initialize_params(&server.key.root);
                    server.awaiting = Some(server.request("initialize", Some(params), commands));
                    server.state = LspServerState::Initializing;
                }
                None
            }
            LspEvent::Message { message, .. } => server.receive(message, commands),
            // `initialize` の応答が解釈できないと準備を終えられないため、失敗にする。
            LspEvent::InvalidMessage { error, .. } => (server.state
                == LspServerState::Initializing)
                .then(|| server.fail_initialize(&error, commands)),
            LspEvent::Exited { code, at, .. } => match server.state {
                LspServerState::Stopping => {
                    server.stopped(next_generation, commands);
                    None
                }
                LspServerState::Starting | LspServerState::Initializing | LspServerState::Ready => {
                    server.crashed(code, at, next_generation, commands)
                }
                LspServerState::Stopped | LspServerState::Failed => None,
            },
            LspEvent::StartFailed { error, .. } => match server.state {
                // 設定の変更で停止していた場合は、新しいコマンドで起動し直す。
                LspServerState::Stopping => {
                    server.stopped(next_generation, commands);
                    None
                }
                LspServerState::Starting | LspServerState::Initializing | LspServerState::Ready => {
                    Some(server.fail(&error))
                }
                LspServerState::Stopped | LspServerState::Failed => None,
            },
        }
    }
}

impl Server {
    fn start(&mut self, next_generation: &mut u64, commands: &mut Vec<LspCommand>) {
        *next_generation += 1;
        self.generation = ServerGeneration(*next_generation);
        self.state = LspServerState::Starting;
        self.next_request = 0;
        self.awaiting = None;
        self.pending.clear();
        self.failure = None;
        self.launch = None;
        self.published_diagnostics = false;
        commands.push(LspCommand::StartServer {
            server: self.id,
            generation: self.generation,
            program: self.spec.program.clone(),
            args: self.spec.args.clone(),
            root: self.key.root.clone(),
        });
    }

    /// 起動しているプロセスに終了を指示する。初期化を終えていれば `shutdown` の応答を待って
    /// `exit` を送り、終えていなければすぐに `exit` を送る。
    fn stop(&mut self, commands: &mut Vec<LspCommand>) {
        match self.state {
            LspServerState::Ready => {
                // `shutdown` の後に届く取り消しは処理されないことがあるため、先に送る。
                for (&id, &(_, cancellation)) in &self.pending {
                    if cancellation == Cancellation::Notify {
                        self.notify_cancel(id, commands);
                    }
                }
                self.awaiting = Some(self.request("shutdown", None, commands));
            }
            LspServerState::Starting | LspServerState::Initializing => {
                self.awaiting = None;
                self.notify("exit", None, commands);
            }
            LspServerState::Stopping | LspServerState::Stopped | LspServerState::Failed => return,
        }
        self.state = LspServerState::Stopping;
        self.pending.clear();
        self.stop_process(commands);
    }

    fn stop_process(&self, commands: &mut Vec<LspCommand>) {
        commands.push(LspCommand::StopServer {
            server: self.id,
            generation: self.generation,
        });
    }

    fn send(&self, message: JsonRpcMessage, commands: &mut Vec<LspCommand>) {
        commands.push(LspCommand::SendMessage {
            server: self.id,
            generation: self.generation,
            message,
        });
    }

    /// 次の識別子でリクエストを送り、その識別子を返す。
    fn request(
        &mut self,
        method: &str,
        params: Option<Value>,
        commands: &mut Vec<LspCommand>,
    ) -> i64 {
        self.next_request += 1;
        let id = JsonRpcId::Number(self.next_request);
        let method = method.to_string();
        self.send(JsonRpcMessage::Request { id, method, params }, commands);
        self.next_request
    }

    fn notify(&self, method: &str, params: Option<Value>, commands: &mut Vec<LspCommand>) {
        let method = method.to_string();
        self.send(JsonRpcMessage::Notification { method, params }, commands);
    }

    fn notify_cancel(&self, id: i64, commands: &mut Vec<LspCommand>) {
        self.notify("$/cancelRequest", Some(json!({"id": id})), commands);
    }

    fn stopped(&mut self, next_generation: &mut u64, commands: &mut Vec<LspCommand>) {
        if std::mem::take(&mut self.fails_after_exit) {
            self.state = LspServerState::Failed;
        } else if self.referenced {
            self.start(next_generation, commands);
        } else {
            self.state = LspServerState::Stopped;
        }
    }

    /// 起動した環境が古くなったプロセスを、新しい環境で起動し直す。環境の確認を終える前に
    /// 起動か初期化に失敗した場合も、再試行する。
    fn environment_changed(
        &mut self,
        next_generation: &mut u64,
        commands: &mut Vec<LspCommand>,
    ) -> Option<LspNotice> {
        // 初期化に失敗したサーバーは、終了を待つ間も失敗として扱う。
        let failed = self.state == LspServerState::Failed || self.fails_after_exit;
        match self.state {
            LspServerState::Stopped => return None,
            // 停止の途中のサーバーは、起動し直すときに新しい環境を評価する。
            LspServerState::Stopping if !failed => return None,
            _ => {}
        }
        self.restarts.clear();
        self.last_failure = None;
        self.fails_after_exit = false;
        if self.state == LspServerState::Failed {
            self.state = LspServerState::Stopped;
            if !self.referenced {
                return None;
            }
            self.start(next_generation, commands);
        } else {
            self.stop(commands);
        }
        Some(LspNotice::Status(format!(
            "LSP: restarting {} in the new environment",
            self.spec.program
        )))
    }

    fn crashed(
        &mut self,
        code: Option<i32>,
        at: Instant,
        next_generation: &mut u64,
        commands: &mut Vec<LspCommand>,
    ) -> Option<LspNotice> {
        self.restarts
            .retain(|&restart| at.saturating_duration_since(restart) < RESTART_WINDOW);
        let status = code.map_or_else(|| "a signal".to_string(), |code| format!("code {code}"));
        if self.restarts.len() < RESTART_LIMIT {
            self.restarts.push(at);
            self.last_failure = Some(format!(
                "{} exited with {status} and was restarted",
                self.spec.program
            ));
            self.start(next_generation, commands);
            return None;
        }
        let reason = format!(
            "{} exited repeatedly, last with {status}",
            self.spec.program
        );
        Some(self.fail(&reason))
    }

    /// `initialize` の失敗として、起動したプロセスを終了させる。終了を確かめるまでは `Stopping`
    /// にして、終了を待つ処理と `:lsp-restart` が、残っているプロセスを追い越さないようにする。
    fn fail_initialize(&mut self, error: &str, commands: &mut Vec<LspCommand>) -> LspNotice {
        self.notify("exit", None, commands);
        self.stop_process(commands);
        self.state = LspServerState::Stopping;
        self.awaiting = None;
        self.pending.clear();
        self.fails_after_exit = true;
        self.record_failure(&format!(
            "{} failed to initialize: {}",
            self.spec.program,
            single_line(error)
        ))
    }

    fn fail(&mut self, reason: &str) -> LspNotice {
        self.state = LspServerState::Failed;
        self.awaiting = None;
        self.pending.clear();
        self.record_failure(reason)
    }

    fn record_failure(&mut self, reason: &str) -> LspNotice {
        let message = format!("LSP: {reason} (:lsp-restart to retry)");
        self.failure = Some(message.clone());
        self.last_failure = Some(reason.to_string());
        LspNotice::Status(message)
    }

    fn receive(
        &mut self,
        message: JsonRpcMessage,
        commands: &mut Vec<LspCommand>,
    ) -> Option<LspNotice> {
        if matches!(
            self.state,
            LspServerState::Stopped | LspServerState::Failed | LspServerState::Starting
        ) {
            return None;
        }
        match message {
            JsonRpcMessage::Response { id, result } => {
                let Some(JsonRpcId::Number(id)) = id else {
                    return None;
                };
                if let Some((request, _)) = self.pending.remove(&id) {
                    return Some(LspNotice::Response {
                        server: self.id,
                        generation: self.generation,
                        request,
                        result,
                    });
                }
                if self.awaiting != Some(id) {
                    return None;
                }
                self.awaiting = None;
                match (self.state, result) {
                    (LspServerState::Initializing, Ok(Value::Object(result))) => {
                        self.capabilities =
                            ServerCapabilities::from_value(result.get("capabilities"));
                        self.notify("initialized", Some(json!({})), commands);
                        self.state = LspServerState::Ready;
                        None
                    }
                    (LspServerState::Initializing, Ok(_)) => {
                        Some(self.fail_initialize("the result is not an object", commands))
                    }
                    (LspServerState::Initializing, Err(error)) => {
                        Some(self.fail_initialize(&error.message, commands))
                    }
                    (LspServerState::Stopping, _) => {
                        self.notify("exit", None, commands);
                        None
                    }
                    _ => None,
                }
            }
            JsonRpcMessage::Request { id, method, params } => {
                let result = answer(&method, params.as_ref());
                let id = Some(id);
                self.send(JsonRpcMessage::Response { id, result }, commands);
                None
            }
            JsonRpcMessage::Notification { method, params } => match method.as_str() {
                "window/showMessage" => {
                    let params = params?;
                    let kind = params.get("type")?.as_u64()?;
                    let message = params.get("message")?.as_str()?;
                    SHOWN_MESSAGE_TYPES.contains(&kind).then(|| {
                        let text = single_line(message);
                        LspNotice::Status(format!("{}: {text}", self.spec.program))
                    })
                }
                "textDocument/publishDiagnostics" => {
                    self.published_diagnostics = true;
                    params.map(|params| LspNotice::Diagnostics {
                        server: self.id,
                        generation: self.generation,
                        params,
                    })
                }
                _ => None,
            },
        }
    }
}

/// サーバーからのリクエストへの最小の応答。応答しないと、サーバーが待ち続けることがある。
fn answer(method: &str, params: Option<&Value>) -> Result<Value, JsonRpcError> {
    match method {
        // 設定は渡さず、要求された項目の数だけ `null` を返してサーバーの既定値を使わせる。
        "workspace/configuration" => {
            let items = params
                .and_then(|params| params.get("items"))
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            Ok(Value::Array(vec![Value::Null; items]))
        }
        "client/registerCapability"
        | "client/unregisterCapability"
        | "window/workDoneProgress/create" => Ok(Value::Null),
        _ => Err(JsonRpcError {
            code: JsonRpcError::METHOD_NOT_FOUND,
            message: format!("Method not found: {method}"),
            data: None,
        }),
    }
}

fn initialize_params(root: &Path) -> Value {
    let uri = file_uri(root);
    let name = root
        .file_name()
        .unwrap_or(root.as_os_str())
        .to_string_lossy();
    json!({
        // このプロセスが終了した場合に、サーバーも終了できるようにする。
        "processId": std::process::id(),
        "clientInfo": {"name": "gledit", "version": env!("CARGO_PKG_VERSION")},
        "rootUri": uri,
        "workspaceFolders": [{"uri": uri, "name": name}],
        // 宣言した機能のリクエストはサーバーから届くため、応答できるものだけを宣言する。
        "capabilities": {
            "general": {"positionEncodings": ["utf-16"]},
            "window": {"workDoneProgress": true},
            "workspace": {
                "configuration": true,
                // 宣言しないと、サーバーは `Array`（18）より後の種別を返さないことがある。
                "symbol": {"symbolKind": {"valueSet": (1..=26).collect::<Vec<u8>>()}},
                // 宣言しないと、サーバーは文書のバージョンを付けた `documentChanges` を返さない。
                "workspaceEdit": {"documentChanges": true},
            },
            "textDocument": {
                "synchronization": {"didSave": true},
                // 古い本文の診断を捨てられるように、`version` を付けるよう指定する。
                "publishDiagnostics": {"versionSupport": true},
                "completion": completion::client_capability(),
                "hover": {"contentFormat": ["plaintext", "markdown"]},
                "definition": {"linkSupport": true},
                "typeDefinition": {"linkSupport": true},
                "implementation": {"linkSupport": true},
                "documentSymbol": {
                    // 宣言しないと、サーバーは親子と名前の範囲を持たない平坦な形式で返す。
                    "hierarchicalDocumentSymbolSupport": true,
                    // 宣言しないと、サーバーは `Array`（18）より後の種別を返さないことがある。
                    "symbolKind": {"valueSet": (1..=26).collect::<Vec<u8>>()},
                },
                "rename": {"prepareSupport": true},
                "codeAction": {
                    // 宣言しないと、サーバーは `Command` だけを返すことがある。
                    "codeActionLiteralSupport": {"codeActionKind": {"valueSet": [
                        "",
                        "quickfix",
                        "refactor",
                        "refactor.extract",
                        "refactor.inline",
                        "refactor.rewrite",
                        "source",
                        "source.organizeImports",
                    ]}},
                    "resolveSupport": {"properties": ["edit"]},
                    // `data` を `codeAction/resolve` で返せないと、省いた編集を返さないサーバーがある。
                    "dataSupport": true,
                },
            },
        },
    })
}

/// ステータスバーに収まるように、改行を空白にする。
pub(crate) fn single_line(text: &str) -> String {
    text.split(char::is_control)
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}
