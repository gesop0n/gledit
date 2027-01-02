//! 定義ジャンプ `gd`（ADR-0024）と、カーソル位置から起動する要求の管理（ADR-0028）の振る舞い。

use std::path::PathBuf;
use std::time::Instant;

use serde_json::{Value, json};

use super::editing_tests::{TempDir, type_keys};
use super::lifecycle_tests::{point, status, text, titles};
use super::lsp_tests::{Started, request_id, response, started, summary};
use super::picker_tests::{labels, selected_label, write};
use super::{LocationPickerKind, Overlay, Workspace};
use crate::lsp::LspRequestKind;
use crate::{
    JsonRpcError, JsonRpcId, JsonRpcMessage, KeyCode, KeyEvent, LspCommand, LspEvent, ProjectCache,
    TaskSlot, VimMode, WorkspaceEffect, WorkspaceEvent, file_uri,
};

/// 3行目の `helper` の呼び出しから、5行目の定義へ移る。どちらの行も、UTF-16の列とバイト位置が
/// 異なる。
pub(super) const MAIN: &str =
    "package main\n\n// 😀\nfunc main() { /* 😀 */ helper() }\n\n/* 😀 */ func helper() {}\n";
/// `helper` の呼び出しの、UTF-16の列とバイト位置。
pub(super) const CALL_UTF16: usize = 23;
pub(super) const CALL_BYTE: usize = 25;
/// `helper` の定義の、UTF-16の列とバイト位置。
pub(super) const DEFINITION_UTF16: usize = 14;
pub(super) const DEFINITION_BYTE: usize = 16;

/// UIの代わりに外部処理を実行する。応答と時間切れは、テストが時期を決める。
pub(super) struct Session {
    pub(super) ws: Workspace,
    pub(super) dir: TempDir,
    pub(super) root: PathBuf,
    server: Option<Started>,
    pub(super) sent: Vec<LspCommand>,
    /// 待ち時間が過ぎていない [`WorkspaceEffect::ScheduleLspRequestTimeout`]。
    timeouts: Vec<WorkspaceEffect>,
    /// 待ち時間が過ぎていない [`WorkspaceEffect::ScheduleWorkspaceSymbolSearch`]。
    pub(super) symbol_searches: Vec<WorkspaceEffect>,
    /// `true` の間は、LSPプロジェクトルートの解決を終えない。
    pub(super) hold_root: bool,
    /// LSPプロジェクトルートの解決結果。`None` は [`Session::root`]。
    pub(super) lsp_root: Option<PathBuf>,
    /// このディレクトリの下の文書は、[`Session::lsp_root`] の代わりに、組の2つ目をルートにする。
    pub(super) lsp_root_overrides: Vec<(PathBuf, PathBuf)>,
    /// 受け取った [`WorkspaceEffect::InvalidateProjectCache`]。
    pub(super) invalidations: Vec<ProjectCache>,
}

impl Session {
    /// `files` を作り、最初のファイルを開く。サーバーは起動を指示されたままになる。
    pub(super) fn open(files: &[(&str, &str)]) -> Self {
        Self::open_under(files, None)
    }

    /// [`Self::open`] と同じだが、LSPプロジェクトルートを `root` の下の `lsp_root` にする。
    pub(super) fn open_under(files: &[(&str, &str)], lsp_root: Option<&str>) -> Self {
        let dir = TempDir::new();
        let root = dir.0.canonicalize().expect("canonical root");
        for (name, content) in files {
            write(&dir, name, content);
        }
        let mut session = Self {
            ws: Workspace::new_in_directory(&root),
            dir,
            lsp_root: lsp_root.map(|path| root.join(path)),
            lsp_root_overrides: Vec::new(),
            invalidations: Vec::new(),
            root,
            server: None,
            sent: Vec::new(),
            timeouts: Vec::new(),
            symbol_searches: Vec::new(),
            hold_root: false,
        };
        session.open_file(files[0].0);
        session
    }

