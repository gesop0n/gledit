//! LSPリクエストのスコープごとの失効と取り消し、サーバーの対応機能の解析（ADR-0052）の振る舞い。
//!
//! ワークスペース検索、補完、リネーム、コードアクションを起動する操作はまだないため、ピッカーは
//! Workspaceの内部APIで開き、要求も内部APIで送る。

use std::path::PathBuf;

use serde_json::{Map, Value, json};

use super::Overlay;
use super::definition_tests::{CALL_UTF16, DEFINITION_BYTE, MAIN, Session, main_go};
use super::lifecycle_tests::status;
use super::lsp_tests::summary;
use crate::lsp::LspRequestKind;
use crate::{
    CodeActionOptions, CompletionOptions, JsonRpcError, JsonRpcId, JsonRpcMessage, KeyEvent,
    LspCommand, LspEvent, LspRequestSlot, RenameOptions, ServerCapabilities, TaskSlot,
    WorkspaceEffect, WorkspaceEvent,
};

const PROVIDERS: [&str; 10] = [
    "definitionProvider",
    "referencesProvider",
    "typeDefinitionProvider",
    "implementationProvider",
    "hoverProvider",
    "documentSymbolProvider",
    "workspaceSymbolProvider",
    "renameProvider",
    "codeActionProvider",
    "completionProvider",
];

/// [`PROVIDERS`] の順の、対応の有無。
fn supported(capabilities: &ServerCapabilities) -> [bool; 10] {
    [
        capabilities.definition,
        capabilities.references,
        capabilities.type_definition,
        capabilities.implementation,
        capabilities.hover,
        capabilities.document_symbol,
        capabilities.workspace_symbol,
        capabilities.rename.is_some(),
        capabilities.code_action.is_some(),
        capabilities.completion.is_some(),
    ]
}

/// `initialize` の応答の `capabilities` を反映した結果。
fn parsed(capabilities: Value) -> ServerCapabilities {
    let session = Session::ready_with(&[("main.go", MAIN)], capabilities);
    let document = session.ws.document().id();
    session
        .ws
        .language_server_capabilities(document)
        .expect("a ready server")
        .clone()
}

fn all_features() -> Value {
    json!({
        "textDocumentSync": 2,
        "definitionProvider": true,
        "hoverProvider": true,
        "documentSymbolProvider": true,
        "workspaceSymbolProvider": true,
        "renameProvider": {"prepareProvider": true},
        "codeActionProvider": true,
        "completionProvider": {"triggerCharacters": ["."]},
    })
}

fn opened() -> Session {
    Session::ready_with(
        &[("main.go", MAIN), ("other.go", "package other\n")],
        all_features(),
    )
}

/// [`MAIN`] の `helper` の呼び出しにカーソルを置く。
fn at_call() -> Session {
    let mut session = opened();
    session.keys("3jfh");
    session.sent.clear();
    session
}

fn inserting_at_call() -> Session {
    let mut session = at_call();
    session.keys("i");
    session
}

fn searching() -> Session {
    let mut session = opened();
    open_symbol_search(&mut session);
    session
}

fn open_symbol_search(session: &mut Session) {
    session.ws.open_picker(Overlay::WorkspaceSymbolPicker);
    session.drive();
}

fn open_buffer_picker(session: &mut Session) {
    session.ws.open_buffer_picker();
    session.drive();
}

fn compose(session: &mut Session, text: &str) {
    session.ws.ime_replace_and_mark_text(None, text, None);
    session.drive();
}

fn commit(session: &mut Session, text: &str) {
    session.ws.commit_text_input(text);
    session.drive();
}

pub(super) fn switch_directory(session: &mut Session) {
    let directory = session.root.join("sub");
    for effect in session.ws.switch_working_directory(directory) {
        if let WorkspaceEffect::Lsp(command) = effect {
            session.sent.push(command);
        }
    }
}

