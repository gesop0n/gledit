//! `:s` / `:%s` の確認、一括適用、古い結果の破棄（ADR-0038）の振る舞い。

use std::fs;
use std::ops::Range;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::json;

use super::editing_tests::{TempDir, open, press, run_effects, type_keys};
use super::lifecycle_tests::{deliver, open_all, perform, status, text, titles};
use super::lsp_sync_tests::{Server, Session, incremental};
use super::search_tests::{active, cursor, matches};
use super::{Focus, PaneFocus, SubstitutePrompt, Workspace};
use crate::substitute::SUBSTITUTE_MATCH_LIMIT;
use crate::{
    BackgroundKind, ByteOffset, JsonRpcMessage, KeyCode, KeyEvent, KeyModifiers, REGEX_LINE_LIMIT,
    SUBSTITUTE_EXPANSION_LIMIT, TextStyleKind, TokenKind, ViewId, VimMode, VimOutcome,
    WorkspaceEffect,
};

const EDITOR: Focus = Focus::Pane(PaneFocus::Editor);
const UP: KeyEvent = KeyEvent::new(KeyCode::Up, KeyModifiers::NONE);
const DOWN: KeyEvent = KeyEvent::new(KeyCode::Down, KeyModifiers::NONE);

fn session(text: &str) -> Workspace {
    Workspace::from_text(text)
}

/// `command` を実行して、照合の要求を保留したまま返す。
fn request_matches(ws: &mut Workspace, command: &str) -> Vec<WorkspaceEffect> {
    type_keys(ws, command);
    ws.take_effects()
}

fn cancel_flag(effects: &[WorkspaceEffect]) -> Arc<AtomicBool> {
    effects
        .iter()
        .find_map(|effect| match effect {
            WorkspaceEffect::FindSubstituteMatches { cancel, .. } => Some(cancel.clone()),
            _ => None,
        })
        .expect("a search for the matches")
}

#[track_caller]
fn assert_not_confirming(ws: &Workspace) {
    assert_eq!(ws.substitute_prompt(), None);
    assert_ne!(ws.active_focus(), Focus::ConfirmSubstitute);
    assert!(matches(ws).is_empty());
    assert!(active(ws).is_empty());
}

#[track_caller]
fn assert_nothing_to_undo(ws: &mut Workspace) {
    assert!(!ws.document().is_dirty());
    press(ws, "u");
    assert_eq!(status(ws), "Already at oldest change");
}

#[test]
fn a_substitution_replaces_the_matches_in_its_range_and_one_undo_restores_them() {
    for (before, keys, after, message, head) in [
        (
            "aa aa\nb\naa",
            ":%s/aa/xyz/g\n",
            "xyz xyz\nb\nxyz",
            "3 substitutions on 2 lines",
            (2, 0),
        ),
        (
            "aa aa\nb\naa",
            ":%s/aa/xyz\n",
            "xyz aa\nb\nxyz",
            "2 substitutions on 2 lines",
            (2, 0),
        ),
        (
            "a a\na a",
            "j:s/a/b/g\n",
            "a a\nb b",
            "2 substitutions on 1 line",
            (1, 2),
        ),
        (
            "a\na\na\na",
            ":2,3s/a/b\n",
            "a\nb\nb\na",
            "2 substitutions on 2 lines",
            (2, 0),
        ),
        (
            "ab ab ab",
            ":s/ab/long/g\n",
            "long long long",
            "3 substitutions on 1 line",
            (0, 10),
        ),
        // 削除した位置が行末を超えると、最後の文字へ移る。
        (
            "ab ab ab",
            ":s/ab//g\n",
            "  ",
            "3 substitutions on 1 line",
            (0, 1),
        ),
        (
            "日本 日本",
            ":s/日本/にほん/g\n",
            "にほん にほん",
            "2 substitutions on 1 line",
            (0, 10),
        ),
        (
            "cat",
            ":s/cat/dog\n",
            "dog",
            "1 substitution on 1 line",
            (0, 0),
        ),
    ] {
        let mut ws = session(before);

        press(&mut ws, keys);

        assert_eq!(text(&ws), after, "{keys:?}");
        assert_eq!(status(&ws), message, "{keys:?}");
        assert_eq!(cursor(&ws), head, "{keys:?}");
        press(&mut ws, "u");
        assert_eq!(text(&ws), before, "{keys:?}");
        assert!(!ws.document().is_dirty(), "{keys:?}");
        press(&mut ws, "\x12");
        assert_eq!(text(&ws), after, "{keys:?}");
    }
}

#[test]
fn the_empty_line_after_a_final_newline_is_a_line_of_the_range() {
    let mut ws = session("a\na\n");

    press(&mut ws, ":%s/a/b\n");
    assert_eq!(text(&ws), "b\nb\n");
    assert_eq!(status(&ws), "2 substitutions on 2 lines");

    press(&mut ws, ":$s/b/c\n");
    assert_eq!(text(&ws), "b\nb\n");
    assert_eq!(status(&ws), "Pattern not found: b");
}

#[test]
fn ctrl_o_goes_back_to_the_line_a_substitution_started_on() {
    let mut ws = session("x\nfoo\ny\nfoo\nz");

    press(&mut ws, ":%s/foo/bar\n");
    assert_eq!(cursor(&ws), (3, 0));
    ws.handle_key(KeyEvent::ctrl_char('o'));

    assert_eq!(cursor(&ws), (0, 0));
}

