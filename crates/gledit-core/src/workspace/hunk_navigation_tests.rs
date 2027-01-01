//! 本文の `]c` / `[c` によるハンク移動と、`<Space>hp` のハンクプレビュー（ADR-0037）の振る舞い。

use std::fs;

use super::editing_tests::{TempDir, press, run_with_line_diff, type_keys};
use super::lifecycle_tests::{status, text};
use super::{Focus, PaneFocus, PopupKind, Workspace};
use crate::{
    DIFF_LINE_LIMIT, KeyEvent, PopupLineKind, VimMode, VimOutcome, WorkspaceEffect, WorkspaceEvent,
    parse_document_diff,
};

const CONTENT: &str =
    "package main\n\n    func a() {}\nkeep1\nadded1\nadded2\nkeep2\nkeep3\n\nkeep4\n";
/// 行2が置き換え、行4と5が追加、行6の下が削除、空の行8が追加。
const DIFF: &str = "@@ -3 +3 @@
-old a
+    func a() {}
@@ -4,0 +5,2 @@
+added1
+added2
@@ -6 +7,0 @@
-gone
@@ -7,0 +9 @@
+
";

fn opened(diff: &str) -> (TempDir, Workspace) {
    let dir = TempDir::new();
    let path = dir.file("a.txt", CONTENT);
    let mut ws = Workspace::new();
    ws.open_path(&path, None, None);
    run_with_line_diff(
        &mut ws,
        &parse_document_diff(diff.as_bytes(), DIFF_LINE_LIMIT),
    );
    (dir, ws)
}

/// カーソルの `(行, 行内のバイト位置)`。
fn cursor(ws: &Workspace) -> (usize, usize) {
    let point = ws
        .document()
        .buffer()
        .byte_to_point(ws.view().selection().head);
    (point.line, point.byte_col)
}

#[track_caller]
fn popup_lines(ws: &Workspace) -> Vec<String> {
    let popup = ws.popup().expect("a popup");
    popup.lines.iter().map(|line| line.text.clone()).collect()
}

#[track_caller]
fn popup_kinds(ws: &Workspace) -> Vec<PopupLineKind> {
    let popup = ws.popup().expect("a popup");
    popup.lines.iter().map(|line| line.kind).collect()
}

/// 各行の注意書き。
#[track_caller]
fn popup_warnings(ws: &Workspace) -> Vec<Option<&str>> {
    let popup = ws.popup().expect("a popup");
    popup.lines.iter().map(|line| line.warning).collect()
}

const UNSAVED: Option<&str> = Some("saved; unsaved edits");

fn jump_back(ws: &mut Workspace) {
    ws.handle_key(KeyEvent::ctrl_char('o'));
}

#[test]
fn bracket_c_moves_to_the_first_non_blank_of_each_hunk_and_wraps_around() {
    let (_dir, mut ws) = opened(DIFF);

    for (keys, at, message) in [
        ("]c", (2, 4), "Hunk 1/4"),
        ("]c", (4, 0), "Hunk 2/4"),
        // 削除のみのハンクは、削除した位置の直前の行に停止する。
        ("]c", (6, 0), "Hunk 3/4"),
        ("]c", (8, 0), "Hunk 4/4"),
        ("]c", (2, 4), "Hunk 1/4 (wrapped)"),
        ("[c", (8, 0), "Hunk 4/4 (wrapped)"),
        ("[c", (6, 0), "Hunk 3/4"),
        // ハンクの途中の行からは、そのハンクの先頭か、次のハンクへ移る。
        ("6G[c", (4, 0), "Hunk 2/4"),
        ("6G]c", (6, 0), "Hunk 3/4"),
    ] {
        press(&mut ws, keys);

        assert_eq!(cursor(&ws), at, "{keys:?}");
        assert_eq!(status(&ws), message, "{keys:?}");
    }
}

#[test]
fn hunk_moves_can_be_retraced_with_ctrl_o() {
    let (_dir, mut ws) = opened(DIFF);
    press(&mut ws, "]c]c");

    jump_back(&mut ws);
    assert_eq!(cursor(&ws), (2, 4));
    jump_back(&mut ws);
    assert_eq!(cursor(&ws), (0, 0));

    // 反対の端への折り返しも、移動履歴に残る。
    press(&mut ws, "[c");
    assert_eq!(cursor(&ws), (8, 0));
    jump_back(&mut ws);
    assert_eq!(cursor(&ws), (0, 0));
}

