//! 開いている全文書の診断の一覧 `<Space>d`（ADR-0034）の振る舞い。

use std::fs;

use serde_json::{Value, json};

use super::definition_tests::Session;
use super::editing_tests::{TempDir, type_keys};
use super::lifecycle_tests::{point, status, text, titles};
use super::picker_tests::{labels, selected_label, write};
use super::{Focus, Overlay, PaneFocus};
use crate::{
    DiagnosticSeverity, JsonRpcMessage, KeyCode, KeyEvent, LspEvent, WorkspaceEffect,
    WorkspaceEvent, file_uri,
};

use DiagnosticSeverity::{Error, Hint, Information, Warning};

const ERROR: u64 = 1;
const WARNING: u64 = 2;
const INFORMATION: u64 = 3;
const HINT: u64 = 4;

const SOURCE: &str = "package main\n\nfunc main() {\n\thelper(x)\n}\n";

fn diagnostic(line: usize, character: usize, severity: u64, message: &str) -> Value {
    json!({
        "range": {
            "start": {"line": line, "character": character},
            "end": {"line": line, "character": character + 1},
        },
        "severity": severity,
        "message": message,
    })
}

/// `names` のファイルをこの順のタブで開き、最初のタブを表示する。
fn opened(names: &[&str]) -> Session {
    let files: Vec<(&str, &str)> = names.iter().map(|&name| (name, SOURCE)).collect();
    let mut session = Session::ready_with(&files, json!({"textDocumentSync": 2}));
    for name in &names[1..] {
        session.open_file(name);
    }
    session.open_file(names[0]);
    session
}

fn publish_to(session: &mut Session, uri: String, diagnostics: &[Value]) {
    let server = session.server();
    session.event(LspEvent::Message {
        server: server.server,
        generation: server.generation,
        message: JsonRpcMessage::Notification {
            method: "textDocument/publishDiagnostics".to_string(),
            params: Some(json!({"uri": uri, "diagnostics": diagnostics})),
        },
    });
}

fn publish(session: &mut Session, name: &str, diagnostics: &[Value]) {
    let uri = session.uri(name);
    publish_to(session, uri, diagnostics);
}

fn severities(session: &mut Session) -> Vec<DiagnosticSeverity> {
    session
        .ws
        .picker_rows(0..usize::MAX)
        .into_iter()
        .map(|row| row.diagnostic.expect("a diagnostic row").severity)
        .collect()
}

/// 選択中の行と、一覧の件数。
fn counts(session: &Session) -> (Option<usize>, usize, usize) {
    let state = session.ws.picker().expect("the list is open");
    (state.selected, state.matched, state.total)
}

fn enter(session: &mut Session) {
    session.press_key(KeyEvent::enter());
}

fn escape(session: &mut Session) {
    session.press_key(KeyEvent::escape());
}

#[test]
fn diagnostics_of_open_documents_are_ordered_by_severity_then_active_document_path_and_position() {
    let mut session = opened(&["main.go", "util.go", "api.go"]);
    // 2つのペインに表示する文書の診断も、1回だけ並べる。
    session.keys(":vsplit\n");
    publish(
        &mut session,
        "util.go",
        &[
            diagnostic(0, 0, INFORMATION, "i-util"),
            diagnostic(0, 0, ERROR, "e-util"),
        ],
    );
    publish(
        &mut session,
        "api.go",
        &[
            diagnostic(0, 0, HINT, "h-api"),
            diagnostic(0, 0, WARNING, "w-api"),
            diagnostic(0, 0, ERROR, "e-api"),
        ],
    );
    publish(
        &mut session,
        "main.go",
        &[
            diagnostic(0, 0, WARNING, "w-main"),
            diagnostic(3, 5, ERROR, "e-main-column-5"),
            diagnostic(3, 1, ERROR, "e-main-column-1"),
            diagnostic(2, 0, ERROR, "e-main-line-3"),
        ],
    );

    session.keys(" d");

    assert_eq!(session.ws.overlay(), Some(Overlay::DiagnosticsPicker));
    assert_eq!(
        labels(&mut session.ws),
        [
            "main.go:3  e-main-line-3",
            "main.go:4  e-main-column-1",
            "main.go:4  e-main-column-5",
            "api.go:1  e-api",
            "util.go:1  e-util",
            "main.go:1  w-main",
            "api.go:1  w-api",
            "util.go:1  i-util",
            "api.go:1  h-api",
        ]
    );
    assert_eq!(
        severities(&mut session),
        [
            Error,
            Error,
            Error,
            Error,
            Error,
            Warning,
            Warning,
            Information,
            Hint
        ]
    );
    assert_eq!(counts(&session), (Some(0), 9, 9));

    escape(&mut session);
    session.open_file("util.go");
    session.keys(" d");

    assert_eq!(labels(&mut session.ws)[0], "util.go:1  e-util");
}