/// 設定の読み込み直しで、Goの言語サーバーの起動コマンドを変更する。コマンドラインを開くと編集の
/// 要求が失効するため、`:reload-config` の処理を直接呼ぶ。
fn change_server_command(session: &mut Session) {
    session
        .ws
        .set_config_path(Some(PathBuf::from("/config/gledit/config.toml")));
    session.ws.reload_config();
    let request = session
        .ws
        .take_effects()
        .into_iter()
        .find_map(|effect| match effect {
            WorkspaceEffect::LoadConfig { request, .. } => Some(request),
            _ => None,
        })
        .expect("a config load request");
    session.ws.handle_event(WorkspaceEvent::ConfigLoaded {
        request,
        result: Ok(Some(
            "[languages.go]\nlsp = { program = \"gopls-next\" }\n".to_string(),
        )),
    });
    session.drive();
}

/// 保存を始めて、結果を返さずに保存中のままにする。
fn start_saving(session: &mut Session) {
    session.ws.save(false);
    for effect in session.ws.take_effects() {
        if let WorkspaceEffect::Lsp(command) = effect {
            session.sent.push(command);
        }
    }
}

/// `kind` を要求して、送った要求の識別子を返す。
#[track_caller]
fn request(session: &mut Session, kind: LspRequestKind) -> i64 {
    request_with(session, kind, Map::new())
}

fn expected_method(kind: LspRequestKind) -> &'static str {
    match kind {
        LspRequestKind::Definition => "textDocument/definition",
        LspRequestKind::References => "textDocument/references",
        LspRequestKind::TypeDefinition => "textDocument/typeDefinition",
        LspRequestKind::Implementation => "textDocument/implementation",
        LspRequestKind::Hover => "textDocument/hover",
        LspRequestKind::DocumentSymbol => "textDocument/documentSymbol",
        LspRequestKind::WorkspaceSymbol => "workspace/symbol",
        LspRequestKind::Completion => "textDocument/completion",
        LspRequestKind::CompletionResolve => "completionItem/resolve",
        LspRequestKind::PrepareRename => "textDocument/prepareRename",
        LspRequestKind::Rename => "textDocument/rename",
        LspRequestKind::CodeAction => "textDocument/codeAction",
        LspRequestKind::CodeActionResolve => "codeAction/resolve",
    }
}

#[track_caller]
fn request_with(session: &mut Session, kind: LspRequestKind, arguments: Map<String, Value>) -> i64 {
    let method = expected_method(kind);
    let before = session.requests_of(method).len();
    session.ws.send_lsp_request_with(kind, arguments);
    session.drive();
    let requests = session.requests_of(method);
    assert_eq!(
        requests.len(),
        before + 1,
        "{:?}",
        session.ws.status_message()
    );
    requests[before].0
}

#[track_caller]
fn assert_not_sent(session: &mut Session, kind: LspRequestKind) {
    let method = expected_method(kind);
    let before = session.requests_of(method).len();
    session.ws.send_lsp_request(kind);
    session.drive();
    assert_eq!(session.requests_of(method).len(), before, "{kind:?}");
}

/// 最後に送った `kind` のパラメータ。
fn last_params(session: &Session, kind: LspRequestKind) -> Value {
    let (_, params) = session
        .requests_of(expected_method(kind))
        .pop()
        .expect("a request was sent");
    params
}

/// `$/cancelRequest` で取り消した要求の識別子。
pub(super) fn canceled(session: &Session) -> Vec<i64> {
    session
        .sent
        .iter()
        .filter_map(|command| match command {
            LspCommand::SendMessage {
                message:
                    JsonRpcMessage::Notification {
                        method,
                        params: Some(params),
                    },
                ..
            } if method == "$/cancelRequest" => params["id"].as_i64(),
            _ => None,
        })
        .collect()
}

#[test]
fn every_provider_is_supported_only_when_it_is_true_or_an_object() {
    for (value, expected) in [
        (Some(json!(true)), true),
        (Some(json!({})), true),
        (Some(json!({"workDoneProgress": true})), true),
        (Some(json!(false)), false),
        (Some(json!(null)), false),
        (Some(json!([true])), false),
        (Some(json!("true")), false),
        (None, false),
    ] {
        let capabilities: Map<String, Value> = PROVIDERS
            .iter()
            .filter_map(|provider| Some((provider.to_string(), value.clone()?)))
            .collect();

        let parsed = parsed(Value::Object(capabilities));

        assert_eq!(supported(&parsed), [expected; 10], "{value:?}");
    }
}

