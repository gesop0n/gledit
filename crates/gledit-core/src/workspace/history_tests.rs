//! コマンドラインと検索の履歴（ADR-0046）の振る舞い。

use super::Workspace;
use super::editing_tests::{TempDir, press, run_effects};
use super::search_tests::{active, cursor, matches};
use crate::vim::{KeyCode, KeyEvent, KeyModifiers};
use crate::{CommandLineKind, VimMode, VimOutcome};

const UP: KeyEvent = KeyEvent::new(KeyCode::Up, KeyModifiers::NONE);
const DOWN: KeyEvent = KeyEvent::new(KeyCode::Down, KeyModifiers::NONE);
const CTRL_P: KeyEvent = KeyEvent::ctrl_char('p');
const CTRL_N: KeyEvent = KeyEvent::ctrl_char('n');
const HISTORY_KEYS: [KeyEvent; 4] = [UP, DOWN, CTRL_P, CTRL_N];

/// `key` を送り、要求された外部処理を実行して、コマンドラインの内容を返す。
fn send(ws: &mut Workspace, key: KeyEvent) -> String {
    ws.handle_key(key);
    run_effects(ws);
    ws.command_line_text()
}

#[test]
fn older_keys_walk_back_through_history_and_newer_keys_return_to_the_draft() {
    for (older, newer) in [(UP, DOWN), (CTRL_P, CTRL_N)] {
        let mut ws = Workspace::new();
        press(&mut ws, ":a\n:b\n:c\n:dr");

        for expected in ["c", "b", "a", "a"] {
            assert_eq!(send(&mut ws, older), expected, "{older:?}");
        }
        for expected in ["b", "c", "dr", "dr"] {
            assert_eq!(send(&mut ws, newer), expected, "{newer:?}");
        }
    }
}

/// `prompt` でコマンドラインを開き、古い項目へ `steps` 回移った内容を順に返して閉じる。
pub(super) fn walk_back(ws: &mut Workspace, prompt: &str, steps: usize) -> Vec<String> {
    press(ws, prompt);
    let lines = (0..steps).map(|_| send(ws, UP)).collect();
    press(ws, "\x1b");
    lines
}

#[test]
fn ex_and_search_histories_are_kept_apart() {
    let mut ws = Workspace::from_text("foo bar");
    press(&mut ws, ":noh\n/foo\n?bar\n");

    assert_eq!(walk_back(&mut ws, ":", 2), ["noh", "noh"]);
    assert_eq!(walk_back(&mut ws, "/", 3), ["bar", "foo", "foo"]);
    assert_eq!(walk_back(&mut ws, "?", 3), ["bar", "foo", "foo"]);
}

#[test]
fn blank_lines_are_not_recorded_and_only_consecutive_duplicates_are_merged() {
    for prompt in [":", "/"] {
        let mut ws = Workspace::new();
        for line in ["z", "a", "a", "", "  ", "\u{3000}", "b", "a"] {
            press(&mut ws, prompt);
            ws.commit_text_input(line);
            press(&mut ws, "\n");
        }

        assert_eq!(
            walk_back(&mut ws, prompt, 5),
            ["a", "b", "a", "z", "z"],
            "{prompt}"
        );
    }
}

#[test]
fn each_history_keeps_only_its_newest_100_entries() {
    let mut ws = Workspace::new();
    press(&mut ws, "/kept\n");
    for number in 0..=100 {
        press(&mut ws, &format!(":c{number}\n"));
    }

    let ex = walk_back(&mut ws, ":", 101);

    assert_eq!(ex[0], "c100");
    assert_eq!(ex[99..], ["c1", "c1"]);
    assert_eq!(walk_back(&mut ws, "/", 1), ["kept"]);
}

#[test]
fn a_confirmed_recall_becomes_the_newest_entry() {
    let mut ws = Workspace::new();
    press(&mut ws, ":a\n:b\n:");
    send(&mut ws, UP);
    send(&mut ws, UP);

    press(&mut ws, "\n");

    assert_eq!(walk_back(&mut ws, ":", 4), ["a", "b", "a", "a"]);
}

#[test]
fn history_keys_do_nothing_without_an_entry_to_move_to() {
    for prompt in [":", "/"] {
        let mut ws = Workspace::new();
        press(&mut ws, prompt);
        press(&mut ws, "typed");

        for key in HISTORY_KEYS {
            assert_eq!(send(&mut ws, key), "typed", "{prompt} {key:?}");
        }
        assert_eq!(ws.vim().mode(), VimMode::Command, "{prompt}");
    }
}

#[test]
fn editing_a_recalled_line_makes_it_the_new_draft() {
    type Edit = fn(&mut Workspace);
    let edits: [(&str, Edit, &str); 5] = [
        ("typing", |ws| press(ws, "x"), "aax"),
        ("backspace", |ws| press(ws, "\x08"), "a"),
        ("reverted edit", |ws| press(ws, "x\x08"), "aa"),
        ("paste", |ws| ws.paste_text("yz"), "aayz"),
        (
            "input method",
            |ws| {
                ws.ime_replace_and_mark_text(None, "にほん", None);
                ws.ime_replace_text(None, "日本");
            },
            "aa日本",
        ),
    ];
    for (name, edit, edited) in edits {
        let mut ws = Workspace::new();
        press(&mut ws, ":aa\n:bb\n:");
        send(&mut ws, UP);
        assert_eq!(send(&mut ws, UP), "aa", "{name}");

        edit(&mut ws);

        assert_eq!(send(&mut ws, DOWN), edited, "{name}");
        assert_eq!(send(&mut ws, UP), "bb", "{name}");
        assert_eq!(send(&mut ws, DOWN), edited, "{name}");
    }
}

