//! ワークスペースシンボルの検索 `<Space>S`（ADR-0053）の振る舞い。

use std::fs;
use std::path::PathBuf;

use serde_json::{Value, json};

use super::definition_tests::{Session, range};
use super::editing_tests::type_keys;
use super::lifecycle_tests::{status, titles};
use super::lsp_scope_tests::{canceled, switch_directory};
use super::lsp_tests::summary;
use super::picker_tests::{labels, selected_label, write};
use super::{Focus, Overlay, PaneFocus, Workspace};
use crate::{
    JsonRpcMessage, KeyEvent, LspCommand, LspEvent, TaskSlot, WorkspaceEffect, WorkspaceEvent,
};

const SYMBOL: &str = "workspace/symbol";

const MAIN: &str = "package main\n\nfunc main() {}\n";
/// 定義の行は、UTF-16の列とバイト位置が異なる。
const GREETER: &str = "package main\n\n/* 😀 */ func Greet() {}\n";
/// [`GREETER`] の `Greet` の、UTF-16の列とバイト位置。
const GREET_UTF16: usize = 14;
const GREET_BYTE: usize = 16;

fn capabilities() -> Value {
    json!({"textDocumentSync": 2, "workspaceSymbolProvider": true})
}

fn opened() -> Session {
    Session::ready_with(
        &[("main.go", MAIN), ("greeter.go", GREETER)],
        capabilities(),
    )
}

/// 検索欄の待ち時間を過ぎさせる。
fn debounce(session: &mut Session) {
    let due = std::mem::take(&mut session.symbol_searches);
    session.run(due);
}

/// 待ち時間を過ぎさせて、送られた要求の識別子と検索語を返す。
#[track_caller]
fn search(session: &mut Session) -> (i64, String) {
    let before = session.requests_of(SYMBOL).len();
    debounce(session);
    let requests = session.requests_of(SYMBOL);
    assert_eq!(
        requests.len(),
        before + 1,
        "{:?}",
        session.ws.status_message()
    );
    let (id, params) = requests[before].clone();
    let query = params["query"].as_str().expect("a query").to_string();
    (id, query)
}

fn is_searching(session: &Session) -> bool {
    session.ws.picker().expect("the picker is open").filtering
}

/// `name` のファイルの `(行, UTF-16の列)` にあるシンボル。
fn symbol(session: &Session, name: &str, kind: u64, file: &str, at: (usize, usize)) -> Value {
    json!({
        "name": name,
        "kind": kind,
        "location": {"uri": session.uri(file), "range": range(at.0, at.1)},
    })
}

fn greet(session: &Session) -> Value {
    symbol(session, "Greet", 12, "greeter.go", (2, GREET_UTF16))
}

fn at_greet() -> (String, usize, usize) {
    ("greeter.go".to_string(), 2, GREET_BYTE)
}

/// `<Space>S` で開き、最初の検索に `result` を応答する。
#[track_caller]
fn list(session: &mut Session, result: Value) {
    session.keys(" S");
    let (id, _) = search(session);
    session.respond(id, result);
}

/// 一覧の件数と、上限を超えて除いた候補があるか。
fn counts(session: &Session) -> (usize, usize, bool) {
    let state = session.ws.picker().expect("the picker is open");
    (state.matched, state.total, state.truncated)
}

fn picker_error(session: &Session) -> Option<String> {
    session.ws.picker().expect("the picker is open").error
}

/// 保存に失敗する状態を作り、失敗の表示が出る前に `open` を入力する。
fn save_fails_after(session: &mut Session, open: &str) -> String {
    fs::write(session.root.join("main.go"), "changed outside\n").expect("write");
    type_keys(&mut session.ws, "x:w\n");
    let saving = session.ws.take_effects();
    session.keys(open);
    session.run(saving);
    let error = status(&session.ws).to_string();
    assert!(error.contains("save aborted"), "{error}");
    error
}

