//! 移動履歴の `Ctrl+o` / `Ctrl+i` と、位置を指定して開く操作（ADR-0017）の振る舞い。

use std::fs;

use super::Workspace;
use super::editing_tests::{TempDir, press, run_effects, type_keys};
use super::lifecycle_tests::{
    active_title, deliver, edit, open_all, perform, point, status, titles,
};
use crate::{KeyEvent, Point, TargetPosition};

fn back(ws: &mut Workspace) {
    ws.handle_key(KeyEvent::ctrl_char('o'));
    run_effects(ws);
}

fn forward(ws: &mut Workspace) {
    ws.handle_key(KeyEvent::ctrl_char('i'));
    run_effects(ws);
}

fn current_line(ws: &Workspace) -> String {
    let line = point(ws).line;
    ws.document().buffer().line_text(line).unwrap().into_owned()
}

/// 1から `last` までの数字を1行ずつ並べた本文。
fn numbered(last: usize) -> String {
    (1..=last).map(|n| format!("{n}\n")).collect()
}

#[test]
fn large_moves_in_a_file_are_retraced_with_ctrl_o_and_ctrl_i() {
    let mut ws = Workspace::from_text("fn alpha() {\n    beta();\n}\ngamma\nbeta\nend");
    press(&mut ws, "Ggg3G%/gamma\nj");

    let visited = [
        Point::new(4, 0),
        Point::new(0, 11),
        Point::new(2, 0),
        Point::new(0, 0),
        Point::new(5, 0),
        Point::new(0, 0),
    ];
    for &expected in &visited[1..] {
        back(&mut ws);
        assert_eq!(point(&ws), expected);
    }
    back(&mut ws);
    assert_eq!(point(&ws), Point::new(0, 0));
    assert_eq!(status(&ws), "Already at oldest position");

    for &expected in visited[..5].iter().rev() {
        forward(&mut ws);
        assert_eq!(point(&ws), expected);
    }
    forward(&mut ws);
    assert_eq!(point(&ws), Point::new(4, 0));
    assert_eq!(status(&ws), "Already at newest position");
}

#[test]
fn searching_for_the_word_under_the_cursor_is_recorded() {
    for (keys, landed) in [("*", Point::new(2, 0)), ("#", Point::new(0, 0))] {
        let mut ws = Workspace::from_text("beta\n    beta\nbeta");
        press(&mut ws, "jw");
        press(&mut ws, keys);
        assert_eq!(point(&ws), landed, "{keys}");

        back(&mut ws);
        assert_eq!(point(&ws), Point::new(1, 4), "{keys}");
    }
}

#[test]
fn small_moves_and_repeated_searches_are_not_recorded() {
    let mut ws = Workspace::from_text("a b\nbeta\nb\nbeta\nc\nbeta");
    press(&mut ws, "jjkllw");
    let before = point(&ws);
    back(&mut ws);
    assert_eq!(point(&ws), before);
    assert_eq!(status(&ws), "Already at oldest position");

    press(&mut ws, "gg/beta\nnn");
    assert_eq!(point(&ws), Point::new(5, 0));
    back(&mut ws);
    assert_eq!(point(&ws), Point::new(0, 0));
}

#[test]
fn a_new_jump_from_the_middle_of_the_history_drops_the_newer_entries() {
    let mut ws = Workspace::from_text(&numbered(20));
    press(&mut ws, "5G10G15G");
    back(&mut ws);
    back(&mut ws);
    assert_eq!(point(&ws).line, 4);

    press(&mut ws, "G");
    forward(&mut ws);
    assert_eq!(status(&ws), "Already at newest position");
    back(&mut ws);
    assert_eq!(point(&ws).line, 4);
    back(&mut ws);
    assert_eq!(point(&ws).line, 0);
}

#[test]
fn consecutive_jumps_from_one_line_keep_only_the_latest_position() {
    let mut ws = Workspace::from_text(&"text\n".repeat(20));
    press(&mut ws, "5G10G5kll15G");
    back(&mut ws);
    back(&mut ws);
    assert_eq!(point(&ws), Point::new(0, 0));

    forward(&mut ws);
    assert_eq!(point(&ws), Point::new(4, 2));
}