    pub(super) fn ready_with(files: &[(&str, &str)], capabilities: Value) -> Self {
        let mut session = Self::open(files);
        session.make_ready(capabilities);
        session
    }

    fn ready(files: &[(&str, &str)]) -> Self {
        Self::ready_with(
            files,
            json!({"definitionProvider": true, "textDocumentSync": 2}),
        )
    }

    /// [`MAIN`] の `helper` の呼び出しにカーソルを置く。
    fn at_call() -> Self {
        let mut session = Self::ready(&[("main.go", MAIN)]);
        session.keys("3jfh");
        session
    }

    pub(super) fn drive(&mut self) {
        loop {
            let effects = self.ws.take_effects();
            if effects.is_empty() {
                break;
            }
            for effect in effects {
                match effect {
                    WorkspaceEffect::Lsp(command) => {
                        if let Some(server) = started(std::slice::from_ref(&command)).pop() {
                            self.server = Some(server);
                        }
                        self.sent.push(command);
                    }
                    WorkspaceEffect::ResolveLspRoot {
                        request,
                        document,
                        path,
                        ..
                    } => {
                        if !self.hold_root {
                            let root = self
                                .lsp_root_overrides
                                .iter()
                                .find(|(directory, _)| path.starts_with(directory))
                                .map(|(_, root)| root)
                                .or(self.lsp_root.as_ref())
                                .unwrap_or(&self.root)
                                .clone();
                            self.ws.handle_event(WorkspaceEvent::LspRootResolved {
                                request,
                                document,
                                root,
                            });
                        }
                    }
                    effect @ WorkspaceEffect::ScheduleLspRequestTimeout { .. } => {
                        self.timeouts.push(effect);
                    }
                    effect @ WorkspaceEffect::ScheduleWorkspaceSymbolSearch { .. } => {
                        self.symbol_searches.push(effect);
                    }
                    WorkspaceEffect::InvalidateProjectCache(cache) => {
                        self.invalidations.push(cache);
                    }
                    // 変更は、要求の直前に送ることを確かめるため、待ち時間を過ぎさせない。
                    WorkspaceEffect::ScheduleLspSync { .. } => {}
                    effect => {
                        if let Some(event) = effect.run() {
                            self.ws.handle_event(event);
                        }
                    }
                }
            }
        }
    }

    pub(super) fn open_file(&mut self, name: &str) {
        let path = self.root.join(name);
        self.ws.open_path(&path, None, None);
        self.drive();
    }

    /// 1キーずつ外部処理を実行しながら入力する。
    pub(super) fn keys(&mut self, keys: &str) {
        for ch in keys.chars() {
            type_keys(&mut self.ws, &ch.to_string());
            self.drive();
        }
    }

    pub(super) fn press_key(&mut self, key: KeyEvent) {
        self.ws.handle_key(key);
        self.drive();
    }

    pub(super) fn ctrl(&mut self, ch: char) {
        self.press_key(KeyEvent::ctrl_char(ch));
    }

    pub(super) fn event(&mut self, event: LspEvent) {
        self.ws.handle_event(WorkspaceEvent::Lsp(event));
        self.drive();
    }

    pub(super) fn server(&self) -> Started {
        self.server.clone().expect("a server was started")
    }

    fn spawned(&mut self) {
        let server = self.server();
        self.event(LspEvent::Started {
            server: server.server,
            generation: server.generation,
        });
    }

    pub(super) fn exit(&mut self) {
        let server = self.server();
        self.event(LspEvent::Exited {
            server: server.server,
            generation: server.generation,
            code: Some(1),
            at: Instant::now(),
        });
    }

    fn message(&mut self, message: JsonRpcMessage) {
        let server = self.server();
        self.event(LspEvent::Message {
            server: server.server,
            generation: server.generation,
            message,
        });
    }

    pub(super) fn make_ready(&mut self, capabilities: Value) {
        self.spawned();
        let id = request_id(&self.sent, "initialize");
        self.message(response(id, json!({"capabilities": capabilities})));
        self.sent.clear();
    }