#[test]
fn space_shift_s_opens_the_picker_and_asks_only_after_the_debounce() {
    let mut session = opened();
    session.keys("Gox\x1b");
    session.sent.clear();

    session.keys(" S");

    assert_eq!(session.ws.overlay(), Some(Overlay::WorkspaceSymbolPicker));
    assert!(is_searching(&session));
    assert_eq!(session.requests_of(SYMBOL), Vec::new());
    assert_eq!(
        session
            .symbol_searches
            .iter()
            .map(WorkspaceEffect::slot)
            .collect::<Vec<_>>(),
        [Some(TaskSlot::WorkspaceSymbolSearch)]
    );

    let (_, query) = search(&mut session);

    assert_eq!(query, "");
    assert_eq!(summary(&session.sent), ["textDocument/didChange", SYMBOL]);
}

#[test]
fn the_picker_opens_from_the_file_tree_and_the_git_view() {
    for (open, focus) in [(" e", PaneFocus::FileTree), (" g", PaneFocus::GitChanges)] {
        let mut session = opened();
        session.keys(open);

        session.keys(" S");

        assert_eq!(
            session.ws.overlay(),
            Some(Overlay::WorkspaceSymbolPicker),
            "{open}"
        );
        search(&mut session);
        session.press_key(KeyEvent::escape());
        assert_eq!(session.ws.active_focus(), Focus::Pane(focus), "{open}");
    }
}

#[test]
fn a_server_that_cannot_search_is_reported_instead_of_opening_the_picker() {
    let mut session = Session::ready_with(&[("main.go", MAIN)], json!({"textDocumentSync": 2}));
    session.keys(" S");
    assert_eq!(session.ws.overlay(), None);
    assert_eq!(
        status(&session.ws),
        "LSP: workspace symbols is not supported"
    );
    assert!(session.symbol_searches.is_empty());

    // 終了したサーバーは、起動し直している間は使えない。
    session.exit();
    session.keys(" S");
    assert_eq!(session.ws.overlay(), None);
    assert_eq!(status(&session.ws), "LSP: language server is not ready");

    write(&session.dir, "notes.txt", "memo\n");
    session.open_file("notes.txt");
    session.keys(" S");
    assert_eq!(session.ws.overlay(), None);
    assert_eq!(status(&session.ws), "No language server for this buffer");
}

#[test]
fn a_save_failure_stays_on_screen_when_the_picker_is_asked_for() {
    for open in [" e", " g", ""] {
        for capabilities in [json!({"textDocumentSync": 2}), capabilities()] {
            let mut session = Session::ready_with(&[("main.go", MAIN)], capabilities.clone());
            let error = save_fails_after(&mut session, open);

            session.keys(" S");

            assert_eq!(status(&session.ws), error, "{open} {capabilities}");
        }
    }
}

#[test]
fn each_query_change_cancels_the_waiting_request_and_only_the_latest_query_is_sent() {
    let mut session = opened();
    session.keys(" S");
    let (first, _) = search(&mut session);

    session.keys("g");

    // 次の要求を送る前に、前の検索語の要求を取り消す。
    assert_eq!(canceled(&session), [first]);
    assert_eq!(session.requests_of(SYMBOL).len(), 1);
    assert!(is_searching(&session));

    session.keys("re");
    let (latest, query) = search(&mut session);
    assert_eq!(query, "gre");
    assert_eq!(session.requests_of(SYMBOL).len(), 2);

    session.press_key(KeyEvent::backspace());
    assert_eq!(canceled(&session), [first, latest]);
    assert_eq!(search(&mut session).1, "gr");
}

#[test]
fn uncommitted_ime_text_is_never_sent() {
    let mut session = opened();
    session.keys(" Sgr");
    debounce(&mut session);
    let sent = session.requests_of(SYMBOL).len();

    session.ws.ime_replace_and_mark_text(None, "に", None);
    session.drive();

    assert!(session.symbol_searches.is_empty());
    assert_eq!(session.requests_of(SYMBOL).len(), sent);

    session.ws.commit_text_input("日本");
    session.drive();
    assert_eq!(search(&mut session).1, "gr日本");
}