#[test]
fn a_substitution_that_cannot_run_says_why_without_searching() {
    for (command, message) in [
        (":s//x\n", "Empty search pattern"),
        (":s/a/b/x\n", "Unknown substitute flag: x"),
        (":0s/a/b\n", "Line 0 is out of range (1-2)"),
        (":2,1s/a/b\n", "Range is reversed: 2,1"),
    ] {
        let mut ws = session("a\na");

        let effects = request_matches(&mut ws, command);

        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, WorkspaceEffect::FindSubstituteMatches { .. })),
            "{command:?}"
        );
        assert_eq!(status(&ws), message, "{command:?}");
    }
}

#[test]
fn a_search_without_usable_matches_leaves_the_document_unchanged() {
    for (content, command, message) in [
        (
            "abc".to_string(),
            ":%s/xyz/b/gc\n",
            "Pattern not found: xyz".to_string(),
        ),
        (
            "a".repeat(SUBSTITUTE_MATCH_LIMIT + 1),
            ":s/a/b/g\n",
            format!("Too many matches (limit: {SUBSTITUTE_MATCH_LIMIT}); substitution aborted"),
        ),
    ] {
        let mut ws = session(&content);

        press(&mut ws, command);

        assert_eq!(status(&ws), message);
        assert_eq!(text(&ws), content);
        assert_not_confirming(&ws);
        assert_nothing_to_undo(&mut ws);
    }
}

#[test]
fn a_result_for_a_document_the_user_has_moved_on_from_is_not_applied() {
    // 照合を待つ間の操作、その後の本文、表示するメッセージ。
    for (keys, expected, message) in [
        ("x", " a", ""),
        ("i", "a a", "Substitute canceled by another operation"),
        ("d", "a a", "Substitute canceled by another operation"),
        (" f", "a a", "Substitute canceled by another operation"),
        ("v", "a a", "Substitute canceled by another operation"),
    ] {
        for command in [":s/a/b/g\n", ":s/a/b/gc\n"] {
            let mut ws = session("a a");
            let search = request_matches(&mut ws, command);
            let events = perform(search);

            type_keys(&mut ws, keys);
            deliver(&mut ws, events);

            assert_eq!(text(&ws), expected, "{command:?} {keys:?}");
            assert_eq!(status(&ws), message, "{command:?} {keys:?}");
            assert_eq!(ws.substitute_prompt(), None, "{command:?} {keys:?}");
        }
    }
}

#[test]
fn a_result_still_applies_to_the_requested_lines_after_the_cursor_moves() {
    let mut ws = session("a\na");
    let search = request_matches(&mut ws, ":s/a/b\n");

    type_keys(&mut ws, "j");
    deliver(&mut ws, perform(search));

    assert_eq!(text(&ws), "b\na");
}

#[test]
fn a_result_is_dropped_after_switching_or_closing_the_tab_it_searched() {
    for keys in ["gt", ":bd\n"] {
        let dir = TempDir::new();
        let a = dir.file("a.txt", "aaa");
        let b = dir.file("b.txt", "aaa");
        let mut ws = open_all(&[&a, &b]);
        let search = request_matches(&mut ws, ":s/a/x/g\n");
        let events = perform(search);

        type_keys(&mut ws, keys);
        deliver(&mut ws, events);

        assert_eq!(text(&ws), "aaa", "{keys:?}");
        assert!(!ws.document().is_dirty(), "{keys:?}");
    }
}

#[test]
fn a_newer_substitution_cancels_the_search_and_ignores_its_result() {
    let mut ws = session("a");
    let first = request_matches(&mut ws, ":s/a/b\n");
    let first_cancel = cancel_flag(&first);
    let late = perform(first);

    let second = request_matches(&mut ws, ":s/a/c\n");
    deliver(&mut ws, late);

    assert!(first_cancel.load(Ordering::Relaxed));
    assert_eq!(text(&ws), "a");
    deliver(&mut ws, perform(second));
    assert_eq!(text(&ws), "c");
}

#[test]
fn switching_the_working_directory_cancels_a_search_in_progress() {
    let dir = TempDir::new();
    let mut ws = session("a");
    let search = request_matches(&mut ws, ":s/a/b\n");
    let cancel = cancel_flag(&search);
    let events = perform(search);

    let _ = ws.switch_working_directory(dir.0.clone());
    deliver(&mut ws, events);

    assert!(cancel.load(Ordering::Relaxed));
    assert_eq!(text(&ws), "a");
}

#[test]
fn confirming_shows_the_candidate_and_takes_only_the_answer_keys() {
    let mut ws = session("a a b\na");
    // 直前の検索の強調は、確認中は候補と区別できるように表示しない。
    press(&mut ws, "/b\ngg0");

    press(&mut ws, ":%s/a/xy/gc\n");

    let prompt = |current| {
        Some(SubstitutePrompt {
            replacement: "xy".into(),
            current,
            total: 3,
        })
    };
    assert_eq!(ws.substitute_prompt(), prompt(1));
    assert_eq!(ws.active_focus(), Focus::ConfirmSubstitute);
    assert!(!ws.accepts_text_input());
    assert_eq!(active(&ws), [(0, 0..1)]);
    assert_eq!(matches(&ws), [(0, 2..3), (1, 0..1)]);

    press(&mut ws, "ix:j\n");
    ws.commit_text_input("z");
    let command_y = KeyEvent::new(
        KeyCode::Char('y'),
        KeyModifiers {
            meta: true,
            ..KeyModifiers::default()
        },
    );
    assert_eq!(ws.handle_key(command_y), VimOutcome::Ignored);
    assert_eq!(ws.substitute_prompt(), prompt(1));
    assert_eq!(text(&ws), "a a b\na");

    press(&mut ws, "y");
    assert_eq!(ws.substitute_prompt(), prompt(2));
    assert_eq!(active(&ws), [(0, 2..3)]);
    assert_eq!(matches(&ws), [(1, 0..1)]);
    // 答えがそろうまで、本文は変えない。
    assert_eq!(text(&ws), "a a b\na");
}

