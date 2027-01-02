//! 言語サーバーの起動、ハンドシェイク、停止と再起動（ADR-0020）の振る舞い。
//!
//! プロセスは呼び出し側が持つため、指示を取り出して、結果を [`WorkspaceEvent`] として渡す。

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::Workspace;
use super::editing_tests::{TempDir, type_keys};
use super::lifecycle_tests::status;
use crate::effect::RequestId;
use crate::{
    JsonRpcError, JsonRpcId, JsonRpcMessage, LanguageId, LspCommand, LspEvent, LspServerId,
    LspServerState, ServerGeneration, TaskSlot, WorkspaceEffect, WorkspaceEvent,
};

const CONFIG_PATH: &str = "/config/gledit/config.toml";

/// 起動を指示されたサーバー。
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Started {
    pub(super) server: LspServerId,
    pub(super) generation: ServerGeneration,
    program: String,
    args: Vec<String>,
    root: PathBuf,
}

/// UIの代わりに外部処理を実行し、言語サーバーへの指示を順に返す。LSPプロジェクトルートは
/// `root` にする。
fn drive(ws: &mut Workspace, root: &Path) -> Vec<LspCommand> {
    let mut commands = Vec::new();
    loop {
        let effects = ws.take_effects();
        if effects.is_empty() {
            return commands;
        }
        for effect in effects {
            match effect {
                WorkspaceEffect::Lsp(command) => commands.push(command),
                WorkspaceEffect::ResolveLspRoot {
                    request, document, ..
                } => ws.handle_event(WorkspaceEvent::LspRootResolved {
                    request,
                    document,
                    root: root.to_path_buf(),
                }),
                effect => {
                    if let Some(event) = effect.run() {
                        ws.handle_event(event);
                    }
                }
            }
        }
    }
}

fn open(ws: &mut Workspace, path: &Path, root: &Path) -> Vec<LspCommand> {
    ws.open_path(path, None, None);
    drive(ws, root)
}

fn keys(ws: &mut Workspace, root: &Path, keys: &str) -> Vec<LspCommand> {
    type_keys(ws, keys);
    drive(ws, root)
}

pub(super) fn started(commands: &[LspCommand]) -> Vec<Started> {
    commands
        .iter()
        .filter_map(|command| match command {
            LspCommand::StartServer {
                server,
                generation,
                program,
                args,
                root,
            } => Some(Started {
                server: *server,
                generation: *generation,
                program: program.clone(),
                args: args.clone(),
                root: root.clone(),
            }),
            _ => None,
        })
        .collect()
}

#[track_caller]
pub(super) fn only_started(commands: &[LspCommand]) -> Started {
    let mut started = started(commands);
    assert_eq!(started.len(), 1, "{commands:?}");
    started.remove(0)
}

fn event(ws: &mut Workspace, root: &Path, event: LspEvent) -> Vec<LspCommand> {
    ws.handle_event(WorkspaceEvent::Lsp(event));
    drive(ws, root)
}

fn spawned(ws: &mut Workspace, server: &Started) -> Vec<LspCommand> {
    event(
        ws,
        &server.root,
        LspEvent::Started {
            server: server.server,
            generation: server.generation,
        },
    )
}

fn message(ws: &mut Workspace, server: &Started, message: JsonRpcMessage) -> Vec<LspCommand> {
    event(
        ws,
        &server.root,
        LspEvent::Message {
            server: server.server,
            generation: server.generation,
            message,
        },
    )
}

fn exited(ws: &mut Workspace, server: &Started, at: Instant) -> Vec<LspCommand> {
    event(
        ws,
        &server.root,
        LspEvent::Exited {
            server: server.server,
            generation: server.generation,
            code: Some(1),
            at,
        },
    )
}

pub(super) fn response(id: i64, result: Value) -> JsonRpcMessage {
    JsonRpcMessage::Response {
        id: Some(JsonRpcId::Number(id)),
        result: Ok(result),
    }
}