#[test]
fn hunk_keys_without_changes_keep_the_cursor_and_say_so() {
    let (_dir, mut ws) = opened("");
    press(&mut ws, "3G");

    for keys in ["]c", "[c"] {
        press(&mut ws, keys);

        assert_eq!(cursor(&ws), (2, 4), "{keys:?}");
        assert_eq!(status(&ws), "No git changes", "{keys:?}");
    }
}

#[test]
fn a_pending_operator_does_not_turn_into_a_hunk_move() {
    let (_dir, mut ws) = opened(DIFF);

    press(&mut ws, "d]c\x1b");

    assert_eq!(cursor(&ws), (0, 0));
    assert_eq!(text(&ws), CONTENT.trim_end_matches('\n'));
}

#[test]
fn hunks_that_share_a_stop_line_are_visited_together() {
    let (_dir, mut ws) = opened(DIFF);
    // 2行目より後ろを削除すると、置き換えと削除のハンクが同じ停止行に並ぶ。
    press(&mut ws, "3GdGgg");
    assert_eq!(ws.document().hunks().len(), 2);

    press(&mut ws, "]c");
    assert_eq!(cursor(&ws), (1, 0));
    assert_eq!(status(&ws), "Hunk 1-2/2");

    press(&mut ws, "]c");
    assert_eq!(cursor(&ws), (1, 0));
    assert_eq!(status(&ws), "Hunk 1-2/2 (wrapped)");

    press(&mut ws, "[c");
    assert_eq!(cursor(&ws), (1, 0));
    assert_eq!(status(&ws), "Hunk 1-2/2 (wrapped)");

    press(&mut ws, " hp");
    assert_eq!(
        popup_lines(&ws),
        [
            "Hunk 1/2 (Deleted -1 +1)",
            "- old a",
            "Hunk 2/2 (Deleted -1 +0)",
            "- gone",
        ]
    );
    use PopupLineKind::{Header, Removed};
    assert_eq!(popup_kinds(&ws), [Header, Removed, Header, Removed]);
    assert_eq!(popup_warnings(&ws), [UNSAVED, None, UNSAVED, None]);
}

#[test]
fn a_hunk_past_the_end_of_the_text_stops_at_the_last_line() {
    // 外部で行が増えたファイルの差分は、再読み込みの前の本文より後ろの行を指す。
    let (_dir, mut ws) = opened("@@ -0,0 +50 @@\n+appended outside\n");

    press(&mut ws, "]c");
    assert_eq!(cursor(&ws), (9, 0));
    press(&mut ws, "]c");
    assert_eq!(status(&ws), "Hunk 1/1 (wrapped)");

    press(&mut ws, " hp");
    assert_eq!(popup_lines(&ws)[0], "Hunk 1/1 (Added -0 +1) [saved]");
}

/// ディスクの内容を書き換えてから保存し、表示された保存の失敗を返す。
fn fail_to_save(dir: &TempDir, ws: &mut Workspace, diff: &str) -> String {
    fs::write(dir.0.join("a.txt"), "changed outside\n").unwrap();
    ws.save(false);
    run_with_line_diff(ws, &parse_document_diff(diff.as_bytes(), DIFF_LINE_LIMIT));
    let failure = status(ws).to_string();
    assert!(failure.contains(":w!"), "{failure}");
    failure
}

#[test]
fn hunk_commands_keep_a_save_failure_on_screen() {
    for (diff, before, keys, at, shows_popup) in [
        (DIFF, "", "]c", (2, 4), false),
        ("", "", "[c", (0, 0), false),
        (DIFF, "3G", " hp", (2, 4), true),
        (DIFF, "", " hp", (0, 0), false),
    ] {
        let (dir, mut ws) = opened(diff);
        press(&mut ws, before);
        let failure = fail_to_save(&dir, &mut ws, diff);

        press(&mut ws, keys);

        assert_eq!(cursor(&ws), at, "{keys:?}");
        assert_eq!(status(&ws), failure, "{keys:?}");
        assert_eq!(ws.popup().is_some(), shows_popup, "{keys:?}");
    }
}

