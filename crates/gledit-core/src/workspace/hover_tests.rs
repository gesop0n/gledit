//! ホバー `K` と、本文のフォーカスを保つ読み取り専用ポップアップ（ADR-0032）の振る舞い。

use serde_json::{Value, json};

use super::definition_tests::{
    CALL_BYTE, CALL_UTF16, DEFINITION_BYTE, DEFINITION_UTF16, MAIN, Session, main_go,
};
use super::editing_tests::type_keys;
use super::lifecycle_tests::{status, text, titles};
use super::lsp_tests::summary;
use super::picker_tests::write;
use super::{Focus, PaneFocus, PopupKind};
use crate::{BackgroundKind, KeyEvent, PopupLine, PopupLineKind, VimMode, VimOutcome};

const HOVER: &str = "textDocument/hover";

type Action = fn(&mut Session);

/// [`MAIN`] の `helper` の呼び出しにカーソルを置き、ホバーに対応するサーバーを用意する。
fn at_call() -> Session {
    let mut session = Session::ready_with(
        &[("main.go", MAIN), ("other.go", "package main\n")],
        json!({"textDocumentSync": 2, "hoverProvider": true}),
    );
    session.keys("3jfh");
    session
}

fn plaintext(value: &str) -> Value {
    json!({"contents": {"kind": "plaintext", "value": value}})
}

#[track_caller]
fn hover(session: &mut Session, result: Value) {
    let id = session.request("K", HOVER);
    session.respond(id, result);
}

fn showing_hover() -> Session {
    let mut session = at_call();
    hover(&mut session, plaintext("func helper()"));
    assert!(session.ws.popup().is_some());
    session
}

#[track_caller]
fn popup_lines(session: &Session) -> Vec<String> {
    let popup = session.ws.popup().expect("a popup");
    popup.lines.iter().map(|line| line.text.clone()).collect()
}

fn search_highlights(session: &Session) -> Vec<usize> {
    let line_count = session.ws.document().buffer().line_count();
    session
        .ws
        .visible_lines(0..line_count)
        .into_iter()
        .filter(|line| {
            line.bg_highlights.iter().any(|highlight| {
                matches!(
                    highlight.kind,
                    BackgroundKind::SearchMatch | BackgroundKind::ActiveSearchMatch
                )
            })
        })
        .map(|line| line.line_index)
        .collect()
}

#[test]
fn k_sends_pending_changes_then_shows_the_hover_at_the_utf16_cursor() {
    let mut session = at_call();
    session.keys("A // x\x1b0fh");
    session.sent.clear();

    let id = session.request("K", HOVER);

    assert_eq!(summary(&session.sent), ["textDocument/didChange", HOVER]);
    assert_eq!(
        session.requests_of(HOVER)[0].1,
        json!({
            "textDocument": {"uri": session.uri("main.go")},
            "position": {"line": 3, "character": CALL_UTF16},
        })
    );
    assert_eq!(session.ws.popup(), None);

    session.respond(id, plaintext("func helper()"));

    let popup = session.ws.popup().expect("a popup");
    assert_eq!(popup.kind, PopupKind::Hover);
    assert_eq!(popup.anchor, session.ws.view().selection().head);
    assert_eq!(
        popup.lines,
        [PopupLine {
            kind: PopupLineKind::Body,
            text: "func helper()".to_string(),
            warning: None,
        }]
    );
    assert_eq!(popup.truncated_lines, 0);
}

#[test]
fn hover_is_requested_only_in_normal_mode_from_a_server_that_provides_it() {
    let mut unsupported = Session::ready_with(
        &[("main.go", MAIN)],
        json!({"definitionProvider": true, "hoverProvider": false}),
    );
    unsupported.keys("K");
    assert_eq!(status(&unsupported.ws), "LSP: hover is not supported");
    assert!(unsupported.requests_of(HOVER).is_empty());

    let mut session = at_call();
    session.keys("dK");
    session.keys("vK\x1b");
    assert!(session.requests_of(HOVER).is_empty());
    assert_eq!(text(&session.ws), MAIN.trim_end_matches('\n'));
}

