//! 参照 `gr`、型定義 `gy`、実装 `gI` のジャンプと、位置の候補の一覧（ADR-0030）の振る舞い。

use serde_json::{Value, json};

use super::definition_tests::{
    CALL_BYTE, CALL_UTF16, DEFINITION_BYTE, DEFINITION_UTF16, MAIN, Session, main_go, range,
};
use super::editing_tests::type_keys;
use super::lifecycle_tests::{status, text};
use super::lsp_tests::summary;
use super::picker_tests::{labels, selected_label, write};
use super::{LocationPickerKind, Overlay};
use crate::{KeyCode, KeyEvent, LspEvent};

/// 位置を要求するキーと、対応するLSPの要求。
#[derive(Debug, Clone, Copy)]
struct Jump {
    keys: &'static str,
    method: &'static str,
    /// ステータスメッセージに表示する名前。
    name: &'static str,
    provider: &'static str,
    list: LocationPickerKind,
}

const DEFINITION: Jump = Jump {
    keys: "gd",
    method: "textDocument/definition",
    name: "definition",
    provider: "definitionProvider",
    list: LocationPickerKind::Definitions,
};
const REFERENCES: Jump = Jump {
    keys: "gr",
    method: "textDocument/references",
    name: "references",
    provider: "referencesProvider",
    list: LocationPickerKind::References,
};
const TYPE_DEFINITION: Jump = Jump {
    keys: "gy",
    method: "textDocument/typeDefinition",
    name: "type definition",
    provider: "typeDefinitionProvider",
    list: LocationPickerKind::TypeDefinitions,
};
const IMPLEMENTATION: Jump = Jump {
    keys: "gI",
    method: "textDocument/implementation",
    name: "implementation",
    provider: "implementationProvider",
    list: LocationPickerKind::Implementations,
};

const ADDED_JUMPS: [Jump; 3] = [REFERENCES, TYPE_DEFINITION, IMPLEMENTATION];

fn all_providers() -> Value {
    json!({
        "textDocumentSync": 2,
        "definitionProvider": true,
        "referencesProvider": true,
        "typeDefinitionProvider": true,
        "implementationProvider": true,
    })
}

/// [`MAIN`] の `helper` の呼び出しにカーソルを置き、すべての位置の要求に対応するサーバーを
/// 用意する。
fn at_call() -> Session {
    let mut session = Session::ready_with(&[("main.go", MAIN)], all_providers());
    session.keys("3jfh");
    session
}

fn overlay_of(jump: Jump) -> Option<Overlay> {
    Some(Overlay::LocationPicker(jump.list))
}

/// `main.go` の `lines` 行目を指す `Location` の配列。
fn locations_on_lines(session: &Session, lines: impl IntoIterator<Item = usize>) -> Vec<Value> {
    lines
        .into_iter()
        .map(|line| session.location("main.go", line, 0))
        .collect()
}

#[test]
fn each_key_sends_pending_changes_then_asks_for_its_locations_at_the_utf16_cursor() {
    for jump in ADDED_JUMPS {
        let mut session = at_call();
        session.keys("A // x\x1b0fh");
        session.sent.clear();

        session.request(jump.keys, jump.method);

        assert_eq!(
            summary(&session.sent),
            ["textDocument/didChange", jump.method]
        );
        let mut expected = json!({
            "textDocument": {"uri": session.uri("main.go")},
            "position": {"line": 3, "character": CALL_UTF16},
        });
        if jump.method == REFERENCES.method {
            expected["context"] = json!({"includeDeclaration": true});
        }
        assert_eq!(session.requests_of(jump.method)[0].1, expected);
    }
}

#[test]
fn each_kind_is_asked_only_of_a_server_that_provides_it() {
    for jump in ADDED_JUMPS {
        let mut others = all_providers();
        others[jump.provider] = json!(false);
        let mut unsupported = Session::ready_with(&[("main.go", MAIN)], others);

        unsupported.keys(jump.keys);

        assert_eq!(
            status(&unsupported.ws),
            format!("LSP: {} is not supported", jump.name)
        );
        assert!(unsupported.requests_of(jump.method).is_empty());

        let mut only = Session::ready_with(&[("main.go", MAIN)], json!({jump.provider: true}));
        only.request(jump.keys, jump.method);
    }
}

#[test]
fn a_single_type_definition_or_implementation_is_jumped_to_and_back() {
    for jump in [TYPE_DEFINITION, IMPLEMENTATION] {
        let mut session = at_call();

        let id = session.request(jump.keys, jump.method);
        session.respond(id, session.location("main.go", 5, DEFINITION_UTF16));

        assert_eq!(session.ws.overlay(), None, "{}", jump.keys);
        assert_eq!(session.at(), main_go(5, DEFINITION_BYTE), "{}", jump.keys);
        session.ctrl('o');
        assert_eq!(session.at(), main_go(3, CALL_BYTE), "{}", jump.keys);
    }
}