#[test]
fn the_answers_decide_which_matches_one_undo_can_restore() {
    const BEFORE: &str = "a a\na\nb a";
    for (answers, after, message) in [
        ("yyyy", "X X\nX\nb X", "4 substitutions on 3 lines"),
        ("ynyn", "X a\nX\nb a", "2 substitutions on 2 lines"),
        ("nnny", "a a\na\nb X", "1 substitution on 1 line"),
        ("a", "X X\nX\nb X", "4 substitutions on 3 lines"),
        ("na", "a X\nX\nb X", "3 substitutions on 3 lines"),
        ("yq", "X a\na\nb a", "1 substitution on 1 line"),
        ("y\x1b", "X a\na\nb a", "1 substitution on 1 line"),
        ("nnnn", BEFORE, "0 substitutions"),
        ("q", BEFORE, "0 substitutions"),
        ("\x1b", BEFORE, "0 substitutions"),
    ] {
        let mut ws = session(BEFORE);
        press(&mut ws, ":%s/a/X/gc\n");

        press(&mut ws, answers);

        assert_eq!(text(&ws), after, "{answers:?}");
        assert_eq!(status(&ws), message, "{answers:?}");
        assert_eq!(ws.active_focus(), EDITOR, "{answers:?}");
        assert_not_confirming(&ws);
        if after == BEFORE {
            assert_eq!(cursor(&ws), (0, 0), "{answers:?}");
            assert_nothing_to_undo(&mut ws);
        } else {
            press(&mut ws, "u");
            assert_eq!(text(&ws), BEFORE, "{answers:?}");
            assert!(!ws.document().is_dirty(), "{answers:?}");
        }
    }
}

#[test]
fn confirming_scrolls_to_each_candidate_and_back_to_the_cursor_when_nothing_is_taken() {
    let long = "-".repeat(200);
    let content = format!("x\n{}{long}x\n{}", "\n".repeat(48), "\n".repeat(50));
    let mut ws = session(&content);
    ws.follow_cursor(10, 80);
    press(&mut ws, ":%s/x/y/gc\n");
    ws.follow_cursor(10, 80);
    assert_eq!(ws.view().scroll_top_line(), 0);

    press(&mut ws, "n");
    ws.follow_cursor(10, 80);
    let top = ws.view().scroll_top_line();
    assert!((top..top + 10).contains(&49), "{top}");
    let left = ws.view().scroll_left_column().0;
    assert!((left..left + 80).contains(&200), "{left}");

    press(&mut ws, "q");
    ws.follow_cursor(10, 80);
    assert_eq!(ws.view().scroll_top_line(), 0);
    assert_eq!(ws.view().scroll_left_column().0, 0);
}

/// `view` の `kind` の強調がある行と範囲。
fn highlighted_in(
    ws: &Workspace,
    view: ViewId,
    kind: BackgroundKind,
) -> Vec<(usize, Range<usize>)> {
    ws.visible_lines_for_view(view, 0..10)
        .into_iter()
        .flat_map(|line| {
            line.bg_highlights
                .into_iter()
                .filter(|highlight| highlight.kind == kind)
                .map(move |highlight| (line.line_index, highlight.range))
        })
        .collect()
}

#[test]
fn another_pane_shows_the_candidates_and_follows_the_replaced_text() {
    let mut ws = session("a end\na end");
    // 元のペインのカーソルは、2行目の `e` に置いたままにする。
    press(&mut ws, "j2l:vsplit\ngg0");
    let other = ws
        .pane_tree()
        .panes()
        .into_iter()
        .filter(|&pane| pane != ws.active_pane())
        .find_map(|pane| ws.pane_active_view(pane))
        .expect("the other pane");

    press(&mut ws, ":%s/a/longer/gc\n");
    assert_eq!(
        highlighted_in(&ws, other, BackgroundKind::SearchMatch),
        [(0, 0..1), (1, 0..1)]
    );
    assert!(highlighted_in(&ws, other, BackgroundKind::ActiveSearchMatch).is_empty());

    press(&mut ws, "a");
    let head = ws.view_by_id(other).expect("the view").selection().head;
    let buffer = ws.document().buffer();
    assert_eq!(buffer.slice_to_string(head..ByteOffset(head.0 + 3)), "end");
    assert_eq!(buffer.byte_to_point(head).line, 1);
}

/// 一致が2件ある確認を始め、1件目を採用する。
#[track_caller]
fn confirm_and_take_the_first_of_two(ws: &mut Workspace) {
    press(ws, ":s/a/b/gc\n");
    assert_eq!(ws.active_focus(), Focus::ConfirmSubstitute);
    let current = |ws: &Workspace| ws.substitute_prompt().map(|p| (p.current, p.total));
    assert_eq!(current(ws), Some((1, 2)));
    press(ws, "y");
    assert_eq!(current(ws), Some((2, 2)));
}

#[test]
fn opening_a_picker_or_switching_directory_ends_the_confirmation_without_replacing() {
    let dir = TempDir::new();
    for interrupt in ["picker", "directory"] {
        let mut ws = session("a a");
        confirm_and_take_the_first_of_two(&mut ws);

        match interrupt {
            "picker" => {
                ws.open_file_picker();
                run_effects(&mut ws);
                press(&mut ws, "\x1b");
            }
            _ => {
                let _ = ws.switch_working_directory(dir.0.clone());
            }
        }

        assert_not_confirming(&ws);
        assert_eq!(ws.active_focus(), EDITOR, "{interrupt}");
        assert_eq!(text(&ws), "a a", "{interrupt}");
        assert_nothing_to_undo(&mut ws);
    }
}