#[test]
fn rows_show_the_relative_or_absolute_path_and_a_message_on_one_line() {
    let mut session = opened(&["main.go", "sub/dir/deep.go"]);
    let outside = TempDir::new();
    let other = write(&outside, "other.go", SOURCE)
        .canonicalize()
        .expect("canonical path");
    session.ws.open_path(&other, None, None);
    session.drive();
    publish(
        &mut session,
        "main.go",
        &[diagnostic(3, 1, ERROR, "first\n  second   third\tfourth")],
    );
    publish(
        &mut session,
        "sub/dir/deep.go",
        &[diagnostic(0, 0, WARNING, "deep")],
    );
    publish_to(
        &mut session,
        file_uri(&other),
        &[diagnostic(0, 0, HINT, "outside")],
    );
    // 開いていないファイルの診断は並べない。
    write(&session.dir, "closed.go", SOURCE);
    publish(
        &mut session,
        "closed.go",
        &[diagnostic(0, 0, ERROR, "closed")],
    );

    session.keys(" d");

    let outside_row = format!("{}:1  outside", other.display());
    assert_eq!(
        labels(&mut session.ws),
        [
            "main.go:4  first second third fourth",
            "sub/dir/deep.go:1  deep",
            outside_row.as_str(),
        ]
    );
    let location_chars = session.ws.picker_rows(0..1)[0]
        .diagnostic
        .expect("a diagnostic row")
        .location_chars;
    assert_eq!(location_chars, "main.go:4".len());
}

#[test]
fn without_diagnostics_the_list_does_not_open_and_says_so() {
    let mut session = opened(&["main.go"]);

    session.keys(" d");

    assert_eq!(session.ws.overlay(), None);
    assert_eq!(status(&session.ws), "No diagnostics");

    // 解消された後も同じ。
    publish(&mut session, "main.go", &[diagnostic(0, 0, ERROR, "gone")]);
    publish(&mut session, "main.go", &[]);
    session.keys("j d");

    assert_eq!(session.ws.overlay(), None);
    assert_eq!(status(&session.ws), "No diagnostics");
}

#[test]
fn a_save_error_is_kept_when_there_is_no_diagnostic_to_list() {
    let mut session = opened(&["main.go"]);
    fs::write(session.root.join("main.go"), "changed outside\n").expect("write");
    session.keys("x:w\n");
    let error = status(&session.ws).to_string();
    assert!(error.contains("save aborted"), "{error}");

    session.keys(" d");

    assert_eq!(status(&session.ws), error);

    publish(&mut session, "main.go", &[diagnostic(0, 0, ERROR, "found")]);
    session.keys(" d");

    assert_eq!(session.ws.overlay(), Some(Overlay::DiagnosticsPicker));
    assert_eq!(session.ws.status_message(), None);
}

#[test]
fn a_save_error_arriving_in_a_side_view_is_kept_when_there_is_no_diagnostic_to_list() {
    for (open, focus) in [(" e", PaneFocus::FileTree), (" g", PaneFocus::GitChanges)] {
        let mut session = opened(&["main.go"]);
        fs::write(session.root.join("main.go"), "changed outside\n").expect("write");
        type_keys(&mut session.ws, "x:w\n");
        let saving = session.ws.take_effects();
        session.keys(open);
        session.run(saving);
        assert_eq!(session.ws.active_focus(), Focus::Pane(focus), "{open}");
        let error = status(&session.ws).to_string();
        assert!(error.contains("save aborted"), "{open}: {error}");

        session.keys(" d");

        assert_eq!(status(&session.ws), error, "{open}");
    }
}

