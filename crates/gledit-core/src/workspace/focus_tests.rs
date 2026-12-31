//! フォーカス、キーの優先順位、Escの段階的な復帰、IMEの振り分け（ADR-0010）の振る舞い。

use super::editing_tests::{TempDir, press, run_effects, type_keys};
use super::lifecycle_tests::{active_title, open_all, status, text};
use super::{Focus, Overlay, PaneFocus, Workspace};
use crate::{KeyEvent, VimMode, VimOutcome};

const EDITOR: Focus = Focus::Pane(PaneFocus::Editor);

fn query(ws: &Workspace) -> String {
    ws.picker().expect("a picker is open").query
}

#[test]
fn leader_keys_open_the_pickers_and_the_picker_keeps_every_key_from_the_document() {
    for (keys, overlay) in [(" f", Overlay::FilePicker), (" b", Overlay::BufferPicker)] {
        let mut ws = Workspace::from_text("abc");
        press(&mut ws, keys);
        assert_eq!(ws.active_focus(), Focus::Overlay(overlay), "{keys:?}");

        press(&mut ws, "ddx:");
        for key in [
            KeyEvent::tab(),
            KeyEvent::ctrl_char('r'),
            KeyEvent::ctrl_char('6'),
        ] {
            assert_eq!(ws.handle_key(key), VimOutcome::Consumed, "{key:?}");
        }
        assert_eq!(query(&ws), "ddx:", "{keys:?}");
        assert_eq!(text(&ws), "abc", "{keys:?}");

        press(&mut ws, "\x08\x1b");
        assert_eq!(ws.active_focus(), EDITOR, "{keys:?}");
        assert_eq!(ws.vim().mode(), VimMode::Normal, "{keys:?}");
        assert_eq!(text(&ws), "abc", "{keys:?}");
    }
}

#[test]
fn a_pending_leader_is_dropped_by_escape_and_by_losing_window_focus() {
    for lose_focus in [false, true] {
        let mut ws = Workspace::from_text("abfc");
        press(&mut ws, " ");
        if lose_focus {
            ws.on_focus_lost();
        } else {
            press(&mut ws, "\x1b");
        }
        // リーダー待ちが残っていれば、`f` がファイル検索を開く。
        press(&mut ws, "fc");
        assert_eq!(ws.active_focus(), EDITOR, "{lose_focus}");
        assert_eq!(ws.view().selection().head.0, 3, "{lose_focus}");
    }
}

#[test]
fn losing_window_focus_keeps_the_picker_and_insert_mode() {
    let mut ws = Workspace::from_text("");
    press(&mut ws, "i");
    ws.open_file_picker();
    press(&mut ws, "ab");

    ws.on_focus_lost();

    assert_eq!(ws.active_focus(), Focus::Overlay(Overlay::FilePicker));
    assert_eq!(query(&ws), "ab");
    press(&mut ws, "\x1b");
    assert_eq!(ws.vim().mode(), VimMode::Insert);
}

#[test]
fn escape_steps_back_one_level_from_a_composing_picker_over_insert_mode() {
    let mut ws = Workspace::from_text("");
    press(&mut ws, "iab");
    ws.open_file_picker();
    ws.update_composition("にほん", 0..9);

    for key in [
        KeyEvent::escape(),
        KeyEvent::enter(),
        KeyEvent::ctrl_char('n'),
    ] {
        assert_eq!(ws.handle_key(key), VimOutcome::PassToIme, "{key:?}");
    }
    assert_eq!(ws.picker().unwrap().preedit, Some(0..9));

    ws.cancel_composition();
    assert_eq!(ws.active_focus(), Focus::Overlay(Overlay::FilePicker));
    press(&mut ws, "\x1b");
    assert_eq!(ws.active_focus(), EDITOR);
    assert_eq!(ws.vim().mode(), VimMode::Insert);
    press(&mut ws, "\x1b");
    assert_eq!(ws.vim().mode(), VimMode::Normal);
    assert_eq!(text(&ws), "ab");
}

#[test]
fn text_input_is_accepted_only_where_text_can_be_typed() {
    let mut ws = Workspace::from_text("abc");
    for (keys, accepts) in [
        ("", false),
        ("d", false),
        ("\x1bv", false),
        ("\x1bi", true),
        ("\x1b:", true),
        ("\x1b f", true),
        ("\x1b b", true),
    ] {
        press(&mut ws, keys);
        assert_eq!(ws.accepts_text_input(), accepts, "{keys:?}");
    }

    press(&mut ws, "\x1bv");
    ws.open_file_picker();
    assert!(ws.accepts_text_input());
}

#[test]
fn opening_a_picker_discards_the_preedit_and_command_line_under_it() {
    let mut ws = Workspace::from_text("abc");
    press(&mut ws, "i");
    ws.update_composition("にほん", 0..9);
    ws.open_file_picker();
    assert_eq!(query(&ws), "");
    press(&mut ws, "\x1b");
    assert!(ws.composition().is_none());
    assert_eq!(text(&ws), "abc");

    press(&mut ws, "\x1b:w");
    ws.open_file_picker();
    assert_eq!(query(&ws), "");
    press(&mut ws, "\x1b");
    assert_eq!(ws.active_focus(), EDITOR);
    assert_eq!(ws.vim().mode(), VimMode::Normal);
}

#[test]
fn japanese_text_committed_by_the_input_method_goes_to_the_picker_query() {
    let mut ws = Workspace::from_text("abc");
    press(&mut ws, " f");
    ws.ime_replace_and_mark_text(None, "にほん", None);
    assert_eq!(query(&ws), "にほん");
    assert_eq!(ws.ime_marked_range(), Some(0..3));

    ws.ime_replace_text(None, "日本");
    assert_eq!(query(&ws), "日本");
    assert_eq!(ws.ime_marked_range(), None);
    assert_eq!(ws.ime_selected_range().0, 2..2);

    // 1行の検索欄には、改行を含む貼り付けを空白にして入れる。
    ws.commit_text_input("a\nb");
    assert_eq!(query(&ws), "日本a b");
    press(&mut ws, "\x08\x08\x08\x08");
    assert_eq!(query(&ws), "日");
    assert_eq!(text(&ws), "abc");
}

#[test]
fn alternate_tab_keys_go_back_and_forth_between_the_last_two_tabs() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a");
    let b = dir.file("b.txt", "b");
    let c = dir.file("c.txt", "c");
    let mut ws = open_all(&[&a, &b, &c]);
    press(&mut ws, "1gt3gt");

    for (keys, expected) in [("  ", "a.txt"), (":b#\n", "c.txt"), (":b #\n", "a.txt")] {
        press(&mut ws, keys);
        assert_eq!(active_title(&ws), expected, "{keys:?}");
    }
    for (key, expected) in [('6', "c.txt"), ('^', "a.txt")] {
        ws.handle_key(KeyEvent::ctrl_char(key));
        run_effects(&mut ws);
        assert_eq!(active_title(&ws), expected, "Ctrl+{key}");
    }

    // Insertモードでは切り替えない。
    press(&mut ws, "i");
    ws.handle_key(KeyEvent::ctrl_char('6'));
    assert_eq!(active_title(&ws), "a.txt");
}

#[test]
fn alternate_tab_without_a_previous_tab_reports_it() {
    let mut ws = Workspace::new();
    type_keys(&mut ws, "  ");
    assert!(status(&ws).contains("No previous tab"));
}
