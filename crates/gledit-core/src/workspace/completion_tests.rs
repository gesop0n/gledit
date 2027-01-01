//! Insertモードの言語サーバー補完（ADR-0057）の振る舞い。

use serde_json::{Value, json};

use super::definition_tests::Session;
use super::lifecycle_tests::{point, status, text};
use super::lsp_scope_tests::canceled;
use super::lsp_tests::summary;
use super::{Focus, PaneFocus};
use crate::{KeyCode, KeyEvent, KeyModifiers, VimMode, VimOutcome};

const COMPLETION: &str = "textDocument/completion";
const RESOLVE: &str = "completionItem/resolve";
const SOURCE: &str = "package main\n\n";

fn capabilities(resolve: bool) -> Value {
    json!({
        "textDocumentSync": 2,
        "completionProvider": {"triggerCharacters": ["."], "resolveProvider": resolve},
    })
}

/// `content` の末尾に行を開き、Insertモードで `typed` を打った状態。
fn typing(content: &str, typed: &str) -> Session {
    let mut session = Session::ready_with(&[("main.go", content)], capabilities(false));
    session.keys("Go");
    session.keys(typed);
    session
}

fn trigger(session: &mut Session) -> i64 {
    let before = session.requests_of(COMPLETION).len();
    session.ctrl(' ');
    let requests = session.requests_of(COMPLETION);
    assert_eq!(
        requests.len(),
        before + 1,
        "{:?}",
        session.ws.status_message()
    );
    requests[before].0
}

/// `typed` を打ってから手動で補完を起動し、`items` を受け取った状態。
fn offered(typed: &str, items: Value) -> Session {
    let mut session = typing(SOURCE, typed);
    let id = trigger(&mut session);
    session.respond(id, items);
    session
}

fn menu_labels(session: &Session) -> Vec<String> {
    session.ws.completion_menu().map_or_else(Vec::new, |menu| {
        (0..menu.row_count())
            .map(|index| menu.row(index).label.to_string())
            .collect()
    })
}