#[test]
fn paths_written_with_dot_dot_are_listed_by_the_file_they_point_to() {
    let mut session = opened(&["main.go"]);
    let outside = TempDir::new();
    let other = write(&outside, "other.go", SOURCE)
        .canonicalize()
        .expect("canonical path");
    write(&session.dir, "util.go", SOURCE);
    write(&session.dir, "sub/keep.go", SOURCE);
    let directory = outside.0.file_name().expect("a directory name");
    session.keys(&format!(":e ../{}/other.go\n", directory.display()));
    session.keys(":e sub/../util.go\n");
    session.open_file("main.go");
    publish(&mut session, "main.go", &[diagnostic(0, 0, ERROR, "main")]);
    publish(&mut session, "util.go", &[diagnostic(0, 0, ERROR, "util")]);
    publish_to(
        &mut session,
        file_uri(&other),
        &[diagnostic(0, 0, ERROR, "outside")],
    );

    session.keys(" d");

    let outside_row = format!("{}:1  outside", other.display());
    assert_eq!(
        labels(&mut session.ws),
        ["main.go:1  main", outside_row.as_str(), "util.go:1  util"]
    );

    // 作業ディレクトリの表記に `..` があっても、内側のファイルは相対パスにする。
    escape(&mut session);
    let effects = session
        .ws
        .switch_working_directory(session.root.join("sub/.."));
    session.run(effects);
    session.keys(" d");

    assert_eq!(labels(&mut session.ws)[0], "main.go:1  main");
}

#[test]
fn the_query_filters_paths_and_messages_and_keeps_the_severity_order() {
    let mut session = opened(&["main.go", "util.go"]);
    publish(
        &mut session,
        "main.go",
        &[
            diagnostic(0, 0, WARNING, "name"),
            diagnostic(2, 0, ERROR, "cannot use the value as a name"),
        ],
    );
    publish(&mut session, "util.go", &[diagnostic(0, 0, HINT, "unused")]);
    session.keys(" d");

    // 短い候補やよく一致する候補を、重い診断より前に出さない。
    session.keys("name");

    assert_eq!(
        labels(&mut session.ws),
        [
            "main.go:3  cannot use the value as a name",
            "main.go:1  name"
        ]
    );
    let row = session.ws.picker_rows(0..2).remove(1);
    let highlighted: String = row
        .highlights
        .iter()
        .filter_map(|&position| row.label.chars().nth(position))
        .collect();
    assert_eq!(highlighted, "name");

    session.keys("\x08\x08\x08\x08util unused");

    assert_eq!(labels(&mut session.ws), ["util.go:1  unused"]);

    session.keys("zzz");

    assert_eq!(counts(&session), (None, 0, 3));
    enter(&mut session);
    assert_eq!(session.ws.overlay(), Some(Overlay::DiagnosticsPicker));
}

#[test]
fn enter_moves_to_the_diagnostic_and_the_jump_can_be_undone() {
    let mut session = opened(&["main.go", "util.go"]);
    publish(
        &mut session,
        "util.go",
        &[diagnostic(3, 1, ERROR, "undefined: helper")],
    );
    session.keys(" d");

    enter(&mut session);

    assert_eq!(session.ws.overlay(), None);
    assert_eq!(session.at(), ("util.go".to_string(), 3, 1));
    assert_eq!(titles(&session.ws), ["main.go", "util.go"]);
    session.ctrl('o');
    assert_eq!(session.at(), ("main.go".to_string(), 0, 0));
    session.ctrl('i');
    assert_eq!(session.at(), ("util.go".to_string(), 3, 1));
}

#[test]
fn a_document_shown_only_in_another_pane_is_shown_in_the_active_pane() {
    let mut session = opened(&["main.go"]);
    publish(&mut session, "main.go", &[diagnostic(3, 1, ERROR, "here")]);
    write(&session.dir, "util.go", SOURCE);
    session.keys(":vsplit util.go\n");
    let pane = session.ws.active_pane();
    assert_eq!(titles(&session.ws), ["util.go"]);

    session.keys(" d");
    enter(&mut session);

    assert_eq!(session.ws.active_pane(), pane);
    assert_eq!(titles(&session.ws), ["util.go", "main.go"]);
    assert_eq!(session.at(), ("main.go".to_string(), 3, 1));
}

#[test]
fn a_position_past_the_end_of_a_line_lands_on_its_last_character() {
    let mut session = opened(&["main.go"]);
    publish(&mut session, "main.go", &[diagnostic(3, 99, ERROR, "eol")]);

    session.keys(" d");
    enter(&mut session);

    let cursor = point(&session.ws);
    assert_eq!((cursor.line, cursor.byte_col), (3, "\thelper(x".len()));
}