#[test]
fn a_search_whose_debounce_ends_during_composition_waits_for_the_composition_to_end() {
    type End = fn(&mut Workspace);
    let ends: [(&str, End, &str); 3] = [
        ("commit", |ws| ws.commit_text_input("日本"), "gr日本"),
        ("cancel", Workspace::cancel_composition, "gr"),
        (
            "emptied",
            |ws| ws.ime_replace_and_mark_text(None, "", None),
            "gr",
        ),
    ];
    for (name, end, query) in ends {
        let mut session = opened();
        session.keys(" Sgr");
        session.ws.ime_replace_and_mark_text(None, "に", None);
        session.drive();

        debounce(&mut session);

        assert_eq!(session.requests_of(SYMBOL), Vec::new(), "{name}");
        assert!(is_searching(&session), "{name}");

        end(&mut session.ws);
        session.drive();

        assert_eq!(search(&mut session).1, query, "{name}");
    }
}

#[test]
fn both_response_forms_are_listed_in_the_server_order_with_relative_paths() {
    let mut session = opened();
    let mut informed = greet(&session);
    informed["containerName"] = json!("main");
    // `WorkspaceSymbol` は、解決に使う値を持つことがある。
    let mut resolvable = symbol(&session, "main", 12, "main.go", (2, 5));
    resolvable["data"] = json!({"id": 1});
    let uri = session.uri("greeter.go");
    let result = json!([
        informed,
        resolvable,
        // 位置の範囲がない項目は、`workspaceSymbol/resolve` が必要なため除く。
        {"name": "Lazy", "kind": 23, "location": {"uri": uri}},
        {"name": "Virtual", "kind": 23, "location": {"uri": "untitled:1", "range": range(0, 0)}},
        {"name": "", "kind": 12, "location": {"uri": uri, "range": range(0, 0)}},
        {"kind": 12, "location": {"uri": uri, "range": range(0, 0)}},
        {"name": "NoLocation", "kind": 12},
        {"name": "Future", "kind": 99, "containerName": "", "location": {"uri": uri, "range": range(0, 0)}},
        {
            "name": "Println",
            "kind": 6,
            "location": {"uri": "file:///usr/local/go/src/fmt/print.go", "range": range(9, 0)},
        },
    ]);

    list(&mut session, result);

    assert_eq!(
        labels(&mut session.ws),
        [
            "fn     Greet  main  greeter.go:3",
            "fn     main  main.go:3",
            "symbol Future  greeter.go:1",
            "method Println  /usr/local/go/src/fmt/print.go:10",
        ]
    );
    assert!(!is_searching(&session));
    assert_eq!(counts(&session), (4, 4, false));
}

#[test]
fn a_response_without_symbols_leaves_an_empty_list() {
    for result in [Value::Null, json!([]), json!({})] {
        let mut session = opened();

        list(&mut session, result.clone());

        assert_eq!(counts(&session), (0, 0, false), "{result}");
        assert!(!is_searching(&session), "{result}");
        assert_eq!(picker_error(&session), None, "{result}");
    }
}

#[test]
fn long_names_and_container_names_are_shortened_at_character_boundaries() {
    let mut session = opened();
    let mut long = symbol(&session, &"名".repeat(300), 12, "main.go", (0, 0));
    long["containerName"] = json!("親".repeat(300));

    list(&mut session, json!([long]));

    assert_eq!(
        labels(&mut session.ws),
        [format!(
            "fn     {}  {}  main.go:1",
            "名".repeat(256),
            "親".repeat(256)
        )]
    );
}

