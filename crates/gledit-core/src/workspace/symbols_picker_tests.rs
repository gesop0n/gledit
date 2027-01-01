//! ドキュメント内シンボルの一覧 `<Space>s`（ADR-0045）の振る舞い。

use std::fs;

use serde_json::{Value, json};

use super::definition_tests::{Session, range};
use super::editing_tests::{TempDir, type_keys};
use super::lifecycle_tests::{status, text, titles};
use super::lsp_tests::summary;
use super::picker_tests::{labels, selected_label, write};
use super::{Focus, Overlay, PaneFocus};
use crate::{KeyEvent, WorkspaceEffect, WorkspaceEvent};

const SYMBOLS: &str = "textDocument/documentSymbol";

/// 2行目と3行目は、シンボルのUTF-16の列とバイト位置が異なる。
const SOURCE: &str = "package 挨拶
type 挨拶者 struct{ 名前 string }
/* 😀 */ func (挨拶者) 挨拶する() {}

func main() {}
";

/// [`SOURCE`] の各シンボルの行。
const LABELS: [&str; 6] = [
    "pkg    挨拶",
    "struct 挨拶者  挨拶",
    "field  名前  挨拶::挨拶者",
    "obj    (挨拶者)  挨拶",
    "method 挨拶する  挨拶::(挨拶者)",
    "fn     main",
];

/// [`LABELS`] の順の、移動先の行と行内のバイト位置。
const PLACES: [(usize, usize); 6] = [(0, 8), (1, 5), (1, 23), (2, 11), (2, 28), (4, 5)];

/// `name_at` はシンボル名の `(行, UTF-16の列)`。定義全体は行頭から始まる。
fn symbol(name: &str, kind: u64, name_at: (usize, usize), children: &[Value]) -> Value {
    json!({
        "name": name,
        "kind": kind,
        "range": range(name_at.0, 0),
        "selectionRange": range(name_at.0, name_at.1),
        "children": children,
    })
}

/// [`SOURCE`] の階層形式の応答。
fn tree() -> Value {
    let field = symbol("名前", 8, (1, 17), &[]);
    let method = symbol("挨拶する", 6, (2, 20), &[]);
    // 名前の範囲が解釈できないため、定義全体の先頭へ移る。
    let receiver = json!({
        "name": "(挨拶者)",
        "kind": 19,
        "range": range(2, 9),
        "selectionRange": {"start": {"line": 2}},
        "children": [method],
    });
    let structure = symbol("挨拶者", 23, (1, 5), &[field]);
    json!([
        symbol("挨拶", 4, (0, 8), &[structure, receiver]),
        symbol("main", 12, (4, 5), &[]),
    ])
}

fn capabilities() -> Value {
    json!({"textDocumentSync": 2, "documentSymbolProvider": true})
}

fn opened() -> Session {
    Session::ready_with(
        &[("main.go", SOURCE), ("other.go", "package other\n")],
        capabilities(),
    )
}

/// `<Space>s` を入力して、`result` を応答する。
#[track_caller]
fn list(session: &mut Session, result: Value) {
    let id = session.request(" s", SYMBOLS);
    session.respond(id, result);
}

fn listed(session: &Session) -> bool {
    session.ws.overlay() == Some(Overlay::DocumentSymbolPicker)
}

/// 一覧の件数と、上限を超えて除いた候補があるか。
fn counts(session: &Session) -> (usize, usize, bool) {
    let state = session.ws.picker().expect("the list is open");
    (state.matched, state.total, state.truncated)
}

fn cursor(session: &Session) -> (usize, usize) {
    let (_, line, byte_col) = session.at();
    (line, byte_col)
}

/// 保存に失敗させて、そのメッセージを返す。
fn fail_to_save(session: &mut Session) -> String {
    fs::write(session.root.join("main.go"), "changed outside\n").expect("write");
    session.keys("x:w\n");
    let error = status(&session.ws).to_string();
    assert!(error.contains("save aborted"), "{error}");
    error
}