#[test]
fn a_reload_from_disk_ends_the_confirmation_without_replacing() {
    let dir = TempDir::new();
    let path = dir.file("a.txt", "a a");
    let mut ws = open(&path, None, None);
    confirm_and_take_the_first_of_two(&mut ws);

    fs::write(&path, "changed a a").unwrap();
    ws.check_external_changes();
    run_effects(&mut ws);

    assert_not_confirming(&ws);
    assert_eq!(text(&ws), "changed a a");
    press(&mut ws, "y");
    assert_eq!(text(&ws), "changed a a");
}

#[test]
fn closing_the_confirmed_tab_ends_the_confirmation_without_replacing() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a");
    let b = dir.file("b.txt", "b");
    let mut ws = open_all(&[&a, &b]);
    type_keys(&mut ws, ":wq\n");
    let save = ws.take_effects();
    let search = request_matches(&mut ws, ":s/b/c/c\n");
    deliver(&mut ws, perform(search));
    assert_eq!(ws.active_focus(), Focus::ConfirmSubstitute);

    deliver(&mut ws, perform(save));

    assert_eq!(titles(&ws), ["a.txt"]);
    assert_not_confirming(&ws);
    assert_eq!(text(&ws), "a");
}

#[test]
fn a_file_that_finishes_loading_during_the_confirmation_opens_behind_it() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a");
    let b = dir.file("b.txt", "b");
    let mut ws = open(&a, None, None);
    type_keys(&mut ws, &format!(":e {}\n", b.display()));
    let load = ws.take_effects();
    let search = request_matches(&mut ws, ":s/a/c/c\n");
    deliver(&mut ws, perform(search));

    deliver(&mut ws, perform(load));

    assert_eq!(titles(&ws), ["a.txt", "b.txt"]);
    assert_eq!(ws.active_focus(), Focus::ConfirmSubstitute);
    press(&mut ws, "y");
    assert_eq!(text(&ws), "c");
}

#[test]
fn the_result_of_a_substitution_does_not_replace_a_save_failure() {
    let dir = TempDir::new();
    let mut ws = session("a");
    let missing = dir.0.join("missing").join("a.txt");
    type_keys(&mut ws, &format!(":w {}\n:s/a/b\n", missing.display()));

    run_effects(&mut ws);

    assert_eq!(text(&ws), "b");
    assert!(status(&ws).starts_with("Save failed"), "{:?}", status(&ws));
}

#[test]
fn replaced_text_is_highlighted_by_a_new_parse() {
    let dir = TempDir::new();
    let path = dir.file("main.rs", "fn main() { let x = 1; }");
    let mut ws = open(&path, None, None);

    press(&mut ws, ":s/1/\"one\"\n");

    let line = ws.visible_lines(0..1).remove(0);
    let start = line.display.text().find("one").expect("the new text");
    let style = line
        .style_spans
        .iter()
        .find(|span| span.range.contains(&start))
        .map(|span| span.style);
    assert_eq!(style, Some(TextStyleKind::Syntax(TokenKind::String)));
}

#[test]
fn a_language_server_receives_the_replacements_and_its_diagnostics_move_with_the_text() {
    let (mut session, _dir, commands) = Session::ready(
        Some(incremental()),
        &[("main.go", "x := 1\nx, y := x, 2\n")],
    );
    let mut server = Server::default();
    server.receive(&commands);
    let diagnostic = json!({
        "range": {
            "start": {"line": 1, "character": 3},
            "end": {"line": 1, "character": 4},
        },
        "severity": 1,
        "message": "y is unused",
    });
    server.receive(&session.message(JsonRpcMessage::Notification {
        method: "textDocument/publishDiagnostics".to_string(),
        params: Some(json!({"uri": session.uri(), "diagnostics": [diagnostic]})),
    }));
    let underlined = |ws: &Workspace| {
        let line = ws.visible_lines(1..2).remove(0);
        line.style_spans
            .iter()
            .filter(|span| span.underline.is_some())
            .map(|span| line.display.text()[span.range.clone()].to_string())
            .collect::<Vec<_>>()
    };

    for (keys, expected) in [
        (":%s/x/count/g\n", "count := 1\ncount, y := count, 2"),
        ("u", "x := 1\nx, y := x, 2"),
    ] {
        server.receive(&session.press(keys));
        server.receive(&session.elapse());

        assert_eq!(session.text(), expected, "{keys:?}");
        assert_eq!(
            server.text(&session.uri()),
            format!("{expected}\n"),
            "{keys:?}"
        );
        assert_eq!(underlined(&session.ws), ["y"], "{keys:?}");
    }
}

#[test]
fn a_change_noticed_on_disk_ends_the_confirmation_without_replacing() {
    let dir = TempDir::new();
    for (delete, message) in [(false, "changed on disk"), (true, "deleted on disk")] {
        let path = dir.file("a.txt", "a");
        let mut ws = open(&path, None, None);
        // 未保存の編集がある本文は再読み込みしないため、リビジョンは変わらない。
        press(&mut ws, "A a\x1b0");
        confirm_and_take_the_first_of_two(&mut ws);

        if delete {
            fs::remove_file(&path).unwrap();
        } else {
            fs::write(&path, "changed").unwrap();
        }
        ws.check_external_changes();
        run_effects(&mut ws);

        assert_not_confirming(&ws);
        assert!(status(&ws).contains(message), "{:?}", status(&ws));
        assert_eq!(text(&ws), "a a", "delete: {delete}");
    }
}