    /// 送った定義の要求の、JSON-RPCの識別子とパラメータ。
    fn requests(&self) -> Vec<(i64, Value)> {
        self.requests_of("textDocument/definition")
    }

    /// 送った `method` の要求の、JSON-RPCの識別子とパラメータ。
    pub(super) fn requests_of(&self, method: &str) -> Vec<(i64, Value)> {
        self.sent
            .iter()
            .filter_map(|command| match command {
                LspCommand::SendMessage {
                    message:
                        JsonRpcMessage::Request {
                            id: JsonRpcId::Number(id),
                            method: sent,
                            params: Some(params),
                        },
                    ..
                } if sent == method => Some((*id, params.clone())),
                _ => None,
            })
            .collect()
    }

    /// `gd` を入力して、送られた要求の識別子を返す。
    #[track_caller]
    fn gd(&mut self) -> i64 {
        self.request("gd", "textDocument/definition")
    }

    /// `keys` を入力して、送られた `method` の要求の識別子を返す。
    #[track_caller]
    pub(super) fn request(&mut self, keys: &str, method: &str) -> i64 {
        let before = self.requests_of(method).len();
        self.keys(keys);
        let requests = self.requests_of(method);
        assert_eq!(requests.len(), before + 1, "{:?}", self.ws.status_message());
        requests[before].0
    }

    pub(super) fn respond(&mut self, id: i64, result: Value) {
        self.message(response(id, result));
    }

    /// サーバーから届いた応答。[`Self::respond`] と違い、外部処理は実行しない。
    pub(super) fn response_event(&self, id: i64, result: Value) -> LspEvent {
        let server = self.server();
        LspEvent::Message {
            server: server.server,
            generation: server.generation,
            message: response(id, result),
        }
    }

    /// 取り出しておいた外部処理を実行して、結果を反映する。
    pub(super) fn run(&mut self, effects: Vec<WorkspaceEffect>) {
        for effect in effects {
            if let Some(event) = effect.run() {
                self.ws.handle_event(event);
            }
        }
        self.drive();
    }

    pub(super) fn respond_error(&mut self, id: i64, message: &str) {
        self.message(JsonRpcMessage::Response {
            id: Some(JsonRpcId::Number(id)),
            result: Err(JsonRpcError {
                code: -32603,
                message: message.to_string(),
                data: None,
            }),
        });
    }

    /// 待ち時間が過ぎていない要求の、タスクのスロット。
    pub(super) fn timeout_slots(&self) -> Vec<Option<TaskSlot>> {
        self.timeouts.iter().map(WorkspaceEffect::slot).collect()
    }

    pub(super) fn time_out(&mut self, index: usize) {
        let effect = self.timeouts.remove(index);
        assert!(matches!(
            effect.slot(),
            Some(TaskSlot::LspRequestTimeout(_))
        ));
        let event = effect.run().expect("a timeout event");
        self.ws.handle_event(event);
        self.drive();
    }

    pub(super) fn uri(&self, name: &str) -> String {
        file_uri(&self.root.join(name))
    }

    pub(super) fn location(&self, name: &str, line: usize, character: usize) -> Value {
        json!({"uri": self.uri(name), "range": range(line, character)})
    }

    /// [`MAIN`] の定義の位置を指す応答。
    fn definition_in_main(&self) -> Value {
        self.location("main.go", 5, DEFINITION_UTF16)
    }

    /// 表示中のファイルと、カーソルの行と行内のバイト位置。
    pub(super) fn at(&self) -> (String, usize, usize) {
        let path = &self.ws.file().expect("a named buffer").canonical_path;
        let name = path.strip_prefix(&self.root).unwrap_or(path);
        let point = point(&self.ws);
        (name.display().to_string(), point.line, point.byte_col)
    }

    /// 応答を使わなかったことを確かめるための、表示の状態。
    pub(super) fn place(&self) -> (Option<Overlay>, Vec<String>, crate::ViewId, usize, VimMode) {
        (
            self.ws.overlay(),
            titles(&self.ws),
            self.ws.active_view_id(),
            self.ws.view().selection().head.0,
            self.ws.vim().mode(),
        )
    }
}