/// `:fmt` の要求を保留し、後から整形結果を渡すイベントを返す。
fn pending_format(session: &mut Session) -> WorkspaceEvent {
    type_keys(&mut session.ws, ":fmt\n");
    session
        .ws
        .take_effects()
        .into_iter()
        .find_map(|effect| match effect {
            WorkspaceEffect::FormatDocument {
                request,
                document,
                revision,
                ..
            } => Some(WorkspaceEvent::DocumentFormatted {
                request,
                document,
                revision,
                result: Ok(format!("// formatted\n{SOURCE}")),
            }),
            _ => None,
        })
        .expect("a format request")
}

#[test]
fn space_s_sends_pending_changes_then_asks_about_the_document_without_a_position() {
    let mut session = opened();
    session.keys("Gox\x1b");
    session.sent.clear();

    session.request(" s", SYMBOLS);

    assert_eq!(summary(&session.sent), ["textDocument/didChange", SYMBOLS]);
    assert_eq!(
        session.requests_of(SYMBOLS)[0].1,
        json!({"textDocument": {"uri": session.uri("main.go")}})
    );
    assert_eq!(session.ws.overlay(), None);
}

#[test]
fn the_list_is_requested_only_from_a_server_that_provides_document_symbols() {
    for (provider, supported) in [
        (json!(true), true),
        (json!({}), true),
        (json!(false), false),
        (Value::Null, false),
    ] {
        let mut session = Session::ready_with(
            &[("main.go", SOURCE)],
            json!({"documentSymbolProvider": provider}),
        );

        session.keys(" s");

        let requested = session.requests_of(SYMBOLS).len();
        assert_eq!(requested, usize::from(supported), "{provider}");
        let message = if supported {
            ""
        } else {
            "LSP: document symbols is not supported"
        };
        assert_eq!(status(&session.ws), message, "{provider}");
    }
}

#[test]
fn nested_symbols_are_listed_depth_first_with_their_parents_and_jump_to_their_names() {
    for (row, place) in PLACES.into_iter().enumerate() {
        let mut session = opened();
        list(&mut session, tree());

        assert_eq!(labels(&mut session.ws), LABELS);
        for _ in 0..row {
            session.ctrl('j');
        }
        session.press_key(KeyEvent::enter());

        assert_eq!(session.ws.overlay(), None);
        assert_eq!(cursor(&session), place, "{}", LABELS[row]);
    }
}

#[test]
fn a_name_position_outside_the_document_falls_back_to_the_start_of_the_definition() {
    // 行は末尾の空行を含めて6行。3行目はUTF-16で29単位、28文字、45バイト。
    const DEFINITION: (usize, usize) = (1, 5);
    for (name_at, expected) in [
        ((2, 29), (2, 44)),
        ((2, 30), DEFINITION),
        ((6, 0), DEFINITION),
        ((999, 0), DEFINITION),
    ] {
        let mut session = opened();
        list(
            &mut session,
            json!([{
                "name": "x",
                "kind": 12,
                "range": range(DEFINITION.0, DEFINITION.1),
                "selectionRange": range(name_at.0, name_at.1),
            }]),
        );

        session.press_key(KeyEvent::enter());

        assert_eq!(cursor(&session), expected, "{name_at:?}");
    }
}

#[test]
fn flat_symbols_of_this_document_keep_their_order_and_container_names() {
    let mut session = Session::ready_with(
        &[("挨拶.go", SOURCE), ("other.go", "package other\n")],
        capabilities(),
    );
    // サーバーは、エディタと違うエンコードのURIを返すことがある。
    let unencoded = format!("file://{}", session.root.join("挨拶.go").display());
    let flat = |name: &str, kind: u64, container: &str, uri: &str, line, character| {
        json!({
            "name": name,
            "kind": kind,
            "containerName": container,
            "location": {"uri": uri, "range": range(line, character)},
        })
    };
    let own = session.uri("挨拶.go");
    let other = session.uri("other.go");

    list(
        &mut session,
        json!([
            flat("main", 12, "", &own, 4, 5),
            flat("other", 12, "", &other, 0, 0),
            flat("remote", 12, "", "untitled:Untitled-1", 0, 0),
            flat("挨拶する", 6, "挨拶者", &unencoded, 2, 20),
        ]),
    );

    assert_eq!(
        labels(&mut session.ws),
        ["fn     main", "method 挨拶する  挨拶者"]
    );
    session.ctrl('j');
    session.press_key(KeyEvent::enter());
    assert_eq!(session.at(), ("挨拶.go".to_string(), 2, 28));
}