#[test]
fn each_provider_is_read_independently() {
    for (index, provider) in PROVIDERS.into_iter().enumerate() {
        let mut expected = [false; 10];
        expected[index] = true;

        let parsed = parsed(json!({ provider: true }));

        assert_eq!(supported(&parsed), expected, "{provider}");
    }
}

#[test]
fn rename_code_action_and_completion_keep_their_options() {
    let detailed = parsed(json!({
        "renameProvider": {"prepareProvider": true},
        "codeActionProvider": {"resolveProvider": true, "codeActionKinds": ["quickfix"]},
        "completionProvider": {
            "triggerCharacters": [".", "::", 1, null],
            "resolveProvider": true,
        },
    }));
    assert_eq!(
        detailed.rename,
        Some(RenameOptions {
            prepare_provider: true
        })
    );
    assert_eq!(
        detailed.code_action,
        Some(CodeActionOptions {
            resolve_provider: true
        })
    );
    assert_eq!(
        detailed.completion,
        Some(CompletionOptions {
            trigger_characters: vec![".".to_string(), "::".to_string()],
            resolve_provider: true,
        })
    );

    for capabilities in [
        json!({"renameProvider": true, "codeActionProvider": true, "completionProvider": true}),
        json!({
            "renameProvider": {"prepareProvider": false},
            "codeActionProvider": {"resolveProvider": "true"},
            "completionProvider": {"triggerCharacters": ".", "resolveProvider": null},
        }),
    ] {
        let plain = parsed(capabilities.clone());

        assert_eq!(
            plain.rename,
            Some(RenameOptions::default()),
            "{capabilities}"
        );
        assert_eq!(
            plain.code_action,
            Some(CodeActionOptions::default()),
            "{capabilities}"
        );
        assert_eq!(
            plain.completion,
            Some(CompletionOptions::default()),
            "{capabilities}"
        );
    }
}

#[test]
fn an_unsupported_request_of_a_new_scope_is_reported_instead_of_sent() {
    let mut session = Session::ready_with(&[("main.go", MAIN)], json!({}));

    for (kind, name) in [
        (LspRequestKind::WorkspaceSymbol, "workspace symbols"),
        (LspRequestKind::Completion, "completion"),
        (LspRequestKind::Rename, "rename"),
        (LspRequestKind::CodeAction, "code action"),
    ] {
        assert_not_sent(&mut session, kind);
        assert_eq!(status(&session.ws), format!("LSP: {name} is not supported"));
    }
}

#[test]
fn a_workspace_search_is_sent_only_from_the_symbol_picker() {
    type Open = fn(&mut Session);
    let others: [(&str, Open); 4] = [
        ("no picker", |_| {}),
        ("tabs", |s| open_buffer_picker(s)),
        ("files", |s| s.keys(" f")),
        ("grep", |s| s.keys(" /")),
    ];
    for (name, open) in others {
        let mut session = opened();
        open(&mut session);

        session.ws.send_lsp_request(LspRequestKind::WorkspaceSymbol);
        session.drive();

        assert_eq!(
            session.requests_of("workspace/symbol"),
            Vec::new(),
            "{name}"
        );
    }
}

#[test]
fn completion_sends_pending_changes_then_asks_at_the_insert_cursor() {
    let mut session = inserting_at_call();
    session.keys("x");
    session.sent.clear();

    request(&mut session, LspRequestKind::Completion);

    assert_eq!(
        summary(&session.sent),
        ["textDocument/didChange", "textDocument/completion"]
    );
    assert_eq!(
        last_params(&session, LspRequestKind::Completion),
        json!({
            "textDocument": {"uri": session.uri("main.go")},
            "position": {"line": 3, "character": CALL_UTF16 + 1},
        })
    );
    assert_eq!(
        session.timeout_slots(),
        [Some(TaskSlot::LspRequestTimeout(
            LspRequestSlot::Completion
        ))]
    );
}