#[test]
fn every_content_form_becomes_plain_lines_without_code_fences() {
    let forms: [(Value, &[&str]); 6] = [
        (
            json!({"kind": "markdown", "value": "```go\r\nfunc helper()\r\n```\r\n\r\n\r\n\r\n\
                helper does nothing.\r\n\tIndented.  \r\n"}),
            &["func helper()", "", "helper does nothing.", "    Indented."],
        ),
        (
            json!({"kind": "plaintext", "value": "\n\nfunc helper()\rhelper does nothing.\n\n"}),
            &["func helper()", "helper does nothing."],
        ),
        (json!("helper"), &["helper"]),
        (
            json!({"language": "go", "value": "func helper()"}),
            &["func helper()"],
        ),
        (
            json!([
                {"language": "go", "value": "func helper()"},
                "",
                "  ~~~\nexample\n  ~~~",
                "````md\nnested\n````",
            ]),
            &["func helper()", "", "example", "", "nested"],
        ),
        // 行内のコードは、コードブロックの区切りではない。
        (
            json!("```helper``` is a function"),
            &["```helper``` is a function"],
        ),
    ];
    for (contents, expected) in forms {
        let mut session = at_call();

        hover(&mut session, json!({"contents": contents.clone()}));

        assert_eq!(popup_lines(&session), expected, "{contents}");
    }
}

#[test]
fn an_empty_hover_is_reported_without_a_popup() {
    for result in [
        Value::Null,
        json!({"contents": ""}),
        json!({"contents": []}),
        json!({"contents": {"language": "go", "value": ""}}),
        json!({"contents": {"kind": "markdown", "value": "```go\n\n```\n  \n"}}),
    ] {
        let mut session = at_call();

        hover(&mut session, result.clone());

        assert_eq!(status(&session.ws), "No hover information", "{result}");
        assert_eq!(session.ws.popup(), None, "{result}");
    }
}

#[test]
fn a_hover_reply_keeps_a_save_failure_on_screen() {
    for result in [Value::Null, plaintext("func helper()")] {
        let mut session = at_call();
        let id = session.request("K", HOVER);
        // 外部で変更されたファイルの保存は失敗する。
        write(&session.dir, "main.go", "changed\n");
        session.ws.save(false);
        session.drive();
        let failure = status(&session.ws).to_string();
        assert!(failure.contains(":w!"), "{failure}");

        session.respond(id, result.clone());

        assert_eq!(status(&session.ws), failure, "{result}");
        assert_eq!(session.ws.popup().is_some(), !result.is_null(), "{result}");
    }
}

#[test]
fn long_lines_wrap_within_72_columns_without_splitting_graphemes() {
    let cases = [
        ("a".repeat(72), vec!["a".repeat(72)]),
        ("a".repeat(73), vec!["a".repeat(72), "a".into()]),
        // 全角は2列を占め、残りが1列なら次の行へ送る。
        ("a".repeat(71) + "日本", vec!["a".repeat(71), "日本".into()]),
        ("あ".repeat(40), vec!["あ".repeat(36), "あ".repeat(4)]),
        // タブは、文書のタブ幅の位置まで展開する。
        (
            "\t".to_string() + &"x".repeat(70),
            vec!["    ".to_string() + &"x".repeat(68), "xx".into()],
        ),
        // 結合文字と、複数のコードポイントでできた絵文字は分けない。
        (
            "a".repeat(71) + "e\u{301}👨\u{200d}👩\u{200d}👧",
            vec!["a".repeat(71) + "e\u{301}", "👨\u{200d}👩\u{200d}👧".into()],
        ),
    ];
    for (line, expected) in cases {
        let mut session = at_call();

        hover(&mut session, plaintext(&line));

        assert_eq!(popup_lines(&session), expected, "{line:?}");
    }
}

#[test]
fn markdown_list_items_in_a_hover_stay_body_text() {
    let mut session = at_call();
    let long_item = format!("- {}", "a".repeat(80));

    hover(
        &mut session,
        json!({"contents": {"kind": "markdown", "value": format!("Options:\n\n- first\n{long_item}")}}),
    );

    assert_eq!(
        popup_lines(&session),
        [
            "Options:".to_string(),
            String::new(),
            "- first".to_string(),
            format!("- {}", "a".repeat(70)),
            "a".repeat(10),
        ]
    );
    let popup = session.ws.popup().expect("a popup");
    assert!(
        popup
            .lines
            .iter()
            .all(|line| line.kind == PopupLineKind::Body && line.warning.is_none()),
        "{:?}",
        popup.lines
    );
}