pub(super) fn range(line: usize, character: usize) -> Value {
    json!({
        "start": {"line": line, "character": character},
        "end": {"line": line, "character": character + 1},
    })
}

pub(super) fn main_go(line: usize, byte_col: usize) -> (String, usize, usize) {
    ("main.go".to_string(), line, byte_col)
}

#[test]
fn gd_sends_pending_changes_then_asks_at_the_utf16_cursor_and_jumps_back_and_forth() {
    let mut session = Session::at_call();
    session.keys("A // x\x1b0fh");
    session.sent.clear();

    let id = session.gd();

    assert_eq!(
        summary(&session.sent),
        ["textDocument/didChange", "textDocument/definition"]
    );
    assert_eq!(
        session.requests()[0].1,
        json!({
            "textDocument": {"uri": session.uri("main.go")},
            "position": {"line": 3, "character": CALL_UTF16},
        })
    );

    session.respond(id, session.definition_in_main());
    assert_eq!(session.at(), main_go(5, DEFINITION_BYTE));

    session.ctrl('o');
    assert_eq!(session.at(), main_go(3, CALL_BYTE));
    session.ctrl('i');
    assert_eq!(session.at(), main_go(5, DEFINITION_BYTE));
}

#[test]
fn a_definition_in_another_file_opens_it_and_ctrl_o_returns_to_the_call() {
    let helper = "package lib\n\nfunc helper() {}\n";
    let mut session = Session::ready(&[("main.go", MAIN), ("lib/helper.go", helper)]);
    session.keys("3jfh");

    let id = session.gd();
    session.respond(id, session.location("lib/helper.go", 2, 5));

    let definition = ("lib/helper.go".to_string(), 2, 5);
    assert_eq!(session.at(), definition);
    assert_eq!(titles(&session.ws), ["main.go", "helper.go"]);

    session.ctrl('o');
    assert_eq!(session.at(), main_go(3, CALL_BYTE));
    session.ctrl('i');
    assert_eq!(session.at(), definition);
}

#[test]
fn every_response_form_jumps_to_the_single_distinct_local_definition() {
    let forms: [fn(&str) -> Value; 4] = [
        |uri| json!({"uri": uri, "range": range(5, DEFINITION_UTF16)}),
        // 重複、ローカルではないURI、位置のない要素は候補にしない。
        |uri| {
            let location = json!({"uri": uri, "range": range(5, DEFINITION_UTF16)});
            json!([
                {"uri": "untitled:Untitled-1", "range": range(0, 0)},
                location,
                {"uri": "file://remote/main.go", "range": range(0, 0)},
                {"uri": uri},
                location,
            ])
        },
        |uri| {
            json!([{
                "originSelectionRange": range(3, CALL_UTF16),
                "targetUri": uri,
                "targetRange": range(3, 0),
                "targetSelectionRange": range(5, DEFINITION_UTF16),
            }])
        },
        |uri| json!([{"targetUri": uri, "targetRange": range(5, DEFINITION_UTF16)}]),
    ];
    for form in forms {
        let mut session = Session::at_call();
        let result = form(&session.uri("main.go"));

        let id = session.gd();
        session.respond(id, result.clone());

        assert_eq!(session.ws.overlay(), None, "{result}");
        assert_eq!(session.at(), main_go(5, DEFINITION_BYTE), "{result}");
    }
}

#[test]
fn a_response_without_a_local_definition_is_reported() {
    for result in [
        Value::Null,
        json!([]),
        json!([{"uri": "jdt://contents/A.class", "range": range(0, 0)}]),
    ] {
        let mut session = Session::at_call();

        let id = session.gd();
        session.respond(id, result.clone());

        assert_eq!(status(&session.ws), "No definition found", "{result}");
        assert_eq!(session.at(), main_go(3, CALL_BYTE));
    }
}

