//! 横スクロールと、カーソルの追従（ADR-0012）の振る舞い。

use std::fs;

use super::Workspace;
use super::editing_tests::{TempDir, open, press, run_effects, type_keys};
use crate::{ByteOffset, KeyEvent};

const LINES: usize = 10;

fn left(ws: &Workspace) -> usize {
    ws.view().scroll_left_column().0
}

/// 表示中のビューの `(先頭の行, 左端の表示列)`。
fn position(ws: &Workspace) -> (usize, usize) {
    (ws.view().scroll_top_line(), left(ws))
}

fn follow(ws: &mut Workspace, columns: usize) {
    ws.follow_cursor(LINES, columns);
}

/// UIと同じように、1キーごとに追従する。
fn act(ws: &mut Workspace, keys: &str) {
    for key in keys.chars() {
        press(ws, &key.to_string());
        follow(ws, 20);
    }
}

fn act_key(ws: &mut Workspace, key: KeyEvent) {
    ws.handle_key(key);
    follow(ws, 20);
}

fn wheel(ws: &mut Workspace, lines: isize, columns: isize) {
    ws.scroll_by_lines(lines);
    ws.scroll_horizontally_by(columns, LINES, 20);
}

fn long_lines() -> Workspace {
    let mut ws = Workspace::from_text(&vec!["x".repeat(100); 60].join("\n"));
    follow(&mut ws, 20);
    ws
}

/// 描画されるカーソルの `(左端の表示列, 右端の次の表示列)`。
fn cursor_columns(ws: &Workspace) -> (usize, usize) {
    let line = ws
        .visible_lines(0..ws.document().buffer().line_count())
        .into_iter()
        .find(|line| line.cursor.is_some())
        .unwrap();
    let range = line.cursor.unwrap().range;
    let start = line.display.column_of(range.start);
    (start, line.display.column_of(range.end).max(start + 1))
}

fn assert_cursor_line_is_shown(ws: &Workspace) {
    let line = ws
        .document()
        .buffer()
        .byte_to_point(ws.view().selection().head)
        .line;
    let top = ws.view().scroll_top_line();
    assert!((top..top + LINES).contains(&line), "line {line}, top {top}");
}

#[test]
fn the_cursor_is_followed_with_a_margin_on_both_sides() {
    let mut ws = Workspace::from_text(&"a".repeat(100));

    act(&mut ws, "14l");
    assert_eq!(left(&ws), 0);

    act(&mut ws, "l");
    assert_eq!(left(&ws), 1);

    act(&mut ws, "$");
    assert_eq!(left(&ws), 99 + 1 + 5 - 20);

    // 表示範囲の余白より内側の移動では、スクロールしない。
    act(&mut ws, "5h");
    assert_eq!(left(&ws), 85);

    act(&mut ws, "20h");
    assert_eq!(left(&ws), 74 - 5);

    act(&mut ws, "0");
    assert_eq!(left(&ws), 0);
}

#[test]
fn wide_characters_after_tabs_and_emoji_stay_whole_at_the_right_edge() {
    let mut ws = Workspace::from_text("\t👨‍👩‍👧漢字漢字漢字");

    press(&mut ws, "f字l");
    follow(&mut ws, 8);

    assert_eq!(cursor_columns(&ws), (10, 12));
    // 幅2の文字の右側にも、左側と同じ3列の余白が残る。
    assert_eq!(left(&ws), 12 + 3 - 8);
}

#[test]
fn the_margin_shrinks_until_the_cursor_fits_a_narrow_viewport() {
    for (columns, expected) in [(4, 10 + 2 + 1 - 4), (2, 10), (1, 10)] {
        let mut ws = Workspace::from_text("abcdefghij漢klm");
        press(&mut ws, "f漢");

        follow(&mut ws, columns);

        assert_eq!(left(&ws), expected, "{columns} columns");
    }
}

#[test]
fn the_cursor_inside_the_ime_preedit_is_followed() {
    let mut ws = Workspace::from_text("abc");
    act(&mut ws, "A");

    ws.ime_replace_and_mark_text(None, &"あ".repeat(30), None);
    follow(&mut ws, 20);
    assert_eq!(cursor_columns(&ws).0, 3 + 60);
    assert_eq!(left(&ws), 63 + 1 + 5 - 20);

    // 変換中の文字列内でカーソルを先頭へ移す。
    ws.ime_replace_and_mark_text(None, &"あ".repeat(30), Some(0..0));
    follow(&mut ws, 20);
    assert_eq!(left(&ws), 0);
}