#[test]
fn only_the_first_two_thousand_symbols_are_kept() {
    for (count, truncated) in [(2_000, false), (2_001, true)] {
        let mut session = opened();
        let uri = session.uri("main.go");
        let mut result: Vec<Value> = (0..count)
            .map(|n| {
                json!({"name": format!("s{n}"), "kind": 12, "location": {"uri": uri, "range": range(0, 0)}})
            })
            .collect();
        // 除く項目は、上限の件数に数えない。
        result.insert(
            0,
            json!({"name": "Lazy", "kind": 12, "location": {"uri": uri}}),
        );

        list(&mut session, json!(result));

        assert_eq!(counts(&session), (2_000, 2_000, truncated), "{count}");
        assert_eq!(
            session.ws.picker_rows(1_999..2_000)[0].label,
            "fn     s1999  main.go:1"
        );
    }
}

#[test]
fn a_failed_or_timed_out_search_clears_the_previous_results_and_says_why() {
    let mut session = opened();
    let result = json!([greet(&session)]);
    list(&mut session, result);

    session.keys("x");
    assert_eq!(counts(&session), (1, 1, false));
    let (id, _) = search(&mut session);
    session.respond_error(id, "boom");

    let failed = "LSP: workspace symbols failed: boom";
    assert_eq!(status(&session.ws), failed);
    assert_eq!(picker_error(&session).as_deref(), Some(failed));
    assert_eq!(counts(&session), (0, 0, false));
    assert!(!is_searching(&session));

    session.keys("y");
    assert_eq!(picker_error(&session), None);
    search(&mut session);
    // 応答済みの2件の待ち時間は、過ぎても何も起きない。
    session.time_out(0);
    session.time_out(0);
    session.time_out(0);

    let timed_out = "LSP: workspace symbols timed out";
    assert_eq!(status(&session.ws), timed_out);
    assert_eq!(picker_error(&session).as_deref(), Some(timed_out));
    assert!(!is_searching(&session));
}

#[test]
fn accepting_opens_an_unopened_file_at_the_symbol_and_the_jump_can_be_undone() {
    let mut session = opened();
    session.keys("2j");
    let from = session.at();
    let result = json!([greet(&session)]);
    list(&mut session, result);

    session.press_key(KeyEvent::enter());

    assert_eq!(session.ws.overlay(), None);
    assert_eq!(session.at(), at_greet());
    assert_eq!(titles(&session.ws), ["main.go", "greeter.go"]);
    session.ctrl('o');
    assert_eq!(session.at(), from);
    session.ctrl('i');
    assert_eq!(session.at(), at_greet());
}

#[test]
fn accepting_a_symbol_of_an_open_document_moves_to_its_tab() {
    let mut session = opened();
    session.open_file("greeter.go");
    session.open_file("main.go");
    let result = json!([greet(&session)]);
    list(&mut session, result);

    session.press_key(KeyEvent::enter());

    assert_eq!(titles(&session.ws), ["main.go", "greeter.go"]);
    assert_eq!(session.at(), at_greet());
    session.ctrl('o');
    assert_eq!(session.at().0, "main.go");
}

#[test]
fn accepting_from_the_file_tree_or_the_git_view_shows_the_symbol_in_the_editor() {
    for open in [" e", " g"] {
        let mut session = opened();
        session.keys(open);
        let result = json!([greet(&session)]);
        list(&mut session, result);

        session.press_key(KeyEvent::enter());

        assert_eq!(
            session.ws.active_focus(),
            Focus::Pane(PaneFocus::Editor),
            "{open}"
        );
        assert_eq!(session.at(), at_greet(), "{open}");
    }
}

#[test]
fn selecting_and_accepting_while_searching_apply_to_the_results() {
    let mut session = opened();
    session.keys(" S");
    session.ctrl('j');
    session.press_key(KeyEvent::enter());
    assert_eq!(session.ws.overlay(), Some(Overlay::WorkspaceSymbolPicker));
    // 確定を待つ間の入力は、検索語にしない。
    session.keys("x");
    assert_eq!(session.ws.picker().expect("the picker is open").query, "");

    let (id, _) = search(&mut session);
    let result = json!([
        symbol(&session, "main", 12, "main.go", (2, 5)),
        greet(&session),
    ]);
    session.respond(id, result);

    assert_eq!(session.ws.overlay(), None);
    assert_eq!(session.at(), at_greet());
}