#[test]
fn the_history_keeps_a_hundred_entries() {
    let mut ws = Workspace::from_text(&numbered(200));
    for line in 2..=121 {
        press(&mut ws, &format!("{line}G"));
    }

    for _ in 0..150 {
        back(&mut ws);
    }

    assert_eq!(status(&ws), "Already at oldest position");
    assert_eq!(point(&ws).line, 21);
}

#[test]
fn moving_between_files_is_retraced_but_switching_tabs_is_not_recorded() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a1\na2");
    let b = dir.file("b.txt", "b1\nb2");
    let c = dir.file("c.txt", "c1\nc2");
    let mut ws = open_all(&[&a, &b]);
    press(&mut ws, "gt");
    back(&mut ws);
    assert_eq!(active_title(&ws), "a.txt");
    assert_eq!(status(&ws), "Already at oldest position");

    press(&mut ws, "jgtj");
    edit(&mut ws, &c);

    for (title, line) in [("b.txt", 1), ("a.txt", 0)] {
        back(&mut ws);
        assert_eq!((active_title(&ws).as_str(), point(&ws).line), (title, line));
    }
    for (title, line) in [("b.txt", 1), ("c.txt", 0)] {
        forward(&mut ws);
        assert_eq!((active_title(&ws).as_str(), point(&ws).line), (title, line));
    }
}

#[test]
fn files_chosen_in_the_pickers_can_be_left_with_ctrl_o() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a1\na2");
    dir.file("b.txt", "b1\nb2");
    let mut ws = Workspace::new_in_directory(&dir.0);
    edit(&mut ws, &a);
    press(&mut ws, "j");

    ws.open_file_picker();
    run_effects(&mut ws);
    ws.commit_text_input("b.txt");
    run_effects(&mut ws);
    press(&mut ws, "\nj");
    assert_eq!(active_title(&ws), "b.txt");

    ws.open_buffer_picker();
    ws.commit_text_input("a.txt");
    run_effects(&mut ws);
    press(&mut ws, "\n");
    assert_eq!(active_title(&ws), "a.txt");

    back(&mut ws);
    assert_eq!((active_title(&ws).as_str(), point(&ws).line), ("b.txt", 1));
    forward(&mut ws);
    assert_eq!((active_title(&ws).as_str(), point(&ws).line), ("a.txt", 1));
}

#[test]
fn a_closed_file_is_opened_again_to_return_to_it() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a1\na2\na3");
    let b = dir.file("b.txt", "b1");
    let mut ws = open_all(&[&a]);
    press(&mut ws, "jl");
    edit(&mut ws, &b);
    press(&mut ws, "1gt:bd\n");
    assert_eq!(titles(&ws), ["b.txt"]);

    back(&mut ws);
    assert_eq!(titles(&ws), ["b.txt", "a.txt"]);
    assert_eq!(active_title(&ws), "a.txt");
    assert_eq!(point(&ws), Point::new(1, 1));

    forward(&mut ws);
    assert_eq!(active_title(&ws), "b.txt");
}

#[test]
fn a_deleted_file_is_reported_and_skipped() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a1");
    let b = dir.file("b.txt", "b1");
    let c = dir.file("c.txt", "c1");
    let mut ws = open_all(&[&a, &b, &c]);
    press(&mut ws, "2gt:bd\n");
    fs::remove_file(&b).unwrap();
    assert_eq!(active_title(&ws), "c.txt");

    back(&mut ws);
    assert!(status(&ws).starts_with("File not found:"));
    assert!(status(&ws).ends_with("b.txt"));
    assert_eq!(active_title(&ws), "a.txt");
    assert_eq!(titles(&ws), ["a.txt", "c.txt"]);

    forward(&mut ws);
    assert_eq!(active_title(&ws), "c.txt");
}