#[test]
fn opening_the_picker_during_a_scrolled_composition_returns_to_the_cursor() {
    let mut ws = Workspace::from_text("abc");
    act(&mut ws, "A");
    ws.ime_replace_and_mark_text(None, &"あ".repeat(30), None);
    follow(&mut ws, 20);

    ws.open_file_picker();
    follow(&mut ws, 20);
    assert_eq!(left(&ws), 0);

    act_key(&mut ws, KeyEvent::escape());
    assert_eq!(left(&ws), 0);
}

#[test]
fn wheel_scroll_keeps_the_cursor_and_stops_after_the_longest_line() {
    let mut ws = Workspace::from_text(&format!("short\n{}", "x".repeat(50)));

    wheel(&mut ws, 0, -3);
    assert_eq!(left(&ws), 0);

    wheel(&mut ws, 0, 12);
    assert_eq!(left(&ws), 12);

    wheel(&mut ws, 0, 1000);
    assert_eq!(left(&ws), 50 + 1 + 5 - 20);
    assert_eq!(ws.view().selection().head.0, 0);

    wheel(&mut ws, 0, -4);
    assert_eq!(left(&ws), 32);

    // 表示範囲が広がって上限を超えていても、右への操作で左へ戻さない。
    ws.scroll_horizontally_by(1, LINES, 80);
    assert_eq!(left(&ws), 32);
    ws.scroll_horizontally_by(-1000, LINES, 80);
    assert_eq!(left(&ws), 0);
}

#[test]
fn the_horizontal_limit_comes_from_the_visible_lines() {
    let mut lines = vec!["short".to_string(); 60];
    lines[50] = "x".repeat(200);
    let mut ws = Workspace::from_text(&lines.join("\n"));

    // 表示するのは40行目から49行目までで、長い行は含まれない。
    wheel(&mut ws, 40, 1000);
    assert_eq!(left(&ws), 0);

    wheel(&mut ws, 1, 1000);
    assert_eq!(left(&ws), 200 + 1 + 5 - 20);

    // 長い行が画面の外へ出ても、左へ戻らない。
    wheel(&mut ws, -41, 5);
    assert_eq!(left(&ws), 186);
}

#[test]
fn wheel_scroll_reaches_the_end_of_the_ime_preedit() {
    let mut ws = Workspace::from_text("abc");
    press(&mut ws, "A");
    ws.ime_replace_and_mark_text(None, &"あ".repeat(30), None);

    wheel(&mut ws, 0, 1000);

    assert_eq!(left(&ws), 63 + 1 + 5 - 20);
}

#[test]
fn switching_tabs_keeps_each_views_scrolled_position() {
    let mut ws = long_lines();
    let first = ws.active_view_id();
    wheel(&mut ws, 40, 30);
    let second = ws.add_view(ws.document().id()).unwrap();
    follow(&mut ws, 20);
    wheel(&mut ws, 3, 7);

    for switch in ["gt", "gT", "1gt", "  ", ":bn\n", ":bp\n", ":b#\n"] {
        act(&mut ws, switch);
        assert_eq!(ws.active_view_id(), first, "{switch:?}");
        assert_eq!(position(&ws), (40, 30), "{switch:?}");
        act(&mut ws, "gt");
        assert_eq!(position(&ws), (3, 7), "{switch:?}");
    }

    act_key(&mut ws, KeyEvent::ctrl_char('6'));
    assert_eq!(position(&ws), (40, 30));
    act(&mut ws, "gt");

    act(&mut ws, " b");
    act_key(&mut ws, KeyEvent::ctrl_char('p'));
    act(&mut ws, "\n");
    assert_eq!(ws.active_view_id(), first);
    assert_eq!(position(&ws), (40, 30));

    // 閉じた後に表示するタブも、位置を保つ。
    act(&mut ws, "gt:bd\n");
    assert_eq!(ws.tabs(), [first]);
    assert!(ws.view_by_id(second).is_none());
    assert_eq!(position(&ws), (40, 30));
}

#[test]
fn moving_returns_to_the_cursor_but_other_keys_keep_the_scrolled_position() {
    let mut ws = long_lines();
    wheel(&mut ws, 40, 30);

    for keys in ["g\x1b", ":\x1b", ":unknown\n"] {
        act(&mut ws, keys);
        assert_eq!(position(&ws), (40, 30), "{keys:?}");
    }

    // カーソルが動けない移動でも、カーソルの位置へ戻る。
    act(&mut ws, "h");
    assert_eq!(position(&ws), (0, 0));
}