#[test]
fn the_results_are_selected_from_the_first_after_each_new_query() {
    let mut session = opened();
    let result = json!([
        symbol(&session, "main", 12, "main.go", (2, 5)),
        greet(&session),
    ]);
    list(&mut session, result.clone());
    session.ctrl('j');

    session.keys("m");
    let (id, _) = search(&mut session);
    session.respond(id, result);

    assert_eq!(selected_label(&mut session.ws), "fn     main  main.go:3");
}

#[test]
fn closing_the_picker_cancels_the_waiting_search_and_sends_no_later_query() {
    let mut session = opened();
    session.keys(" S");
    let (id, _) = search(&mut session);

    session.press_key(KeyEvent::escape());

    assert_eq!(canceled(&session), [id]);
    let result = json!([greet(&session)]);
    session.respond(id, result);
    assert_eq!(session.ws.overlay(), None);

    session.keys(" S");
    session.press_key(KeyEvent::escape());
    debounce(&mut session);
    assert_eq!(session.requests_of(SYMBOL).len(), 1);
}

#[test]
fn switching_the_working_directory_closes_the_picker_and_cancels_the_search() {
    let mut session = opened();
    session.keys(" S");
    let (id, _) = search(&mut session);

    switch_directory(&mut session);
    session.drive();

    assert_eq!(session.ws.overlay(), None);
    assert_eq!(canceled(&session), [id]);
}

/// 設定の読み込み直しを始めて、結果が届く前で止める。
fn start_reloading_config(session: &mut Session) -> WorkspaceEvent {
    session
        .ws
        .set_config_path(Some(PathBuf::from("/config/gledit/config.toml")));
    type_keys(&mut session.ws, ":reload-config\n");
    let mut request = None;
    for effect in session.ws.take_effects() {
        match effect {
            WorkspaceEffect::LoadConfig { request: load, .. } => request = Some(load),
            WorkspaceEffect::Lsp(command) => session.sent.push(command),
            _ => {}
        }
    }
    // Goの言語サーバーの起動コマンドを変更する設定。反映すると、サーバーを起動し直す。
    WorkspaceEvent::ConfigLoaded {
        request: request.expect("a config load request"),
        result: Ok(Some(
            "[languages.go]\nlsp = { program = \"gopls-next\" }\n".to_string(),
        )),
    }
}

#[test]
fn a_restarted_or_exited_server_drops_the_waiting_search() {
    for restart in [true, false] {
        let mut session = opened();
        let loaded = restart.then(|| start_reloading_config(&mut session));
        session.keys(" S");
        let (id, _) = search(&mut session);

        match loaded {
            Some(loaded) => {
                session.ws.handle_event(loaded);
                session.drive();
            }
            None => session.exit(),
        }

        // 起動し直す場合は、停止させる前に要求を取り消す。
        let expected: &[i64] = if restart { &[id] } else { &[] };
        assert_eq!(canceled(&session), expected, "restart {restart}");
        assert!(!is_searching(&session), "restart {restart}");
        assert_eq!(
            picker_error(&session).as_deref(),
            Some("LSP: language server is not ready"),
            "restart {restart}"
        );

        // 停止したサーバーへは、後の検索語も送らない。
        session.keys("a");
        debounce(&mut session);
        assert_eq!(session.requests_of(SYMBOL).len(), 1, "restart {restart}");
        assert_eq!(
            picker_error(&session).as_deref(),
            Some("LSP: language server is not ready"),
            "restart {restart}"
        );
    }
}