#[test]
fn a_hover_over_16_lines_keeps_15_and_counts_the_rest() {
    let numbered = |count: usize| (1..=count).map(|n| n.to_string()).collect::<Vec<_>>();
    for (count, hidden) in [(16, 0), (17, 2), (40, 25)] {
        let mut session = at_call();

        hover(&mut session, plaintext(&numbered(count).join("\n")));

        let mut expected = numbered(count);
        if hidden > 0 {
            expected.truncate(15);
            expected.push(format!("… ({hidden} more lines)"));
        }
        assert_eq!(popup_lines(&session), expected, "{count}");
        let popup = session.ws.popup().expect("a popup");
        assert_eq!(popup.truncated_lines, hidden, "{count}");
        let omitted = popup
            .lines
            .iter()
            .filter(|line| line.kind == PopupLineKind::Omission)
            .count();
        assert_eq!(omitted, usize::from(hidden > 0), "{count}");
    }

    // 折り返した行も、1行ずつ数える。
    let mut session = at_call();
    hover(&mut session, plaintext(&"a".repeat(72 * 20)));
    assert_eq!(popup_lines(&session)[15], "… (5 more lines)");
}

#[test]
fn a_popup_leaves_focus_and_text_input_with_the_document() {
    let session = showing_hover();

    assert_eq!(session.ws.active_focus(), Focus::Pane(PaneFocus::Editor));
    assert!(!session.ws.accepts_text_input());
    assert_eq!(session.ws.vim().mode(), VimMode::Normal);
    assert_eq!(session.at(), main_go(3, CALL_BYTE));
}

#[test]
fn escape_closes_only_the_popup_and_the_next_escape_clears_the_search_highlight() {
    let mut session = at_call();
    session.keys("/helper\n");
    hover(&mut session, plaintext("func helper()"));
    let highlighted = search_highlights(&session);
    assert_eq!(highlighted, [3, 5]);

    let outcome = session.ws.handle_key(KeyEvent::escape());

    assert_eq!(outcome, VimOutcome::Consumed);
    assert_eq!(session.ws.popup(), None);
    assert_eq!(search_highlights(&session), highlighted);

    session.keys("\x1b");
    assert!(search_highlights(&session).is_empty());
}

#[test]
fn a_key_closes_the_popup_and_still_does_its_own_operation() {
    let mut session = showing_hover();
    session.keys("j");
    assert_eq!(session.ws.popup(), None);
    assert_eq!(session.at().1, 4);

    let mut session = showing_hover();
    session.keys("dd");
    assert_eq!(session.ws.popup(), None);
    assert!(!text(&session.ws).contains("func main"));

    let mut session = showing_hover();
    session.keys("iz");
    assert_eq!(session.ws.popup(), None);
    assert!(text(&session.ws).contains("zhelper()"));

    let mut session = showing_hover();
    hover(&mut session, plaintext("again"));
    assert_eq!(popup_lines(&session), ["again"]);
}

#[test]
fn a_key_that_changes_nothing_on_screen_still_closes_the_popup() {
    // 入力の途中、モードの切り替え、再要求、未対応のキー。
    for key in ["y", "3", ":", "/", "v", "V", "K", "z"] {
        let mut session = showing_hover();

        type_keys(&mut session.ws, key);

        assert_eq!(session.ws.popup(), None, "{key}");
    }

    // 先頭の行で上へ移る操作は、カーソルを動かせない。
    let mut session = at_call();
    session.keys("gg");
    hover(&mut session, plaintext("package main"));
    session.keys("k");
    assert_eq!(session.ws.popup(), None);
}

#[test]
fn switching_the_view_or_opening_another_screen_closes_the_popup() {
    let keys: [(&str, Action); 9] = [
        ("next tab", |s| s.keys("gt")),
        ("split pane", |s| {
            s.ctrl('w');
            s.keys("v");
        }),
        ("file picker key", |s| s.keys(" f")),
        ("buffer picker key", |s| s.keys(" b")),
        ("grep picker key", |s| s.keys(" /")),
        ("git view", |s| s.keys(" g")),
        ("file tree", |s| s.keys(" e")),
        ("search", |s| s.keys("/h")),
        ("insert", |s| s.keys("i")),
    ];
    // キー以外の操作と、非同期に届く結果。
    let others: [(&str, Action); 11] = [
        ("vertical scroll", |s| {
            let view = s.ws.active_view_id();
            s.ws.scroll_view_by_lines(view, 1);
        }),
        ("horizontal scroll", |s| {
            let view = s.ws.active_view_id();
            s.ws.scroll_view_by_columns(view, 1, 10, 10);
        }),
        ("file tree scroll", |s| s.ws.scroll_file_tree_by(1, 0.0)),
        ("file picker", |s| s.ws.open_file_picker()),
        ("buffer picker", |s| s.ws.open_buffer_picker()),
        ("activated tab", |s| {
            let other = s.ws.tabs()[1];
            s.ws.activate_view(other);
        }),
        ("opened file", |s| s.open_file("other.go")),
        ("working directory", |s| {
            let effects = s.ws.switch_working_directory(s.root.clone());
            s.run(effects);
        }),
        ("reload after an external change", |s| {
            write(&s.dir, "main.go", "package main\n");
            s.ws.check_external_changes();
        }),
        ("server exit", |s| s.exit()),
        ("server shutdown", |s| {
            s.ws.shutdown_language_servers();
        }),
    ];
    for (name, action) in keys.into_iter().chain(others) {
        let mut session = Session::ready_with(
            &[("main.go", MAIN), ("other.go", "package main\n")],
            json!({"textDocumentSync": 2, "hoverProvider": true}),
        );
        session.open_file("other.go");
        session.keys("gT3jfh");
        assert_eq!(titles(&session.ws), ["main.go", "other.go"]);
        hover(&mut session, plaintext("func helper()"));
        assert!(session.ws.popup().is_some(), "{name}");

        action(&mut session);
        session.drive();

        assert_eq!(session.ws.popup(), None, "{name}");
    }
}