#[test]
fn several_definitions_open_a_picker_that_filters_selects_and_jumps() {
    let mut session = Session::ready(&[
        ("main.go", MAIN),
        ("a/one.go", "package a\n\nfunc helper() {}\n"),
        ("b/two.go", "package b\nfunc helper() {}\n"),
    ]);
    session.keys("3jfh");
    let link =
        |name: &str, line| json!({"targetUri": session.uri(name), "targetRange": range(line, 5)});
    let result = json!([
        link("b/two.go", 1),
        link("a/one.go", 2),
        link("b/two.go", 1),
        link("main.go", 5),
    ]);

    let id = session.gd();
    session.respond(id, result.clone());

    assert_eq!(
        session.ws.overlay(),
        Some(Overlay::LocationPicker(LocationPickerKind::Definitions))
    );
    assert!(session.ws.accepts_text_input());
    assert_eq!(
        labels(&mut session.ws),
        ["b/two.go:2", "a/one.go:3", "main.go:6"]
    );
    assert_eq!(selected_label(&mut session.ws), "b/two.go:2");
    assert_eq!(session.at(), main_go(3, CALL_BYTE));

    session.ctrl('j');
    assert_eq!(selected_label(&mut session.ws), "a/one.go:3");
    session.ctrl('k');
    assert_eq!(selected_label(&mut session.ws), "b/two.go:2");
    session.press_key(KeyEvent::new(KeyCode::Up, Default::default()));
    assert_eq!(selected_label(&mut session.ws), "main.go:6");
    session.press_key(KeyEvent::new(KeyCode::Down, Default::default()));
    assert_eq!(selected_label(&mut session.ws), "b/two.go:2");

    session.keys("one");
    assert_eq!(labels(&mut session.ws), ["a/one.go:3"]);
    let row = session.ws.picker_rows(0..1).remove(0);
    let highlighted: String = row
        .highlights
        .iter()
        .filter_map(|&index| row.label.chars().nth(index))
        .collect();
    assert_eq!(highlighted, "one");

    session.keys("\n");
    assert_eq!(session.ws.overlay(), None);
    assert_eq!(session.at(), ("a/one.go".to_string(), 2, 5));
    session.ctrl('o');
    assert_eq!(session.at(), main_go(3, CALL_BYTE));

    let id = session.gd();
    session.respond(id, result);
    session.keys("\x1b");
    assert_eq!(session.ws.overlay(), None);
    assert_eq!(session.at(), main_go(3, CALL_BYTE));
}

#[test]
fn a_definition_is_labelled_with_its_workspace_path_or_else_its_absolute_path() {
    let long = "a_directory_with_a_rather_long_name/another_directory_with_a_long_name/\
                nested_definition.go";
    let mut session = Session::at_call();
    write(&session.dir, long, "package long\n");
    let outside = TempDir::new();
    let external = outside.file("external.go", "package external\n");

    let id = session.gd();
    session.respond(
        id,
        json!([
            session.location(long, 0, 0),
            {"uri": file_uri(&external), "range": range(0, 0)},
        ]),
    );

    // 表示する幅に合わせた省略はUIが行うため、長いパスも省略しない。
    assert_eq!(
        labels(&mut session.ws),
        [format!("{long}:1"), format!("{}:1", external.display())]
    );
}

#[test]
fn an_operation_while_waiting_discards_the_response() {
    type Action = fn(&mut Session);
    let actions: [(&str, Action); 14] = [
        ("cursor move", |s| s.keys("l")),
        ("move and return", |s| s.keys("lh")),
        ("edit", |s| s.keys("x")),
        ("command line", |s| s.keys(":\x1b")),
        ("visual mode", |s| s.keys("v\x1b")),
        ("pending operator", |s| s.keys("d")),
        ("next tab", |s| s.keys("gt")),
        ("tab and back", |s| s.keys("gtgT")),
        ("split pane", |s| {
            s.ctrl('w');
            s.keys("v");
        }),
        ("file picker", |s| {
            s.ws.open_file_picker();
            s.drive();
            s.keys("\x1b");
        }),
        ("git view", |s| s.keys(" g")),
        ("file tree", |s| s.keys(" e")),
        ("another file", |s| s.open_file("other.go")),
        ("closing the document", |s| s.keys(":bd\n")),
    ];
    for (name, action) in actions {
        let mut session = Session::ready(&[("main.go", MAIN), ("other.go", "package main\n")]);
        session.open_file("other.go");
        session.keys("gt3jfh");
        assert_eq!(session.at(), main_go(3, CALL_BYTE));
        let id = session.gd();

        action(&mut session);
        let before = session.place();
        session.respond(id, session.definition_in_main());

        assert_eq!(session.place(), before, "{name}");
    }
}