#[test]
fn completion_is_canceled_when_the_text_the_mode_or_the_view_changes_or_ime_starts() {
    type Action = fn(&mut Session);
    let actions: [(&str, Action); 6] = [
        ("typing", |s| s.keys("x")),
        ("backspace", |s| s.press_key(KeyEvent::backspace())),
        ("normal mode", |s| s.press_key(KeyEvent::escape())),
        ("composition", |s| compose(s, "に")),
        // タブのクリックで表示を切り替える。
        ("another tab", |s| {
            let other = s.ws.tabs()[1];
            s.ws.activate_view(other);
            s.drive();
        }),
        ("picker", |s| open_buffer_picker(s)),
    ];
    for (name, action) in actions {
        let mut session = opened();
        session.open_file("other.go");
        session.open_file("main.go");
        session.keys("3jfhi");
        let id = request(&mut session, LspRequestKind::Completion);

        action(&mut session);

        assert_eq!(canceled(&session), [id], "{name}");
        session.respond_error(id, "boom");
        assert!(!status(&session.ws).contains("boom"), "{name}");
    }
}

#[test]
fn a_rejected_completion_or_search_leaves_the_waiting_definition_request() {
    let mut session = at_call();
    let definition = session.request("gd", "textDocument/definition");

    // Normalモードでは補完を、ピッカーがなければ検索を送らない。
    assert_not_sent(&mut session, LspRequestKind::Completion);
    assert_not_sent(&mut session, LspRequestKind::WorkspaceSymbol);

    assert_eq!(canceled(&session), Vec::<i64>::new());
    session.respond(definition, session.location("main.go", 5, 14));
    assert_eq!(session.at(), main_go(5, DEFINITION_BYTE));
}

#[test]
fn completion_is_not_asked_while_ime_text_is_uncommitted() {
    let mut session = inserting_at_call();
    compose(&mut session, "に");

    assert_not_sent(&mut session, LspRequestKind::Completion);
}

#[test]
fn a_replaced_or_timed_out_completion_is_canceled_on_the_server() {
    let mut session = inserting_at_call();
    let replaced = request(&mut session, LspRequestKind::Completion);
    let latest = request(&mut session, LspRequestKind::Completion);
    assert_eq!(canceled(&session), [replaced]);

    session.time_out(0);
    assert_eq!(status(&session.ws), "");
    session.time_out(0);

    assert_eq!(status(&session.ws), "LSP: completion timed out");
    assert_eq!(canceled(&session), [replaced, latest]);
}

#[test]
fn an_answered_completion_is_reported_on_failure_and_never_canceled() {
    let mut session = inserting_at_call();
    let id = request(&mut session, LspRequestKind::Completion);

    session.respond_error(id, "boom");
    assert_eq!(status(&session.ws), "LSP: completion failed: boom");
    session.keys("x");

    assert_eq!(canceled(&session), Vec::<i64>::new());
}

#[test]
fn a_workspace_search_asks_the_committed_query_and_is_canceled_when_it_changes() {
    let mut session = searching();
    commit(&mut session, "he");
    let first = request(&mut session, LspRequestKind::WorkspaceSymbol);
    assert_eq!(
        last_params(&session, LspRequestKind::WorkspaceSymbol),
        json!({"query": "he"})
    );
    assert_eq!(
        session.timeout_slots(),
        [Some(TaskSlot::LspRequestTimeout(
            LspRequestSlot::WorkspaceSearch
        ))]
    );

    // 未確定文字は検索語に含めない。
    compose(&mut session, "に");
    let second = request(&mut session, LspRequestKind::WorkspaceSymbol);
    assert_eq!(
        last_params(&session, LspRequestKind::WorkspaceSymbol),
        json!({"query": "he"})
    );
    commit(&mut session, "l");

    assert_eq!(canceled(&session), [first, second]);
    session.respond_error(second, "boom");
    assert!(!status(&session.ws).contains("boom"));

    let third = request(&mut session, LspRequestKind::WorkspaceSymbol);
    session.press_key(KeyEvent::backspace());
    assert_eq!(canceled(&session), [first, second, third]);
}

#[test]
fn a_workspace_search_is_canceled_when_its_picker_closes_even_if_another_opens() {
    let mut session = searching();
    let closed = request(&mut session, LspRequestKind::WorkspaceSymbol);
    session.press_key(KeyEvent::escape());
    assert_eq!(canceled(&session), [closed]);

    open_symbol_search(&mut session);
    let reopened = request(&mut session, LspRequestKind::WorkspaceSymbol);
    session.ws.handle_key(KeyEvent::escape());
    open_symbol_search(&mut session);
    assert_eq!(canceled(&session), [closed, reopened]);

    let replaced = request(&mut session, LspRequestKind::WorkspaceSymbol);
    open_buffer_picker(&mut session);
    assert_eq!(canceled(&session), [closed, reopened, replaced]);
    session.respond_error(replaced, "boom");
    assert!(!status(&session.ws).contains("boom"));
}