#[test]
fn a_single_reference_opens_the_list_instead_of_jumping() {
    let mut session = at_call();

    let id = session.request("gr", REFERENCES.method);
    session.respond(id, session.location("main.go", 5, DEFINITION_UTF16));

    assert_eq!(session.ws.overlay(), overlay_of(REFERENCES));
    assert_eq!(labels(&mut session.ws), ["main.go:6"]);
    assert_eq!(session.at(), main_go(3, CALL_BYTE));

    session.keys("\n");
    assert_eq!(session.ws.overlay(), None);
    assert_eq!(session.at(), main_go(5, DEFINITION_BYTE));
    session.ctrl('o');
    assert_eq!(session.at(), main_go(3, CALL_BYTE));
    session.ctrl('i');
    assert_eq!(session.at(), main_go(5, DEFINITION_BYTE));
}

#[test]
fn several_locations_open_the_list_of_the_requested_kind() {
    for jump in ADDED_JUMPS {
        let mut session = at_call();

        let id = session.request(jump.keys, jump.method);
        session.respond(id, json!(locations_on_lines(&session, [5, 3])));

        assert_eq!(session.ws.overlay(), overlay_of(jump), "{}", jump.keys);
        assert_eq!(labels(&mut session.ws), ["main.go:6", "main.go:4"]);
        assert_eq!(session.at(), main_go(3, CALL_BYTE), "{}", jump.keys);
    }
}

#[test]
fn the_reference_list_filters_selects_jumps_and_cancels() {
    let mut session = Session::ready_with(
        &[
            ("main.go", MAIN),
            ("a/one.go", "package a\n\nfunc use() { helper() }\n"),
            ("b/two.go", "package b\nfunc use() { helper() }\n"),
        ],
        all_providers(),
    );
    session.keys("3jfh");
    let result = json!([
        session.location("main.go", 5, DEFINITION_UTF16),
        session.location("a/one.go", 2, 13),
        session.location("b/two.go", 1, 13),
    ]);

    let id = session.request("gr", REFERENCES.method);
    session.respond(id, result.clone());

    assert!(session.ws.accepts_text_input());
    assert_eq!(
        labels(&mut session.ws),
        ["main.go:6", "a/one.go:3", "b/two.go:2"]
    );
    session.ctrl('j');
    assert_eq!(selected_label(&mut session.ws), "a/one.go:3");
    session.ctrl('k');
    assert_eq!(selected_label(&mut session.ws), "main.go:6");
    session.press_key(KeyEvent::new(KeyCode::Up, Default::default()));
    assert_eq!(selected_label(&mut session.ws), "b/two.go:2");
    session.press_key(KeyEvent::new(KeyCode::Down, Default::default()));
    assert_eq!(selected_label(&mut session.ws), "main.go:6");

    session.keys("two");
    assert_eq!(labels(&mut session.ws), ["b/two.go:2"]);
    session.keys("\n");
    assert_eq!(session.ws.overlay(), None);
    assert_eq!(session.at(), ("b/two.go".to_string(), 1, 13));
    session.ctrl('o');
    assert_eq!(session.at(), main_go(3, CALL_BYTE));

    let id = session.request("gr", REFERENCES.method);
    session.respond(id, result);
    session.keys("\x1b");
    assert_eq!(session.ws.overlay(), None);
    assert_eq!(session.at(), main_go(3, CALL_BYTE));
}

#[test]
fn every_response_form_lists_the_distinct_local_references_in_order() {
    type Form = fn(&Session) -> Value;
    let forms: [(Form, &[&str]); 3] = [
        (|s| s.location("main.go", 5, 0), &["main.go:6"]),
        (
            |s| {
                json!([
                    {"uri": "untitled:Untitled-1", "range": range(0, 0)},
                    s.location("main.go", 5, 0),
                    {"uri": "file://remote/main.go", "range": range(0, 0)},
                    {"uri": s.uri("main.go")},
                    s.location("main.go", 3, CALL_UTF16),
                    s.location("main.go", 5, 0),
                ])
            },
            &["main.go:6", "main.go:4"],
        ),
        (
            |s| {
                let link = |line| {
                    json!({
                        "targetUri": s.uri("main.go"),
                        "targetRange": range(0, 0),
                        "targetSelectionRange": range(line, 0),
                    })
                };
                json!([link(5), link(3), link(5)])
            },
            &["main.go:6", "main.go:4"],
        ),
    ];
    for (form, expected) in forms {
        let mut session = at_call();
        let result = form(&session);

        let id = session.request("gr", REFERENCES.method);
        session.respond(id, result.clone());

        assert_eq!(labels(&mut session.ws), expected, "{result}");
    }
}