#[test]
fn a_new_command_line_starts_from_the_newest_entry_and_its_own_draft() {
    let mut ws = Workspace::new();
    press(&mut ws, ":a\n:b\n/s\n");
    for (prompt, newest) in [(":", "b"), ("/", "s")] {
        press(&mut ws, prompt);
        press(&mut ws, "old");
        send(&mut ws, UP);
        send(&mut ws, UP);
        press(&mut ws, "\x1b");

        press(&mut ws, prompt);

        assert_eq!(send(&mut ws, DOWN), "", "{prompt}");
        assert_eq!(send(&mut ws, UP), newest, "{prompt}");
        assert_eq!(send(&mut ws, DOWN), "", "{prompt}");
        press(&mut ws, "\x1b");
    }
}

#[test]
fn history_keys_are_left_to_the_input_method_while_composing() {
    for prompt in [":", "/"] {
        let mut ws = Workspace::new();
        press(&mut ws, ":a\n/a\n");
        press(&mut ws, prompt);
        ws.ime_replace_and_mark_text(None, "にほん", None);
        run_effects(&mut ws);

        for key in HISTORY_KEYS {
            assert_eq!(ws.handle_key(key), VimOutcome::PassToIme, "{key:?}");
            assert_eq!(ws.command_line_text(), "にほん", "{prompt} {key:?}");
        }

        ws.cancel_composition();
        assert_eq!(send(&mut ws, UP), "a", "{prompt}");
    }
}

#[test]
fn ime_composition_suppresses_history_recording() {
    let meta_enter = KeyEvent::new(
        KeyCode::Enter,
        KeyModifiers {
            meta: true,
            ..KeyModifiers::NONE
        },
    );
    for prompt in [":", "/"] {
        let mut ws = Workspace::new();
        press(&mut ws, prompt);
        ws.commit_text_input("abc");
        ws.ime_replace_and_mark_text(None, "にほん", None);
        run_effects(&mut ws);

        ws.handle_key(meta_enter);
        run_effects(&mut ws);

        assert_eq!(walk_back(&mut ws, prompt, 1), [""], "{prompt}");
    }
}

#[test]
fn file_tree_name_inputs_neither_record_nor_recall_history() {
    let dir = TempDir::new();
    let mut ws = Workspace::new_in_directory(&dir.0);
    press(&mut ws, ":noh\n/needle\n");
    press(&mut ws, " e");

    press(&mut ws, "a");
    assert_eq!(ws.vim().command_line_kind(), CommandLineKind::NewEntry);
    for key in HISTORY_KEYS {
        assert_eq!(send(&mut ws, key), "", "{key:?}");
    }
    press(&mut ws, "new.txt\n");
    assert!(dir.0.join("new.txt").exists());

    press(&mut ws, "R");
    assert_eq!(ws.vim().command_line_kind(), CommandLineKind::Rename);
    for key in HISTORY_KEYS {
        assert_eq!(send(&mut ws, key), "new.txt", "{key:?}");
    }
    press(&mut ws, "2\n");
    assert!(dir.0.join("new.txt2").exists());

    press(&mut ws, "\x1b");
    assert_eq!(walk_back(&mut ws, ":", 2), ["noh", "noh"]);
    assert_eq!(walk_back(&mut ws, "/", 2), ["needle", "needle"]);
}

#[test]
fn a_recalled_search_is_previewed_and_escape_returns_to_the_start() {
    let text: String = (0..100).map(|line| format!("line {line}\n")).collect();
    let mut ws = Workspace::from_text(&text);
    press(&mut ws, "/line 7\n/line 90\nggjjl");
    press(&mut ws, ":noh\n");
    ws.follow_cursor(10, 80);
    ws.scroll_by_lines(40);

    press(&mut ws, "/");
    assert_eq!(send(&mut ws, UP), "line 90");
    ws.follow_cursor(10, 80);
    assert_eq!(cursor(&ws), (90, 0));
    assert_eq!(matches(&ws), [(90, 0..7)]);
    assert_eq!(active(&ws), [(90, 0..7)]);

    assert_eq!(send(&mut ws, CTRL_P), "line 7");
    assert_eq!(cursor(&ws), (7, 0));
    assert_eq!(active(&ws), [(7, 0..6)]);

    press(&mut ws, "\x1b");
    ws.follow_cursor(10, 80);
    assert_eq!(ws.vim().mode(), VimMode::Normal);
    assert_eq!(cursor(&ws), (2, 1));
    assert_eq!(ws.view().scroll_top_line(), 40);
    assert!(matches(&ws).is_empty());
}

#[test]
fn returning_to_the_draft_previews_the_draft_again() {
    let mut ws = Workspace::from_text("x\nbeta\nalpha");
    press(&mut ws, "/alpha\ngg");

    press(&mut ws, "/bet");
    assert_eq!(cursor(&ws), (1, 0));
    send(&mut ws, UP);
    assert_eq!(cursor(&ws), (2, 0));
    send(&mut ws, DOWN);
    assert_eq!(cursor(&ws), (1, 0));
    assert_eq!(matches(&ws), [(1, 0..3)]);

    press(&mut ws, "\x1b/");
    send(&mut ws, UP);
    send(&mut ws, DOWN);
    assert_eq!(cursor(&ws), (0, 0));
    assert!(matches(&ws).is_empty());
}

#[test]
fn a_recalled_search_runs_in_the_direction_of_the_current_prompt() {
    let mut ws = Workspace::from_text("a\nb\na");
    press(&mut ws, "/a\nggj?");

    send(&mut ws, UP);
    assert_eq!(cursor(&ws), (0, 0));
    press(&mut ws, "\n");

    assert_eq!(cursor(&ws), (0, 0));
    press(&mut ws, "n");
    assert_eq!(cursor(&ws), (2, 0));
}