#[test]
fn a_save_aborted_by_a_change_on_disk_ends_the_confirmation() {
    let dir = TempDir::new();
    let path = dir.file("a.txt", "a");
    let mut ws = open(&path, None, None);
    press(&mut ws, "A a\x1b0");
    type_keys(&mut ws, ":w\n");
    let save = ws.take_effects();
    fs::write(&path, "changed").unwrap();
    confirm_and_take_the_first_of_two(&mut ws);

    deliver(&mut ws, perform(save));

    assert_not_confirming(&ws);
    assert!(status(&ws).contains("changed on disk"), "{:?}", status(&ws));
    assert_eq!(text(&ws), "a a");
}

#[test]
fn a_result_arriving_after_a_change_on_disk_is_noticed_is_not_applied() {
    let dir = TempDir::new();
    let path = dir.file("a.txt", "a a");
    let mut ws = open(&path, None, None);
    let search = request_matches(&mut ws, ":%s/a/b/g\n");
    let cancel = cancel_flag(&search);
    let events = perform(search);
    fs::write(&path, "changed a a").unwrap();
    ws.check_external_changes();
    let check = ws.take_effects();
    // 確認の結果だけを反映し、再読み込みは完了させない。
    deliver(&mut ws, perform(check));
    let reload = ws.take_effects();

    deliver(&mut ws, events);

    assert!(cancel.load(Ordering::Relaxed));
    assert_eq!(text(&ws), "a a");
    deliver(&mut ws, perform(reload));
    assert_eq!(text(&ws), "changed a a");
    assert!(!ws.document().is_dirty());
}

#[test]
fn a_result_arriving_while_a_command_is_typed_applies_unless_it_has_to_ask() {
    let dir = TempDir::new();
    for (command, expected) in [(":%s/a/b/g\n", "b b"), (":%s/a/b/gc\n", "a a")] {
        let path = dir.file("a.txt", "a a");
        let mut ws = open(&path, None, None);
        let search = request_matches(&mut ws, command);
        let events = perform(search);
        type_keys(&mut ws, ":w");

        deliver(&mut ws, events);

        assert_eq!(text(&ws), expected, "{command:?}");
        assert_eq!(ws.active_focus(), Focus::CommandLine, "{command:?}");
        assert_eq!(ws.command_line_text(), "w", "{command:?}");
        press(&mut ws, "\n");
        assert_eq!(fs::read_to_string(&path).unwrap(), expected, "{command:?}");
        assert!(!ws.document().is_dirty(), "{command:?}");
    }
}

#[test]
fn a_result_arriving_while_a_search_is_typed_moves_where_the_search_started() {
    let mut ws = session("foo\naa\nfoo");
    let search = request_matches(&mut ws, ":%s/aa/b/g\n");
    let events = perform(search);
    press(&mut ws, "/foo");
    assert_eq!(cursor(&ws), (2, 0));

    deliver(&mut ws, events);
    run_effects(&mut ws);

    assert_eq!(text(&ws), "foo\nb\nfoo");
    assert_eq!(cursor(&ws), (2, 0));
    press(&mut ws, "\x1b");
    assert_eq!(cursor(&ws), (1, 0));
    // 移動履歴には、検索の候補ではなく、適用前のカーソル位置を残す。
    ws.handle_key(KeyEvent::ctrl_char('o'));
    assert_eq!(cursor(&ws), (0, 0));
}

#[test]
fn a_result_is_dropped_after_the_pane_that_asked_for_it_is_closed() {
    let mut ws = session("a");
    press(&mut ws, ":vsplit\n");
    let search = request_matches(&mut ws, ":%s/a/b\n");
    let events = perform(search);
    ws.handle_key(KeyEvent::ctrl_char('w'));
    press(&mut ws, "q");
    assert_eq!(ws.pane_tree().panes().len(), 1);

    deliver(&mut ws, events);

    assert_eq!(text(&ws), "a");
    assert_nothing_to_undo(&mut ws);
}

#[test]
fn starting_to_confirm_brings_a_candidate_scrolled_out_of_view_back() {
    let mut ws = session(&format!("x{}", "\n".repeat(50)));
    ws.follow_cursor(10, 80);
    ws.scroll_by_lines(30);
    ws.follow_cursor(10, 80);
    assert_eq!(ws.view().scroll_top_line(), 30);

    press(&mut ws, ":%s/x/y/gc\n");
    ws.follow_cursor(10, 80);

    assert_eq!(ws.view().scroll_top_line(), 0);
}

#[test]
fn a_substitution_run_after_a_save_failed_leaves_the_failure_on_screen() {
    for command in [":s//x", ":0s/a/b", ":s/z/y", ":s/a/b", ":'<,'>s/a/b"] {
        let mut ws = session("a");
        type_keys(&mut ws, command);
        // 無名バッファは保存できない。
        ws.save(false);

        press(&mut ws, "\n");

        assert_eq!(status(&ws), "No file name", "{command:?}");
    }
}

#[test]
fn a_reload_that_cannot_replace_the_text_ends_the_confirmation() {
    let dir = TempDir::new();
    let keep: fn(&Path) = |_| {};
    let delete: fn(&Path) = |path| fs::remove_file(path).unwrap();
    let garble: fn(&Path) = |path| fs::write(path, [0xff]).unwrap();
    // 再読み込みを待つ間の編集、確認を始めた後のディスクへの操作、表示するメッセージ。
    for (edit, change, message) in [
        ("", delete, "Reload failed"),
        ("", garble, "Reload failed"),
        ("A x\x1b0", keep, "changed on disk"),
    ] {
        let path = dir.file("a.txt", "a a");
        let mut ws = open(&path, None, None);
        fs::write(&path, "changed a a").unwrap();
        ws.check_external_changes();
        let check = ws.take_effects();
        deliver(&mut ws, perform(check));
        let reload = ws.take_effects();
        press(&mut ws, edit);
        confirm_and_take_the_first_of_two(&mut ws);
        let before = text(&ws);

        change(&path);
        deliver(&mut ws, perform(reload));

        assert_not_confirming(&ws);
        assert!(status(&ws).contains(message), "{:?}", status(&ws));
        assert_eq!(text(&ws), before, "{message}");
    }
}