#[test]
fn the_list_keeps_the_first_2000_distinct_locations_and_marks_the_rest_as_truncated() {
    let noisy_response = |session: &Session, distinct: usize| {
        let mut locations = locations_on_lines(session, [0, 0]);
        locations.push(json!({"uri": "untitled:Untitled-1", "range": range(0, 0)}));
        locations.extend(locations_on_lines(session, 1..distinct));
        locations.extend(locations_on_lines(session, [0]));
        json!(locations)
    };
    for (distinct, truncated) in [(2_000, false), (2_001, true)] {
        let mut session = at_call();

        let id = session.request("gr", REFERENCES.method);
        session.respond(id, noisy_response(&session, distinct));

        let state = session.ws.picker().expect("the list is open");
        assert_eq!(
            (state.total, state.truncated),
            (2_000, truncated),
            "{distinct}"
        );
        let listed = labels(&mut session.ws);
        assert_eq!(listed.first().map(String::as_str), Some("main.go:1"));
        assert_eq!(listed.last().map(String::as_str), Some("main.go:2000"));

        session.keys("2000");
        let state = session.ws.picker().expect("the list is open");
        assert_eq!((state.matched, state.truncated), (1, truncated));
    }
}

#[test]
fn a_response_without_a_location_is_reported_with_the_name_of_the_request() {
    for jump in [DEFINITION, REFERENCES, TYPE_DEFINITION, IMPLEMENTATION] {
        for result in [
            Value::Null,
            json!([]),
            json!([{"uri": "jdt://contents/A.class", "range": range(0, 0)}]),
        ] {
            let mut session = at_call();

            let id = session.request(jump.keys, jump.method);
            session.respond(id, result.clone());

            assert_eq!(
                status(&session.ws),
                format!("No {} found", jump.name),
                "{result}"
            );
            assert_eq!(session.ws.overlay(), None, "{result}");
            assert_eq!(session.at(), main_go(3, CALL_BYTE), "{result}");
        }
    }
}

#[test]
fn a_response_keeps_a_save_failure_on_screen() {
    for jump in ADDED_JUMPS {
        for lines in [&[][..], &[5, 3]] {
            let mut session = at_call();
            let id = session.request(jump.keys, jump.method);
            // 外部で変更されたファイルの保存は失敗する。
            write(&session.dir, "main.go", "changed\n");
            session.ws.save(false);
            let save = session.ws.take_effects();
            session.run(save);
            let failure = status(&session.ws).to_string();
            assert!(failure.contains(":w!"), "{failure}");

            session.respond(id, json!(locations_on_lines(&session, lines.to_vec())));

            assert_eq!(status(&session.ws), failure, "{} {lines:?}", jump.keys);
        }
    }
}

#[test]
fn a_move_an_edit_or_a_search_while_waiting_discards_the_response() {
    for jump in ADDED_JUMPS {
        for action in ["l", "lh", "x", "/func\n", "*"] {
            let mut session = at_call();
            let id = session.request(jump.keys, jump.method);

            session.keys(action);
            let before = session.place();
            session.respond(id, json!(locations_on_lines(&session, [5, 0])));

            assert_eq!(session.place(), before, "{} {action:?}", jump.keys);
        }
    }
}

#[test]
fn an_unanswered_request_times_out_and_its_late_response_is_ignored() {
    for jump in ADDED_JUMPS {
        let mut session = at_call();
        let id = session.request(jump.keys, jump.method);

        session.time_out(0);

        assert_eq!(status(&session.ws), format!("LSP: {} timed out", jump.name));
        let before = session.place();
        session.respond(id, json!(locations_on_lines(&session, [5, 0])));
        assert_eq!(session.place(), before, "{}", jump.keys);
    }
}

#[test]
fn a_later_location_request_replaces_the_waiting_one() {
    let mut session = at_call();
    let definition = session.request("gd", DEFINITION.method);
    let references = session.request("gr", REFERENCES.method);

    session.respond(definition, session.location("main.go", 5, DEFINITION_UTF16));
    assert_eq!(session.at(), main_go(3, CALL_BYTE));
    assert_eq!(session.ws.overlay(), None);

    session.respond(references, session.location("main.go", 5, DEFINITION_UTF16));
    assert_eq!(session.ws.overlay(), overlay_of(REFERENCES));
}

#[test]
fn a_server_exit_while_waiting_gives_up_the_request() {
    let mut session = at_call();
    let id = session.request("gr", REFERENCES.method);
    let old = session.server();
    let late = session.response_event(id, json!(locations_on_lines(&session, [5])));

    session.event(LspEvent::Exited {
        server: old.server,
        generation: old.generation,
        code: Some(1),
        at: std::time::Instant::now(),
    });

    assert_eq!(status(&session.ws), "LSP: language server is not ready");
    session.event(late);
    assert_eq!(session.ws.overlay(), None);
}

#[test]
fn location_keys_are_normal_mode_commands_without_an_operator() {
    let mut session = at_call();

    for jump in ADDED_JUMPS {
        type_keys(&mut session.ws, &format!("d{}", jump.keys));
        type_keys(&mut session.ws, &format!("v{}\x1b", jump.keys));
        session.run(Vec::new());

        assert!(session.requests_of(jump.method).is_empty(), "{}", jump.keys);
    }
    assert_eq!(text(&session.ws), MAIN.trim_end_matches('\n'));
}