#[test]
fn kinds_are_abbreviated_and_unknown_kinds_are_still_listed() {
    let mut session = opened();
    let kinds = [json!(1), json!(26), json!(0), json!(27), Value::Null];
    let result: Vec<Value> = kinds
        .into_iter()
        .map(|kind| json!({"name": "x", "kind": kind, "range": range(0, 0)}))
        .collect();

    list(&mut session, json!(result));

    assert_eq!(
        labels(&mut session.ws),
        ["file   x", "type   x", "symbol x", "symbol x", "symbol x"]
    );
}

#[test]
fn a_long_parent_name_is_shortened_before_it_is_copied_to_every_child() {
    // 切り詰めずに子へ複製すると、親の名前（1.2 MB）だけで約2.4 GBを確保する。
    let parent = "親".repeat(400_000);
    let children: Vec<Value> = (0..1_999)
        .map(|n| symbol(&format!("child {n}"), 12, (0, 0), &[]))
        .collect();
    let mut session = opened();

    list(&mut session, json!([symbol(&parent, 2, (0, 0), &children)]));

    let shortened = "親".repeat(256);
    assert_eq!(
        session.ws.picker_rows(0..1)[0].label,
        format!("mod    {shortened}")
    );
    assert_eq!(
        session.ws.picker_rows(1_999..2_000)[0].label,
        format!("fn     child 1998  {shortened}")
    );
}

#[test]
fn joined_parent_names_are_shortened_to_the_same_limit_as_a_name() {
    let (outer, inner) = ("a".repeat(200), "b".repeat(200));
    let leaf = symbol("leaf", 12, (0, 0), &[]);
    let middle = symbol(&inner, 2, (0, 0), &[leaf]);
    let mut session = opened();

    list(&mut session, json!([symbol(&outer, 2, (0, 0), &[middle])]));

    assert_eq!(
        session.ws.picker_rows(2..3)[0].label,
        format!("fn     leaf  {outer}::{}", "b".repeat(54))
    );
}

#[test]
fn long_names_of_flat_symbols_are_shortened() {
    let mut session = opened();
    let uri = session.uri("main.go");

    list(
        &mut session,
        json!([{
            "name": "n".repeat(300),
            "kind": 12,
            "containerName": "c".repeat(300),
            "location": {"uri": uri, "range": range(0, 0)},
        }]),
    );

    assert_eq!(
        labels(&mut session.ws),
        [format!("fn     {}  {}", "n".repeat(256), "c".repeat(256))]
    );
}

#[test]
fn only_the_first_two_thousand_symbols_are_kept() {
    for (children, truncated) in [(1_999, false), (2_000, true)] {
        let mut session = opened();
        let children: Vec<Value> = (0..children)
            .map(|n| symbol(&format!("child {n}"), 12, (0, 0), &[]))
            .collect();

        list(
            &mut session,
            json!([symbol("parent", 2, (0, 0), &children)]),
        );

        assert_eq!(counts(&session), (2_000, 2_000, truncated));
        assert_eq!(
            session.ws.picker_rows(1_999..2_000)[0].label,
            "fn     child 1998  parent"
        );
    }
}

#[test]
fn a_response_without_symbols_says_so_instead_of_opening_the_list() {
    for result in [
        Value::Null,
        json!([]),
        json!([{"name": "x", "kind": 12, "location": {"uri": "untitled:1", "range": range(0, 0)}}]),
        json!([{"name": "x", "kind": 12}]),
    ] {
        let mut session = opened();

        list(&mut session, result.clone());

        assert_eq!(session.ws.overlay(), None, "{result}");
        assert_eq!(status(&session.ws), "No symbols found", "{result}");
    }
}

