//! `<Space>rn` と `<Space>ca`、確認画面（ADR-0056）の振る舞い。

use serde_json::{Value, json};

use super::Overlay;
use super::definition_tests::Session;
use super::editing_tests::TempDir;
use super::lifecycle_tests::{edit, read, status, text};
use super::picker_tests::labels;
use crate::{
    CommandLineKind, Focus, JsonRpcMessage, KeyCode, KeyEvent, LspCommand, LspEvent,
    MultiFileEditOutcome, PaneFocus, VimMode, WorkspaceEffect, WorkspaceEvent,
};

/// 3行目の `helper` の呼び出しを、`other.go` の定義とまとめてリネームする。
const MAIN: &str = "package main\n\nfunc main() { helper() }\n";
const OTHER: &str = "package main\n\nfunc helper() {}\n";

/// [`MAIN`] の本文（末尾の改行は含まない）の `helper` を置き換えたもの。
fn main_text(name: &str) -> String {
    MAIN.trim_end().replace("helper", name)
}

fn capabilities() -> Value {
    json!({
        "textDocumentSync": 2,
        "renameProvider": {"prepareProvider": true},
        "codeActionProvider": {"resolveProvider": true},
    })
}

/// `main.go` の `helper` の呼び出しにカーソルを置く。
fn at_helper(capabilities: Value) -> Session {
    let mut session = Session::ready_with(&[("main.go", MAIN), ("other.go", OTHER)], capabilities);
    session.keys("2jfh");
    session
}

fn span(line: usize, start: usize, end: usize) -> Value {
    json!({
        "start": {"line": line, "character": start},
        "end": {"line": line, "character": end},
    })
}

fn replace(line: usize, start: usize, end: usize, new_text: &str) -> Value {
    json!({"range": span(line, start, end), "newText": new_text})
}

/// `helper` を `new_name` にする、2ファイルの `changes`。
fn rename_changes(session: &Session, new_name: &str) -> Value {
    json!({"changes": {
        session.uri("main.go"): [replace(2, 14, 20, new_name)],
        session.uri("other.go"): [replace(2, 5, 11, new_name)],
    }})
}

/// `prepareRename` で `helper` を初期値にして、`assist` への変更を要求する。
fn request_rename(session: &mut Session) -> i64 {
    let prepare = session.request(" rn", "textDocument/prepareRename");
    session.respond(
        prepare,
        json!({"range": span(2, 14, 20), "placeholder": "helper"}),
    );
    session.request("\x08\x08\x08\x08\x08\x08assist\n", "textDocument/rename")
}

fn preview_files(session: &Session) -> Vec<(String, usize, bool)> {
    let review = session.ws.edit_review().expect("the preview is open");
    review
        .preview
        .files
        .iter()
        .map(|file| {
            let path = file.path.strip_prefix(review.root).unwrap_or(&file.path);
            (path.display().to_string(), file.changes, file.open)
        })
        .collect()
}

fn publish(session: &mut Session, diagnostics: Value) {
    let server = session.server();
    let params = json!({"uri": session.uri("main.go"), "diagnostics": diagnostics});
    session.event(LspEvent::Message {
        server: server.server,
        generation: server.generation,
        message: JsonRpcMessage::Notification {
            method: "textDocument/publishDiagnostics".to_string(),
            params: Some(params),
        },
    });
}

/// `codeAction` を要求して、`actions` を返す。
fn offer_actions(session: &mut Session, actions: Value) {
    let request = session.request(" ca", "textDocument/codeAction");
    session.respond(request, actions);
}

fn quickfix(session: &Session) -> Value {
    json!({
        "title": "Rename to assist",
        "kind": "quickfix",
        "edit": rename_changes(session, "assist"),
    })
}

fn sent_params(session: &Session, method: &str) -> Value {
    session.requests_of(method).pop().expect("a request").1
}

#[test]
fn a_rename_applies_to_every_file_after_the_preview_is_confirmed() {
    let mut session = at_helper(capabilities());

    let rename = request_rename(&mut session);
    let params = sent_params(&session, "textDocument/rename");
    assert_eq!(params["newName"], json!("assist"));
    assert_eq!(params["position"], json!({"line": 2, "character": 14}));

    session.respond(rename, rename_changes(&session, "assist"));

    assert_eq!(session.ws.overlay(), Some(Overlay::EditPreview));
    assert!(!session.ws.accepts_text_input());
    let review = session.ws.edit_review().expect("the preview");
    assert_eq!(review.title, "Rename helper to assist");
    assert_eq!(
        review.preview.warning().as_deref(),
        Some("1 unopened file will be saved directly and cannot be undone with u")
    );
    assert_eq!(
        preview_files(&session),
        [
            ("main.go".to_string(), 1, true),
            ("other.go".to_string(), 1, false),
        ]
    );
    assert_eq!(text(&session.ws), main_text("helper"));

    session.keys("y");

    assert_eq!(session.ws.overlay(), None);
    assert_eq!(text(&session.ws), main_text("assist"));
    assert_eq!(
        read(&session.root.join("other.go")),
        OTHER.replace("helper", "assist")
    );
    assert_eq!(read(&session.root.join("main.go")), MAIN);
    session.keys("u");
    assert_eq!(text(&session.ws), main_text("helper"));
}

#[test]
fn the_preview_is_canceled_by_n_or_escape_without_changing_anything() {
    for cancel in [
        KeyEvent::new(crate::KeyCode::Char('n'), Default::default()),
        KeyEvent::escape(),
    ] {
        let mut session = at_helper(capabilities());
        let rename = request_rename(&mut session);
        session.respond(rename, rename_changes(&session, "assist"));

        session.press_key(cancel);

        assert_eq!(session.ws.overlay(), None, "{cancel:?}");
        assert!(session.ws.multi_file_edit_preview().is_none());
        assert_eq!(text(&session.ws), main_text("helper"));
        assert_eq!(read(&session.root.join("other.go")), OTHER);
    }
}

#[test]
fn the_preview_moves_its_selection_and_keeps_other_keys_away_from_the_buffer() {
    let mut session = at_helper(capabilities());
    let rename = request_rename(&mut session);
    session.respond(rename, rename_changes(&session, "assist"));

    session.keys("jjj");
    assert_eq!(session.ws.edit_review().expect("the preview").selected, 1);
    session.keys("kxi");

    assert_eq!(session.ws.edit_review().expect("the preview").selected, 0);
    assert_eq!(session.ws.vim().mode(), VimMode::Normal);
    assert_eq!(text(&session.ws), main_text("helper"));
}

#[test]
fn opening_a_picker_discards_the_preview() {
    let mut session = at_helper(capabilities());
    let rename = request_rename(&mut session);
    session.respond(rename, rename_changes(&session, "assist"));

    session.ws.open_buffer_picker();

    assert_eq!(session.ws.overlay(), Some(Overlay::BufferPicker));
    assert!(session.ws.multi_file_edit_preview().is_none());
}