#[test]
fn only_the_first_two_thousand_in_list_order_are_kept() {
    let mut session = opened(&["main.go", "util.go"]);
    let hints: Vec<Value> = (0..1_999)
        .map(|n| diagnostic(0, 0, HINT, &format!("hint {n}")))
        .collect();
    publish(&mut session, "main.go", &hints);
    publish(&mut session, "util.go", &[diagnostic(0, 0, ERROR, "error")]);
    session.keys(" d");

    assert_eq!(counts(&session), (Some(0), 2_000, 2_000));
    assert!(!session.ws.picker().expect("open").truncated);

    publish(
        &mut session,
        "util.go",
        &[
            diagnostic(0, 0, ERROR, "error"),
            diagnostic(1, 0, ERROR, "another error"),
        ],
    );

    // 後ろの文書の重い診断を残し、末尾の軽い診断を除く。
    assert_eq!(counts(&session), (Some(0), 2_000, 2_000));
    assert!(session.ws.picker().expect("open").truncated);
    assert_eq!(
        session.ws.picker_rows(0..3)[1].label,
        "util.go:2  another error"
    );
    assert_eq!(
        session.ws.picker_rows(1_999..2_000)[0].label,
        "main.go:1  hint 1997"
    );
}

#[test]
fn new_diagnostics_rebuild_the_list_keeping_the_query_and_the_selected_diagnostic() {
    let mut session = opened(&["main.go"]);
    let kept = diagnostic(3, 1, ERROR, "broken call");
    publish(
        &mut session,
        "main.go",
        &[diagnostic(2, 0, ERROR, "broken signature"), kept.clone()],
    );
    session.keys(" dbroken");
    session.ctrl('j');
    assert_eq!(selected_label(&mut session.ws), "main.go:4  broken call");

    publish(
        &mut session,
        "main.go",
        &[
            diagnostic(0, 0, ERROR, "broken package"),
            diagnostic(2, 0, ERROR, "broken signature"),
            kept.clone(),
            diagnostic(3, 2, ERROR, "unrelated"),
        ],
    );

    assert_eq!(session.ws.picker().expect("open").query, "broken");
    assert_eq!(counts(&session), (Some(2), 3, 4));
    assert_eq!(selected_label(&mut session.ws), "main.go:4  broken call");

    // 選んでいた診断がなくなれば、一覧の同じ順番に収まる候補を選ぶ。
    publish(
        &mut session,
        "main.go",
        &[
            diagnostic(0, 0, ERROR, "broken package"),
            diagnostic(2, 0, ERROR, "broken signature"),
        ],
    );

    assert_eq!(counts(&session), (Some(1), 2, 2));
}

#[test]
fn the_list_stays_open_with_composing_text_when_every_diagnostic_is_resolved() {
    let mut session = opened(&["main.go"]);
    publish(&mut session, "main.go", &[diagnostic(0, 0, ERROR, "error")]);
    session.keys(" der");
    session.ws.update_composition("ろ", 0..3);

    publish(&mut session, "main.go", &[]);

    assert_eq!(session.ws.overlay(), Some(Overlay::DiagnosticsPicker));
    assert_eq!(counts(&session), (None, 0, 0));
    let state = session.ws.picker().expect("open");
    assert_eq!((state.query.as_str(), state.preedit), ("erろ", Some(2..5)));

    publish(&mut session, "main.go", &[diagnostic(0, 0, ERROR, "error")]);

    assert_eq!(counts(&session), (Some(0), 1, 1));
}

#[test]
fn a_stopped_server_removes_its_diagnostics_from_the_open_list() {
    let mut session = opened(&["main.go"]);
    publish(&mut session, "main.go", &[diagnostic(0, 0, ERROR, "error")]);
    session.keys(" d");

    session.exit();

    assert_eq!(counts(&session), (None, 0, 0));
}

#[test]
fn reloading_a_changed_file_removes_its_diagnostics_from_the_open_list() {
    let mut session = opened(&["main.go", "util.go"]);
    publish(&mut session, "main.go", &[diagnostic(0, 0, ERROR, "main")]);
    publish(&mut session, "util.go", &[diagnostic(0, 0, ERROR, "util")]);
    session.keys(" d");

    fs::write(session.root.join("util.go"), "package other\n").expect("write");
    session.ws.check_external_changes();
    session.drive();

    assert_eq!(labels(&mut session.ws), ["main.go:1  main"]);
}