#[test]
fn a_search_that_has_not_moved_the_cursor_yet_discards_the_response() {
    for key in ["*", "#", "n", "N"] {
        let mut session = Session::at_call();
        // 一度検索してから強調を消して本文を変え、次の検索が結果を待つようにする。
        session.keys("*:noh\nggA x\x1bgg3j0fh");
        assert_eq!(session.at(), main_go(3, CALL_BYTE), "{key}");
        let id = session.gd();

        type_keys(&mut session.ws, key);
        let search = session.ws.take_effects();
        let before = session.place();
        let response = session.response_event(id, session.location("main.go", 0, 0));
        session.ws.handle_event(WorkspaceEvent::Lsp(response));
        assert_eq!(session.place(), before, "{key}");

        session.run(search);
        assert_eq!(session.at(), main_go(5, DEFINITION_BYTE), "{key}");
    }
}

#[test]
fn only_the_latest_gd_is_answered() {
    let mut session = Session::at_call();

    let first = session.gd();
    let second = session.gd();
    session.respond(first, session.definition_in_main());
    assert_eq!(session.at(), main_go(3, CALL_BYTE));

    session.respond(second, session.definition_in_main());
    assert_eq!(session.at(), main_go(5, DEFINITION_BYTE));
}

#[test]
fn a_request_without_a_response_times_out_unless_it_was_replaced_or_discarded() {
    let mut session = Session::at_call();

    session.gd();
    let id = session.gd();
    session.time_out(0);
    assert_eq!(status(&session.ws), "");
    session.time_out(0);
    assert_eq!(status(&session.ws), "LSP: definition timed out");
    session.respond(id, session.definition_in_main());
    assert_eq!(session.at(), main_go(3, CALL_BYTE));

    session.gd();
    session.keys("lh");
    session.time_out(0);
    assert_eq!(status(&session.ws), "");

    let id = session.gd();
    session.respond(id, session.definition_in_main());
    session.time_out(0);
    assert_eq!(status(&session.ws), "");
}

#[test]
fn gd_explains_why_no_definition_can_be_requested() {
    let mut unnamed = Workspace::from_text("helper");
    type_keys(&mut unnamed, "gd");
    assert_eq!(status(&unnamed), "No language server for this buffer");

    let mut text_file = Session::open(&[("note.txt", "helper")]);
    text_file.keys("gd");
    assert_eq!(status(&text_file.ws), "No language server for this buffer");

    let mut resolving = Session::open(&[("note.txt", ""), ("main.go", MAIN)]);
    resolving.hold_root = true;
    resolving.open_file("main.go");
    resolving.keys("gd");
    assert_eq!(status(&resolving.ws), "LSP: language server is not ready");

    let mut starting = Session::open(&[("main.go", MAIN)]);
    starting.keys("gd");
    assert_eq!(status(&starting.ws), "LSP: language server is not ready");
    starting.spawned();
    starting.keys("gd");
    assert_eq!(status(&starting.ws), "LSP: language server is not ready");
    assert!(starting.requests().is_empty());

    let mut missing = Session::open(&[("main.go", MAIN)]);
    let server = missing.server();
    missing.event(LspEvent::StartFailed {
        server: server.server,
        generation: server.generation,
        error: "gopls not found in PATH".to_string(),
    });
    missing.keys("gd");
    assert_eq!(
        status(&missing.ws),
        "LSP: gopls not found in PATH (:lsp-restart to retry)"
    );

    let mut broken = Session::open(&[("main.go", MAIN)]);
    broken.spawned();
    let id = request_id(&broken.sent, "initialize");
    broken.respond_error(id, "boom");
    broken.keys("gd");
    assert_eq!(
        status(&broken.ws),
        "LSP: gopls failed to initialize: boom (:lsp-restart to retry)"
    );

    let mut restarting = Session::at_call();
    restarting.keys(":lsp-restart\n");
    restarting.keys("gd");
    assert_eq!(status(&restarting.ws), "LSP: language server is not ready");
}