#[test]
fn recorded_lines_follow_insertions_deletions_and_undo_above_them() {
    let mut ws = Workspace::from_text(&numbered(30));
    press(&mut ws, "20GggOnew\x1b");
    back(&mut ws);
    assert_eq!((current_line(&ws).as_str(), point(&ws).line), ("20", 20));

    press(&mut ws, "gg3dd");
    back(&mut ws);
    assert_eq!((current_line(&ws).as_str(), point(&ws).line), ("20", 17));

    press(&mut ws, "ggu");
    back(&mut ws);
    assert_eq!((current_line(&ws).as_str(), point(&ws).line), ("20", 20));
}

#[test]
fn undo_brings_a_recorded_line_back_after_it_was_deleted() {
    let mut ws = Workspace::from_text("a\nb\nc\nd");
    press(&mut ws, "jggjdduk");

    back(&mut ws);

    assert_eq!((current_line(&ws).as_str(), point(&ws).line), ("b", 1));
}

#[test]
fn an_entry_of_a_deleted_last_line_is_skipped_when_it_falls_on_the_cursor_line() {
    let mut ws = Workspace::from_text("a\nb\nc");
    press(&mut ws, "Gggjjdd");

    back(&mut ws);

    assert_eq!((current_line(&ws).as_str(), point(&ws).line), ("a", 0));
}

#[test]
fn a_line_recorded_in_text_that_can_no_longer_be_redone_is_still_followed() {
    let mut ws = Workspace::from_text("1\n2\n3\n4\n5");
    press(&mut ws, "Oa\nb\x1b5GgguOx\x1b");

    back(&mut ws);

    assert_eq!(current_line(&ws), "3");
}

#[test]
fn discarding_unsaved_edits_returns_entries_to_their_saved_lines() {
    // 記録した行の上への追加、記録した行の削除、保存後の追加、保存した内容をRedoから捨てた後。
    for edits in [
        "kOnew\x1b",
        "kdddd",
        "kOnew\x1b:w\nOmore\x1b",
        "kOnew\x1b:w\nuOx\ny\x1b",
    ] {
        for discard in [":bd!\n", ":e!\n"] {
            let dir = TempDir::new();
            let a = dir.file("a.txt", "a1\na2\na3");
            let b = dir.file("b.txt", "b1");
            let mut ws = open_all(&[&a]);
            press(&mut ws, "j");
            edit(&mut ws, &b);
            press(&mut ws, "gt");
            press(&mut ws, edits);
            press(&mut ws, discard);

            back(&mut ws);

            assert_eq!(current_line(&ws), "a2", "{edits:?} {discard:?}");
        }
    }
}

#[cfg(unix)]
#[test]
fn an_entry_of_a_closed_link_follows_the_file_reopened_under_its_own_path() {
    use std::os::unix::fs::symlink;

    let dir = TempDir::new();
    let a = dir.file("a.txt", "a1\na2\na3");
    let link = dir.0.join("link.txt");
    symlink(&a, &link).unwrap();
    let b = dir.file("b.txt", "b1");
    let mut ws = open_all(&[&link]);
    press(&mut ws, "j");
    edit(&mut ws, &b);
    press(&mut ws, "1gt:bd\n");
    edit(&mut ws, &a);
    press(&mut ws, "Onew\x1b");

    back(&mut ws);
    assert_eq!(active_title(&ws), "b.txt");
    back(&mut ws);

    assert_eq!(active_title(&ws), "a.txt");
    assert_eq!(current_line(&ws), "a2");
}

#[test]
fn entries_of_a_reopened_file_follow_its_edits_again() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a1\na2\na3");
    let b = dir.file("b.txt", "b1");
    let mut ws = open_all(&[&a]);
    press(&mut ws, "j");
    edit(&mut ws, &b);
    press(&mut ws, "1gt:bd\n");
    edit(&mut ws, &a);
    press(&mut ws, "Onew\x1b");

    back(&mut ws);
    assert_eq!(active_title(&ws), "b.txt");
    back(&mut ws);
    assert_eq!((current_line(&ws).as_str(), point(&ws).line), ("a2", 2));
}