#[test]
fn a_workspace_search_is_canceled_when_the_working_directory_switches() {
    let mut session = searching();
    let id = request(&mut session, LspRequestKind::WorkspaceSymbol);

    switch_directory(&mut session);

    assert_eq!(canceled(&session), [id]);
}

#[test]
fn rename_asks_with_the_new_name_and_survives_cursor_movement() {
    let mut session = at_call();
    let arguments = Map::from_iter([("newName".to_string(), json!("renamed"))]);
    let id = request_with(&mut session, LspRequestKind::Rename, arguments);
    assert_eq!(
        last_params(&session, LspRequestKind::Rename),
        json!({
            "textDocument": {"uri": session.uri("main.go")},
            "position": {"line": 3, "character": CALL_UTF16},
            "newName": "renamed",
        })
    );

    session.keys("l");
    assert_eq!(canceled(&session), Vec::<i64>::new());
    session.respond_error(id, "boom");

    assert_eq!(status(&session.ws), "LSP: rename failed: boom");
}

#[test]
fn an_edit_request_is_canceled_by_an_edit_a_focus_move_or_a_save() {
    type Action = fn(&mut Session);
    let actions: [(&str, Action); 9] = [
        ("edit", |s| s.keys("x")),
        ("jump history", |s| s.ctrl('o')),
        ("another directory", |s| switch_directory(s)),
        ("insert mode", |s| s.keys("i")),
        ("another tab", |s| s.open_file("other.go")),
        ("split pane", |s| s.keys(":sp\n")),
        ("picker", |s| s.keys(" f")),
        ("file tree", |s| s.keys(" e")),
        ("save", |s| start_saving(s)),
    ];
    for (name, action) in actions {
        let mut session = at_call();
        let id = request(&mut session, LspRequestKind::Rename);

        action(&mut session);

        assert_eq!(canceled(&session), [id], "{name}");
        session.respond_error(id, "boom");
        assert!(!status(&session.ws).contains("boom"), "{name}");
    }
}

#[test]
fn a_waiting_rename_and_a_hover_do_not_replace_or_time_out_each_other() {
    let mut session = at_call();
    let rename = request(&mut session, LspRequestKind::Rename);
    let hover = session.request("K", "textDocument/hover");
    assert_eq!(canceled(&session), Vec::<i64>::new());
    assert_eq!(
        session.timeout_slots(),
        [
            Some(TaskSlot::LspRequestTimeout(LspRequestSlot::Edit)),
            Some(TaskSlot::LspRequestTimeout(LspRequestSlot::Normal)),
        ]
    );

    session.respond(hover, json!({"contents": "func helper()"}));
    assert!(session.ws.popup().is_some());
    session.time_out(0);

    assert_eq!(status(&session.ws), "LSP: rename timed out");
    assert_eq!(canceled(&session), [rename]);
}

#[test]
fn a_rename_keeps_waiting_when_a_later_hover_is_discarded() {
    let mut session = at_call();
    let rename = request(&mut session, LspRequestKind::Rename);
    let hover = session.request("K", "textDocument/hover");

    session.ws.scroll_by_lines(1);
    session.drive();

    session.respond(hover, json!({"contents": "func helper()"}));
    assert_eq!(session.ws.popup(), None);
    session.respond_error(rename, "boom");
    assert_eq!(status(&session.ws), "LSP: rename failed: boom");
}

#[test]
fn an_edit_request_is_not_sent_while_the_document_is_being_saved() {
    let mut session = at_call();
    start_saving(&mut session);

    assert_not_sent(&mut session, LspRequestKind::CodeAction);

    assert_eq!(
        status(&session.ws),
        "LSP: code action is not available while saving"
    );
}