fn notification(method: &str, params: Value) -> JsonRpcMessage {
    JsonRpcMessage::Notification {
        method: method.to_string(),
        params: Some(params),
    }
}

/// 指示の並びを、種類とメソッド名で表す。
pub(super) fn summary(commands: &[LspCommand]) -> Vec<String> {
    commands
        .iter()
        .map(|command| match command {
            LspCommand::StartServer { program, .. } => format!("start {program}"),
            LspCommand::StopServer { .. } => "stop".to_string(),
            LspCommand::CheckEnvironment { .. } => "check environment".to_string(),
            LspCommand::SendMessage { message, .. } => match message {
                JsonRpcMessage::Request { method, .. }
                | JsonRpcMessage::Notification { method, .. } => method.clone(),
                JsonRpcMessage::Response { .. } => "response".to_string(),
            },
        })
        .collect()
}

pub(super) fn request_id(commands: &[LspCommand], name: &str) -> i64 {
    commands
        .iter()
        .find_map(|command| match command {
            LspCommand::SendMessage {
                message:
                    JsonRpcMessage::Request {
                        id: JsonRpcId::Number(id),
                        method,
                        ..
                    },
                ..
            } if method == name => Some(*id),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no {name} request: {commands:?}"))
}

/// 起動した通知と `initialize` の応答を返して、準備を終えた状態にする。
fn make_ready(ws: &mut Workspace, server: &Started) {
    let initialize = spawned(ws, server);
    let id = request_id(&initialize, "initialize");
    let commands = message(ws, server, response(id, json!({"capabilities": {}})));
    let summary = summary(&commands);
    assert_eq!(summary.first().map(String::as_str), Some("initialized"));
    assert!(
        summary[1..]
            .iter()
            .all(|method| method == "textDocument/didOpen"),
        "{summary:?}"
    );
}

fn state(ws: &Workspace) -> Option<LspServerState> {
    ws.language_server_state(ws.document().id())
}

/// `go.mod` のあるディレクトリと、その中のGoのファイル。
fn go_project(files: &[&str]) -> (TempDir, Vec<PathBuf>) {
    let dir = TempDir::new();
    let paths = files.iter().map(|name| dir.file(name, "")).collect();
    (dir, paths)
}

/// 開いて `Ready` にしたGoの文書。
fn ready_go() -> (Workspace, TempDir, PathBuf, Started) {
    let (dir, files) = go_project(&["main.go"]);
    let mut ws = Workspace::new();
    let server = only_started(&open(&mut ws, &files[0], &dir.0));
    make_ready(&mut ws, &server);
    (ws, dir, files[0].clone(), server)
}

#[test]
fn opening_a_file_asks_the_caller_for_the_project_root_first() {
    let (dir, files) = go_project(&["main.go"]);
    let mut ws = Workspace::new();
    ws.set_initial_directory(dir.0.clone());
    ws.open_path(&files[0], None, None);
    let document = loop {
        let mut effects = ws.take_effects();
        let resolve = effects
            .iter()
            .position(|effect| matches!(effect, WorkspaceEffect::ResolveLspRoot { .. }));
        if let Some(index) = resolve {
            let effect = effects.remove(index);
            assert_eq!(effect.slot(), Some(TaskSlot::LspRoot(ws.document().id())));
            let WorkspaceEffect::ResolveLspRoot {
                request,
                document,
                language,
                path,
                workspace_root,
            } = effect
            else {
                unreachable!();
            };
            assert_eq!(language, LanguageId::new("go"));
            assert_eq!(path, files[0].canonicalize().unwrap());
            assert_eq!(workspace_root, dir.0);
            // 前の要求の結果は使わない。
            ws.handle_event(WorkspaceEvent::LspRootResolved {
                request: RequestId(request.0 + 100),
                document,
                root: dir.0.clone(),
            });
            break document;
        }
        for effect in effects {
            if let Some(event) = effect.run() {
                ws.handle_event(event);
            }
        }
    };

    assert!(drive(&mut ws, &dir.0).is_empty());
    assert_eq!(ws.language_server_state(document), None);
}

#[test]
fn a_started_server_is_initialized_and_becomes_ready() {
    let (dir, files) = go_project(&["main.go"]);
    let mut ws = Workspace::new();

    let server = only_started(&open(&mut ws, &files[0], &dir.0));
    assert_eq!(
        (
            server.program.as_str(),
            server.args.as_slice(),
            &server.root
        ),
        ("gopls", &[][..], &dir.0)
    );
    assert_eq!(state(&ws), Some(LspServerState::Starting));

    let commands = spawned(&mut ws, &server);
    assert_eq!(state(&ws), Some(LspServerState::Initializing));
    let [
        LspCommand::SendMessage {
            message:
                JsonRpcMessage::Request {
                    method,
                    params: Some(params),
                    ..
                },
            ..
        },
    ] = commands.as_slice()
    else {
        panic!("unexpected commands: {commands:?}");
    };
    assert_eq!(method, "initialize");
    let uri = format!("file://{}", dir.0.display());
    assert_eq!(params["rootUri"], json!(uri));
    assert_eq!(params["workspaceFolders"][0]["uri"], json!(uri));
    assert_eq!(params["processId"], json!(std::process::id()));
    assert_eq!(
        params["capabilities"]["general"]["positionEncodings"],
        json!(["utf-16"])
    );
    assert_eq!(
        params["capabilities"]["textDocument"]["hover"]["contentFormat"],
        json!(["plaintext", "markdown"])
    );
    let text_document = &params["capabilities"]["textDocument"];
    let completion = &text_document["completion"]["completionItem"];
    assert_eq!(completion["snippetSupport"], json!(false));
    assert_eq!(completion["insertReplaceSupport"], json!(true));
    assert_eq!(
        completion["resolveSupport"]["properties"],
        json!(["detail", "documentation", "additionalTextEdits"])
    );
    assert_eq!(text_document["rename"]["prepareSupport"], json!(true));
    assert_eq!(
        text_document["codeAction"]["resolveSupport"]["properties"],
        json!(["edit"])
    );
    assert!(
        text_document["codeAction"]["codeActionLiteralSupport"]["codeActionKind"]["valueSet"]
            .as_array()
            .is_some_and(|kinds| kinds.contains(&json!("quickfix")))
    );
    assert_eq!(
        params["capabilities"]["workspace"]["workspaceEdit"]["documentChanges"],
        json!(true)
    );

    let id = request_id(&commands, "initialize");
    let commands = message(&mut ws, &server, response(id, json!({"capabilities": {}})));

    assert_eq!(summary(&commands), ["initialized", "textDocument/didOpen"]);
    assert_eq!(state(&ws), Some(LspServerState::Ready));
}

#[test]
fn the_root_uri_percent_encodes_characters_outside_the_path_syntax() {
    let dir = TempDir::new();
    let root = dir.0.join("my project#1");
    fs::create_dir(&root).unwrap();
    let file = dir.file("my project#1/main.go", "");
    let mut ws = Workspace::new();
    let server = only_started(&open(&mut ws, &file, &root));

    let commands = spawned(&mut ws, &server);

    let [
        LspCommand::SendMessage {
            message:
                JsonRpcMessage::Request {
                    params: Some(params),
                    ..
                },
            ..
        },
    ] = commands.as_slice()
    else {
        panic!("unexpected commands: {commands:?}");
    };
    let uri = params["rootUri"].as_str().unwrap();
    assert!(uri.ends_with("/my%20project%231"), "{uri}");
}

#[test]
fn a_failed_initialize_response_stops_the_server_and_reports_it() {
    let (dir, files) = go_project(&["main.go"]);
    let mut ws = Workspace::new();
    let server = only_started(&open(&mut ws, &files[0], &dir.0));
    let id = request_id(&spawned(&mut ws, &server), "initialize");

    let commands = message(
        &mut ws,
        &server,
        JsonRpcMessage::Response {
            id: Some(JsonRpcId::Number(id)),
            result: Err(JsonRpcError {
                code: -32603,
                message: "bad\nworkspace".to_string(),
                data: None,
            }),
        },
    );

    assert_eq!(summary(&commands), ["exit", "stop"]);
    assert_eq!(state(&ws), Some(LspServerState::Stopping));
    assert!(ws.has_running_language_servers());
    assert_eq!(
        status(&ws),
        "LSP: gopls failed to initialize: bad workspace (:lsp-restart to retry)"
    );
    assert!(exited(&mut ws, &server, Instant::now()).is_empty());
    assert_eq!(state(&ws), Some(LspServerState::Failed));
    assert!(!ws.has_running_language_servers());
}

#[test]
fn lsp_restart_after_a_failed_initialize_waits_for_the_process_to_exit() {
    let (dir, files) = go_project(&["main.go"]);
    let mut ws = Workspace::new();
    let server = only_started(&open(&mut ws, &files[0], &dir.0));
    let id = request_id(&spawned(&mut ws, &server), "initialize");
    message(&mut ws, &server, response(id, Value::Null));

    assert!(keys(&mut ws, &dir.0, ":lsp-restart\n").is_empty());
    assert!(ws.has_running_language_servers());
    let restarted = only_started(&exited(&mut ws, &server, Instant::now()));

    assert!(restarted.generation > server.generation);
    make_ready(&mut ws, &restarted);
}

/// ルートをファイルのあるディレクトリにする呼び出し側として開き、起動を指示されたサーバーを返す。
fn open_rooted_at_parent(ws: &mut Workspace, path: &Path) -> Vec<Started> {
    ws.open_path(path, None, None);
    let mut commands = Vec::new();
    loop {
        let effects = ws.take_effects();
        if effects.is_empty() {
            return started(&commands);
        }
        for effect in effects {
            match effect {
                WorkspaceEffect::Lsp(command) => commands.push(command),
                WorkspaceEffect::ResolveLspRoot {
                    request,
                    document,
                    path,
                    ..
                } => ws.handle_event(WorkspaceEvent::LspRootResolved {
                    request,
                    document,
                    root: path.parent().unwrap().to_path_buf(),
                }),
                effect => {
                    if let Some(event) = effect.run() {
                        ws.handle_event(event);
                    }
                }
            }
        }
    }
}

#[test]
fn another_spelling_of_the_same_directory_shares_the_server() {
    let (dir, files) = go_project(&["a.go", "b.go"]);
    fs::create_dir(dir.0.join("sub")).unwrap();
    let mut ws = Workspace::new();

    let mut servers = open_rooted_at_parent(&mut ws, &files[0]);
    servers.extend(open_rooted_at_parent(&mut ws, &dir.0.join("sub/../b.go")));

    assert_eq!(servers.len(), 1, "{servers:?}");
}

#[test]
fn an_initialize_result_that_is_not_an_object_fails_the_server() {
    for result in [Value::Null, json!("ok"), json!([])] {
        let (dir, files) = go_project(&["main.go"]);
        let mut ws = Workspace::new();
        let server = only_started(&open(&mut ws, &files[0], &dir.0));
        let id = request_id(&spawned(&mut ws, &server), "initialize");

        let commands = message(&mut ws, &server, response(id, result.clone()));

        assert_eq!(summary(&commands), ["exit", "stop"], "{result}");
        exited(&mut ws, &server, Instant::now());
        assert_eq!(state(&ws), Some(LspServerState::Failed), "{result}");
        assert_eq!(
            status(&ws),
            "LSP: gopls failed to initialize: the result is not an object (:lsp-restart to retry)"
        );
    }
}

#[test]
fn an_unreadable_message_fails_only_a_server_that_is_initializing() {
    let invalid = |server: &Started| LspEvent::InvalidMessage {
        server: server.server,
        generation: server.generation,
        error: "jsonrpc must be \"2.0\"".to_string(),
    };
    let (mut ws, dir, _file, server) = ready_go();
    assert!(event(&mut ws, &dir.0, invalid(&server)).is_empty());
    assert_eq!(state(&ws), Some(LspServerState::Ready));

    let (dir, files) = go_project(&["main.go"]);
    let mut ws = Workspace::new();
    let server = only_started(&open(&mut ws, &files[0], &dir.0));
    spawned(&mut ws, &server);

    let commands = event(&mut ws, &dir.0, invalid(&server));

    assert_eq!(summary(&commands), ["exit", "stop"]);
    assert_eq!(state(&ws), Some(LspServerState::Stopping));
    assert_eq!(
        status(&ws),
        "LSP: gopls failed to initialize: jsonrpc must be \"2.0\" (:lsp-restart to retry)"
    );
}

#[test]
fn documents_of_one_root_share_a_server_that_stops_with_the_last_tab() {
    let (dir, files) = go_project(&["a.go", "b.go"]);
    let mut ws = Workspace::new();
    let server = only_started(&open(&mut ws, &files[0], &dir.0));
    make_ready(&mut ws, &server);
    assert_eq!(
        summary(&open(&mut ws, &files[1], &dir.0)),
        ["textDocument/didOpen"]
    );

    assert_eq!(
        summary(&keys(&mut ws, &dir.0, ":bd\n")),
        ["textDocument/didClose"]
    );
    let commands = keys(&mut ws, &dir.0, ":bd\n");

    assert_eq!(
        summary(&commands),
        ["textDocument/didClose", "shutdown", "stop"]
    );
    let id = request_id(&commands, "shutdown");
    let commands = message(&mut ws, &server, response(id, Value::Null));
    assert_eq!(summary(&commands), ["exit"]);
    assert!(exited(&mut ws, &server, Instant::now()).is_empty());
}

#[test]
fn a_tab_reopened_while_the_server_is_stopping_starts_it_again_after_it_exits() {
    let (mut ws, dir, file, server) = ready_go();
    keys(&mut ws, &dir.0, ":bd\n");

    assert!(open(&mut ws, &file, &dir.0).is_empty());
    let commands = exited(&mut ws, &server, Instant::now());

    let restarted = only_started(&commands);
    assert_eq!(restarted.server, server.server);
    assert!(restarted.generation > server.generation);
}

#[test]
fn closing_a_server_that_is_not_initialized_yet_sends_only_exit() {
    let (dir, files) = go_project(&["main.go"]);
    let mut ws = Workspace::new();
    open(&mut ws, &files[0], &dir.0);

    let commands = keys(&mut ws, &dir.0, ":bd\n");

    assert_eq!(summary(&commands), ["exit", "stop"]);
}

#[test]
fn servers_are_separate_per_language_and_root() {
    let dir = TempDir::new();
    for name in ["a", "b"] {
        fs::create_dir(dir.0.join(name)).unwrap();
    }
    let go = dir.file("a/main.go", "");
    let other_go = dir.file("b/main.go", "");
    let rust = dir.file("a/lib.rs", "");
    let cpp = dir.file("a/main.cpp", "");
    let nix = dir.file("a/flake.nix", "");
    let text = dir.file("a/notes.txt", "");
    let (a, b) = (dir.0.join("a"), dir.0.join("b"));
    let mut ws = Workspace::new();

    let mut programs = Vec::new();
    for (path, root) in [
        (&go, &a),
        (&other_go, &b),
        (&rust, &a),
        (&cpp, &a),
        (&nix, &a),
        (&text, &a),
    ] {
        programs.extend(
            started(&open(&mut ws, path, root))
                .into_iter()
                .map(|server| (server.program, server.root)),
        );
    }

    let expected: Vec<(String, PathBuf)> = [
        ("gopls", &a),
        ("gopls", &b),
        ("rust-analyzer", &a),
        ("clangd", &a),
        ("nil", &a),
    ]
    .into_iter()
    .map(|(program, root)| (program.to_string(), root.clone()))
    .collect();
    assert_eq!(programs, expected);
}

#[test]
fn events_of_an_old_generation_are_ignored() {
    let (dir, files) = go_project(&["main.go"]);
    let mut ws = Workspace::new();
    let first = only_started(&open(&mut ws, &files[0], &dir.0));
    let id = request_id(&spawned(&mut ws, &first), "initialize");
    let second = only_started(&exited(&mut ws, &first, Instant::now()));

    assert!(spawned(&mut ws, &first).is_empty());
    assert!(message(&mut ws, &first, response(id, json!({}))).is_empty());
    assert!(exited(&mut ws, &first, Instant::now()).is_empty());

    assert_eq!(state(&ws), Some(LspServerState::Starting));
    make_ready(&mut ws, &second);
}

#[test]
fn server_requests_get_minimal_responses() {
    let (mut ws, _dir, _file, server) = ready_go();
    let not_found = |method: &str| JsonRpcError {
        code: JsonRpcError::METHOD_NOT_FOUND,
        message: format!("Method not found: {method}"),
        data: None,
    };
    let cases = [
        (
            "workspace/configuration",
            json!({"items": [{}, {}, {}]}),
            Ok(json!([null, null, null])),
        ),
        (
            "client/registerCapability",
            json!({"registrations": []}),
            Ok(Value::Null),
        ),
        ("client/unregisterCapability", json!({}), Ok(Value::Null)),
        (
            "window/workDoneProgress/create",
            json!({"token": "a"}),
            Ok(Value::Null),
        ),
        (
            "workspace/applyEdit",
            json!({}),
            Err(not_found("workspace/applyEdit")),
        ),
    ];

    for (method, params, result) in cases {
        let id = JsonRpcId::String(method.to_string());
        let request = JsonRpcMessage::Request {
            id: id.clone(),
            method: method.to_string(),
            params: Some(params),
        };

        let commands = message(&mut ws, &server, request);

        assert_eq!(
            commands,
            [LspCommand::SendMessage {
                server: server.server,
                generation: server.generation,
                message: JsonRpcMessage::Response {
                    id: Some(id),
                    result,
                },
            }],
            "{method}"
        );
    }
}

#[test]
fn errors_and_warnings_from_the_server_reach_the_status_bar() {
    let (mut ws, _dir, _file, server) = ready_go();

    for (kind, shown) in [(1, true), (2, true), (3, false), (4, false)] {
        let before = status(&ws).to_string();
        let params = json!({"type": kind, "message": format!("message {kind}\nsecond line")});
        message(&mut ws, &server, notification("window/showMessage", params));

        let expected = if shown {
            format!("gopls: message {kind} second line")
        } else {
            before
        };
        assert_eq!(status(&ws), expected, "type {kind}");
    }

    let before = status(&ws).to_string();
    for (method, params) in [
        (
            "textDocument/publishDiagnostics",
            json!({"uri": "file:///a.go", "diagnostics": []}),
        ),
        ("$/progress", json!({})),
    ] {
        assert!(message(&mut ws, &server, notification(method, params)).is_empty());
    }
    assert_eq!(status(&ws), before);
    assert_eq!(state(&ws), Some(LspServerState::Ready));
}

#[test]
fn a_crashing_server_restarts_three_times_within_a_minute_and_then_fails() {
    let (dir, files) = go_project(&["main.go"]);
    let mut ws = Workspace::new();
    let mut server = only_started(&open(&mut ws, &files[0], &dir.0));
    let start = Instant::now();

    for seconds in 0..3 {
        let at = start + Duration::from_secs(seconds);
        server = only_started(&exited(&mut ws, &server, at));
        assert_eq!(state(&ws), Some(LspServerState::Starting), "{seconds}");
    }
    let commands = exited(&mut ws, &server, start + Duration::from_secs(3));

    assert!(commands.is_empty(), "{commands:?}");
    assert_eq!(state(&ws), Some(LspServerState::Failed));
    assert_eq!(
        status(&ws),
        "LSP: gopls exited repeatedly, last with code 1 (:lsp-restart to retry)"
    );
}

#[test]
fn crashes_spread_over_more_than_a_minute_keep_restarting() {
    let (dir, files) = go_project(&["main.go"]);
    let mut ws = Workspace::new();
    let mut server = only_started(&open(&mut ws, &files[0], &dir.0));
    let start = Instant::now();

    for crash in 0..10 {
        let at = start + Duration::from_secs(crash * 30);
        server = only_started(&exited(&mut ws, &server, at));
    }

    make_ready(&mut ws, &server);
}

#[test]
fn a_server_that_cannot_start_is_reported_once_until_lsp_restart() {
    let (dir, files) = go_project(&["a.go", "b.go"]);
    let mut ws = Workspace::new();
    let server = only_started(&open(&mut ws, &files[0], &dir.0));

    let commands = event(
        &mut ws,
        &dir.0,
        LspEvent::StartFailed {
            server: server.server,
            generation: server.generation,
            error: "gopls not found in PATH".to_string(),
        },
    );

    assert!(commands.is_empty(), "{commands:?}");
    assert_eq!(
        status(&ws),
        "LSP: gopls not found in PATH (:lsp-restart to retry)"
    );
    assert!(open(&mut ws, &files[1], &dir.0).is_empty());
    assert!(!status(&ws).contains("LSP"), "{}", status(&ws));
    assert!(keys(&mut ws, &dir.0, ":bd\n:bd\n").is_empty());
    assert!(open(&mut ws, &files[0], &dir.0).is_empty());

    let commands = keys(&mut ws, &dir.0, ":lsp-restart\n");

    assert!(only_started(&commands).generation > server.generation);
    assert_eq!(status(&ws), "LSP: restarting gopls");
}

#[test]
fn a_start_failure_is_shown_after_the_startup_config_warning_until_the_user_acts() {
    let (dir, files) = go_project(&["main.go"]);
    let mut ws = Workspace::new();
    ws.open_launch_file(&files[0], None, None);
    ws.load_startup_config(Ok(Some("foo = 1".to_string())));
    let server = only_started(&drive(&mut ws, &dir.0));
    let failed = |server: &Started| LspEvent::StartFailed {
        server: server.server,
        generation: server.generation,
        error: "gopls not found in PATH".to_string(),
    };
    let failure = "LSP: gopls not found in PATH (:lsp-restart to retry)";

    event(&mut ws, &dir.0, failed(&server));
    assert_eq!(
        status(&ws),
        format!("Config: unknown key foo  |  {failure}")
    );

    let server = only_started(&keys(&mut ws, &dir.0, ":lsp-restart\n"));
    event(&mut ws, &dir.0, failed(&server));
    assert_eq!(status(&ws), failure);
}

#[test]
fn lsp_restart_shuts_a_running_server_down_before_starting_it_again() {
    let (mut ws, dir, _file, server) = ready_go();

    let commands = keys(&mut ws, &dir.0, ":lsp-restart\n");

    assert_eq!(summary(&commands), ["shutdown", "stop"]);
    let id = request_id(&commands, "shutdown");
    message(&mut ws, &server, response(id, Value::Null));
    let restarted = only_started(&exited(&mut ws, &server, Instant::now()));
    make_ready(&mut ws, &restarted);
}

#[test]
fn lsp_restart_without_a_language_server_reports_it() {
    let dir = TempDir::new();
    let text = dir.file("a.txt", "");
    let mut ws = Workspace::new();
    open(&mut ws, &text, &dir.0);

    assert!(keys(&mut ws, &dir.0, ":lsp-restart\n").is_empty());

    assert_eq!(status(&ws), "No language server for this buffer");
}

fn configured_go(config: &str) -> (Workspace, TempDir, Started) {
    let (dir, files) = go_project(&["main.go"]);
    let mut ws = Workspace::new();
    ws.set_config_path(Some(PathBuf::from(CONFIG_PATH)));
    ws.load_startup_config(Ok(Some(config.to_string())));
    let server = only_started(&open(&mut ws, &files[0], &dir.0));
    make_ready(&mut ws, &server);
    (ws, dir, server)
}

fn reload(ws: &mut Workspace, root: &Path, config: &str) -> Vec<LspCommand> {
    type_keys(ws, ":reload-config\n");
    let request = ws
        .take_effects()
        .into_iter()
        .find_map(|effect| match effect {
            WorkspaceEffect::LoadConfig { request, .. } => Some(request),
            _ => None,
        })
        .expect("a config load request");
    ws.handle_event(WorkspaceEvent::ConfigLoaded {
        request,
        result: Ok(Some(config.to_string())),
    });
    drive(ws, root)
}

#[test]
fn reload_config_restarts_a_server_with_the_new_command() {
    let (mut ws, dir, server) = configured_go("");

    let commands = reload(
        &mut ws,
        &dir.0,
        "[languages.go]\nlsp = { program = \"gopls-next\", args = [\"-v\"] }\n",
    );

    assert_eq!(summary(&commands), ["shutdown", "stop"]);
    message(
        &mut ws,
        &server,
        response(request_id(&commands, "shutdown"), Value::Null),
    );
    let restarted = only_started(&exited(&mut ws, &server, Instant::now()));
    assert_eq!(
        (restarted.program, restarted.args),
        ("gopls-next".to_string(), vec!["-v".to_string()])
    );
}

#[test]
fn reload_config_that_leaves_the_server_command_alone_keeps_it_running() {
    let (mut ws, dir, _server) = configured_go("");

    let commands = reload(&mut ws, &dir.0, "[languages.go]\nindent = { width = 2 }\n");

    assert!(commands.is_empty(), "{commands:?}");
    assert_eq!(state(&ws), Some(LspServerState::Ready));
}

#[test]
fn reload_config_stops_a_disabled_server_and_starts_it_again_when_enabled() {
    let (mut ws, dir, server) = configured_go("");

    let commands = reload(
        &mut ws,
        &dir.0,
        "[languages.go]\nlsp = { enabled = false }\n",
    );

    assert_eq!(
        summary(&commands),
        ["textDocument/didClose", "shutdown", "stop"]
    );
    message(
        &mut ws,
        &server,
        response(request_id(&commands, "shutdown"), Value::Null),
    );
    assert!(exited(&mut ws, &server, Instant::now()).is_empty());
    assert_eq!(state(&ws), None);

    let commands = reload(&mut ws, &dir.0, "");

    assert_eq!(only_started(&commands).program, "gopls");
}

#[test]
fn reload_config_that_changes_the_command_retries_a_failed_server() {
    let (dir, files) = go_project(&["main.go"]);
    let mut ws = Workspace::new();
    ws.set_config_path(Some(PathBuf::from(CONFIG_PATH)));
    let server = only_started(&open(&mut ws, &files[0], &dir.0));
    event(
        &mut ws,
        &dir.0,
        LspEvent::StartFailed {
            server: server.server,
            generation: server.generation,
            error: "gopls not found in PATH".to_string(),
        },
    );
    assert!(reload(&mut ws, &dir.0, "").is_empty());

    let commands = reload(
        &mut ws,
        &dir.0,
        "[languages.go]\nlsp = { program = \"/opt/gopls\" }\n",
    );

    assert_eq!(only_started(&commands).program, "/opt/gopls");
}

#[test]
fn quitting_stops_every_server_after_its_shutdown_response_and_starts_none_again() {
    let (mut ws, dir, _file, server) = ready_go();

    let commands = ws.shutdown_language_servers();

    assert_eq!(summary(&commands), ["shutdown", "stop"]);
    assert!(drive(&mut ws, &dir.0).is_empty());
    assert!(ws.has_running_language_servers());
    let id = request_id(&commands, "shutdown");
    let commands = message(&mut ws, &server, response(id, Value::Null));
    assert_eq!(summary(&commands), ["exit"]);
    assert!(exited(&mut ws, &server, Instant::now()).is_empty());
    assert!(!ws.has_running_language_servers());
}