#[test]
fn an_unnamed_buffer_is_reopened_under_the_name_it_was_saved_with() {
    let dir = TempDir::new();
    let other = dir.file("other.txt", "other");
    let mut ws = Workspace::new_in_directory(&dir.0);
    press(&mut ws, "ione\ntwo\nthree\x1bggG:w new.rs\n");
    edit(&mut ws, &other);
    press(&mut ws, "1gt:bd\n");
    assert_eq!(titles(&ws), ["other.txt"]);

    back(&mut ws);
    assert_eq!((active_title(&ws).as_str(), point(&ws).line), ("new.rs", 2));
    back(&mut ws);
    assert_eq!((active_title(&ws).as_str(), point(&ws).line), ("new.rs", 0));
}

#[test]
fn an_unnamed_buffer_cannot_be_returned_to_after_it_is_closed() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a1");
    let mut ws = Workspace::new();
    press(&mut ws, "ione\ntwo\x1bgg");
    edit(&mut ws, &a);
    press(&mut ws, "1gt:bd!\n");

    back(&mut ws);

    assert_eq!(titles(&ws), ["a.txt"]);
    assert_eq!(status(&ws), "Already at oldest position");
}

#[test]
fn a_history_reopen_is_dropped_when_the_user_moves_on_before_it_finishes() {
    // 大きな移動は移る前の位置を追加するため、閉じたファイルは1つ遠くなる。
    for (keys, steps) in [
        ("G", 2),
        ("/b3\n", 2),
        ("gt", 1),
        ("i\x1b", 1),
        ("v\x1b", 1),
        ("dd", 1),
        ("x", 1),
    ] {
        let dir = TempDir::new();
        let a = dir.file("a.txt", "a1\na2");
        let b = dir.file("b.txt", "b1\nb2\nb3");
        let c = dir.file("c.txt", "c1");
        let mut ws = open_all(&[&c, &a]);
        press(&mut ws, "j");
        edit(&mut ws, &b);
        press(&mut ws, "2gt:bd\n");

        ws.handle_key(KeyEvent::ctrl_char('o'));
        let reopening = ws.take_effects();
        type_keys(&mut ws, keys);
        let shown = active_title(&ws);
        deliver(&mut ws, perform(reopening));
        run_effects(&mut ws);
        assert_eq!(active_title(&ws), shown, "{keys:?}");
        assert_eq!(titles(&ws), ["c.txt", "b.txt"], "{keys:?}");

        for _ in 0..steps {
            back(&mut ws);
        }
        assert_eq!(
            (active_title(&ws).as_str(), point(&ws).line),
            ("a.txt", 1),
            "{keys:?}"
        );
    }
}

#[test]
fn a_file_still_loading_opens_in_the_background_after_the_user_jumps() {
    for keys in ["G", "gg", "/a2\n", "i\x1b", "v\x1b"] {
        let dir = TempDir::new();
        let a = dir.file("a.txt", "a1\na2");
        let b = dir.file("b.txt", "b1");
        let mut ws = open_all(&[&a]);

        ws.open_path(&b, None, None);
        let loading = ws.take_effects();
        type_keys(&mut ws, keys);
        deliver(&mut ws, perform(loading));

        assert_eq!(active_title(&ws), "a.txt", "{keys:?}");
        assert_eq!(titles(&ws), ["a.txt", "b.txt"], "{keys:?}");
        assert!(status(&ws).contains("background tab"), "{keys:?}");
    }
}

#[test]
fn a_position_in_an_unopened_file_is_resolved_after_it_is_loaded() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a1");
    let b = dir.file("b.txt", "first\n\u{1F600}日本\n");
    for (position, expected) in [
        (
            TargetPosition::Utf16 {
                line: 1,
                utf16_col: 3,
            },
            Point::new(1, 7),
        ),
        (
            TargetPosition::Byte {
                line: 1,
                byte_col: 5,
            },
            Point::new(1, 4),
        ),
        (TargetPosition::Line { line: 2 }, Point::new(1, 0)),
    ] {
        let mut ws = open_all(&[&a]);

        ws.open_at(&b, Some(position));
        run_effects(&mut ws);

        assert_eq!(active_title(&ws), "b.txt", "{position:?}");
        assert_eq!(point(&ws), expected, "{position:?}");
        back(&mut ws);
        assert_eq!(active_title(&ws), "a.txt", "{position:?}");
    }
}