#[test]
fn space_hp_shows_what_the_hunk_at_the_cursor_replaced() {
    use PopupLineKind::{Header, Note, Removed};
    let cases: [(&str, [&str; 2], [PopupLineKind; 2]); 3] = [
        (
            "3G",
            ["Hunk 1/4 (Modified -1 +1) [saved]", "- old a"],
            [Header, Removed],
        ),
        // 追加ハンクは、範囲内のどの行からも表示できる。
        (
            "6G",
            [
                "Hunk 2/4 (Added -0 +2) [saved]",
                "(Added lines; no previous content in HEAD)",
            ],
            [Header, Note],
        ),
        (
            "7G",
            ["Hunk 3/4 (Deleted -1 +0) [saved]", "- gone"],
            [Header, Removed],
        ),
    ];
    for (keys, expected, kinds) in cases {
        let (_dir, mut ws) = opened(DIFF);
        press(&mut ws, keys);

        press(&mut ws, " hp");

        assert_eq!(popup_lines(&ws), expected, "{keys:?}");
        assert_eq!(popup_kinds(&ws), kinds, "{keys:?}");
        assert_eq!(popup_warnings(&ws), [None, None], "{keys:?}");
        let popup = ws.popup().expect("a popup");
        assert_eq!(popup.kind, PopupKind::GitHunk);
        assert_eq!(popup.anchor, ws.view().selection().head);
        assert_eq!(ws.active_focus(), Focus::Pane(PaneFocus::Editor));
        assert!(!ws.accepts_text_input());
        assert_eq!(ws.vim().mode(), VimMode::Normal);
    }
}

#[test]
fn space_hp_away_from_any_hunk_says_so_without_a_popup() {
    let (_dir, mut ws) = opened(DIFF);

    for keys in ["1G", "4G", "8G", "10G"] {
        press(&mut ws, keys);

        press(&mut ws, " hp");

        assert_eq!(ws.popup(), None, "{keys:?}");
        assert_eq!(status(&ws), "No git hunk at cursor", "{keys:?}");
    }
}

#[test]
fn only_p_completes_the_space_h_prefix() {
    let (_dir, mut ws) = opened(DIFF);
    press(&mut ws, "3G");

    for keys in [" hx", " h\x1b"] {
        press(&mut ws, keys);

        assert_eq!(ws.popup(), None, "{keys:?}");
        assert!(!ws.vim().has_pending(), "{keys:?}");
        assert_eq!(cursor(&ws), (2, 4), "{keys:?}");
    }
    assert_eq!(text(&ws), CONTENT.trim_end_matches('\n'));
}

#[test]
fn a_preview_follows_unsaved_edits_and_says_that_the_diff_is_of_the_saved_file() {
    let (_dir, mut ws) = opened(DIFF);

    press(&mut ws, "ggOx\x1b4G hp");
    assert_eq!(popup_lines(&ws), ["Hunk 1/4 (Modified -1 +1)", "- old a"]);
    assert_eq!(popup_warnings(&ws), [UNSAVED, None]);

    press(&mut ws, "\x1bu3G hp");
    assert_eq!(
        popup_lines(&ws),
        ["Hunk 1/4 (Modified -1 +1) [saved]", "- old a"]
    );
    assert_eq!(popup_warnings(&ws), [None, None]);
}

/// 先頭の行より前にあった `removed` を削除したハンクだけの差分。
fn deletion_before_the_first_line(removed: &[String]) -> String {
    let body: String = removed.iter().map(|line| format!("-{line}\n")).collect();
    format!("@@ -1,{} +0,0 @@\n{body}", removed.len())
}

#[test]
fn removed_lines_are_expanded_and_wrapped_within_72_columns() {
    let removed = [
        "\treturn".to_string(),
        "x\u{c}y".to_string(),
        "a".repeat(80),
        // 全角は2列を占め、残りが1列なら次の行へ送る。
        "a".repeat(69) + "日本",
        "a".repeat(69) + "\tb",
        String::new(),
    ];
    let (_dir, mut ws) = opened(&deletion_before_the_first_line(&removed));

    press(&mut ws, " hp");

    assert_eq!(
        popup_lines(&ws),
        [
            "Hunk 1/1 (Deleted -6 +0) [saved]".to_string(),
            // タブは、削除した行の先頭を基準に展開する。
            "-     return".to_string(),
            "- x\u{fffd}y".to_string(),
            "- ".to_string() + &"a".repeat(70),
            "a".repeat(10),
            "- ".to_string() + &"a".repeat(69),
            "日本".to_string(),
            // 展開したタブは、行の境目で分ける。
            "- ".to_string() + &"a".repeat(69) + " ",
            "  b".to_string(),
            "- ".to_string(),
        ]
    );
    // 行頭に `- ` がない折り返した行も、削除した行。
    assert_eq!(popup_kinds(&ws)[1..], [PopupLineKind::Removed; 9]);
}