#[test]
fn accepting_a_symbol_keeps_a_save_failure_on_screen() {
    // 保存の失敗が表示された後に確定する場合と、確定を待つ間に失敗する場合。
    for deferred in [false, true] {
        // 移動先が未オープンの場合と、開いている場合。
        for opened_target in [false, true] {
            let case = format!("deferred {deferred}, opened {opened_target}");
            let mut session = opened();
            if opened_target {
                session.open_file("greeter.go");
                session.open_file("main.go");
            }
            save_fails_after(&mut session, if deferred { " S\n" } else { " S" });

            let (id, _) = search(&mut session);
            let result = json!([greet(&session)]);
            session.respond(id, result);
            if !deferred {
                session.press_key(KeyEvent::enter());
            }

            assert_eq!(session.ws.overlay(), None, "{case}");
            assert_eq!(session.at(), at_greet(), "{case}");
            // 別のファイルへ移ったため、どのファイルの保存が失敗したかも示す。
            let kept = status(&session.ws);
            assert!(
                kept.contains("main.go: File changed on disk; save aborted"),
                "{case}: {kept}"
            );
        }
    }
}

/// `greeter.go` の定義の前に、1行を追加して保存された状態にする。
fn change_greeter_outside(session: &Session) {
    fs::write(
        session.root.join("greeter.go"),
        format!("// header\n{GREETER}"),
    )
    .expect("write");
}

/// `greeter.go` を開いたまま、`main.go` を表示する。
fn opened_with_greeter_in_a_tab() -> Session {
    let mut session = opened();
    session.open_file("greeter.go");
    session.open_file("main.go");
    session
}

#[test]
fn reloading_an_open_document_drops_the_results_and_searches_again() {
    let mut session = opened_with_greeter_in_a_tab();
    let result = json!([greet(&session)]);
    list(&mut session, result);

    change_greeter_outside(&session);
    session.ws.check_external_changes();
    session.drive();

    assert_eq!(counts(&session), (0, 0, false));
    assert!(is_searching(&session));
    let (id, _) = search(&mut session);
    let moved = symbol(&session, "Greet", 12, "greeter.go", (3, GREET_UTF16));
    session.respond(id, json!([moved]));
    session.press_key(KeyEvent::enter());
    assert_eq!(session.at(), ("greeter.go".to_string(), 3, GREET_BYTE));
}

#[test]
fn reloading_an_open_document_cancels_the_waiting_request_and_accept() {
    let mut session = opened_with_greeter_in_a_tab();
    session.keys(" S");
    session.press_key(KeyEvent::enter());
    let (first, _) = search(&mut session);

    change_greeter_outside(&session);
    session.ws.check_external_changes();
    session.drive();

    assert_eq!(canceled(&session), [first]);
    let (second, _) = search(&mut session);
    let result = json!([greet(&session)]);
    session.respond(second, result);
    // 再読み込みの前の確定は、検索し直した候補へ適用しない。
    assert_eq!(session.ws.overlay(), Some(Overlay::WorkspaceSymbolPicker));
    assert_eq!(counts(&session), (1, 1, false));
}

#[test]
fn accepting_right_after_a_reload_searches_again_instead_of_jumping() {
    let mut session = opened_with_greeter_in_a_tab();
    let result = json!([greet(&session)]);
    list(&mut session, result);
    change_greeter_outside(&session);
    session.ws.check_external_changes();
    // 確認と再読み込みの結果だけを反映し、次の外部処理を取り出す前に確定する。
    for _ in 0..2 {
        for effect in session.ws.take_effects() {
            if let Some(event) = effect.run() {
                session.ws.handle_event(event);
            }
        }
    }

    session.press_key(KeyEvent::enter());

    assert_eq!(session.ws.overlay(), Some(Overlay::WorkspaceSymbolPicker));
    assert!(is_searching(&session));
    assert_eq!(session.at().0, "main.go");
}