#[test]
fn the_rename_input_starts_from_each_form_of_the_prepare_rename_response() {
    for (response, expected) in [
        (span(2, 14, 18), "help"),
        (
            json!({"range": span(2, 14, 20), "placeholder": "Helper"}),
            "Helper",
        ),
        (json!({"defaultBehavior": true}), "helper"),
    ] {
        let mut session = at_helper(capabilities());
        let prepare = session.request(" rn", "textDocument/prepareRename");

        session.respond(prepare, response);

        assert_eq!(session.ws.active_focus(), Focus::CommandLine);
        assert_eq!(
            session.ws.vim().command_line_kind(),
            CommandLineKind::RenameSymbol
        );
        assert_eq!(session.ws.command_line_text(), expected);
    }
}

#[test]
fn without_prepare_support_the_word_under_the_cursor_is_renamed() {
    let mut session = at_helper(json!({"textDocumentSync": 2, "renameProvider": true}));
    session.keys("ll");

    session.keys(" rn");

    assert_eq!(session.ws.command_line_text(), "helper");
    assert!(session.requests_of("textDocument/prepareRename").is_empty());
    let rename = session.request("s\n", "textDocument/rename");
    let params = sent_params(&session, "textDocument/rename");
    assert_eq!(params["newName"], json!("helpers"));
    assert_eq!(params["position"], json!({"line": 2, "character": 16}));
    session.respond(rename, json!(null));
    assert_eq!(status(&session.ws), "Rename helper to helpers: no changes");
}

#[test]
fn a_symbol_the_server_cannot_rename_opens_no_input() {
    for response in [json!(null), json!({"defaultBehavior": false})] {
        let mut session = at_helper(capabilities());
        let prepare = session.request(" rn", "textDocument/prepareRename");

        session.respond(prepare, response);

        assert_eq!(status(&session.ws), "LSP: this symbol cannot be renamed");
        assert_eq!(session.ws.vim().mode(), VimMode::Normal);
    }

    let mut session = at_helper(capabilities());
    let prepare = session.request(" rn", "textDocument/prepareRename");
    session.respond_error(prepare, "no identifier found");
    assert_eq!(
        status(&session.ws),
        "LSP: prepare rename failed: no identifier found"
    );
    assert_eq!(session.ws.vim().mode(), VimMode::Normal);
}

#[test]
fn a_server_without_rename_or_code_actions_reports_it() {
    let mut session = at_helper(json!({"textDocumentSync": 2}));

    session.keys(" rn");
    assert_eq!(status(&session.ws), "LSP: rename is not supported");
    session.keys(" ca");
    assert_eq!(status(&session.ws), "LSP: code action is not supported");
    assert_eq!(session.ws.vim().mode(), VimMode::Normal);
}

#[test]
fn an_empty_or_unchanged_name_sends_no_rename() {
    for input in ["\n", "\x08\x08\x08\x08\x08\x08\n"] {
        let mut session = at_helper(capabilities());
        let prepare = session.request(" rn", "textDocument/prepareRename");
        session.respond(prepare, json!({"defaultBehavior": true}));

        session.keys(input);

        assert!(session.requests_of("textDocument/rename").is_empty());
        assert_eq!(session.ws.vim().mode(), VimMode::Normal);
    }
}

#[test]
fn a_rename_is_dropped_when_the_buffer_changes_while_waiting() {
    let mut session = at_helper(capabilities());
    let prepare = session.request(" rn", "textDocument/prepareRename");
    session.keys("x");

    session.respond(prepare, json!({"defaultBehavior": true}));

    assert_eq!(session.ws.vim().mode(), VimMode::Normal);
    session.keys("u");
    let rename = request_rename(&mut session);
    session.keys("x");
    session.respond(rename, rename_changes(&session, "assist"));
    assert!(session.ws.edit_review().is_none());
}

#[test]
fn the_rename_input_closes_when_the_server_exits() {
    let mut session = at_helper(capabilities());
    let prepare = session.request(" rn", "textDocument/prepareRename");
    session.respond(prepare, json!({"defaultBehavior": true}));

    session.exit();

    assert_eq!(session.ws.vim().mode(), VimMode::Normal);
    assert_eq!(session.ws.active_focus(), Focus::Pane(PaneFocus::Editor));
}

#[test]
fn a_composing_name_is_not_confirmed_by_enter() {
    let mut session = at_helper(capabilities());
    let prepare = session.request(" rn", "textDocument/prepareRename");
    session.respond(prepare, json!({"defaultBehavior": true}));
    session.ws.ime_replace_and_mark_text(None, "てすと", None);

    session.press_key(KeyEvent::enter());

    assert!(session.requests_of("textDocument/rename").is_empty());
    assert_eq!(session.ws.vim().mode(), VimMode::Command);
}

#[test]
fn the_rename_input_closes_when_a_save_starts() {
    let mut session = at_helper(capabilities());
    let prepare = session.request(" rn", "textDocument/prepareRename");
    session.respond(prepare, json!({"defaultBehavior": true}));

    // 保存の結果を返さずに、保存中のままにする。
    session.ws.save(false);
    session.ws.take_effects();

    assert_eq!(session.ws.vim().mode(), VimMode::Normal);
}

#[test]
fn the_preview_closes_when_another_tab_is_shown() {
    let mut session = at_helper(capabilities());
    session.open_file("other.go");
    let other = session.ws.active_view_id();
    session.open_file("main.go");
    session.keys("gg2jfh");
    let rename = request_rename(&mut session);
    session.respond(rename, rename_changes(&session, "assist"));

    session.ws.activate_view(other);
    session.drive();

    assert!(session.ws.edit_review().is_none());
    assert!(session.ws.multi_file_edit_preview().is_none());
    assert_eq!(
        status(&session.ws),
        "Rename helper to assist canceled, nothing changed"
    );
}

#[test]
fn a_rename_keeps_the_message_of_a_failed_save() {
    let mut session = at_helper(capabilities());
    std::fs::write(session.root.join("main.go"), "changed outside\n").expect("write");
    session.keys("x:w\n");
    let error = status(&session.ws).to_string();
    assert!(error.contains("save aborted"), "{error}");

    session.keys(" rn");

    assert_eq!(status(&session.ws), error);
    assert_eq!(session.requests_of("textDocument/prepareRename").len(), 1);
}