#[test]
fn code_actions_ask_for_the_cursor_range_unless_the_caller_gives_a_context() {
    let mut session = at_call();
    request(&mut session, LspRequestKind::CodeAction);
    let position = json!({"line": 3, "character": CALL_UTF16});
    assert_eq!(
        last_params(&session, LspRequestKind::CodeAction),
        json!({
            "textDocument": {"uri": session.uri("main.go")},
            "range": {"start": position, "end": position},
            "context": {"diagnostics": []},
        })
    );

    let context = json!({"diagnostics": [], "only": ["quickfix"]});
    let arguments = Map::from_iter([("context".to_string(), context.clone())]);
    request_with(&mut session, LspRequestKind::CodeAction, arguments);

    assert_eq!(
        last_params(&session, LspRequestKind::CodeAction)["context"],
        context
    );
}

#[test]
fn prepare_rename_is_asked_only_when_the_server_provides_it() {
    let mut session = at_call();
    request(&mut session, LspRequestKind::PrepareRename);

    let mut session = Session::ready_with(&[("main.go", MAIN)], json!({"renameProvider": true}));
    assert_not_sent(&mut session, LspRequestKind::PrepareRename);

    assert_eq!(status(&session.ws), "LSP: prepare rename is not supported");
    request(&mut session, LspRequestKind::Rename);
}

#[test]
fn a_planned_server_stop_cancels_the_waiting_request_before_shutdown() {
    type Open = fn() -> Session;
    type Stop = fn(&mut Session);
    let requests: [(LspRequestKind, Open); 3] = [
        (LspRequestKind::Completion, inserting_at_call),
        (LspRequestKind::WorkspaceSymbol, searching),
        (LspRequestKind::Rename, at_call),
    ];
    let stops: [(&str, Stop); 3] = [
        ("config change", change_server_command),
        ("lsp restart", |s| {
            s.ws.restart_language_server();
            s.drive();
        }),
        ("app quit", |s| {
            let commands = s.ws.shutdown_language_servers();
            s.sent.extend(commands);
        }),
    ];
    for (kind, open) in requests {
        for (name, stop) in stops {
            let mut session = open();
            let id = request(&mut session, kind);
            session.sent.clear();

            stop(&mut session);

            assert_eq!(
                summary(&session.sent),
                ["$/cancelRequest", "shutdown", "stop"],
                "{kind:?} {name}"
            );
            assert_eq!(canceled(&session), [id], "{kind:?} {name}");
        }
    }
}

#[test]
fn a_planned_server_stop_sends_no_cancel_for_a_cursor_request() {
    let mut session = at_call();
    session.request("gd", "textDocument/definition");
    session.sent.clear();

    change_server_command(&mut session);

    assert_eq!(summary(&session.sent), ["shutdown", "stop"]);
}

#[test]
fn a_request_to_a_server_that_exited_is_dropped_without_a_cancel_notification() {
    for (kind, mut session) in [
        (LspRequestKind::Completion, inserting_at_call()),
        (LspRequestKind::WorkspaceSymbol, searching()),
        (LspRequestKind::Rename, at_call()),
    ] {
        let id = request(&mut session, kind);
        let server = session.server();
        let late = LspEvent::Message {
            server: server.server,
            generation: server.generation,
            message: JsonRpcMessage::Response {
                id: Some(JsonRpcId::Number(id)),
                result: Err(JsonRpcError {
                    code: -32603,
                    message: "boom".to_string(),
                    data: None,
                }),
            },
        };

        session.exit();
        session.event(late);

        assert_eq!(
            status(&session.ws),
            "LSP: language server is not ready",
            "{kind:?}"
        );
        assert_eq!(canceled(&session), Vec::<i64>::new(), "{kind:?}");
        let document = session.ws.document().id();
        assert_eq!(session.ws.language_server_capabilities(document), None);
    }
}

#[test]
fn cursor_and_document_requests_are_discarded_without_a_cancel_notification() {
    let mut session = at_call();

    session.request("gd", "textDocument/definition");
    session.request("K", "textDocument/hover");
    session.request(" s", "textDocument/documentSymbol");
    assert_eq!(
        session.timeout_slots(),
        [Some(TaskSlot::LspRequestTimeout(LspRequestSlot::Normal)); 3]
    );
    session.keys("i");

    assert_eq!(canceled(&session), Vec::<i64>::new());
}