#[test]
fn a_preview_over_16_rows_counts_the_rows_left_out() {
    let removed: Vec<String> = (1..=20).map(|number| number.to_string()).collect();
    let (_dir, mut ws) = opened(&deletion_before_the_first_line(&removed));

    press(&mut ws, " hp");

    let lines = popup_lines(&ws);
    assert_eq!(lines.len(), 16);
    assert_eq!(lines[14], "- 14");
    assert_eq!(lines[15], "… (6 more lines)");
    assert_eq!(popup_kinds(&ws)[15], PopupLineKind::Omission);
    assert_eq!(ws.popup().expect("a popup").truncated_lines, 6);
}

#[test]
fn a_single_very_long_removed_line_keeps_15_rows_and_counts_the_rest() {
    // 全角は2列を占めるため、1行に入る数が半分になる。
    for (removed, first_row, next_row, hidden) in [
        ("a".repeat(5000), "a".repeat(70), "a".repeat(72), 56),
        ("あ".repeat(3000), "あ".repeat(35), "あ".repeat(36), 70),
    ] {
        let (_dir, mut ws) = opened(&deletion_before_the_first_line(&[removed]));

        press(&mut ws, " hp");

        let mut expected = vec![
            "Hunk 1/1 (Deleted -1 +0) [saved]".to_string(),
            format!("- {first_row}"),
        ];
        expected.resize(15, next_row);
        expected.push(format!("… ({hidden} more lines)"));
        assert_eq!(popup_lines(&ws), expected);
        assert_eq!(popup_kinds(&ws)[1..15], [PopupLineKind::Removed; 14]);
        assert_eq!(ws.popup().expect("a popup").truncated_lines, hidden);
    }
}

#[test]
fn a_hunk_preview_closes_with_escape_or_the_next_operation() {
    let (_dir, mut ws) = opened(DIFF);

    press(&mut ws, "3G hp");
    assert_eq!(ws.handle_key(KeyEvent::escape()), VimOutcome::Consumed);
    assert_eq!(ws.popup(), None);

    press(&mut ws, " hp");
    press(&mut ws, "l");
    assert_eq!(ws.popup(), None);
    assert_eq!(cursor(&ws), (2, 5));
}

/// 行の差分の取得は結果を返さずに取り出し、それ以外の外部処理はすべて実行する。
fn hold_line_diffs(ws: &mut Workspace) -> Vec<WorkspaceEvent> {
    let mut held = Vec::new();
    loop {
        let effects = ws.take_effects();
        if effects.is_empty() {
            return held;
        }
        for effect in effects {
            match effect {
                WorkspaceEffect::LoadDocumentDiff {
                    request,
                    document,
                    path,
                    ..
                } => held.push(WorkspaceEvent::DocumentDiffLoaded {
                    request,
                    document,
                    path,
                    result: Ok(parse_document_diff(DIFF.as_bytes(), DIFF_LINE_LIMIT)),
                    head: None,
                }),
                effect => {
                    if let Some(event) = effect.run() {
                        ws.handle_event(event);
                    }
                }
            }
        }
    }
}

#[test]
fn a_new_line_diff_of_the_shown_document_closes_its_hunk_preview() {
    let (dir, mut ws) = opened(DIFF);
    let other = dir.file("b.txt", "other\n");
    ws.open_path(&other, None, None);
    let of_other = hold_line_diffs(&mut ws);
    assert_eq!(of_other.len(), 1);
    type_keys(&mut ws, "gT");
    run_with_line_diff(
        &mut ws,
        &parse_document_diff(DIFF.as_bytes(), DIFF_LINE_LIMIT),
    );
    press(&mut ws, "3G hp");

    for event in of_other {
        ws.handle_event(event);
    }
    assert!(ws.popup().is_some(), "another document");

    ws.check_external_changes();
    let of_shown = hold_line_diffs(&mut ws);
    assert_eq!(of_shown.len(), 1);
    assert!(ws.popup().is_some(), "waiting for the diff");

    for event in of_shown {
        ws.handle_event(event);
    }
    assert_eq!(ws.popup(), None);
}