#[test]
fn a_server_that_cannot_answer_is_reported() {
    let mut session = Session::ready_with(&[("main.go", SOURCE)], json!({"textDocumentSync": 2}));
    session.keys(" s");
    assert_eq!(
        status(&session.ws),
        "LSP: document symbols is not supported"
    );
    assert!(session.requests_of(SYMBOLS).is_empty());

    session.exit();
    session.keys(" s");
    assert_eq!(status(&session.ws), "LSP: language server is not ready");

    write(&session.dir, "notes.txt", "memo\n");
    session.open_file("notes.txt");
    session.keys(" s");
    assert_eq!(status(&session.ws), "No language server for this buffer");

    let mut session = opened();
    let id = session.request(" s", SYMBOLS);
    session.respond_error(id, "boom");
    assert_eq!(status(&session.ws), "LSP: document symbols failed: boom");

    let mut session = opened();
    session.request(" s", SYMBOLS);
    session.time_out(0);
    assert_eq!(status(&session.ws), "LSP: document symbols timed out");
}

#[test]
fn a_save_failure_stays_on_screen_when_the_list_does_not_open() {
    let mut session = Session::ready_with(&[("main.go", SOURCE)], json!({"textDocumentSync": 2}));
    let error = fail_to_save(&mut session);
    session.keys(" s");
    assert_eq!(status(&session.ws), error);

    let mut session = opened();
    let error = fail_to_save(&mut session);
    list(&mut session, json!([]));
    assert_eq!(status(&session.ws), error);
}

#[test]
fn a_save_failure_arriving_in_a_side_view_stays_on_screen_when_the_list_does_not_open() {
    for (open, focus) in [(" e", PaneFocus::FileTree), (" g", PaneFocus::GitChanges)] {
        let mut session = opened();
        fs::write(session.root.join("main.go"), "changed outside\n").expect("write");
        type_keys(&mut session.ws, "x:w\n");
        let saving = session.ws.take_effects();
        session.keys(open);
        session.run(saving);
        assert_eq!(session.ws.active_focus(), Focus::Pane(focus), "{open}");
        let error = status(&session.ws).to_string();
        assert!(error.contains("save aborted"), "{open}: {error}");

        list(&mut session, json!([]));

        assert_eq!(status(&session.ws), error, "{open}");
    }
}

#[test]
fn moving_the_cursor_while_waiting_keeps_the_request() {
    let mut session = opened();
    session.keys("/func\n");
    let id = session.request(" s", SYMBOLS);
    let from = cursor(&session);

    // 回数や複数のキーを伴う移動と、検索の移動。
    session.keys("ggjj2l3kGn*Nfm");
    session.ctrl('d');
    assert_ne!(cursor(&session), from);
    session.respond(id, tree());

    assert!(listed(&session));
}

#[test]
fn an_operation_while_waiting_discards_the_response() {
    type Action = fn(&mut Session);
    let actions: [(&str, Action); 10] = [
        ("edit", |s| s.keys("x")),
        ("insert mode", |s| s.keys("i\x1b")),
        ("command line", |s| s.keys(":\x1b")),
        ("another tab", |s| s.keys("gtgT")),
        ("another pane", |s| {
            for _ in 0..2 {
                s.ctrl('w');
                s.keys("w");
            }
        }),
        ("file tree", |s| s.keys(" e\x1b")),
        ("file picker", |s| s.keys(" f\x1b")),
        ("server restart", Session::exit),
        ("reload", |s| {
            fs::write(s.root.join("main.go"), "package main\n").expect("write");
            s.ws.check_external_changes();
            s.drive();
        }),
        ("directory", |s| {
            let effects = s.ws.switch_working_directory(s.root.join("."));
            s.run(effects);
        }),
    ];
    for (name, action) in actions {
        let mut session = opened();
        session.keys(":vsplit\n");
        session.open_file("other.go");
        session.open_file("main.go");
        let id = session.request(" s", SYMBOLS);

        action(&mut session);
        session.respond(id, tree());

        assert!(!listed(&session), "{name}");
    }
}