#[test]
fn a_refused_quit_keeps_its_warning_over_the_substitution() {
    // 照合の結果が終了の操作より先に届くか。
    for (command, arrives_first) in [
        (":%s/a/b/gc\n", true),
        (":%s/a/b/gc\n", false),
        (":%s/a/b/g\n", false),
    ] {
        let mut ws = session("a");
        press(&mut ws, "A a\x1b0");
        let events = perform(request_matches(&mut ws, command));
        let (early, late) = if arrives_first {
            (events, Vec::new())
        } else {
            (Vec::new(), events)
        };
        deliver(&mut ws, early);

        assert!(!ws.request_quit());
        deliver(&mut ws, late);

        assert_not_confirming(&ws);
        assert!(
            status(&ws).starts_with("Unsaved changes"),
            "{command:?} {:?}",
            status(&ws)
        );
        assert_eq!(text(&ws), "a a", "{command:?}");
    }
}

const FOUR_LINES: &str = "old\nold old\nold\nold";

#[test]
fn colon_in_visual_mode_substitutes_only_the_lines_of_the_selection() {
    const MIDDLE: &str = "old\nnew new\nnew\nold";
    for (select, after) in [
        ("jvj", MIDDLE),
        ("jjvk", MIDDLE),
        ("jVj", MIDDLE),
        ("jjVk", MIDDLE),
        ("jv", "old\nnew new\nold\nold"),
    ] {
        let mut ws = session(FOUR_LINES);

        press(&mut ws, &format!("{select}:"));
        assert_eq!(ws.command_line_text(), "'<,'>", "{select}");
        assert_eq!(ws.active_focus(), Focus::CommandLine, "{select}");
        press(&mut ws, "s/old/new/g\n");

        assert_eq!(text(&ws), after, "{select}");
        assert_eq!(ws.vim().mode(), VimMode::Normal, "{select}");
        press(&mut ws, "u");
        assert_eq!(text(&ws), FOUR_LINES, "{select}");
        assert!(!ws.document().is_dirty(), "{select}");
    }
}

#[test]
fn a_confirmed_substitution_on_the_selected_lines_is_restored_by_one_undo() {
    let mut ws = session(FOUR_LINES);

    press(&mut ws, "jVj:s/old/new/gc\n");
    assert_eq!(ws.substitute_prompt().map(|prompt| prompt.total), Some(3));
    press(&mut ws, "yny");

    assert_eq!(text(&ws), "old\nnew old\nnew\nold");
    press(&mut ws, "u");
    assert_eq!(text(&ws), FOUR_LINES);
    assert!(!ws.document().is_dirty());
}

const NO_SELECTION: &str = "Invalid range: '<,'>";
const ERASE_RANGE: &str = "\x08\x08\x08\x08\x08";

#[track_caller]
fn assert_the_selection_is_forgotten(ws: &mut Workspace) {
    assert_eq!(ws.vim().mode(), VimMode::Normal);
    let before = text(ws);

    press(ws, ":'<,'>s/old/new/g\n");

    assert_eq!(status(ws), NO_SELECTION);
    assert_eq!(text(ws), before);
}

#[test]
fn the_selection_lasts_only_as_long_as_the_command_line_opened_on_it() {
    let emptied = format!("V:{ERASE_RANGE}\x08");
    let another_command = format!("V:{ERASE_RANGE}noh\n");
    for keys in ["", "V:\x1b", &emptied, &another_command, "V:s/absent/new\n"] {
        let mut ws = session("old");
        press(&mut ws, keys);

        assert_the_selection_is_forgotten(&mut ws);
    }
}

#[test]
fn a_substitution_recalled_without_a_selection_replaces_nothing() {
    let mut ws = session("old");
    press(&mut ws, "V:s/old/new\nu:");

    ws.handle_key(UP);
    assert_eq!(ws.command_line_text(), "'<,'>s/old/new");
    press(&mut ws, "\n");

    assert_eq!(status(&ws), NO_SELECTION);
    assert_eq!(text(&ws), "old");
}

#[test]
fn a_substitution_recalled_on_a_new_selection_applies_to_it() {
    let mut ws = session("old\nold\nold");
    press(&mut ws, "V:s/old/new\njV:");

    ws.handle_key(UP);
    press(&mut ws, "\n");

    assert_eq!(text(&ws), "new\nnew\nold");
}

#[test]
fn history_on_a_command_line_opened_from_visual_mode_starts_from_its_own_draft() {
    let mut ws = session("old");
    press(&mut ws, ":noh\n:dr");
    ws.handle_key(UP);
    press(&mut ws, "\x1bV:");

    for (key, line) in [(DOWN, "'<,'>"), (UP, "noh"), (DOWN, "'<,'>")] {
        ws.handle_key(key);
        assert_eq!(ws.command_line_text(), line);
    }
}

#[test]
fn leaving_the_view_or_the_directory_forgets_the_selection() {
    let dir = TempDir::new();
    for interrupt in ["tab", "pane", "directory", "quit"] {
        let mut ws = session("old");
        match interrupt {
            "pane" => press(&mut ws, ":vsplit\n"),
            // 未保存の編集があると、終了を拒否する。
            "quit" => press(&mut ws, "A old\x1b"),
            _ => {}
        }
        press(&mut ws, "V:");
        let origin = ws.active_view_id();

        match interrupt {
            "tab" => {
                ws.add_view(ws.view().document_id()).expect("a new tab");
                ws.activate_view(origin);
            }
            "pane" => {
                let other = ws
                    .pane_tree()
                    .panes()
                    .into_iter()
                    .filter(|&pane| pane != ws.active_pane())
                    .find_map(|pane| ws.pane_active_view(pane))
                    .expect("the other pane");
                ws.activate_view(other);
                ws.activate_view(origin);
            }
            "directory" => {
                let _ = ws.switch_working_directory(dir.0.clone());
            }
            _ => assert!(!ws.request_quit()),
        }

        assert_the_selection_is_forgotten(&mut ws);
    }
}