#[test]
fn only_a_server_that_provides_definitions_is_asked() {
    for capabilities in [json!({}), json!({"definitionProvider": false})] {
        let mut session = Session::ready_with(&[("main.go", MAIN)], capabilities.clone());
        session.keys("gd");
        assert_eq!(
            status(&session.ws),
            "LSP: definition is not supported",
            "{capabilities}"
        );
        assert!(session.requests().is_empty());
    }

    let mut session = Session::ready_with(
        &[("main.go", MAIN)],
        json!({"definitionProvider": {"workDoneProgress": true}}),
    );
    session.gd();
}

#[test]
fn a_failed_request_and_a_missing_definition_file_are_reported() {
    let mut session = Session::at_call();
    let id = session.gd();
    session.respond_error(id, "no identifier\nfound");
    assert_eq!(
        status(&session.ws),
        "LSP: definition failed: no identifier found"
    );

    let id = session.gd();
    session.respond(id, session.location("gone.go", 0, 0));
    assert_eq!(
        status(&session.ws),
        format!("File not found: {}", session.root.join("gone.go").display())
    );
    assert_eq!(titles(&session.ws), ["main.go"]);
}

#[test]
fn a_server_that_exits_while_waiting_gives_up_the_request() {
    let mut session = Session::at_call();
    let id = session.gd();
    let old = session.server();

    session.exit();
    assert_eq!(status(&session.ws), "LSP: language server is not ready");

    session.event(LspEvent::Message {
        server: old.server,
        generation: old.generation,
        message: response(id, session.definition_in_main()),
    });
    assert_eq!(session.at(), main_go(3, CALL_BYTE));
}

#[test]
fn gd_is_a_normal_mode_command_without_an_operator() {
    let mut session = Session::at_call();

    session.keys("dgd");
    session.keys("vgd\x1b");

    assert!(session.requests().is_empty());
    assert_eq!(text(&session.ws), MAIN.trim_end_matches('\n'));
}

#[test]
fn a_definition_jump_keeps_a_save_failure_on_screen() {
    // 定義の応答が指す位置と、移った後に表示するファイル。
    for (target, line, shown) in [
        ("main.go", 5, "main.go"),
        ("other.go", 2, "other.go"),
        ("gone.go", 0, "main.go"),
    ] {
        let mut session = Session::ready(&[
            ("main.go", MAIN),
            ("other.go", "package main\n\nfunc helper() {}\n"),
        ]);
        session.keys("3jfh");
        let id = session.gd();
        // 外部で変更されたファイルの保存は失敗する。
        write(&session.dir, "main.go", "changed\n");
        session.ws.save(false);
        session.drive();
        let failure = status(&session.ws).to_string();
        assert!(failure.contains(":w!"), "{failure}");

        session.respond(id, session.location(target, line, 0));

        assert_eq!(session.at().0, shown, "{target}");
        let kept = status(&session.ws);
        assert!(
            kept.contains("File changed on disk; save aborted"),
            "{target}: {kept}"
        );
        // 別のファイルへ移った場合は、どのファイルの保存が失敗したかも示す。
        assert_eq!(
            kept.contains("main.go: "),
            shown != "main.go",
            "{target}: {kept}"
        );
    }
}