#[test]
fn a_versioned_document_change_is_applied_only_to_the_synced_version() {
    let document_changes = |session: &Session, version: i64| {
        json!({"documentChanges": [
            {
                "textDocument": {"uri": session.uri("main.go"), "version": version},
                "edits": [replace(2, 14, 20, "assist")],
            },
            {
                "textDocument": {"uri": session.uri("other.go"), "version": null},
                "edits": [replace(2, 5, 11, "assist")],
            },
        ]})
    };

    let mut session = at_helper(capabilities());
    let rename = request_rename(&mut session);
    session.respond(rename, document_changes(&session, 7));
    assert!(session.ws.edit_review().is_none());
    assert_eq!(
        status(&session.ws),
        "Rename helper to assist canceled, nothing changed: main.go: \
         the server edited an old version"
    );

    let rename = request_rename(&mut session);
    session.respond(rename, document_changes(&session, 1));
    session.keys("y");
    assert_eq!(text(&session.ws), main_text("assist"));
}

/// 応答を作る関数と、表示する中止の理由。
type RejectedEdit = (fn(&Session) -> Value, &'static str);

#[test]
fn an_edit_that_cannot_be_applied_as_a_whole_is_rejected() {
    let cases: [RejectedEdit; 7] = [
        (
            |session| {
                json!({"documentChanges": [
                    {
                        "textDocument": {"uri": session.uri("main.go"), "version": 1},
                        "edits": [replace(2, 14, 20, "assist")],
                    },
                    {
                        "kind": "rename",
                        "oldUri": session.uri("other.go"),
                        "newUri": session.uri("assist.go"),
                    },
                ]})
            },
            "it creates, renames, or deletes files",
        ),
        (
            |_| json!({"changes": {"untitled:1": [replace(0, 0, 0, "x")]}}),
            "it edits a document that is not a local file",
        ),
        (
            |session| {
                let far = usize::try_from(i32::MAX).expect("64-bit") + 1;
                json!({"changes": {session.uri("main.go"): [replace(2, 0, far, "x")]}})
            },
            "the server returned an invalid edit",
        ),
        (
            |session| json!({"changes": {session.uri("main.go"): [replace(9, 0, 0, "x")]}}),
            "main.go: edit range is out of bounds",
        ),
        (
            |session| json!({"changes": {session.uri("main.go"): [replace(2, 999, 500, "x")]}}),
            "main.go: edit range is reversed",
        ),
        (
            |session| json!({"changes": {session.uri("other.go"): [replace(4, 0, 0, "x")]}}),
            "other.go: edit range is out of bounds",
        ),
        (
            |session| json!({"changes": {session.uri("../outside.go"): [replace(0, 0, 0, "x")]}}),
            "outside.go: outside the project",
        ),
    ];
    for (edit, reason) in cases {
        let mut session = at_helper(capabilities());
        std::fs::write(session.root.join("../outside.go"), "package main\n").expect("write");
        let rename = request_rename(&mut session);

        session.respond(rename, edit(&session));

        assert!(session.ws.edit_review().is_none(), "{reason}");
        let message = status(&session.ws);
        assert!(message.contains("nothing changed"), "{message}");
        assert!(message.contains(reason), "{message}");
        assert_eq!(text(&session.ws), main_text("helper"));
    }
}

#[test]
fn an_edit_of_another_buffer_changed_while_waiting_is_rejected() {
    let mut session = at_helper(capabilities());
    session.open_file("other.go");
    session.open_file("main.go");
    session.keys("gg2jfh");
    let rename = request_rename(&mut session);

    // 表示中の文書を変えずに、開いている別の文書だけを編集する。
    let root = session.root.clone();
    let edits = vec![crate::FileEdits {
        path: root.join("other.go"),
        edits: crate::SourceEdits::Bytes(vec![crate::TextEdit::new(
            crate::ByteOffset(0)..crate::ByteOffset(0),
            "// note\n",
        )]),
    }];
    assert!(session.ws.plan_multi_file_edit(&root, edits));
    session.drive();
    assert!(session.ws.apply_multi_file_edit());
    session.drive();

    session.respond(rename, rename_changes(&session, "assist"));

    assert!(session.ws.edit_review().is_none());
    assert_eq!(
        status(&session.ws),
        "Rename helper to assist canceled, nothing changed: other.go: buffer changed"
    );
}

#[test]
fn an_edit_of_unsaved_changes_the_server_does_not_have_is_rejected() {
    let mut session = at_helper(capabilities());
    let notes = session.root.join("notes.txt");
    std::fs::write(&notes, "helper\n").expect("write");
    edit(&mut session.ws, &notes);
    session.keys("x");
    session.open_file("main.go");
    session.keys("gg2jfh");
    let rename = request_rename(&mut session);

    session.respond(
        rename,
        json!({"changes": {session.uri("notes.txt"): [replace(0, 0, 6, "assist")]}}),
    );

    assert!(session.ws.edit_review().is_none());
    assert!(
        status(&session.ws)
            .ends_with("notes.txt: unsaved changes are unknown to the language server"),
        "{}",
        status(&session.ws)
    );
}

#[test]
fn a_save_of_the_edited_buffer_started_in_the_preview_cancels_the_apply() {
    let mut session = at_helper(capabilities());
    let rename = request_rename(&mut session);
    session.respond(rename, rename_changes(&session, "assist"));

    session.ws.save(false);
    assert!(!session.ws.apply_multi_file_edit());

    assert!(
        status(&session.ws).contains("save in progress"),
        "{}",
        status(&session.ws)
    );
    assert!(matches!(
        session.ws.multi_file_edit_outcome(),
        Some(MultiFileEditOutcome::Canceled(_))
    ));
    assert_eq!(text(&session.ws), main_text("helper"));
}

#[test]
fn code_actions_are_requested_for_the_cursor_with_the_overlapping_diagnostics() {
    let mut session = at_helper(capabilities());
    let overlapping = json!({
        "range": span(2, 14, 20),
        "severity": 1,
        "code": "UndeclaredName",
        "source": "compiler",
        "data": {"fix": 1},
        "message": "undefined: helper",
    });
    publish(
        &mut session,
        json!([
            overlapping,
            {"range": span(0, 0, 7), "message": "elsewhere"},
        ]),
    );

    session.keys(" ca");

    let params = sent_params(&session, "textDocument/codeAction");
    assert_eq!(params["range"], span(2, 14, 14));
    assert_eq!(params["context"]["diagnostics"], json!([overlapping]));
    assert_eq!(params["context"]["triggerKind"], json!(1));
}

#[test]
fn code_actions_for_a_visual_selection_send_the_selected_range() {
    for (keys, range, count) in [("ve", span(2, 14, 20), 1), ("V", span(2, 0, 24), 2)] {
        let mut session = at_helper(capabilities());
        publish(
            &mut session,
            json!([
                {"range": span(2, 0, 4), "message": "keyword"},
                {"range": span(2, 14, 20), "message": "call"},
            ]),
        );
        session.keys(keys);

        session.keys(" ca");

        let params = sent_params(&session, "textDocument/codeAction");
        assert_eq!(params["range"], range, "{keys}");
        assert_eq!(
            params["context"]["diagnostics"].as_array().map(Vec::len),
            Some(count),
            "{keys}"
        );
        assert_eq!(session.ws.vim().mode(), VimMode::Normal);
    }
}

#[test]
fn a_diagnostic_moved_by_an_edit_is_sent_with_its_current_range() {
    let mut session = at_helper(capabilities());
    publish(
        &mut session,
        json!([{"range": span(2, 14, 20), "code": 7, "message": "call"}]),
    );
    session.keys("ggO\x1b4Gfh");

    session.keys(" ca");

    let params = sent_params(&session, "textDocument/codeAction");
    assert_eq!(
        params["context"]["diagnostics"],
        json!([{"range": span(3, 14, 20), "code": 7, "message": "call"}])
    );
}

#[test]
fn an_empty_code_action_response_is_reported() {
    for response in [json!([]), json!(null)] {
        let mut session = at_helper(capabilities());

        offer_actions(&mut session, response);

        assert_eq!(status(&session.ws), "No code actions available");
        assert_eq!(session.ws.overlay(), None);
    }
}

#[test]
fn a_selected_quickfix_is_applied_after_the_preview_is_confirmed() {
    let mut session = at_helper(capabilities());
    let actions = json!([
        {"title": "Extract function", "kind": "refactor.extract", "edit": {}},
        quickfix(&session),
    ]);
    offer_actions(&mut session, actions);
    assert_eq!(session.ws.overlay(), Some(Overlay::CodeActionPicker));
    assert_eq!(
        labels(&mut session.ws),
        ["refactor  Extract function", "quickfix  Rename to assist",]
    );

    session.ctrl('n');
    session.press_key(KeyEvent::enter());

    assert_eq!(
        session.ws.edit_review().expect("the preview").title,
        "Rename to assist"
    );
    session.press_key(KeyEvent::enter());
    assert_eq!(text(&session.ws), main_text("assist"));
    assert_eq!(
        read(&session.root.join("other.go")),
        OTHER.replace("helper", "assist")
    );
}

#[test]
fn code_actions_that_need_a_server_command_are_refused() {
    let session = at_helper(capabilities());
    let actions = [
        json!({"title": "Tidy", "command": "go.tidy", "arguments": []}),
        json!({
            "title": "Extract and rename",
            "edit": rename_changes(&session, "assist"),
            "command": {"title": "Rename", "command": "editor.rename"},
        }),
        json!({"title": "Lazy", "command": {"title": "Run", "command": "run"}}),
    ];
    drop(session);
    for action in actions {
        let mut session = at_helper(capabilities());
        offer_actions(&mut session, json!([action]));

        session.press_key(KeyEvent::enter());

        assert_eq!(
            status(&session.ws),
            "LSP: code actions that run a server command are not supported"
        );
        assert!(session.ws.edit_review().is_none());
        assert!(session.requests_of("codeAction/resolve").is_empty());
        assert!(session.requests_of("workspace/executeCommand").is_empty());
    }
}

#[test]
fn an_action_without_an_edit_is_resolved_before_the_preview() {
    let action = json!({"title": "Lazy fix", "kind": "quickfix", "data": {"id": 3}});
    let mut session = at_helper(capabilities());
    offer_actions(&mut session, json!([action]));

    let resolve = {
        let before = session.requests_of("codeAction/resolve").len();
        session.press_key(KeyEvent::enter());
        let requests = session.requests_of("codeAction/resolve");
        assert_eq!(requests.len(), before + 1);
        assert_eq!(requests[before].1, action);
        requests[before].0
    };
    let mut resolved = action.clone();
    resolved["edit"] = rename_changes(&session, "assist");
    session.respond(resolve, resolved);

    assert_eq!(
        session.ws.edit_review().expect("the preview").title,
        "Lazy fix"
    );
    assert_eq!(preview_files(&session).len(), 2);
}

#[test]
fn a_resolved_action_with_a_command_or_without_an_edit_is_refused() {
    for (resolved, message) in [
        (
            json!({"title": "Lazy", "edit": {}, "command": {"title": "c", "command": "c"}}),
            "LSP: code actions that run a server command are not supported",
        ),
        (json!({"title": "Lazy"}), "LSP: code action has no edit"),
    ] {
        let mut session = at_helper(capabilities());
        offer_actions(&mut session, json!([{"title": "Lazy"}]));
        session.press_key(KeyEvent::enter());
        let (resolve, _) = session
            .requests_of("codeAction/resolve")
            .pop()
            .expect("a resolve request");

        session.respond(resolve, resolved);

        assert_eq!(status(&session.ws), message);
        assert!(session.ws.edit_review().is_none());
    }
}

#[test]
fn a_resolve_response_after_the_buffer_changes_is_ignored() {
    let mut session = at_helper(capabilities());
    offer_actions(&mut session, json!([{"title": "Lazy"}]));
    session.press_key(KeyEvent::enter());
    let (resolve, _) = session
        .requests_of("codeAction/resolve")
        .pop()
        .expect("a resolve request");
    session.keys("x");

    let edit = rename_changes(&session, "assist");
    session.respond(resolve, json!({"title": "Lazy", "edit": edit}));

    assert!(session.ws.edit_review().is_none());
}

#[test]
fn an_action_without_an_edit_is_refused_without_resolve_support() {
    let mut session = at_helper(json!({"textDocumentSync": 2, "codeActionProvider": true}));
    offer_actions(&mut session, json!([{"title": "Lazy"}]));

    session.press_key(KeyEvent::enter());

    assert_eq!(status(&session.ws), "LSP: code action has no edit");
    assert!(session.requests_of("codeAction/resolve").is_empty());
}

#[test]
fn columns_past_the_end_of_a_line_are_moved_to_the_end() {
    let mut session = at_helper(capabilities());
    let rename = request_rename(&mut session);
    let end = usize::try_from(i32::MAX).expect("64-bit");

    session.respond(
        rename,
        json!({"changes": {
            session.uri("main.go"): [replace(2, 14, 999, "assist()")],
            session.uri("other.go"): [replace(2, 5, end, "assist() {}")],
        }}),
    );
    session.keys("y");

    assert_eq!(text(&session.ws), "package main\n\nfunc main() { assist()");
    assert_eq!(
        read(&session.root.join("other.go")),
        "package main\n\nfunc assist() {}\n"
    );
}

#[test]
fn an_action_is_not_applied_to_an_unopened_file_changed_after_the_list_was_shown() {
    let mut session = at_helper(capabilities());
    let actions = json!([quickfix(&session)]);
    offer_actions(&mut session, actions);
    assert_eq!(session.ws.overlay(), Some(Overlay::CodeActionPicker));
    // 置き換える位置はそのままの内容で、後ろに追記する。
    let changed = format!("{OTHER}// later\n");
    std::fs::write(session.root.join("other.go"), &changed).expect("write");

    session.press_key(KeyEvent::enter());

    assert!(session.ws.edit_review().is_none());
    assert_eq!(
        status(&session.ws),
        "Rename to assist canceled, nothing changed: other.go: file changed on disk"
    );
    assert_eq!(text(&session.ws), main_text("helper"));
    assert_eq!(read(&session.root.join("other.go")), changed);
}

/// `codeAction` の応答を反映して、一覧を開く前の外部処理を実行せずに返す。
fn hold_actions(session: &mut Session, actions: Value) -> Vec<WorkspaceEffect> {
    let request = session.request(" ca", "textDocument/codeAction");
    let response = session.response_event(request, actions);
    session.ws.handle_event(WorkspaceEvent::Lsp(response));
    session.ws.take_effects()
}

fn hold_listing(session: &mut Session) -> Vec<WorkspaceEffect> {
    let actions = json!([quickfix(session)]);
    hold_actions(session, actions)
}

#[test]
fn the_action_list_is_opened_only_for_the_state_it_was_requested_in() {
    let mut session = at_helper(capabilities());
    let held = hold_listing(&mut session);
    assert_eq!(session.ws.overlay(), None);
    session.run(held);
    assert_eq!(session.ws.overlay(), Some(Overlay::CodeActionPicker));

    let mut session = at_helper(capabilities());
    let held = hold_listing(&mut session);
    session.keys("x");
    session.run(held);
    assert_eq!(session.ws.overlay(), None);

    let mut session = at_helper(capabilities());
    let held = hold_listing(&mut session);
    session.exit();
    session.run(held);
    assert_eq!(session.ws.overlay(), None);
}

#[test]
fn the_action_list_closes_when_the_server_exits() {
    let mut session = at_helper(capabilities());
    let actions = json!([quickfix(&session)]);
    offer_actions(&mut session, actions);

    session.exit();

    assert_eq!(session.ws.overlay(), None);
    session.press_key(KeyEvent::enter());
    assert!(session.ws.edit_review().is_none());
    assert_eq!(text(&session.ws), main_text("helper"));
}

#[cfg(unix)]
#[test]
fn an_edit_through_a_symbolic_link_is_checked_as_the_file_it_points_to() {
    let versioned = |session: &Session, name: &str, version: Value| {
        json!({
            "textDocument": {"uri": session.uri(name), "version": version},
            "edits": [replace(2, 14, 20, "assist")],
        })
    };
    let linked = || {
        let session = at_helper(capabilities());
        for (link, target) in [("alias.go", "main.go"), ("second.go", "other.go")] {
            std::os::unix::fs::symlink(target, session.root.join(link)).expect("link");
        }
        session
    };

    let mut session = linked();
    let rename = request_rename(&mut session);
    let edit = json!({"documentChanges": [versioned(&session, "alias.go", json!(7))]});
    session.respond(rename, edit);
    assert_eq!(
        status(&session.ws),
        "Rename helper to assist canceled, nothing changed: main.go: \
         the server edited an old version"
    );

    for (first, second) in [("main.go", "alias.go"), ("other.go", "second.go")] {
        let mut session = linked();
        let rename = request_rename(&mut session);
        let edit = json!({"changes": {
            session.uri(first): [replace(2, 0, 0, "x")],
            session.uri(second): [replace(2, 0, 0, "x")],
        }});

        session.respond(rename, edit);

        assert!(session.ws.edit_review().is_none(), "{second}");
        assert!(
            status(&session.ws).ends_with(&format!("{first}: it lists the same document twice")),
            "{}",
            status(&session.ws)
        );
    }

    let mut session = linked();
    let rename = request_rename(&mut session);
    let edit = json!({"documentChanges": [versioned(&session, "alias.go", json!(1))]});
    session.respond(rename, edit);
    session.keys("y");
    assert_eq!(text(&session.ws), main_text("assist"));
}

/// 変更を受け取らないサーバーの能力。`sync` は `textDocumentSync` の値。
fn without_changes(sync: Value) -> Value {
    json!({"textDocumentSync": sync, "renameProvider": true})
}

/// 開いている `name` の1行目を編集して `then` のキーを入力し、`main.go` の `helper` へ戻る。
fn edit_buffer(session: &mut Session, name: &str, then: &str) {
    session.open_file(name);
    session.keys("ggAx\x1b");
    session.keys(then);
    session.open_file("main.go");
    session.keys("gg2jfh");
}

/// `helper` を `helpers` へ変更する `rename` の応答を返す。
fn rename_to_helpers(session: &mut Session) {
    session.keys(" rn");
    let rename = session.request("s\n", "textDocument/rename");
    session.respond(rename, rename_changes(session, "helpers"));
}

const UNSAVED: &str = "unsaved changes are unknown to the language server";
const OUTDATED: &str = "the language server does not have the current content";

/// 変更を受け取らないサーバーの `textDocumentSync` と、編集した後のキー、拒否の理由。
fn stale_buffers() -> [(Value, &'static str, &'static str); 3] {
    let open_only = || json!({"openClose": true, "change": 0});
    [
        (open_only(), "", UNSAVED),
        (json!(0), "", UNSAVED),
        (open_only(), ":w\n", OUTDATED),
    ]
}

#[test]
fn a_server_that_receives_no_changes_cannot_edit_text_it_does_not_have() {
    for (sync, then, reason) in stale_buffers() {
        let mut session = at_helper(without_changes(sync.clone()));
        edit_buffer(&mut session, "other.go", then);

        rename_to_helpers(&mut session);

        assert!(session.ws.edit_review().is_none(), "{sync} {then}");
        assert_eq!(
            status(&session.ws),
            format!("Rename helper to helpers canceled, nothing changed: other.go: {reason}")
        );
        assert_eq!(text(&session.ws), main_text("helper"));
    }
}

#[test]
fn an_edit_is_not_requested_while_the_server_does_not_have_the_current_buffer() {
    for (sync, then, reason) in stale_buffers() {
        let mut session = at_helper(json!({
            "textDocumentSync": sync,
            "renameProvider": {"prepareProvider": true},
            "codeActionProvider": true,
        }));
        edit_buffer(&mut session, "main.go", then);

        for (keys, method, label) in [
            (" rn", "textDocument/prepareRename", "prepare rename"),
            (" ca", "textDocument/codeAction", "code action"),
        ] {
            session.keys(keys);

            assert!(session.requests_of(method).is_empty(), "{sync} {then}");
            assert_eq!(
                status(&session.ws),
                format!("LSP: {label} is not available: {reason}")
            );
        }

        let mut session = at_helper(without_changes(sync.clone()));
        edit_buffer(&mut session, "main.go", then);

        session.keys(" rns\n");

        assert!(session.requests_of("textDocument/rename").is_empty());
        assert_eq!(
            status(&session.ws),
            format!("LSP: rename is not available: {reason}")
        );
    }
}

#[test]
fn a_server_that_reads_the_files_can_edit_a_saved_buffer() {
    let mut session = at_helper(without_changes(json!(0)));
    edit_buffer(&mut session, "main.go", ":w\n");

    rename_to_helpers(&mut session);

    session.keys("y");
    assert!(text(&session.ws).contains("helpers()"));
}

#[test]
fn a_full_text_sent_on_save_lets_the_server_edit_the_saved_content() {
    let capabilities =
        || without_changes(json!({"openClose": true, "change": 0, "save": {"includeText": true}}));
    let mut session = at_helper(capabilities());
    edit_buffer(&mut session, "main.go", ":w\n");

    rename_to_helpers(&mut session);

    session.keys("y");
    assert!(text(&session.ws).contains("helpers()"));

    // 保存中に追加した編集は、サーバーへ送っていない。
    let mut session = at_helper(capabilities());
    session.keys("ggAx\x1b");
    session.ws.save(false);
    let held = session.ws.take_effects();
    session.keys("Ay\x1b");
    session.run(held);
    session.keys("gg2jfh");

    session.keys(" rns\n");

    assert!(session.requests_of("textDocument/rename").is_empty());
    assert_eq!(
        status(&session.ws),
        format!("LSP: rename is not available: {UNSAVED}")
    );
}

#[test]
fn a_server_that_reads_the_files_cannot_edit_a_buffer_that_differs_from_the_disk() {
    const DIVERGED: &str = "LSP: rename is not available: file changed on disk";
    for deleted in [false, true] {
        let mut session = at_helper(without_changes(json!(0)));
        session.keys("ggAx\x1b");
        let path = session.root.join("main.go");
        if deleted {
            std::fs::remove_file(&path).expect("remove");
        } else {
            std::fs::write(&path, OTHER).expect("write");
        }
        session.ws.check_external_changes();
        session.drive();
        // 元に戻すと未保存の変更はなくなるが、ディスクの内容とは食い違ったままになる。
        session.keys("ugg2jfh");

        session.keys(" rns\n");

        assert!(session.requests_of("textDocument/rename").is_empty());
        assert_eq!(status(&session.ws), DIVERGED, "{deleted}");
    }

    // 要求した後に見つかった食い違いは、置き換える対象が別の文書でも拒否する。
    let mut session = at_helper(without_changes(json!(0)));
    session.keys(" rn");
    let rename = session.request("s\n", "textDocument/rename");
    std::fs::remove_file(session.root.join("main.go")).expect("remove");
    session.ws.check_external_changes();
    session.drive();
    let edit = json!({"changes": {session.uri("other.go"): [replace(2, 5, 11, "helpers")]}});

    session.respond(rename, edit);

    assert!(session.ws.edit_review().is_none());
    assert_eq!(
        status(&session.ws),
        "Rename helper to helpers canceled, nothing changed: file changed on disk"
    );
}

#[test]
fn an_edit_of_other_files_is_not_applied_after_the_requesting_file_changes_on_disk() {
    // (ディスクの変更を検出する前に適用を指示したか、削除したか、表示するメッセージ)。内容を
    // 変更した場合は再読み込みするため、指示する前なら再読み込みのメッセージが残る。
    for (confirmed_first, deleted, message) in [
        (
            false,
            true,
            "Rename helper to helpers canceled, nothing changed: main.go: file changed on disk",
        ),
        (false, false, "Reloaded from disk"),
        (
            true,
            true,
            "Edit canceled, nothing changed: main.go: file changed on disk",
        ),
        (
            true,
            false,
            "Edit canceled, nothing changed: main.go: file changed on disk",
        ),
    ] {
        let mut session = at_helper(without_changes(json!(0)));
        session.keys(" rn");
        let rename = session.request("s\n", "textDocument/rename");
        let edit = json!({"changes": {session.uri("other.go"): [replace(2, 5, 11, "helpers")]}});
        session.respond(rename, edit);
        assert!(session.ws.edit_review().is_some(), "{message}");
        let held = if confirmed_first {
            session.ws.handle_key(KeyEvent::enter());
            session.ws.take_effects()
        } else {
            Vec::new()
        };

        let path = session.root.join("main.go");
        if deleted {
            std::fs::remove_file(&path).expect("remove");
        } else {
            std::fs::write(&path, OTHER).expect("write");
        }
        session.ws.check_external_changes();
        session.drive();
        if confirmed_first {
            session.run(held);
        } else {
            session.keys("y");
        }

        assert!(session.ws.edit_review().is_none(), "{message}");
        assert_eq!(read(&session.root.join("other.go")), OTHER, "{message}");
        assert_eq!(status(&session.ws), message);
    }
}

/// `main.go` から要求して、`other.go` だけを置き換える確認画面を開く。
fn review_other_file_only(session: &mut Session) {
    session.keys("gg2jfh");
    session.keys(" rn");
    // `prepareRename` に対応するサーバーは、入力の前に要求を送る。
    if let Some((prepare, _)) = session.requests_of("textDocument/prepareRename").pop() {
        session.respond(prepare, span(2, 14, 20));
    }
    let rename = session.request("s\n", "textDocument/rename");
    let edit = json!({"changes": {session.uri("other.go"): [replace(2, 5, 11, "helpers")]}});
    session.respond(rename, edit);
    assert!(
        session.ws.edit_review().is_some(),
        "{:?}",
        status(&session.ws)
    );
}

/// 1件ずつ実行し、次に要求された外部処理を返す。
fn run_step(session: &mut Session, effects: Vec<WorkspaceEffect>) -> Vec<WorkspaceEffect> {
    for effect in effects {
        if let Some(event) = effect.run() {
            session.ws.handle_event(event);
        }
    }
    session.ws.take_effects()
}

#[test]
fn a_requesting_file_changed_on_disk_without_being_noticed_stops_the_apply() {
    const CANCELED: &str = "Edit canceled, nothing changed: main.go: file changed on disk";
    const FAILED: &str =
        "Edit failed: failed 1 (main.go: file changed on disk); not saved 1 (other.go)";
    for server in [without_changes(json!(0)), capabilities()] {
        // 適用を指示した後、変更する前に終える外部処理の数。0は一時ファイルの書き出し、1は
        // 書き出した後の確認、2は置き換えの前。
        for (completed, message) in [(0, CANCELED), (1, CANCELED), (2, FAILED)] {
            for deleted in [true, false] {
                let mut session = at_helper(server.clone());
                review_other_file_only(&mut session);
                session.ws.handle_key(KeyEvent::enter());
                let mut effects = session.ws.take_effects();
                for _ in 0..completed {
                    effects = run_step(&mut session, effects);
                }

                let path = session.root.join("main.go");
                if deleted {
                    std::fs::remove_file(&path).expect("remove");
                } else {
                    std::fs::write(&path, OTHER).expect("write");
                }
                // 次の外部処理が、後の段階を待たずに拒否する。
                let rest = run_step(&mut session, effects);

                let case = format!("{server}, completed: {completed}, deleted: {deleted}");
                assert_eq!(status(&session.ws), message, "{case}");
                session.run(rest);
                assert_eq!(read(&session.root.join("other.go")), OTHER, "{case}");
            }
        }
    }
}

#[test]
fn unsaved_changes_the_server_has_do_not_stop_an_edit_of_another_file() {
    for before_apply in ["", "save", "rewrite"] {
        let mut session = at_helper(capabilities());
        session.keys("ggAx\x1b");
        review_other_file_only(&mut session);
        match before_apply {
            // 利用者が保存すると、確かめる基準は保存した内容になる。
            "save" => {
                session.ws.save(false);
                session.drive();
            }
            // 内容が同じであれば、更新日時が変わっても適用する。
            "rewrite" => {
                std::fs::write(session.root.join("main.go"), MAIN).expect("write");
            }
            _ => {}
        }

        session.press_key(KeyEvent::enter());

        assert_eq!(
            read(&session.root.join("other.go")),
            OTHER.replace("helper", "helpers"),
            "{before_apply}: {}",
            status(&session.ws)
        );
    }
}

#[test]
fn an_apply_while_the_requesting_file_is_being_saved_is_canceled() {
    let mut session = at_helper(capabilities());
    session.keys("ggAx\x1b");
    review_other_file_only(&mut session);

    session.ws.save(false);

    assert!(!session.ws.apply_multi_file_edit());
    assert_eq!(
        status(&session.ws),
        "Edit canceled, nothing changed: main.go: save in progress"
    );
}

#[test]
fn a_server_that_was_not_given_the_buffer_receives_the_whole_text_before_changes() {
    let mut session = Session::open(&[("main.go", MAIN)]);
    session.keys("ggAx\x1b");
    session.make_ready(json!({
        "textDocumentSync": {"openClose": false, "change": 2},
        "renameProvider": true,
    }));
    session.keys("ggAy\x1b2jfh");

    session.keys(" rn");
    session.request("s\n", "textDocument/rename");

    let changes = session.sent.iter().find_map(|command| match command {
        LspCommand::SendMessage {
            message:
                JsonRpcMessage::Notification {
                    method,
                    params: Some(params),
                },
            ..
        } if method == "textDocument/didChange" => Some(params["contentChanges"].clone()),
        _ => None,
    });
    assert_eq!(
        changes,
        Some(json!([{"text": MAIN.replacen("package main", "package mainxy", 1)}]))
    );
}

#[test]
fn a_diagnostic_of_a_line_break_is_dropped_when_the_break_is_removed() {
    let range = |start: (usize, usize), end: (usize, usize)| {
        json!({
            "start": {"line": start.0, "character": start.1},
            "end": {"line": end.0, "character": end.1},
        })
    };
    let published = || {
        let mut session = Session::ready_with(
            &[("main.go", "package main\n\n// a\n// b\n")],
            capabilities(),
        );
        publish(
            &mut session,
            json!([{"range": range((2, 4), (3, 0)), "message": "break"}]),
        );
        session
    };

    let mut session = published();
    session.keys("3GJ");

    let diagnostics = session.ws.document().diagnostics().expect("published");
    assert!(diagnostics.items.is_empty());

    // 行末への追加では改行が残るため、改行を指し続ける。
    let mut session = published();
    session.keys("3GAx\x1bh");

    session.keys(" ca");

    let params = sent_params(&session, "textDocument/codeAction");
    assert_eq!(
        params["context"]["diagnostics"],
        json!([{"range": range((2, 5), (3, 0)), "message": "break"}])
    );
}

#[test]
fn a_diagnostic_to_the_final_newline_is_dropped_by_an_edit_inside_it() {
    let mut session = Session::ready_with(&[("main.go", "package main\n\n// a\n")], capabilities());
    publish(
        &mut session,
        json!([{"range": {
            "start": {"line": 2, "character": 0},
            "end": {"line": 3, "character": 0},
        }, "message": "line"}]),
    );

    session.keys("3GAx\x1b");

    let diagnostics = session.ws.document().diagnostics().expect("published");
    assert!(diagnostics.items.is_empty());
}

#[test]
fn a_version_for_a_buffer_the_server_does_not_receive_is_rejected() {
    for (version, accepted) in [(json!(7), false), (json!(null), true)] {
        let mut session = at_helper(without_changes(json!(0)));
        session.keys(" rn");
        let rename = session.request("s\n", "textDocument/rename");
        let edit = json!({"documentChanges": [{
            "textDocument": {"uri": session.uri("main.go"), "version": version},
            "edits": [replace(2, 14, 20, "helpers")],
        }]});

        session.respond(rename, edit);

        assert_eq!(session.ws.edit_review().is_some(), accepted, "{version}");
        if !accepted {
            assert_eq!(
                status(&session.ws),
                "Rename helper to helpers canceled, nothing changed: main.go: \
                 the server edited an old version"
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn a_link_changed_to_an_open_buffer_after_the_list_was_shown_is_rejected() {
    // `None` は、一覧を開いた時点で対象が存在しない。
    for before in [None, Some("other.go")] {
        let mut session = at_helper(capabilities());
        let link = session.root.join("link.go");
        if let Some(target) = before {
            std::os::unix::fs::symlink(target, &link).expect("link");
        }
        let actions = json!([{"title": "Edit", "edit": {"changes": {
            session.uri("link.go"): [replace(2, 14, 20, "assist")],
        }}}]);
        offer_actions(&mut session, actions);
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink("main.go", &link).expect("link");

        session.press_key(KeyEvent::enter());

        assert!(session.ws.edit_review().is_none(), "{before:?}");
        assert_eq!(
            status(&session.ws),
            "Edit canceled, nothing changed: link.go: file changed on disk"
        );
        assert_eq!(text(&session.ws), main_text("helper"));
    }
}

#[cfg(unix)]
#[test]
fn a_link_to_an_open_buffer_that_stays_the_same_is_edited() {
    let mut session = at_helper(capabilities());
    std::os::unix::fs::symlink("main.go", session.root.join("link.go")).expect("link");
    let actions = json!([{"title": "Edit", "edit": {"changes": {
        session.uri("link.go"): [replace(2, 14, 20, "assist")],
    }}}]);
    offer_actions(&mut session, actions);

    session.press_key(KeyEvent::enter());
    session.press_key(KeyEvent::enter());

    assert_eq!(text(&session.ws), main_text("assist"));
}

#[cfg(unix)]
#[test]
fn only_unopened_targets_inside_the_project_are_read_for_the_action_list() {
    let outside = TempDir::new();
    let secret = outside.file("secret.go", OTHER);
    let mut session = at_helper(capabilities());
    std::os::unix::fs::symlink(&secret, session.root.join("link.go")).expect("link");
    // 開いている `main.go` を指す別名も読み込まない。
    std::os::unix::fs::symlink("main.go", session.root.join("alias.go")).expect("link");
    let targets = [
        "other.go",
        "link.go",
        "alias.go",
        secret.to_str().expect("UTF-8 path"),
    ];
    let changes: serde_json::Map<_, _> = targets
        .iter()
        .map(|name| (session.uri(name), json!([replace(2, 5, 11, "assist")])))
        .collect();
    let actions = json!([{"title": "Edit", "edit": {"changes": changes}}]);

    let snapshots = hold_actions(&mut session, actions)
        .into_iter()
        .find_map(|effect| match effect.run() {
            Some(WorkspaceEvent::FilesSnapshotted { snapshots, .. }) => Some(snapshots),
            _ => None,
        })
        .expect("the targets are recorded");

    assert!(snapshots.has_content(&session.root.join("other.go")));
    assert!(!snapshots.has_content(&session.root.join("link.go")));
    assert!(!snapshots.has_content(&session.root.join("alias.go")));
    assert!(!snapshots.has_content(&secret));
}

#[test]
fn the_targets_of_actions_that_run_a_command_are_not_recorded() {
    let mut session = at_helper(capabilities());
    let actions = json!([{
        "title": "Run",
        "edit": rename_changes(&session, "assist"),
        "command": {"title": "Run", "command": "run"},
    }]);

    let effects = hold_actions(&mut session, actions);

    assert!(
        !effects
            .iter()
            .any(|effect| matches!(effect, WorkspaceEffect::SnapshotFiles { .. }))
    );
    assert_eq!(session.ws.overlay(), Some(Overlay::CodeActionPicker));
}

#[test]
fn escape_cancels_the_action_list_that_is_being_prepared() {
    let mut session = at_helper(capabilities());
    let held = hold_listing(&mut session);

    session.keys("\x1b");
    session.run(held);

    assert_eq!(session.ws.overlay(), None);
}

#[test]
fn a_diagnostic_after_the_final_newline_stays_after_it_when_lines_are_added() {
    // 診断より前と後ろのそれぞれに行を追加してから、診断を表示する行末へ移る。
    for (added, cursor) in [("ggO\x1b", "G$"), ("Goz\x1b", "3G$")] {
        let mut session = at_helper(capabilities());
        publish(
            &mut session,
            json!([{"range": span(3, 0, 0), "message": "expected"}]),
        );
        session.keys(added);
        session.keys(cursor);

        session.keys(" ca");

        let params = sent_params(&session, "textDocument/codeAction");
        assert_eq!(
            params["context"]["diagnostics"],
            json!([{"range": span(4, 0, 0), "message": "expected"}]),
            "{added}"
        );
    }
}

#[test]
fn a_zero_width_diagnostic_inside_a_character_keeps_its_column_after_an_edit() {
    // 結合文字の前と、肌の色を指定した絵文字の途中。どちらも表示では1文字になる。
    for (line, column) in [("// e\u{301}x", 4), ("// \u{1f44d}\u{1f3fd}x", 5)] {
        let content = format!("package main\n\n{line}\n");
        let mut session = Session::ready_with(&[("main.go", &content)], capabilities());
        publish(
            &mut session,
            json!([{"range": span(2, column, column), "message": "expected"}]),
        );
        session.keys("ggO\x1b4G0lll");

        session.keys(" ca");

        let params = sent_params(&session, "textDocument/codeAction");
        assert_eq!(
            params["context"]["diagnostics"],
            json!([{"range": span(3, column, column), "message": "expected"}]),
            "{line}"
        );
    }
}

#[test]
fn a_zero_width_diagnostic_moved_by_an_edit_stays_zero_width() {
    for (column, cursor) in [(14, "4Gfh"), (24, "4G$")] {
        let mut session = at_helper(capabilities());
        publish(
            &mut session,
            json!([{"range": span(2, column, column), "message": "expected"}]),
        );
        session.keys("ggO\x1b");
        session.keys(cursor);

        session.keys(" ca");

        let params = sent_params(&session, "textDocument/codeAction");
        assert_eq!(
            params["context"]["diagnostics"],
            json!([{"range": span(3, column, column), "message": "expected"}]),
            "{column}"
        );
    }
}

/// 確認画面で適用を確定して、言語サーバーへの変更の送信を待つ要求だけを残して実行する。
fn apply_holding_syncs(session: &mut Session) -> Vec<WorkspaceEffect> {
    session.ws.handle_key(KeyEvent::enter());
    let mut syncs = Vec::new();
    loop {
        let effects = session.ws.take_effects();
        if effects.is_empty() {
            return syncs;
        }
        for effect in effects {
            match effect {
                WorkspaceEffect::ScheduleLspSync { .. } => syncs.push(effect),
                WorkspaceEffect::Lsp(command) => session.sent.push(command),
                effect => {
                    if let Some(event) = effect.run() {
                        session.ws.handle_event(event);
                    }
                }
            }
        }
    }
}

/// 送った `didChange` の、文書のURIとバージョン。
fn changed_documents(session: &Session) -> Vec<(String, i64)> {
    let mut changed: Vec<_> = session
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
            } if method == "textDocument/didChange" => Some((
                params["textDocument"]["uri"].as_str()?.to_string(),
                params["textDocument"]["version"].as_i64()?,
            )),
            _ => None,
        })
        .collect();
    changed.sort();
    changed
}

#[test]
fn every_open_document_edited_by_a_rename_is_sent_to_the_server() {
    let mut session = at_helper(capabilities());
    session.open_file("other.go");
    session.open_file("main.go");
    session.keys("gg2jfh");
    let rename = request_rename(&mut session);
    session.respond(rename, rename_changes(&session, "assist"));
    session.sent.clear();

    let syncs = apply_holding_syncs(&mut session);
    session.run(syncs);

    assert_eq!(
        changed_documents(&session),
        [(session.uri("main.go"), 2), (session.uri("other.go"), 2)]
    );
}

#[test]
fn a_new_symbol_name_is_not_kept_in_the_command_or_search_history() {
    let mut session = at_helper(capabilities());
    session.keys(":noh\n/package\n");
    session.keys("gg2jfh");
    // 確定した入力と、取り消した入力の両方を確かめる。
    let rename = request_rename(&mut session);
    session.respond(rename, json!(null));
    let prepare = session.request(" rn", "textDocument/prepareRename");
    session.respond(prepare, json!({"defaultBehavior": true}));
    session.keys("s\x1b");

    for (prompt, previous) in [(":", "noh"), ("/", "package")] {
        session.keys(prompt);
        for _ in 0..2 {
            session.press_key(KeyEvent::new(KeyCode::Up, Default::default()));
            assert_eq!(session.ws.command_line_text(), previous, "{prompt}");
        }
        session.keys("\x1b");
    }
}