#[test]
fn a_change_on_disk_while_the_command_is_typed_forgets_the_selection() {
    let dir = TempDir::new();
    for (edit, delete) in [("", false), ("A old\x1b", false), ("A old\x1b", true)] {
        let path = dir.file("a.txt", "old\nold");
        let mut ws = open(&path, None, None);
        press(&mut ws, edit);
        press(&mut ws, "V:");

        if delete {
            fs::remove_file(&path).unwrap();
        } else {
            fs::write(&path, "old\nold\nold").unwrap();
        }
        ws.check_external_changes();
        run_effects(&mut ws);
        let before = text(&ws);
        press(&mut ws, "s/old/new/g\n");

        assert_eq!(status(&ws), NO_SELECTION, "{edit:?} {delete}");
        assert_eq!(text(&ws), before, "{edit:?} {delete}");
    }
}

#[test]
fn an_edit_applied_while_the_command_is_typed_forgets_the_selection() {
    let mut ws = session("a\na");
    let search = request_matches(&mut ws, ":%s/a/old/g\n");
    let events = perform(search);
    type_keys(&mut ws, "V:");

    deliver(&mut ws, events);
    press(&mut ws, "s/old/new\n");

    assert_eq!(status(&ws), NO_SELECTION);
    assert_eq!(text(&ws), "old\nold");
}

#[test]
fn erasing_the_selected_range_leaves_an_ordinary_ex_command() {
    let dir = TempDir::new();
    let path = dir.file("a.txt", "old\nold");
    let mut ws = open(&path, None, None);

    press(&mut ws, &format!("V:{ERASE_RANGE}%s/old/new\n"));
    assert_eq!(text(&ws), "new\nnew");

    press(&mut ws, &format!("V:{ERASE_RANGE}w\n"));
    assert_eq!(fs::read_to_string(&path).unwrap(), "new\nnew");
}

#[test]
fn the_r_flag_replaces_regex_matches_with_their_captures_and_one_undo_restores_them() {
    for (before, command, after) in [
        // `r` がなければ、記号もそのまま照合する。
        ("a.b aXb", ":s/a.b/x/g\n", "x aXb"),
        ("a.b aXb", ":s/a.b/x/gr\n", "x x"),
        ("a=1 b=2", r":%s/(\w+)=(\d+)/$2:$1/gr", "1:a 2:b"),
        ("姓=山田", r":s/(\S+)=(\S+)/$2=$1/r", "山田=姓"),
        // 定義されていない番号と名前は空になり、それ以外の `$` は残る。
        (
            "key: value",
            r":s/(?P<k>\w+): (\w+)/${2}=${k} $0 $$ $9${none}$x ${/r",
            "value=key key: value $ $x ${",
        ),
        // 番号の直後の英字は、名前の一部にしない。
        ("ab", r":s/(a)(b)/$2x$1y/r", "bxay"),
        ("Foo foo", ":s/foo/x/gr\n", "x x"),
        ("Foo foo", ":s/foo/x/grI\n", "Foo x"),
        ("Foo foo", ":s/Foo/x/gr\n", "x foo"),
        ("Foo foo", ":s/Foo/x/gri\n", "x x"),
        ("a\\b a b", r":s/a\\b/x/gr", "x a b"),
        ("a/b", r":s/a\/b/c\/d/r", "c/d"),
        ("a|b ab", r":s|a\|b|x|gr", "x ab"),
        ("a<b", r":s<a\<b<x<r", "x"),
    ] {
        let mut ws = session(before);
        let command = format!("{}\n", command.trim_end_matches('\n'));

        press(&mut ws, &command);

        assert_eq!(text(&ws), after, "{command:?}");
        press(&mut ws, "u");
        assert_eq!(text(&ws), before, "{command:?}");
        assert!(!ws.document().is_dirty(), "{command:?}");
    }
}

#[test]
fn zero_width_matches_are_replaced_once_at_each_position() {
    for (before, command, after, message) in [
        (
            "a\n\n日",
            ":%s/^/> /r\n",
            "> a\n> \n> 日",
            "3 substitutions on 3 lines",
        ),
        (
            "a\r\n\r\n日\n",
            ":%s/$/;/r\n",
            "a;\r\n;\r\n日;\n",
            "3 substitutions on 3 lines",
        ),
        (
            "日本",
            ":s/x*/-/gr\n",
            "-日-本-",
            "3 substitutions on 1 line",
        ),
        (
            "baaac",
            ":s/a*/-/gr\n",
            "-b-c-",
            "3 substitutions on 1 line",
        ),
        ("é a", r":s/\b/|/gr", "|é| |a|", "4 substitutions on 1 line"),
    ] {
        let mut ws = session(before);
        let command = format!("{}\n", command.trim_end_matches('\n'));

        press(&mut ws, &command);

        assert_eq!(text(&ws), after, "{command:?}");
        assert_eq!(status(&ws), message, "{command:?}");
        press(&mut ws, "u");
        assert_eq!(text(&ws), before, "{command:?}");
    }
}