#[test]
fn a_save_failure_that_arrives_while_the_definition_loads_stays_on_screen() {
    let mut session = Session::at_call();
    let id = session.gd();
    write(&session.dir, "main.go", "changed\n");
    session.ws.save(false);
    let save = session.ws.take_effects();

    let response = session.response_event(id, session.location("gone.go", 0, 0));
    session.ws.handle_event(WorkspaceEvent::Lsp(response));
    let load = session.ws.take_effects();
    session.run(save);
    let failure = status(&session.ws).to_string();
    assert!(failure.contains(":w!"), "{failure}");
    session.run(load);

    assert_eq!(status(&session.ws), failure);
}

#[test]
fn a_file_open_started_while_waiting_wins_over_the_response() {
    type Start = fn(&mut Session);
    let starts: [(&str, Start); 3] = [
        ("Ctrl+o to a closed file", |s| {
            s.ws.handle_key(KeyEvent::ctrl_char('o'));
        }),
        ("open", |s| {
            let path = s.root.join("other.go");
            s.ws.open_path(&path, None, None);
        }),
        ("open from the OS", |s| {
            let path = s.root.join("other.go");
            s.ws.open_from_os(None, vec![path]);
        }),
    ];
    for (name, start) in starts {
        let mut session = Session::ready(&[("main.go", MAIN), ("other.go", "package main\n")]);
        // `other.go` は閉じて、移動履歴にだけ残す。
        session.open_file("other.go");
        session.open_file("main.go");
        session.keys("gt:bd\n");
        session.keys("3jfh");
        assert_eq!(session.at(), main_go(3, CALL_BYTE));
        assert_eq!(titles(&session.ws), ["main.go"]);
        let id = session.gd();

        start(&mut session);
        let load = session.ws.take_effects();
        // ファイルを読み込み終える前に、定義の応答が届く。
        let response = session.response_event(id, session.definition_in_main());
        session.ws.handle_event(WorkspaceEvent::Lsp(response));
        session.run(load);

        assert_eq!(session.at().0, "other.go", "{name}");
    }
}

#[test]
fn a_discarded_or_timed_out_request_is_no_longer_awaited_from_the_server() {
    let mut session = Session::at_call();
    let timed_out = session.gd();
    session.time_out(0);
    let moved = session.gd();
    session.keys("lh");
    let replaced = session.gd();
    let latest = session.gd();

    // 待っていない応答は、接続の管理が知らせない。
    let awaited = [timed_out, moved, replaced, latest].map(|id| {
        let response = session.response_event(id, Value::Null);
        session.ws.lsp.manager.handle_event(response).is_some()
    });

    assert_eq!(awaited, [false, false, false, true]);
}

#[test]
fn a_request_of_another_kind_replaces_the_waiting_one() {
    let mut session = Session::ready_with(
        &[("main.go", MAIN)],
        json!({"definitionProvider": true, "hoverProvider": true}),
    );
    session.keys("3jfh");
    let definition = session.gd();

    session.keys("K");

    let response = session.response_event(definition, session.definition_in_main());
    assert!(session.ws.lsp.manager.handle_event(response).is_none());
    // 取り消した要求の時間切れは知らせず、後の要求の時間切れは種別の名前で知らせる。
    session.time_out(0);
    assert_eq!(status(&session.ws), "");
    session.time_out(0);
    assert_eq!(status(&session.ws), "LSP: hover timed out");
}

#[test]
fn a_request_that_gets_no_definition_keeps_a_save_failure_on_screen() {
    type Answer = fn(&mut Session, i64);
    let answers: [(&str, Answer); 3] = [
        ("error", |s, id| s.respond_error(id, "boom")),
        ("timeout", |s, _| s.time_out(0)),
        ("unsupported", |s, _| {
            s.ws.send_lsp_request(LspRequestKind::References);
            s.drive();
        }),
    ];
    for (name, answer) in answers {
        let mut session = Session::at_call();
        let id = session.gd();
        // 外部で変更されたファイルの保存は失敗する。
        write(&session.dir, "main.go", "changed\n");
        session.ws.save(false);
        session.drive();
        let failure = status(&session.ws).to_string();
        assert!(failure.contains(":w!"), "{failure}");

        answer(&mut session, id);

        assert_eq!(status(&session.ws), failure, "{name}");
    }
}
