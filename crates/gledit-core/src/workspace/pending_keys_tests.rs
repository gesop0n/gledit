//! 入力途中のキー列の表示（ADR-0040）の振る舞い。

use super::Workspace;
use super::editing_tests::{press, type_keys};
use super::picker_tests::project;
use crate::vim::KeyEvent;

fn pending(ws: &Workspace) -> Option<String> {
    ws.pending_keys()
}

fn ctrl_w(ws: &mut Workspace) {
    ws.handle_key(KeyEvent::ctrl_char('w'));
}

#[test]
fn an_incomplete_editor_sequence_is_shown_until_it_resolves_or_is_rejected() {
    let cases = [
        ("2", "2", "j"),
        ("10", "10", "j"),
        ("d", "d", "d"),
        ("c", "c", "c"),
        ("y", "y", "y"),
        (">", ">", ">"),
        ("<", "<", "<"),
        ("2d", "2d", "d"),
        ("d2", "d2", "w"),
        ("2d3", "2d3", "w"),
        ("di", "di", "w"),
        ("ca", "ca", "w"),
        ("g", "g", "g"),
        ("g", "g", "q"),
        ("dg", "dg", "g"),
        ("f", "f", "a"),
        ("F", "F", "a"),
        ("t", "t", "a"),
        ("T", "T", "a"),
        ("d2f", "d2f", "a"),
        ("\"", "\"", "q"),
        ("2\"", "2\"", "q"),
        ("\"+", "\"+", "p"),
        ("\"*", "\"+", "p"),
        ("\"+2d", "\"+2d", "d"),
        (" ", "Space", " "),
        (" h", "Space h", "p"),
        ("]", "]", "c"),
        ("[", "[", "d"),
        ("vi", "i", "w"),
        ("va", "a", "w"),
        ("v2", "2", "l"),
    ];
    for (keys, shown, last) in cases {
        let mut ws = Workspace::from_text("abc abc\nabc");
        press(&mut ws, keys);
        assert_eq!(pending(&ws).as_deref(), Some(shown), "{keys:?}");
        press(&mut ws, last);
        assert_eq!(pending(&ws), None, "{keys:?} + {last:?}");
    }
}

#[test]
fn ctrl_w_is_shown_until_the_pane_key() {
    let mut ws = Workspace::new();

    ctrl_w(&mut ws);
    assert_eq!(pending(&ws).as_deref(), Some("Ctrl+w"));

    press(&mut ws, "w");
    assert_eq!(pending(&ws), None);
}

#[test]
fn escape_removes_the_pending_keys() {
    for keys in ["2d", "di", "f", " ", " h", "\"+", "]", "vg"] {
        let mut ws = Workspace::from_text("abc");
        press(&mut ws, keys);
        assert!(pending(&ws).is_some(), "{keys:?}");
        press(&mut ws, "\x1b");
        assert_eq!(pending(&ws), None, "{keys:?}");
    }

    let mut ws = Workspace::new();
    ctrl_w(&mut ws);
    press(&mut ws, "\x1b");
    assert_eq!(pending(&ws), None);
}

#[test]
fn nothing_is_pending_while_text_is_typed_in_insert_mode_or_the_command_line() {
    let mut ws = Workspace::from_text("abc");
    for keys in [
        "i", "2d", "\x1b", "ciw", "\x1b", ":", "2d", "\x08", "\x08", "\n", "/", "g", "\x1b",
    ] {
        press(&mut ws, keys);
        assert_eq!(pending(&ws), None, "after {keys:?}");
    }
}

#[test]
fn the_sidebar_shows_its_own_pending_keys() {
    let dir = project(&["a.txt"]);
    let mut ws = Workspace::new_in_directory(&dir.0);
    press(&mut ws, " e");

    for (key, shown) in [(" ", "Space"), ("g", "g"), ("z", "z")] {
        press(&mut ws, key);
        assert_eq!(pending(&ws).as_deref(), Some(shown), "{key:?}");
        press(&mut ws, "\x1b");
        assert_eq!(pending(&ws), None, "{key:?}");
    }

    ctrl_w(&mut ws);
    assert_eq!(pending(&ws).as_deref(), Some("Ctrl+w"));
    press(&mut ws, "l");
    assert_eq!(pending(&ws), None);
}

#[test]
fn the_git_view_shows_its_own_pending_keys() {
    let mut ws = Workspace::new();
    // 表示だけを確かめるため、`git` の要求は実行しない。
    type_keys(&mut ws, " g");

    let changes = [(" ", "Space", "x"), ("g", "g", "g")];
    let diff = [("]", "]", "c"), ("[", "[", "c"), ("z", "z", "l")];
    for (pane_key, cases) in [("", &changes[..]), ("l", &diff[..])] {
        type_keys(&mut ws, pane_key);
        for &(key, shown, last) in cases {
            type_keys(&mut ws, key);
            assert_eq!(pending(&ws).as_deref(), Some(shown), "{key:?}");
            type_keys(&mut ws, last);
            assert_eq!(pending(&ws), None, "{key:?} + {last:?}");

            type_keys(&mut ws, key);
            type_keys(&mut ws, "\x1b");
            assert_eq!(pending(&ws), None, "{key:?} + Esc");
        }
    }
}

#[test]
fn losing_window_focus_removes_the_pending_keys_of_every_pane() {
    let dir = project(&["a.txt"]);
    let mut ws = Workspace::new_in_directory(&dir.0);
    let cases = [
        ("", "2d", "2d"),
        ("", " h", "Space h"),
        (" e", " ", "Space"),
        (" g", "g", "g"),
    ];
    for (open, keys, shown) in cases {
        type_keys(&mut ws, open);
        type_keys(&mut ws, keys);
        assert_eq!(pending(&ws).as_deref(), Some(shown), "{keys:?}");

        ws.on_focus_lost();

        assert_eq!(pending(&ws), None, "{keys:?}");
    }
}

#[test]
fn a_picker_hides_the_pending_keys_and_closing_it_does_not_bring_them_back() {
    let mut ws = Workspace::from_text("abc");
    type_keys(&mut ws, "2d");

    ws.open_file_picker();
    assert_eq!(pending(&ws), None);
    type_keys(&mut ws, "2d");
    assert_eq!(pending(&ws), None);

    type_keys(&mut ws, "\x1b");
    assert_eq!(pending(&ws), None);
}

#[test]
fn nothing_is_pending_while_a_substitution_is_being_confirmed() {
    let mut ws = Workspace::from_text("abc abc");
    press(&mut ws, ":%s/abc/x/gc\n");
    assert!(ws.substitute_prompt().is_some());

    press(&mut ws, "2d");

    assert!(ws.substitute_prompt().is_some());
    assert_eq!(pending(&ws), None);
}

#[test]
fn a_delete_confirmation_survives_losing_focus_and_takes_the_next_key() {
    let dir = project(&["a.txt"]);
    let mut ws = Workspace::new_in_directory(&dir.0);
    press(&mut ws, " ed");
    let confirming = |ws: &Workspace| ws.file_tree().unwrap().confirm_delete;
    assert_eq!(confirming(&ws).as_deref(), Some("a.txt"));
    assert_eq!(pending(&ws), None);

    ws.on_focus_lost();
    assert_eq!(confirming(&ws).as_deref(), Some("a.txt"));

    // `<Space>` は確認への答えになり、リーダー待ちにはならない。
    press(&mut ws, " ");
    assert_eq!(confirming(&ws), None);
    assert_eq!(pending(&ws), None);
}