#[test]
fn confirming_a_regex_substitution_previews_the_expansion_of_each_match() {
    let mut ws = session("a=1, b=2, c=3");
    press(&mut ws, ":s/(\\w)=(\\d)/$2$1/gcr\n");

    let prompt = |replacement: &'static str, current| {
        Some(SubstitutePrompt {
            replacement: replacement.into(),
            current,
            total: 3,
        })
    };
    assert_eq!(ws.substitute_prompt(), prompt("1a", 1));
    assert_eq!(active(&ws), [(0, 0..3)]);
    press(&mut ws, "y");
    assert_eq!(ws.substitute_prompt(), prompt("2b", 2));
    press(&mut ws, "n");
    assert_eq!(ws.substitute_prompt(), prompt("3c", 3));
    press(&mut ws, "y");

    assert_eq!(text(&ws), "1a, b=2, 3c");
    press(&mut ws, "u");
    assert_eq!(text(&ws), "a=1, b=2, c=3");
}

#[test]
fn confirming_an_empty_match_still_marks_where_it_is() {
    let mut ws = session("ab\ncd");
    press(&mut ws, ":%s/^/> /cr\n");
    assert_eq!(active(&ws), [(0, 0..0)]);
    assert_eq!(matches(&ws), [(1, 0..0)]);
    press(&mut ws, "q");

    press(&mut ws, ":%s/$/;/cr\n");
    assert_eq!(active(&ws), [(0, 2..2)]);
    assert_eq!(matches(&ws), [(1, 2..2)]);
    press(&mut ws, "y");
    assert_eq!(active(&ws), [(1, 2..2)]);
    press(&mut ws, "a");

    assert_eq!(text(&ws), "ab;\ncd;");
}

#[test]
fn a_regex_substitution_that_cannot_run_safely_changes_nothing() {
    let long_line = "a".repeat(REGEX_LINE_LIMIT + 1);
    let captured = "a".repeat(200_000);
    let amplified = "$0".repeat(100);
    for (content, command, message) in [
        (
            "(a)".to_string(),
            ":s/(a/x/r\n".to_string(),
            "Invalid regex: unclosed group".to_string(),
        ),
        (
            "aa".to_string(),
            ":s/(a)\\1/x/r\n".to_string(),
            "Invalid regex: backreferences are not supported".to_string(),
        ),
        (
            format!("a\n{long_line}"),
            ":%s/a/b/r\n".to_string(),
            format!("Line 2 is too long for regex search (limit: {REGEX_LINE_LIMIT} bytes)"),
        ),
        // 1件の展開が上限を超える場合。
        (
            captured,
            format!(":s/a+/{amplified}/r\n"),
            format!(
                "Replacement is too large (limit: {SUBSTITUTE_EXPANSION_LIMIT} bytes); \
                 substitution aborted"
            ),
        ),
        // 一致ごとには小さくても、合計が上限を超える場合。
        (
            "a".repeat(SUBSTITUTE_EXPANSION_LIMIT / 200 + 1),
            format!(":s/a/{}/gcr\n", "x".repeat(200)),
            format!(
                "Replacement is too large (limit: {SUBSTITUTE_EXPANSION_LIMIT} bytes); \
                 substitution aborted"
            ),
        ),
    ] {
        let mut ws = session(&content);

        press(&mut ws, &command);

        assert_eq!(status(&ws), message);
        assert!(text(&ws) == content, "{message}");
        assert_not_confirming(&ws);
        assert_nothing_to_undo(&mut ws);
    }
}

#[test]
fn a_fixed_string_substitution_is_not_limited_by_the_size_of_the_inserted_text() {
    let count = SUBSTITUTE_EXPANSION_LIMIT / 200 + 1;
    let mut ws = session(&"a".repeat(count));

    press(&mut ws, &format!(":s/a/{}/g\n", "x".repeat(200)));

    assert_eq!(status(&ws), format!("{count} substitutions on 1 line"));
    assert_eq!(ws.document().buffer().byte_len().0, count * 200);
}

#[test]
fn a_long_expansion_is_shortened_in_the_prompt_but_replaced_in_full() {
    let mut ws = session(&"あ".repeat(300));

    press(&mut ws, ":s/あ+/$0$0/cr\n");

    let prompt = ws.substitute_prompt().map(|prompt| prompt.replacement);
    assert_eq!(
        prompt.as_deref(),
        Some(format!("{}…", "あ".repeat(200)).as_str())
    );
    press(&mut ws, "y");
    assert!(text(&ws) == "あ".repeat(600));
}

#[test]
fn an_empty_document_has_one_empty_line_to_substitute() {
    for command in [
        ":s/^/hello/r\n",
        ":%s/$/hello/r\n",
        ":1s/^$/hello/r\n",
        ":$s/x*/hello/gr\n",
    ] {
        let mut ws = session("");

        press(&mut ws, command);

        assert_eq!(text(&ws), "hello", "{command:?}");
        assert_eq!(status(&ws), "1 substitution on 1 line", "{command:?}");
        press(&mut ws, "u");
        assert_eq!(text(&ws), "", "{command:?}");
    }
}

#[test]
fn the_empty_line_after_the_final_newline_is_replaced_only_when_the_range_names_it_alone() {
    for (keys, after) in [
        (":%s/^/> /r\n", "> a\n"),
        (":1,$s/^/> /r\n", "> a\n"),
        (":1,2s/^/> /r\n", "> a\n"),
        (":%s/$/;/r\n", "a;\n"),
        (":2s/^/> /r\n", "a\n> "),
        (":$s/$/;/r\n", "a\n;"),
        ("G:s/^/> /r\n", "a\n> "),
        ("GV:s/^/> /r\n", "a\n> "),
        ("ggVG:s/^/> /r\n", "> a\n"),
    ] {
        let mut ws = session("a\n");

        press(&mut ws, keys);

        assert_eq!(text(&ws), after, "{keys:?}");
    }
}