/// `textDocument/didChange` を送った文書のURI。
fn changed_documents(session: &Session) -> Vec<String> {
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
            } if method == "textDocument/didChange" => {
                params["textDocument"]["uri"].as_str().map(str::to_string)
            }
            _ => None,
        })
        .collect()
}

#[test]
fn unsent_changes_of_hidden_documents_reach_the_server_before_the_search() {
    // 検索を開く前の再読み込みと、開いている間の再読み込み。
    for open_first in [false, true] {
        let mut session = opened_with_greeter_in_a_tab();
        if open_first {
            session.keys(" S");
        }
        change_greeter_outside(&session);
        session.ws.check_external_changes();
        session.drive();
        if !open_first {
            session.keys(" S");
        }
        session.sent.clear();

        // 文書の同期の待ち時間より先に、検索の待ち時間が過ぎる。
        search(&mut session);

        assert_eq!(
            summary(&session.sent),
            ["textDocument/didChange", SYMBOL],
            "opened first {open_first}"
        );
        assert_eq!(
            changed_documents(&session),
            [session.uri("greeter.go")],
            "opened first {open_first}"
        );
    }
}

#[test]
fn positions_outside_the_lsp_integer_range_are_dropped() {
    let mut session = opened();
    let uri = session.uri("greeter.go");
    let at = |name: &str, line: u64, character: u64| {
        let position = json!({"line": line, "character": character});
        json!({
            "name": name,
            "kind": 12,
            "location": {"uri": uri, "range": {"start": position, "end": position}},
        })
    };
    let max = u64::from(u32::MAX);
    let result = json!([
        at("HugeLine", u64::MAX, 0),
        at("LongLine", max + 1, 0),
        at("HugeColumn", 0, u64::MAX),
        at("WideColumn", 0, max + 1),
        at("Last", max, max),
    ]);

    list(&mut session, result);

    assert_eq!(
        labels(&mut session.ws),
        ["fn     Last  greeter.go:4294967296"]
    );
    // 本文より後ろの位置は、末尾の行へ移る。
    session.press_key(KeyEvent::enter());
    assert_eq!(session.at().0, "greeter.go");
    assert_eq!(session.at().1, 2);
}

#[test]
fn a_successful_search_clears_the_error_of_the_previous_one() {
    for timed_out in [false, true] {
        let mut session = opened();
        session.keys(" S");
        let (id, _) = search(&mut session);
        if timed_out {
            session.time_out(0);
        } else {
            session.respond_error(id, "boom");
        }
        assert!(status(&session.ws).starts_with("LSP: workspace symbols"));

        session.keys("g");
        let (id, _) = search(&mut session);
        session.respond(id, json!([]));

        assert_eq!(session.ws.status_message(), None, "timed out {timed_out}");
        assert_eq!(picker_error(&session), None, "timed out {timed_out}");
    }
}

#[test]
fn a_successful_search_keeps_a_message_shown_after_the_error() {
    // 保存の失敗と、言語サーバーからの通知。
    for save_failure in [true, false] {
        let mut session = opened();
        let saving = save_failure.then(|| {
            fs::write(session.root.join("main.go"), "changed outside\n").expect("write");
            type_keys(&mut session.ws, "x:w\n");
            session.ws.take_effects()
        });
        session.keys(" S");
        let (id, _) = search(&mut session);
        session.respond_error(id, "boom");
        match saving {
            Some(saving) => session.run(saving),
            None => {
                let server = session.server();
                session.event(LspEvent::Message {
                    server: server.server,
                    generation: server.generation,
                    message: JsonRpcMessage::Notification {
                        method: "window/showMessage".to_string(),
                        params: Some(json!({"type": 2, "message": "indexing"})),
                    },
                });
            }
        }
        let shown = status(&session.ws).to_string();
        assert!(!shown.contains("boom"), "{shown}");

        session.keys("g");
        let (id, _) = search(&mut session);
        session.respond(id, json!([]));

        assert_eq!(status(&session.ws), shown, "save failure {save_failure}");
    }
}