#[test]
fn a_line_jump_in_a_background_tab_is_revealed_when_it_is_shown() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a");
    let b = dir.file("b.txt", &"line\n".repeat(100));
    let mut ws = open(&a, None, None);
    follow(&mut ws, 20);

    // 読み込み中にNormalモードを抜けたため、後ろのタブで開く。
    ws.open_path(&b, Some(80), None);
    type_keys(&mut ws, "i");
    run_effects(&mut ws);
    follow(&mut ws, 20);
    act(&mut ws, "\x1bgt");

    assert_eq!(ws.view().selection().head, ByteOffset(79 * "line\n".len()));
    assert_cursor_line_is_shown(&ws);
}

#[test]
fn opening_a_shown_file_again_reveals_the_cursor() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", &"line\n".repeat(100));
    let b = dir.file("b.txt", "b");
    let mut ws = open(&a, None, None);
    follow(&mut ws, 20);
    ws.scroll_by_lines(50);
    ws.open_path(&b, None, None);
    run_effects(&mut ws);
    follow(&mut ws, 20);

    ws.open_path(&a, None, None);
    follow(&mut ws, 20);

    assert_eq!(ws.view().scroll_top_line(), 0);
}

#[test]
fn a_cursor_moved_by_an_edit_in_another_view_is_revealed_on_return() {
    let mut ws = long_lines();
    let first = ws.active_view_id();
    act(&mut ws, "30G");
    ws.add_view(ws.document().id()).unwrap();
    follow(&mut ws, 20);

    act(&mut ws, &format!("O{}\x1b", "\n".repeat(30)));
    ws.activate_view(first);
    follow(&mut ws, 20);

    assert_cursor_line_is_shown(&ws);
}

#[test]
fn a_reload_that_moves_the_cursor_column_at_the_same_byte_is_followed() {
    let dir = TempDir::new();
    let path = dir.file("a.txt", &format!("{}b", "a".repeat(40)));
    let mut ws = open(&path, None, None);
    press(&mut ws, "$");
    follow(&mut ws, 80);
    assert_eq!(left(&ws), 0);

    fs::write(&path, format!("{}b", "\t".repeat(40))).unwrap();
    ws.check_external_changes();
    run_effects(&mut ws);
    follow(&mut ws, 80);

    assert_eq!(ws.view().selection().head, ByteOffset(40));
    assert_eq!(left(&ws), 160 + 1 + 5 - 80);
}

#[test]
fn deleting_long_text_pulls_every_view_back_when_it_is_shown() {
    let mut ws = Workspace::from_text(&format!("{}\n{}", "x".repeat(80), "y".repeat(30)));
    follow(&mut ws, 20);
    let first = ws.active_view_id();
    wheel(&mut ws, 0, 60);
    ws.add_view(ws.document().id()).unwrap();
    follow(&mut ws, 20);
    wheel(&mut ws, 0, 40);

    act(&mut ws, "dd");
    assert_eq!(left(&ws), 0);

    ws.activate_view(first);
    follow(&mut ws, 20);
    assert_eq!(left(&ws), 30 + 1 + 5 - 20);
}

#[test]
fn an_edit_that_keeps_a_longer_line_keeps_the_scrolled_position() {
    let mut ws = Workspace::from_text(&format!("abc\n{}", "x".repeat(80)));
    follow(&mut ws, 20);
    let first = ws.active_view_id();
    wheel(&mut ws, 0, 60);
    ws.add_view(ws.document().id()).unwrap();

    act(&mut ws, "x");
    ws.activate_view(first);
    follow(&mut ws, 20);

    assert_eq!(left(&ws), 60);
}

#[test]
fn reloading_shorter_content_pulls_the_view_back() {
    let dir = TempDir::new();
    let path = dir.file("a.txt", &"x".repeat(80));
    let mut ws = open(&path, None, None);
    follow(&mut ws, 20);
    wheel(&mut ws, 0, 60);

    fs::write(&path, "y".repeat(30)).unwrap();
    ws.check_external_changes();
    run_effects(&mut ws);
    follow(&mut ws, 20);

    assert_eq!(left(&ws), 30 + 1 + 5 - 20);
}