#[test]
fn an_edit_behind_the_list_updates_the_line_numbers() {
    let mut session = opened(&["main.go"]);
    publish(&mut session, "main.go", &[diagnostic(3, 1, ERROR, "error")]);
    type_keys(&mut session.ws, ":fmt\n");
    let format = session
        .ws
        .take_effects()
        .into_iter()
        .find_map(|effect| match effect {
            WorkspaceEffect::FormatDocument {
                request,
                document,
                revision,
                ..
            } => Some((request, document, revision)),
            _ => None,
        })
        .expect("a format request");
    session.keys(" d");

    let (request, document, revision) = format;
    session.ws.handle_event(WorkspaceEvent::DocumentFormatted {
        request,
        document,
        revision,
        result: Ok(format!("// formatted\n{SOURCE}")),
    });
    session.drive();

    assert_eq!(labels(&mut session.ws), ["main.go:5  error"]);
}

/// `util.go` の保存して閉じる操作を、保存を終える前で止めて一覧を開く。
fn listing_while_util_is_closing() -> (Session, Vec<WorkspaceEffect>) {
    let mut session = opened(&["main.go", "util.go"]);
    publish(&mut session, "util.go", &[diagnostic(0, 0, ERROR, "util")]);
    publish(&mut session, "main.go", &[diagnostic(0, 0, HINT, "main")]);
    session.open_file("util.go");
    type_keys(&mut session.ws, ":wq\n");
    let saving = session.ws.take_effects();
    session.keys(" d");
    assert_eq!(counts(&session), (Some(0), 2, 2));
    (session, saving)
}

#[test]
fn closing_a_document_removes_its_diagnostics_from_the_open_list() {
    let (mut session, saving) = listing_while_util_is_closing();

    session.run(saving);

    assert_eq!(titles(&session.ws), ["main.go"]);
    assert_eq!(labels(&mut session.ws), ["main.go:1  main"]);
}

#[test]
fn accepting_a_diagnostic_of_a_closed_document_only_closes_the_list() {
    let (mut session, saving) = listing_while_util_is_closing();
    // 閉じたことを一覧へ反映する前に、確定する。
    for effect in saving {
        if let Some(event) = effect.run() {
            session.ws.handle_event(event);
        }
    }
    assert_eq!(titles(&session.ws), ["main.go"]);
    let cursor = session.ws.view().selection();

    session.ws.handle_key(KeyEvent::enter());

    assert_eq!(session.ws.overlay(), None);
    assert_eq!(titles(&session.ws), ["main.go"]);
    assert_eq!(session.ws.view().selection(), cursor);
    assert_eq!(text(&session.ws), SOURCE.trim_end());
}

#[test]
fn the_list_opens_from_the_file_tree_and_the_git_view_and_enter_returns_to_the_text() {
    for (open, focus) in [(" e", PaneFocus::FileTree), (" g", PaneFocus::GitChanges)] {
        let mut session = opened(&["main.go"]);
        publish(&mut session, "main.go", &[diagnostic(3, 1, ERROR, "error")]);
        session.keys(open);
        assert_eq!(session.ws.active_focus(), Focus::Pane(focus), "{open}");

        session.keys(" d");

        assert_eq!(
            session.ws.overlay(),
            Some(Overlay::DiagnosticsPicker),
            "{open}"
        );
        enter(&mut session);
        assert_eq!(
            session.ws.active_focus(),
            Focus::Pane(PaneFocus::Editor),
            "{open}"
        );
        assert_eq!(session.at(), ("main.go".to_string(), 3, 1), "{open}");
    }
}

#[test]
fn switching_the_working_directory_closes_the_list() {
    let mut session = opened(&["main.go"]);
    publish(&mut session, "main.go", &[diagnostic(0, 0, ERROR, "error")]);
    session.keys(" d");
    let next = TempDir::new();

    let effects = session.ws.switch_working_directory(next.0.clone());
    session.run(effects);

    assert_eq!(session.ws.overlay(), None);
}

#[test]
fn arrow_keys_move_through_the_diagnostics() {
    let mut session = opened(&["main.go"]);
    publish(
        &mut session,
        "main.go",
        &[
            diagnostic(0, 0, ERROR, "first"),
            diagnostic(1, 0, ERROR, "second"),
        ],
    );
    session.keys(" d");

    session.press_key(KeyEvent::new(KeyCode::Down, Default::default()));

    assert_eq!(selected_label(&mut session.ws), "main.go:2  second");
    session.ctrl('k');
    assert_eq!(selected_label(&mut session.ws), "main.go:1  first");
}