fn menu_selected(session: &Session) -> Option<String> {
    let menu = session.ws.completion_menu()?;
    Some(menu.row(menu.selected()).label.to_string())
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn current_line(session: &Session) -> String {
    let buffer = session.ws.document().buffer();
    buffer
        .line_text(point(&session.ws).line)
        .expect("the cursor is on a line")
        .into_owned()
}

fn lsp_position(line: usize, character: usize) -> Value {
    json!({"line": line, "character": character})
}

fn edit(line: usize, start: usize, end: usize, new_text: &str) -> Value {
    json!({
        "range": {"start": lsp_position(line, start), "end": lsp_position(line, end)},
        "newText": new_text,
    })
}

fn import_item() -> Value {
    json!({
        "label": "strings",
        "kind": 9,
        "additionalTextEdits": [edit(1, 0, 0, "import \"strings\"\n")],
    })
}

#[test]
fn a_trigger_character_requests_completion_after_sending_the_change() {
    let mut session = typing(SOURCE, "fmt");

    let id = session.request(".", COMPLETION);

    let (_, params) = session.requests_of(COMPLETION).remove(0);
    assert_eq!(params["position"], lsp_position(2, 4));
    assert_eq!(
        params["context"],
        json!({"triggerKind": 2, "triggerCharacter": "."})
    );
    let sent = summary(&session.sent);
    let requested = sent.iter().position(|method| method == COMPLETION).unwrap();
    assert_eq!(sent[requested - 1], "textDocument/didChange");

    session.respond(
        id,
        json!({"isIncomplete": false, "items": [
            {"label": "Println", "kind": 3, "detail": "func(a ...any)", "sortText": "b"},
            {"label": "Errorf", "kind": 2, "sortText": "a"},
        ]}),
    );
    assert_eq!(menu_labels(&session), ["Errorf", "Println"]);
    let row = session.ws.completion_menu().unwrap().row(1);
    assert_eq!((row.kind, row.detail), ("fn", Some("func(a ...any)")));
    assert_eq!(session.ws.active_focus(), Focus::Pane(PaneFocus::Editor));
    assert_eq!(session.ws.vim().mode(), VimMode::Insert);
}

#[test]
fn ctrl_space_and_ctrl_n_request_completion_for_the_word_before_the_cursor() {
    for trigger_key in [KeyEvent::ctrl_char(' '), KeyEvent::ctrl_char('n')] {
        let mut session = typing(SOURCE, "pri");

        session.press_key(trigger_key);
        let requests = session.requests_of(COMPLETION);
        assert_eq!(requests.len(), 1, "{trigger_key:?}");
        assert_eq!(requests[0].1["context"], json!({"triggerKind": 1}));
        session.respond(
            requests[0].0,
            json!([{"label": "print"}, {"label": "panic"}]),
        );

        assert_eq!(menu_labels(&session), ["print"]);
        session.press_key(KeyEvent::tab());
        assert_eq!(current_line(&session), "print");
    }
}

#[test]
fn a_server_without_completion_reports_why_nothing_happened() {
    let mut session = Session::ready_with(&[("main.go", SOURCE)], json!({"textDocumentSync": 2}));
    session.keys("Gofmt.");

    session.ctrl(' ');

    assert_eq!(status(&session.ws), "LSP: completion is not supported");
    assert!(session.requests_of(COMPLETION).is_empty());
    assert!(session.ws.completion_menu().is_none());
}

#[test]
fn an_empty_result_is_reported_only_for_manual_completion() {
    let mut session = typing(SOURCE, "fmt");
    let id = session.request(".", COMPLETION);
    session.respond(id, json!(null));
    assert_eq!(status(&session.ws), "");

    let id = trigger(&mut session);
    session.respond(id, json!([]));

    assert_eq!(status(&session.ws), "LSP: no completions");
    assert!(session.ws.completion_menu().is_none());
}

#[test]
fn arrows_and_ctrl_n_p_move_the_selection_and_wrap_around() {
    let mut session = offered("", json!([{"label": "a"}, {"label": "b"}, {"label": "c"}]));
    assert_eq!(menu_selected(&session).as_deref(), Some("a"));

    for (pressed, expected) in [
        (key(KeyCode::Down), "b"),
        (KeyEvent::ctrl_char('n'), "c"),
        (KeyEvent::ctrl_char('n'), "a"),
        (key(KeyCode::Up), "c"),
        (KeyEvent::ctrl_char('p'), "b"),
    ] {
        session.press_key(pressed);
        assert_eq!(menu_selected(&session).as_deref(), Some(expected));
    }

    session.press_key(KeyEvent::enter());
    assert_eq!(current_line(&session), "b");
    assert_eq!(session.requests_of(COMPLETION).len(), 1);
}

#[test]
fn the_preselected_candidate_is_selected_first() {
    let session = offered(
        "",
        json!([{"label": "a"}, {"label": "b", "preselect": true}]),
    );

    assert_eq!(menu_selected(&session).as_deref(), Some("b"));
}

#[test]
fn accepting_replaces_the_word_and_stays_in_insert_mode_in_the_buffer() {
    for accept in [KeyEvent::tab(), KeyEvent::enter()] {
        let mut session = offered("x := Pr", json!([{"label": "Println"}]));

        session.press_key(accept);

        assert_eq!(current_line(&session), "x := Println", "{accept:?}");
        assert_eq!(point(&session.ws).byte_col, 12);
        assert_eq!(session.ws.vim().mode(), VimMode::Insert);
        assert_eq!(session.ws.active_focus(), Focus::Pane(PaneFocus::Editor));
        assert!(session.ws.completion_menu().is_none());
    }
}

#[test]
fn typing_and_backspace_narrow_the_candidates_without_asking_again() {
    let mut session = typing(SOURCE, "fmt");
    let id = session.request(".", COMPLETION);
    session.respond(
        id,
        json!([{"label": "Print"}, {"label": "Println"}, {"label": "Sprintf"}]),
    );

    session.keys("pr");
    assert_eq!(menu_labels(&session), ["Print", "Println"]);
    session.keys("\x08\x08");
    assert_eq!(menu_labels(&session), ["Print", "Println", "Sprintf"]);
    session.keys("s");
    assert_eq!(menu_labels(&session), ["Sprintf"]);
    session.keys("x");
    assert!(session.ws.completion_menu().is_none());
    session.keys("\x08");
    assert!(session.ws.completion_menu().is_none());
    assert_eq!(session.requests_of(COMPLETION).len(), 1);
}

#[test]
fn leaving_the_word_closes_the_popup() {
    for keys in ["(", " ", "\x08", "\n"] {
        let mut session = typing(SOURCE, "fmt");
        let id = session.request(".", COMPLETION);
        session.respond(id, json!([{"label": "Println"}]));

        session.keys(keys);

        assert!(session.ws.completion_menu().is_none(), "{keys:?}");
        assert_eq!(session.requests_of(COMPLETION).len(), 1, "{keys:?}");
    }
}

#[test]
fn pasting_closes_the_popup() {
    let mut session = offered("", json!([{"label": "print"}]));

    session.ws.paste_text("pr");
    session.drive();

    assert!(session.ws.completion_menu().is_none());
}

#[test]
fn an_incomplete_list_is_requested_again_while_typing() {
    let mut session = typing(SOURCE, "fmt");
    let id = session.request(".", COMPLETION);
    session.respond(
        id,
        json!({"isIncomplete": true, "items": [{"label": "Print"}, {"label": "Println"}]}),
    );

    let second = session.request("P", COMPLETION);
    let (_, params) = session.requests_of(COMPLETION).remove(1);
    assert_eq!(params["context"], json!({"triggerKind": 3}));
    assert_eq!(menu_labels(&session), ["Print", "Println"]);

    let third = session.request("r", COMPLETION);
    assert_eq!(canceled(&session), [second]);
    session.respond(second, json!([{"label": "Stale"}]));
    assert_eq!(menu_labels(&session), ["Print", "Println"]);
    session.respond(third, json!([{"label": "Printf"}]));
    assert_eq!(menu_labels(&session), ["Printf"]);
}

#[test]
fn typing_before_the_first_response_asks_again() {
    let mut session = typing(SOURCE, "fmt");
    let first = session.request(".", COMPLETION);

    let second = session.request("P", COMPLETION);

    assert_eq!(canceled(&session), [first]);
    session.respond(second, json!([{"label": "Println"}]));
    assert_eq!(menu_labels(&session), ["Println"]);
}

#[test]
fn a_failed_request_is_reported() {
    let mut session = typing(SOURCE, "fmt");
    let id = session.request(".", COMPLETION);

    session.respond_error(id, "boom");

    assert_eq!(status(&session.ws), "LSP: completion failed: boom");
    assert!(session.ws.completion_menu().is_none());
}

#[test]
fn escape_closes_the_popup_first_and_leaves_insert_mode_second() {
    let mut session = offered("pr", json!([{"label": "print"}]));

    session.press_key(KeyEvent::escape());
    assert!(session.ws.completion_menu().is_none());
    assert_eq!(session.ws.vim().mode(), VimMode::Insert);
    assert_eq!(current_line(&session), "pr");

    session.press_key(KeyEvent::escape());
    assert_eq!(session.ws.vim().mode(), VimMode::Normal);
}

#[test]
fn ime_preedit_cancels_the_pending_request_and_discards_its_response() {
    let mut session = typing(SOURCE, "fmt");
    let id = session.request(".", COMPLETION);

    session.ws.ime_replace_and_mark_text(None, "に", None);
    session.drive();
    assert_eq!(canceled(&session), [id]);

    session.respond(id, json!([{"label": "Println"}]));
    assert!(session.ws.completion_menu().is_none());
}

#[test]
fn ime_preedit_closes_the_popup_and_leaves_every_key_to_the_input_method() {
    let mut session = offered("", json!([{"label": "a"}, {"label": "b"}]));

    session.ws.ime_replace_and_mark_text(None, "に", None);
    assert!(session.ws.completion_menu().is_none());
    for pressed in [
        KeyEvent::tab(),
        KeyEvent::enter(),
        KeyEvent::ctrl_char('n'),
        KeyEvent::ctrl_char('p'),
        key(KeyCode::Up),
        key(KeyCode::Down),
        KeyEvent::escape(),
        KeyEvent::ctrl_char(' '),
    ] {
        assert_eq!(
            session.ws.handle_key(pressed),
            VimOutcome::PassToIme,
            "{pressed:?}"
        );
    }
    session.drive();

    assert_eq!(session.requests_of(COMPLETION).len(), 1);
    assert_eq!(session.ws.vim().mode(), VimMode::Insert);
    assert_eq!(
        session.ws.composition().map(|c| c.text.as_str()),
        Some("に")
    );
}

#[test]
fn snippets_are_inserted_as_plain_text() {
    let mut session = typing(SOURCE, "");
    // 複数行の候補は、次に開く行のインデントに影響するため最後に置く。
    for (snippet, expected, column) in [
        ("foo($1)$0", "foo()", 4),
        ("foo(${1:value}, $2)", "foo(value, )", 11),
        ("${1|pub,priv|} fn", "pub fn", 6),
        ("${1:foo ${2:bar}}!", "foo bar!", 8),
        ("\\$x \\} \\\\ $$0;", "$x } \\ $;", 8),
        (
            "${NAME:sel}-$name-${WORD/(.*)/${1:/upcase}/g};",
            "sel--;",
            6,
        ),
        ("${1:x} = $1", "x = x", 5),
        ("a {\n\t$0\n}", "\t", 1),
    ] {
        let id = trigger(&mut session);
        session.respond(
            id,
            json!([{"label": "snippet", "insertTextFormat": 2, "insertText": snippet}]),
        );
        session.press_key(KeyEvent::tab());

        assert_eq!(current_line(&session), expected, "{snippet:?}");
        assert_eq!(point(&session.ws).byte_col, column, "{snippet:?}");
        session.keys("\x1bo");
    }
}

#[test]
fn the_inserted_text_comes_from_the_text_edit_then_insert_text_then_label() {
    for (item, expected) in [
        (
            json!({"label": "L", "filterText": "x", "insertText": "I",
                "textEdit": edit(2, 0, 1, "E")}),
            "E",
        ),
        (
            json!({"label": "L", "filterText": "x", "insertText": "I"}),
            "I",
        ),
        (json!({"label": "x$1", "insertTextFormat": 2}), "x"),
        (json!({"label": "x", "insertText": "x$1"}), "x$1"),
    ] {
        let mut session = offered("x", json!([item]));

        session.press_key(KeyEvent::tab());

        assert_eq!(current_line(&session), expected);
    }
}

#[test]
fn an_insert_replace_edit_keeps_the_text_after_the_cursor() {
    let range = |start, end| json!({"start": lsp_position(2, start), "end": lsp_position(2, end)});
    for (text_edit, expected) in [
        (
            json!({"newText": "format", "insert": range(0, 3), "replace": range(0, 6)}),
            "formatBar",
        ),
        (edit(2, 0, 6, "format"), "format"),
    ] {
        let mut session = typing(SOURCE, "fooBar");
        session.press_key(KeyEvent::escape());
        session.keys("hhi");
        let id = trigger(&mut session);

        session.respond(
            id,
            json!([{"label": "format", "filterText": "foo", "textEdit": text_edit}]),
        );
        session.press_key(KeyEvent::tab());

        assert_eq!(current_line(&session), expected);
    }
}

#[test]
fn additional_edits_and_the_typed_text_are_undone_by_one_u() {
    for (eol, content) in [("\n", SOURCE), ("\r\n", "package main\r\n\r\n")] {
        let mut session = typing(content, "x := st");
        let before_insert = format!("package main{eol}");
        let id = trigger(&mut session);
        session.respond(id, json!([import_item()]));

        session.press_key(KeyEvent::tab());
        let completed = format!("package main{eol}import \"strings\"{eol}{eol}x := strings");
        assert_eq!(text(&session.ws), completed);
        assert_eq!(point(&session.ws).line, 3);
        assert_eq!(point(&session.ws).byte_col, 12);

        session.keys(".ToUpper\x1bu");
        assert_eq!(text(&session.ws), before_insert);
        session.ctrl('r');
        assert_eq!(text(&session.ws), format!("{completed}.ToUpper"));
    }
}

#[test]
fn additional_edits_follow_the_text_typed_after_the_response() {
    let mut session = typing(SOURCE, "st");
    let id = trigger(&mut session);
    session.respond(
        id,
        json!([{"label": "strings", "additionalTextEdits": [edit(2, 2, 2, ";")]}]),
    );

    session.keys("ri");
    session.press_key(KeyEvent::tab());

    assert_eq!(current_line(&session), "strings;");
}

#[test]
fn invalid_additional_edits_are_all_ignored() {
    let valid = edit(0, 0, 0, "// ");
    for invalid in [
        // 主な置き換えと重なる。
        edit(2, 0, 1, "y"),
        // 開始が終了より後。
        edit(0, 3, 1, "y"),
        // 本文の外。
        edit(9, 0, 0, "y"),
        edit(0, 0, 99, "y"),
        // `u32` に収まらない。
        edit(0, 0, 1 << 33, "y"),
        // 互いに重なる。
        edit(0, 0, 3, "y"),
        // NULを含む内容は、保存すると開き直せない。
        edit(1, 0, 0, "\u{0}"),
    ] {
        let mut session = offered(
            "st",
            json!([{"label": "strings",
                "additionalTextEdits": [valid, edit(0, 1, 2, "z"), invalid]}]),
        );

        session.press_key(KeyEvent::tab());

        assert_eq!(text(&session.ws), "package main\n\nstrings", "{invalid}");
        assert_eq!(
            status(&session.ws),
            "LSP: ignored invalid additional edits",
            "{invalid}"
        );
    }
}

#[test]
fn positions_are_utf16_code_units_and_must_not_split_a_character() {
    let content = "package main\n\nvar s = \"😀é\"\n";
    let typed = "x := \"😀\"; st";
    let main = edit(3, 11, 13, "strings");
    for (additional, expected_line) in [
        (edit(2, 11, 12, "e"), "var s = \"😀e\""),
        // サロゲートペアの途中。
        (edit(2, 10, 12, "e"), "var s = \"😀é\""),
    ] {
        let mut session = typing(content, typed);
        let id = trigger(&mut session);
        session.respond(
            id,
            json!([{"label": "strings", "textEdit": main,
                "additionalTextEdits": [additional]}]),
        );

        session.press_key(KeyEvent::tab());

        assert_eq!(current_line(&session), "x := \"😀\"; strings");
        assert_eq!(
            session.ws.document().buffer().line_text(2).unwrap(),
            expected_line
        );
    }
}

#[test]
fn an_item_whose_range_does_not_cover_the_cursor_is_not_offered() {
    let session = offered(
        "ab",
        json!([
            {"label": "ab-before", "textEdit": edit(2, 0, 1, "x")},
            {"label": "ab-other-line", "textEdit": edit(0, 0, 0, "x")},
            {"label": "ab"},
        ]),
    );

    assert_eq!(menu_labels(&session), ["ab"]);
}

fn resolving(typed: &str) -> (Session, i64) {
    let mut session = Session::ready_with(&[("main.go", SOURCE)], capabilities(true));
    session.keys("Go");
    session.keys(typed);
    let id = trigger(&mut session);
    session.respond(id, json!([{"label": "strings", "data": 7}]));
    let before = session.requests_of(RESOLVE).len();
    session.press_key(KeyEvent::tab());
    let requests = session.requests_of(RESOLVE);
    assert_eq!(requests.len(), before + 1);
    assert_eq!(requests[before].1, json!({"label": "strings", "data": 7}));
    (session, requests[before].0)
}

#[test]
fn accepting_resolves_the_item_to_get_its_additional_edits() {
    let (mut session, id) = resolving("st");
    assert_eq!(current_line(&session), "st");

    session.respond(id, import_item());

    assert_eq!(
        text(&session.ws),
        "package main\nimport \"strings\"\n\nstrings"
    );
    session.keys("\x1bu");
    assert_eq!(text(&session.ws), "package main\n");
}

#[test]
fn an_edit_while_resolving_discards_the_accepted_item() {
    let (mut session, id) = resolving("st");

    session.keys("r");
    assert!(canceled(&session).contains(&id));
    session.respond(id, import_item());

    assert_eq!(text(&session.ws), "package main\n\nstr");
}

#[test]
fn ime_or_leaving_insert_mode_while_resolving_discards_the_accepted_item() {
    for interrupt in [
        (|session: &mut Session| session.ws.ime_replace_and_mark_text(None, "に", None))
            as fn(&mut Session),
        |session| session.press_key(KeyEvent::escape()),
    ] {
        let (mut session, id) = resolving("st");

        // 1回目の `Esc` は候補を閉じるだけで、Insertモードを続ける。
        interrupt(&mut session);
        session.drive();
        session.respond(id, import_item());

        assert!(canceled(&session).contains(&id));
        assert!(!text(&session.ws).contains("strings"));
    }
}

#[test]
fn the_item_is_applied_without_additional_edits_when_resolving_fails() {
    let (mut session, id) = resolving("st");
    session.respond_error(id, "boom");
    assert_eq!(text(&session.ws), "package main\n\nstrings");
    assert_eq!(status(&session.ws), "LSP: completion resolve failed: boom");

    let (mut session, _) = resolving("st");
    session.time_out(session.timeout_slots().len() - 1);
    assert_eq!(text(&session.ws), "package main\n\nstrings");
    assert_eq!(status(&session.ws), "LSP: completion resolve timed out");
}

#[test]
fn dot_repeats_the_completed_text() {
    let mut session = offered("pr", json!([{"label": "println"}]));

    session.press_key(KeyEvent::tab());
    session.keys("()\x1b.");

    assert_eq!(text(&session.ws), "package main\n\nprintln()\nprintln()");
}

#[test]
fn a_stopped_server_closes_the_popup() {
    let mut session = offered("", json!([{"label": "print"}]));

    session.exit();

    assert!(session.ws.completion_menu().is_none());
}

#[test]
fn text_containing_nul_is_never_offered() {
    let session = offered(
        "a",
        json!([
            {"label": "a\u{0}label"},
            {"label": "a-insert", "insertText": "a\u{0}"},
            {"label": "a-edit", "textEdit": edit(2, 0, 1, "a\u{0}")},
            {"label": "a-ok"},
        ]),
    );

    assert_eq!(menu_labels(&session), ["a-ok"]);
}

#[test]
fn resolved_edits_that_cannot_be_written_are_ignored() {
    let half = "a".repeat(40_000);
    for additional in [
        json!([edit(1, 0, 0, "\u{0}\n")]),
        // 合計が上限を超える。
        json!([edit(0, 0, 0, &half), edit(1, 0, 0, &half)]),
    ] {
        let (mut session, id) = resolving("st");

        session.respond(
            id,
            json!({"label": "strings", "additionalTextEdits": additional}),
        );

        assert_eq!(text(&session.ws), "package main\n\nstrings");
        assert_eq!(status(&session.ws), "LSP: ignored invalid additional edits");
    }
}

#[test]
fn additional_edits_over_the_size_limit_are_all_ignored() {
    let half = "a".repeat(40_000);
    let breaks = "\n".repeat(40_000);
    for (content, additional) in [
        // 合計が上限を超える。
        (SOURCE, json!([edit(0, 0, 0, &half), edit(1, 0, 0, &half)])),
        // CRLFに変換すると上限を超える。
        ("package main\r\n\r\n", json!([edit(0, 0, 0, &breaks)])),
    ] {
        let mut session = typing(content, "st");
        let id = trigger(&mut session);
        session.respond(
            id,
            json!([{"label": "strings", "additionalTextEdits": additional}]),
        );

        session.press_key(KeyEvent::tab());

        assert_eq!(text(&session.ws), format!("{content}strings"));
        assert_eq!(status(&session.ws), "LSP: ignored invalid additional edits");
    }
}

#[test]
fn replacing_a_range_away_from_the_cursor_discards_the_candidates() {
    let mut session = typing(SOURCE, "fooBar.baz");
    session.press_key(KeyEvent::escape());
    session.keys("0llli");
    let id = trigger(&mut session);
    session.respond(
        id,
        json!([{"label": "format", "filterText": "foo", "textEdit": edit(2, 0, 6, "format")}]),
    );
    assert_eq!(menu_labels(&session), ["format"]);

    // 入力メソッドが、カーソルより後ろの `Bar` を削除する。
    session.ws.ime_replace_text(Some(17..20), "");
    session.drive();

    assert!(session.ws.completion_menu().is_none());
    session.press_key(KeyEvent::tab());
    assert!(current_line(&session).ends_with(".baz"));
}

#[test]
fn an_empty_incomplete_list_is_asked_again_by_the_next_character() {
    for (typed, items) in [("", json!([])), ("x", json!([{"label": "other"}]))] {
        let mut session = typing(SOURCE, typed);
        let id = trigger(&mut session);
        session.respond(id, json!({"isIncomplete": true, "items": items}));
        assert!(session.ws.completion_menu().is_none());

        let id = session.request("y", COMPLETION);

        let (_, params) = session.requests_of(COMPLETION).remove(1);
        assert_eq!(params["context"], json!({"triggerKind": 3}), "{typed:?}");
        session.respond(id, json!([{"label": format!("{typed}yes")}]));
        assert_eq!(menu_labels(&session), [format!("{typed}yes")]);
    }
}

#[test]
fn a_separator_closes_the_popup_even_when_a_candidate_still_matches() {
    for (label, separator) in [("print(x)", "("), ("print all", " "), ("print;", ";")] {
        let mut session = offered("print", json!([{"label": label}]));

        session.keys(separator);
        assert!(session.ws.completion_menu().is_none(), "{separator:?}");
        session.press_key(KeyEvent::enter());

        assert_eq!(point(&session.ws).line, 3, "{separator:?}");
        assert_eq!(
            session.ws.document().buffer().line_text(2).unwrap(),
            format!("print{separator}")
        );
    }
}

#[test]
fn dot_repeats_the_typing_at_the_place_the_snippet_left_the_cursor() {
    for (typed, expected) in [("x", "foo(x)"), ("xy\x08", "foo(x)"), ("x\x08\x08", "foo)")] {
        let mut session = offered(
            "",
            json!([{"label": "foo", "insertTextFormat": 2, "insertText": "foo($1)$0"}]),
        );

        session.press_key(KeyEvent::tab());
        session.keys(typed);
        session.press_key(KeyEvent::escape());
        session.keys(".");

        assert_eq!(
            text(&session.ws),
            format!("package main\n\n{expected}\n{expected}"),
            "{typed:?}"
        );
    }
}

fn numbered_items(count: usize) -> Vec<Value> {
    (0..count)
        .map(|index| json!({"label": format!("item{index:05}")}))
        .collect()
}

#[test]
fn a_huge_list_is_cut_and_asked_again_while_typing() {
    let mut session = offered("", json!(numbered_items(1_500)));
    assert_eq!(session.ws.completion_menu().unwrap().row_count(), 1_000);

    session.request("i", COMPLETION);

    let (_, params) = session.requests_of(COMPLETION).remove(1);
    assert_eq!(params["context"], json!({"triggerKind": 3}));
}

#[test]
fn candidates_are_cut_only_after_narrowing_to_the_typed_word() {
    let mut items = numbered_items(1_500);
    items.push(json!({"label": "zeta"}));

    let session = offered("z", json!(items));

    assert_eq!(menu_labels(&session), ["zeta"]);
}

#[test]
fn long_labels_and_details_are_shortened_only_on_screen() {
    let label = "a".repeat(10_000);
    let mut session = offered("", json!([{"label": label, "detail": "b".repeat(10_000)}]));

    let row = session.ws.completion_menu().unwrap().row(0);
    assert_eq!(row.label.chars().count(), 256);
    assert_eq!(row.detail.unwrap().chars().count(), 256);
    assert!(row.label.ends_with('…'));
    session.press_key(KeyEvent::tab());
    assert_eq!(current_line(&session), label);
}

#[test]
fn too_large_insertions_are_never_offered() {
    // 展開してから大きくなるスニペット。
    let expanding = format!("${{1:{}}}{}", "a".repeat(1_000), "$1".repeat(100));

    let session = offered(
        "",
        json!([
            {"label": "plain", "insertText": "a".repeat(100_000)},
            {"label": "snippet", "insertTextFormat": 2, "insertText": expanding},
            {"label": "small"},
        ]),
    );

    assert_eq!(menu_labels(&session), ["small"]);
}

#[test]
fn snippets_beyond_the_expansion_limit_are_asked_again_while_typing() {
    let snippet = format!("${{1:{}}}{}", "a".repeat(1_000), "$1".repeat(30));
    let items: Vec<Value> = (0..100)
        .map(|index| {
            json!({"label": format!("item{index:03}"), "insertTextFormat": 2, "insertText": snippet})
        })
        .collect();

    let mut session = offered("", json!(items));
    let count = session.ws.completion_menu().unwrap().row_count();
    assert!((1..100).contains(&count), "{count}");
    session.request("i", COMPLETION);

    let (_, params) = session.requests_of(COMPLETION).remove(1);
    assert_eq!(params["context"], json!({"triggerKind": 3}));
}

#[test]
fn backspacing_past_the_response_discards_the_candidates_until_the_next_one() {
    // `panic` は打った語に一致しないため、受け取ったときに捨てられる。
    let mut session = offered("pr", json!([{"label": "print"}, {"label": "panic"}]));

    let second = session.request("\x08", COMPLETION);
    assert!(session.ws.completion_menu().is_none());
    let third = session.request("a", COMPLETION);

    assert!(session.ws.completion_menu().is_none());
    assert_eq!(canceled(&session), [second]);
    session.respond(third, json!([{"label": "print"}, {"label": "panic"}]));
    assert_eq!(menu_labels(&session), ["panic"]);
}

#[test]
fn dot_repeats_a_completion_that_replaced_text_after_the_cursor() {
    let content = "package main\n\nfooBar\nfooBar\nfooB\ntail";
    let mut session = Session::ready_with(&[("main.go", content)], capabilities(false));
    session.keys("jj0llli");
    let id = trigger(&mut session);
    session.respond(
        id,
        json!([{"label": "format", "filterText": "foo", "insertTextFormat": 2,
            "textEdit": edit(2, 0, 6, "format($1)")}]),
    );
    session.press_key(KeyEvent::tab());
    session.keys("x\x1b");

    session.keys("j0lll.");
    assert_eq!(
        text(&session.ws),
        "package main\n\nformat(x)\nformat(x)\nfooB\ntail"
    );
    session.keys("u");
    assert_eq!(
        text(&session.ws),
        "package main\n\nformat(x)\nfooBar\nfooB\ntail"
    );

    // カーソルより後ろが短い行でも、改行は消さない。
    session.keys("j0lll.");
    assert_eq!(
        text(&session.ws),
        "package main\n\nformat(x)\nfooBar\nformat(x)\ntail"
    );
}

#[test]
fn the_chosen_candidate_stays_selected_among_the_same_labels() {
    // 詳細が違う組と、`data` の一部だけが違う組。`data` の `position` は要求ごとに変わる。
    for (details, ids) in [(["errors", "list"], [1, 1]), (["pkg", "pkg"], [1, 2])] {
        for incomplete in [false, true] {
            let items = |position: u32| {
                let item = |index: usize| {
                    json!({"label": "New", "detail": details[index],
                        "data": {"id": ids[index], "position": position}})
                };
                let mut items = vec![item(0), item(1)];
                // 要求し直した応答では、前に別の候補が増える。
                if position > 0 {
                    items.push(json!({"label": "Nap"}));
                }
                json!({"isIncomplete": incomplete, "items": items})
            };
            let mut session = offered("", items(0));
            session.press_key(key(KeyCode::Down));

            session.keys("N");
            let expected = if incomplete {
                let (id, _) = session.requests_of(COMPLETION).pop().unwrap();
                session.respond(id, items(1));
                2
            } else {
                1
            };

            let menu = session.ws.completion_menu().unwrap();
            assert_eq!(menu.selected(), expected, "{details:?} {incomplete}");
        }
    }
}

#[test]
fn dot_repeat_of_a_completion_does_not_delete_past_the_start_of_the_line() {
    let content = "fooBar\nxBar\nBar";
    let mut session = Session::ready_with(&[("main.go", content)], capabilities(false));
    session.keys("llli");
    let id = trigger(&mut session);
    session.respond(id, json!([{"label": "format", "filterText": "foo"}]));
    session.press_key(KeyEvent::tab());
    session.keys("\x1b");

    // 打った語より、カーソルの前が短い行。
    session.keys("j0l.");
    assert_eq!(text(&session.ws), "formatBar\nformatBar\nBar");
    session.keys("u");
    assert_eq!(text(&session.ws), "formatBar\nxBar\nBar");

    // カーソルが行頭にある行。
    session.keys("j0.");
    assert_eq!(text(&session.ws), "formatBar\nxBar\nformatBar");
}

#[test]
fn an_unchanged_candidate_stays_selected_when_another_one_shares_its_data() {
    // 1件目の `data` は、2件目の `data` を含む。`position` がある場合は、要求し直すと
    // どちらも完全には一致しなくなる。
    for moves in [false, true] {
        let items = |position: u32| {
            let mut with_import = json!({"id": 1, "import": "a"});
            let mut plain = json!({"id": 1});
            if moves {
                with_import["position"] = position.into();
                plain["position"] = position.into();
            }
            json!({"isIncomplete": true, "items": [
                {"label": "New", "data": with_import},
                {"label": "New", "data": plain},
            ]})
        };
        let mut session = offered("", items(0));
        session.press_key(key(KeyCode::Down));

        let id = session.request("N", COMPLETION);
        session.respond(id, items(1));

        let menu = session.ws.completion_menu().unwrap();
        assert_eq!(menu.selected(), 1, "{moves}");
    }
}