#[test]
fn closing_another_pane_after_its_save_closes_the_popup() {
    let mut session = at_call();
    session.ctrl('w');
    session.keys("v:e other.go\n");
    // 後から保存で閉じるペインは、タブを1つだけにする。
    session.keys("gT:bd\n");
    session.keys("ix\x1b");
    // 保存を終える前に、元のペインへ移ってホバーを表示する。
    type_keys(&mut session.ws, ":wq\n");
    let save = session.ws.take_effects();
    session.ctrl('w');
    session.keys("w");
    assert_eq!(session.at(), main_go(3, CALL_BYTE));
    hover(&mut session, plaintext("func helper()"));

    session.run(save);

    assert_eq!(session.ws.pane_tree().panes().len(), 1);
    assert_eq!(session.ws.popup(), None);
}

#[test]
fn the_caller_can_dismiss_the_popup() {
    let mut session = showing_hover();

    session.ws.dismiss_popup();

    assert_eq!(session.ws.popup(), None);
}

#[test]
fn a_hover_reply_is_discarded_after_moving_editing_searching_or_timing_out() {
    let actions: [(&str, Action); 5] = [
        ("cursor move", |s| s.keys("l")),
        ("move and return", |s| s.keys("lh")),
        ("edit", |s| s.keys("x")),
        ("search", |s| s.keys("*")),
        ("tab and back", |s| s.keys("gtgT")),
    ];
    for (name, action) in actions {
        let mut session = at_call();
        session.open_file("other.go");
        session.keys("gT");
        let id = session.request("K", HOVER);

        action(&mut session);
        session.respond(id, plaintext("func helper()"));

        assert_eq!(session.ws.popup(), None, "{name}");
    }

    let mut session = at_call();
    let id = session.request("K", HOVER);
    session.time_out(0);
    assert_eq!(status(&session.ws), "LSP: hover timed out");
    session.respond(id, plaintext("func helper()"));
    assert_eq!(session.ws.popup(), None);
}

fn dismissals() -> [(&'static str, Action); 4] {
    [
        ("vertical scroll", |s| {
            let view = s.ws.active_view_id();
            s.ws.scroll_view_by_lines(view, 1);
        }),
        ("horizontal scroll", |s| {
            let view = s.ws.active_view_id();
            s.ws.scroll_view_by_columns(view, 1, 10, 10);
        }),
        ("file tree scroll", |s| s.ws.scroll_file_tree_by(1, 0.0)),
        ("dismiss", |s| s.ws.dismiss_popup()),
    ]
}

#[test]
fn a_hover_reply_is_discarded_after_scrolling_or_dismissing() {
    for (name, action) in dismissals() {
        let mut session = at_call();
        let id = session.request("K", HOVER);

        action(&mut session);
        session.drive();
        session.respond(id, plaintext("func helper()"));

        assert_eq!(session.ws.popup(), None, "{name}");
        session.time_out(0);
        assert_eq!(status(&session.ws), "", "{name}");
    }
}

#[test]
fn scrolling_or_dismissing_keeps_waiting_for_a_definition() {
    for (name, action) in dismissals() {
        let mut session = Session::ready_with(
            &[("main.go", MAIN)],
            json!({"textDocumentSync": 2, "definitionProvider": true}),
        );
        session.keys("3jfh");
        let id = session.request("gd", "textDocument/definition");

        action(&mut session);
        session.drive();
        session.respond(id, session.location("main.go", 5, DEFINITION_UTF16));

        assert_eq!(session.at(), main_go(5, DEFINITION_BYTE), "{name}");
    }
}