#[test]
fn a_response_arriving_in_the_middle_of_a_key_sequence_does_not_take_the_next_key() {
    let mut session = opened();
    let id = session.request(" s", SYMBOLS);
    session.keys("d");

    session.respond(id, tree());
    session.keys("d");

    assert_eq!(session.ws.overlay(), None);
    assert!(
        !text(&session.ws).contains("package"),
        "{}",
        text(&session.ws)
    );

    for (open, pending) in [(" e", " "), (" g", "g")] {
        let mut session = opened();
        session.keys(open);
        let id = session.request(" s", SYMBOLS);
        session.keys(pending);

        session.respond(id, tree());

        assert_eq!(session.ws.overlay(), None, "{open}");
    }
}

#[test]
fn the_query_filters_names_kinds_and_parents_keeping_the_document_order() {
    let mut session = opened();
    list(&mut session, tree());

    for (query, expected) in [
        ("(挨拶者)", &LABELS[3..5]),
        ("struct", &LABELS[1..2]),
        ("main", &LABELS[5..]),
        // 短い行やよく一致する行を、前の行より先に出さない。
        ("挨拶", &LABELS[..5]),
    ] {
        session.keys(query);

        assert_eq!(labels(&mut session.ws), expected, "{query}");
        assert_eq!(selected_label(&mut session.ws), expected[0], "{query}");
        for _ in query.chars() {
            session.press_key(KeyEvent::backspace());
        }
    }
}

#[test]
fn enter_jumps_to_the_symbol_and_the_jump_can_be_undone() {
    let mut session = opened();
    session.keys("2j");
    let from = cursor(&session);
    list(&mut session, tree());
    session.keys("main");

    session.press_key(KeyEvent::enter());

    assert_eq!(session.ws.overlay(), None);
    assert_eq!(cursor(&session), PLACES[5]);
    session.ctrl('o');
    assert_eq!(cursor(&session), from);
    session.ctrl('i');
    assert_eq!(cursor(&session), PLACES[5]);
}

#[test]
fn the_list_closes_when_the_document_or_the_working_directory_changes() {
    type Change = fn(&mut Session, WorkspaceEvent);
    let changes: [(&str, Change); 3] = [
        ("format", |s, formatted| {
            s.ws.handle_event(formatted);
            s.drive();
        }),
        ("reload", |s, _| {
            // 整形を待つ文書は、未保存の編集がないため再読み込みする。
            fs::write(s.root.join("main.go"), "package main\n").expect("write");
            s.ws.check_external_changes();
            s.drive();
        }),
        ("directory", |s, _| {
            let next = TempDir::new();
            let effects = s.ws.switch_working_directory(next.0.clone());
            s.run(effects);
        }),
    ];
    for (name, change) in changes {
        let mut session = opened();
        let formatted = pending_format(&mut session);
        list(&mut session, tree());
        assert!(listed(&session), "{name}");

        change(&mut session, formatted);

        assert_eq!(session.ws.overlay(), None, "{name}");
        assert_eq!(titles(&session.ws), ["main.go"], "{name}");
    }
}

#[test]
fn accepting_before_the_list_is_closed_does_not_move_to_a_stale_position() {
    let mut session = opened();
    let formatted = pending_format(&mut session);
    list(&mut session, tree());
    session.ctrl('j');
    // 整形結果を反映した後、画面を更新する前に確定する。
    session.ws.handle_event(formatted);
    let selection = session.ws.view().selection();

    session.ws.handle_key(KeyEvent::enter());

    assert_eq!(session.ws.overlay(), None);
    assert_eq!(session.ws.view().selection(), selection);
}

#[test]
fn the_list_opens_from_the_file_tree_and_the_git_view() {
    for (open, focus) in [(" e", PaneFocus::FileTree), (" g", PaneFocus::GitChanges)] {
        let mut session = opened();
        session.keys(open);

        list(&mut session, tree());

        assert!(listed(&session), "{open}");
        session.press_key(KeyEvent::escape());
        assert_eq!(session.ws.active_focus(), Focus::Pane(focus), "{open}");

        list(&mut session, tree());
        session.ctrl('j');
        session.press_key(KeyEvent::enter());

        assert_eq!(
            session.ws.active_focus(),
            Focus::Pane(PaneFocus::Editor),
            "{open}"
        );
        assert_eq!(cursor(&session), PLACES[1], "{open}");
    }
}
