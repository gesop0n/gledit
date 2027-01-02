//! 実際の子プロセスを使う、[`LspHost`] とWorkspaceの結合テスト。
//!
//! Nixのビルドサンドボックスでも動くように、サーバー役はシェルスクリプトにする。

use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

use gledit_core::{KeyCode, KeyEvent, LspServerState, VimOutcome, Workspace, WorkspaceEffect};

use super::*;

const TIMEOUT: Duration = Duration::from_secs(20);

const MOCK_SERVER: &str = include_str!("mock_server.sh");

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("gledit-lsp-test-{}-{unique}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn write(&self, name: &str, contents: &str) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, contents).unwrap();
        path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn host() -> (LspHost, Receiver<LspEvent>) {
    let (sender, events) = mpsc::channel();
    let host = LspHost::new(move |event| {
        let _ = sender.send(event);
    });
    (host, events)
}

fn next(events: &Receiver<LspEvent>) -> LspEvent {
    events
        .recv_timeout(TIMEOUT)
        .expect("a language server event")
}

/// UIの代わりに、Workspaceの外部処理を実行する。
struct Client {
    ws: Workspace,
    host: LspHost,
    events: Receiver<LspEvent>,
}

impl Client {
    /// Goの言語サーバーを `program` と `args` にして、`path` を開く。
    fn open(program: &str, args: &[&str], path: &Path) -> Self {
        let args: Vec<String> = args.iter().map(|arg| format!("'{arg}'")).collect();
        let config = format!(
            "[languages.go]\nlsp = {{ program = '{program}', args = [{}] }}\n",
            args.join(", ")
        );
        let (host, events) = host();
        let mut ws = Workspace::new();
        ws.load_startup_config(Ok(Some(config)));
        ws.open_path(path, None, None);
        let mut client = Self { ws, host, events };
        client.dispatch();
        client
    }

    fn dispatch(&mut self) {
        loop {
            let effects = self.ws.take_effects();
            if effects.is_empty() {
                return;
            }
            for effect in effects {
                match effect {
                    WorkspaceEffect::Lsp(command) => {
                        self.host.execute(command, &CommandEnv::inherit(), None)
                    }
                    // 変更の送信は待たずに実行する。待ち時間はe2eで通す。
                    effect @ (WorkspaceEffect::LoadFile { .. }
                    | WorkspaceEffect::SaveFile { .. }
                    | WorkspaceEffect::ResolveLspRoot { .. }
                    | WorkspaceEffect::ScheduleLspSync { .. }) => {
                        if let Some(event) =
                            crate::effects::run_effect(effect, &CommandEnv::inherit())
                        {
                            self.ws.handle_event(event);
                        }
                    }
                    // `git` などは、このテストでは実行しない。
                    _ => {}
                }
            }
        }
    }

    /// `done` を満たすまでイベントを反映し、受け取ったイベントを返す。
    fn run_until(&mut self, done: impl Fn(&Workspace, &LspEvent) -> bool) -> Vec<LspEvent> {
        let mut received = Vec::new();
        loop {
            let event = next(&self.events);
            received.push(event.clone());
            self.host.release_exited(&event);
            self.ws
                .handle_event(gledit_core::WorkspaceEvent::Lsp(event.clone()));
            self.dispatch();
            if done(&self.ws, &event) {
                return received;
            }
        }
    }

    /// キーを続けて入力してから、外部処理を実行する。`\n` はEnter、`\x1b` はEsc。
    fn type_keys(&mut self, keys: &str) {
        for ch in keys.chars() {
            let key = match ch {
                '\n' => KeyEvent::enter(),
                '\x1b' => KeyEvent::escape(),
                _ => KeyEvent::new(KeyCode::Char(ch), Default::default()),
            };
            if self.ws.handle_key(key) == VimOutcome::ExpectTextInput {
                self.ws.commit_text_input(&ch.to_string());
            }
        }
        self.dispatch();
    }

    fn command(&mut self, command: &str) {
        self.type_keys(&format!(":{command}\n"));
    }

    fn state(&self) -> Option<LspServerState> {
        self.ws.language_server_state(self.ws.document().id())
    }
}

/// サーバーが受け取ったメッセージ。
fn messages(log: &Path) -> Vec<JsonRpcMessage> {
    fs::read_to_string(log)
        .unwrap()
        .lines()
        .map(|line| JsonRpcMessage::parse(line.as_bytes()).unwrap())
        .collect()
}

/// サーバーが受け取ったメッセージを、順にメソッド名か応答の内容で表す。
fn received(log: &Path) -> Vec<String> {
    messages(log)
        .into_iter()
        .map(|message| match message {
            JsonRpcMessage::Request { method, .. }
            | JsonRpcMessage::Notification { method, .. } => method,
            JsonRpcMessage::Response { id, result } => format!("{id:?} {result:?}"),
        })
        .collect()
}

#[test]
fn a_server_process_is_initialized_answered_and_shut_down_through_its_pipes() {
    let dir = TempDir::new();
    dir.write("go.mod", "module example\n");
    let source = dir.write("main.go", "package main\n");
    let mock = dir.write("mock.sh", MOCK_SERVER);
    let log = dir.0.join("received.log");
    let mut client = Client::open(
        "sh",
        &[mock.to_str().unwrap(), log.to_str().unwrap()],
        &source,
    );

    client.run_until(|ws, _| ws.status_message() == Some("sh: mock warning"));
    assert_eq!(client.state(), Some(LspServerState::Ready));

    client.command("bd");
    let events = client.run_until(|_, event| matches!(event, LspEvent::Exited { .. }));

    assert!(
        matches!(events.last(), Some(LspEvent::Exited { code: Some(0), .. })),
        "{events:?}"
    );
    assert!(client.host.servers.is_empty());
    assert_eq!(
        received(&log),
        [
            "initialize",
            "initialized",
            "textDocument/didOpen",
            r#"Some(String("cfg")) Ok(Array [Null, Null])"#,
            "textDocument/didClose",
            "shutdown",
            "exit",
        ]
    );
}

#[test]
fn a_server_process_receives_the_open_changes_save_and_close_of_a_document() {
    let dir = TempDir::new();
    let source = dir.write("main.go", "package main\n");
    let mock = dir.write("mock.sh", MOCK_SERVER);
    let log = dir.0.join("received.log");
    let mut client = Client::open(
        "sh",
        &[mock.to_str().unwrap(), log.to_str().unwrap()],
        &source,
    );
    client.run_until(|ws, _| ws.status_message() == Some("sh: mock warning"));

    client.type_keys("A // 日本語 😀\x1b");
    // 2回目の変更は、待ち時間を待たずに保存の直前に送る。
    client.type_keys("A!\x1b:w\n");
    client.command("bd");
    client.run_until(|_, event| matches!(event, LspEvent::Exited { .. }));

    let documents: Vec<(String, String)> = messages(&log)
        .into_iter()
        .filter_map(|message| match message {
            JsonRpcMessage::Notification {
                method,
                params: Some(params),
            } => {
                let method = method.strip_prefix("textDocument/")?.to_string();
                let detail = match method.as_str() {
                    "didOpen" => params["textDocument"]["text"].to_string(),
                    // バージョン、最初の変更の列、入力した順につないだ文字列。
                    "didChange" => {
                        let changes = params["contentChanges"].as_array()?;
                        let text: String = changes
                            .iter()
                            .filter_map(|change| change["text"].as_str())
                            .collect();
                        format!(
                            "{} {} {text}",
                            params["textDocument"]["version"],
                            changes[0]["range"]["start"]["character"]
                        )
                    }
                    "didSave" => params["text"].to_string(),
                    _ => String::new(),
                };
                Some((method, detail))
            }
            _ => None,
        })
        .collect();
    let expected = [
        ("didOpen", r#""package main\n""#),
        ("didChange", "2 12  // 日本語 😀"),
        // 「😀」はUTF-16で2単位になる。
        ("didChange", "3 22 !"),
        ("didSave", r#""package main // 日本語 😀!\n""#),
        ("didClose", ""),
    ]
    .map(|(method, detail)| (method.to_string(), detail.to_string()));
    assert_eq!(documents, expected);
    assert_eq!(
        fs::read_to_string(&source).unwrap(),
        "package main // 日本語 😀!\n"
    );
}

#[test]
fn a_server_that_keeps_exiting_is_restarted_three_times_and_then_given_up() {
    let dir = TempDir::new();
    let source = dir.write("main.go", "package main\n");
    let mut client = Client::open("sh", &["-c", "exit 7"], &source);

    let events = client.run_until(|ws, _| {
        ws.status_message()
            .is_some_and(|message| message.contains("exited repeatedly"))
    });

    let starts = events
        .iter()
        .filter(|event| matches!(event, LspEvent::Started { .. }))
        .count();
    assert_eq!(starts, 4);
    assert_eq!(client.state(), Some(LspServerState::Failed));
    assert_eq!(
        client.ws.status_message(),
        Some("LSP: sh exited repeatedly, last with code 7 (:lsp-restart to retry)")
    );
}

#[test]
fn a_program_that_is_not_installed_is_reported_as_a_start_failure() {
    let dir = TempDir::new();
    let source = dir.write("main.go", "package main\n");
    let mut client = Client::open("gledit-missing-language-server", &[], &source);

    client.run_until(|_, event| matches!(event, LspEvent::StartFailed { .. }));

    assert_eq!(client.state(), Some(LspServerState::Failed));
    assert_eq!(
        client.ws.status_message(),
        Some("LSP: gledit-missing-language-server not found in PATH (:lsp-restart to retry)")
    );
}

#[test]
fn quitting_sends_exit_after_the_shutdown_response() {
    let dir = TempDir::new();
    let source = dir.write("main.go", "package main\n");
    let mock = dir.write("mock.sh", MOCK_SERVER);
    let log = dir.0.join("received.log");
    let mut client = Client::open(
        "sh",
        &[mock.to_str().unwrap(), log.to_str().unwrap()],
        &source,
    );
    client.run_until(|ws, _| ws.status_message() == Some("sh: mock warning"));

    for command in client.ws.shutdown_language_servers() {
        client.host.execute(command, &CommandEnv::inherit(), None);
    }
    client.run_until(|ws, _| !ws.has_running_language_servers());

    assert!(received(&log).ends_with(&["shutdown".to_string(), "exit".to_string()]));
}

const HUNG: (LspServerId, ServerGeneration) = (LspServerId(1), ServerGeneration(1));

/// `sh -c script` をサーバーとして起動し、起動の通知まで待つ。
fn start_script(
    host: &mut LspHost,
    events: &Receiver<LspEvent>,
    root: &Path,
    (server, generation): (LspServerId, ServerGeneration),
    script: &str,
) {
    host.execute(
        LspCommand::StartServer {
            server,
            generation,
            program: "sh".to_string(),
            args: vec!["-c".to_string(), script.to_string()],
            root: root.to_path_buf(),
        },
        &CommandEnv::inherit(),
        None,
    );
    assert!(matches!(next(events), LspEvent::Launching { .. }));
    assert!(matches!(next(events), LspEvent::Started { .. }));
}

/// 標準入力を読まず、自分では終了しないサーバーを起動する。
fn start_hung_server(host: &mut LspHost, events: &Receiver<LspEvent>, root: &Path) {
    start_script(host, events, root, HUNG, "exec sleep 60");
}

fn send(host: &mut LspHost, (server, generation): (LspServerId, ServerGeneration), method: &str) {
    host.execute(
        LspCommand::SendMessage {
            server,
            generation,
            message: JsonRpcMessage::Notification {
                method: method.to_string(),
                params: None,
            },
        },
        &CommandEnv::inherit(),
        None,
    );
}

#[test]
fn a_server_that_ignores_stop_is_killed_after_the_grace_period() {
    let dir = TempDir::new();
    let (mut host, events) = host();
    host.grace = Duration::from_millis(100);
    start_hung_server(&mut host, &events, &dir.0);

    host.execute(
        LspCommand::StopServer {
            server: HUNG.0,
            generation: HUNG.1,
        },
        &CommandEnv::inherit(),
        None,
    );

    // シグナルで終了するため、終了コードはない。
    assert!(matches!(next(&events), LspEvent::Exited { code: None, .. }));
}

#[test]
fn dropping_the_host_kills_a_hung_server_without_waiting_for_it() {
    let dir = TempDir::new();
    let (mut host, events) = host();
    host.grace = Duration::from_secs(60);
    start_hung_server(&mut host, &events, &dir.0);

    let started = Instant::now();
    drop(host);

    assert!(started.elapsed() < Duration::from_secs(1));
    assert!(matches!(next(&events), LspEvent::Exited { code: None, .. }));
}

#[test]
fn a_server_that_closes_its_output_but_keeps_running_is_killed() {
    let dir = TempDir::new();
    let (mut host, events) = host();

    start_script(&mut host, &events, &dir.0, HUNG, "exec >&-; exec sleep 60");

    assert!(matches!(next(&events), LspEvent::Exited { code: None, .. }));
}

#[test]
fn a_broken_pipe_shortens_the_wait_for_a_server_that_was_told_to_stop() {
    let dir = TempDir::new();
    let (mut host, events) = host();
    host.grace = Duration::from_secs(60);
    // 停止の指示を受けた後に、出力を閉じる。
    let script = "sleep 0.3; exec >&-; exec sleep 60";
    start_script(&mut host, &events, &dir.0, HUNG, script);

    host.execute(
        LspCommand::StopServer {
            server: HUNG.0,
            generation: HUNG.1,
        },
        &CommandEnv::inherit(),
        None,
    );

    assert!(matches!(next(&events), LspEvent::Exited { code: None, .. }));
}

#[test]
fn a_server_that_closes_its_input_but_keeps_running_is_killed_on_the_next_write() {
    let dir = TempDir::new();
    let (mut host, events) = host();
    // 標準入力を閉じた後に通知を送り、閉じ終えたことを知らせる。
    let script = r#"exec <&-; body='{"jsonrpc":"2.0","method":"closed"}'
        printf 'Content-Length: %d\r\n\r\n%s' "${#body}" "$body"; exec sleep 60"#;
    start_script(&mut host, &events, &dir.0, HUNG, script);
    assert!(matches!(next(&events), LspEvent::Message { .. }));

    send(&mut host, HUNG, "initialized");

    assert!(matches!(next(&events), LspEvent::Exited { code: None, .. }));
}

#[test]
fn a_server_that_does_not_read_is_disconnected_without_blocking_the_sender() {
    let dir = TempDir::new();
    let (mut host, events) = host();
    start_hung_server(&mut host, &events, &dir.0);
    // パイプと送信待ちの両方があふれる量を送る。
    let method = "x".repeat(8 * 1024);

    let started = Instant::now();
    for _ in 0..1000 {
        send(&mut host, HUNG, &method);
    }

    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(matches!(next(&events), LspEvent::Exited { code: None, .. }));
}

#[test]
fn an_exited_server_releases_its_connection_and_keeps_the_newer_one() {
    let dir = TempDir::new();
    let (mut host, events) = host();
    let newer = (HUNG.0, ServerGeneration(2));
    start_script(&mut host, &events, &dir.0, newer, "exec sleep 60");
    start_script(&mut host, &events, &dir.0, HUNG, "exit 0");
    let exited = next(&events);
    assert!(matches!(exited, LspEvent::Exited { .. }), "{exited:?}");

    host.release_exited(&exited);

    assert_eq!(host.servers.keys().copied().collect::<Vec<_>>(), [newer]);
}

#[test]
fn events_are_taken_in_bounded_batches() {
    let (sender, events) = async_channel::unbounded();
    let event = |server| LspEvent::Started {
        server: LspServerId(server),
        generation: ServerGeneration(1),
    };
    for server in 0..100 {
        sender.try_send(event(server)).unwrap();
    }

    let batch = crate::effects::event_batch(events.try_recv().unwrap(), &events);

    assert_eq!(batch.len(), crate::effects::LSP_EVENT_BATCH);
    assert_eq!(batch[0], event(0));
    assert_eq!(events.len(), 100 - crate::effects::LSP_EVENT_BATCH);
}

/// `path` を開いて、起動を指示されたサーバーのルートを返す。プロセスは起動しない。
fn started_roots(ws: &mut Workspace, path: &Path) -> Vec<PathBuf> {
    ws.open_path(path, None, None);
    let mut roots = Vec::new();
    loop {
        let effects = ws.take_effects();
        if effects.is_empty() {
            return roots;
        }
        for effect in effects {
            match effect {
                WorkspaceEffect::Lsp(LspCommand::StartServer { root, .. }) => roots.push(root),
                effect @ (WorkspaceEffect::LoadFile { .. }
                | WorkspaceEffect::ResolveLspRoot { .. }) => {
                    if let Some(event) = crate::effects::run_effect(effect, &CommandEnv::inherit())
                    {
                        ws.handle_event(event);
                    }
                }
                _ => {}
            }
        }
    }
}

#[test]
fn links_and_dot_segments_resolve_to_one_project_root() {
    let dir = TempDir::new();
    let project = dir.0.join("project");
    fs::create_dir_all(project.join("sub")).unwrap();
    for name in ["a.go", "b.go"] {
        fs::write(project.join("sub").join(name), "package main\n").unwrap();
    }
    fs::write(project.join("c.go"), "package main\n").unwrap();
    let link = dir.0.join("link");
    std::os::unix::fs::symlink(&project, &link).unwrap();
    let mut ws = Workspace::new();
    // マーカーがないため、ワークスペースルートが使われる。
    ws.set_initial_directory(link.clone());

    let mut roots = started_roots(&mut ws, &link.join("sub/a.go"));
    roots.extend(started_roots(&mut ws, &project.join("sub/../c.go")));
    roots.extend(started_roots(&mut ws, &project.join("sub/b.go")));

    assert_eq!(roots, [project.canonicalize().unwrap()]);
}
