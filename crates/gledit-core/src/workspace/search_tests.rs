//! 文書内検索（ADR-0013）の振る舞い。

use std::ops::Range;

use super::Workspace;
use super::editing_tests::{TempDir, press, run_effects, type_keys};
use super::lifecycle_tests::{open_all, status, text};
use crate::{BackgroundKind, VimMode, VimOutcome, WorkspaceEffect};

fn session(text: &str, keys: &str) -> Workspace {
    let mut ws = Workspace::from_text(text);
    press(&mut ws, keys);
    ws
}

pub(super) fn cursor(ws: &Workspace) -> (usize, usize) {
    let point = ws
        .document()
        .buffer()
        .byte_to_point(ws.view().selection().head);
    (point.line, point.byte_col)
}

fn highlighted(ws: &Workspace, kind: BackgroundKind) -> Vec<(usize, Range<usize>)> {
    let line_count = ws.document().buffer().line_count();
    ws.visible_lines(0..line_count)
        .into_iter()
        .flat_map(|line| {
            line.bg_highlights
                .into_iter()
                .filter(|highlight| highlight.kind == kind)
                .map(move |highlight| (line.line_index, highlight.range))
        })
        .collect()
}

pub(super) fn matches(ws: &Workspace) -> Vec<(usize, Range<usize>)> {
    highlighted(ws, BackgroundKind::SearchMatch)
}

pub(super) fn active(ws: &Workspace) -> Vec<(usize, Range<usize>)> {
    highlighted(ws, BackgroundKind::ActiveSearchMatch)
}

#[test]
fn cancelling_a_search_shows_the_cursor_in_a_window_that_shrank_while_searching() {
    let text = (1..=60).map(|n| format!("line {n}\n")).collect::<String>();
    let mut ws = session(&text, "25G");
    ws.follow_cursor(30, 80);
    press(&mut ws, "/");
    ws.follow_cursor(30, 80);
    ws.follow_cursor(10, 80);

    press(&mut ws, "\x1b");
    ws.follow_cursor(10, 80);

    assert_eq!(cursor(&ws), (24, 0));
    let top = ws.view().scroll_top_line();
    assert!((top..top + 10).contains(&24), "{top}");
}

#[test]
fn typing_a_search_previews_the_next_match_and_enter_keeps_it_highlighted() {
    let mut ws = session("ab abc\nabd abc", "");

    press(&mut ws, "/ab");
    assert_eq!(cursor(&ws), (0, 3));
    assert_eq!(matches(&ws).len(), 4);
    assert_eq!(active(&ws), [(0, 3..5)]);

    press(&mut ws, "c");
    assert_eq!(cursor(&ws), (0, 3));
    assert_eq!(matches(&ws), [(0, 3..6), (1, 4..7)]);

    press(&mut ws, "\n");
    assert_eq!(ws.vim().mode(), VimMode::Normal);
    assert_eq!(cursor(&ws), (0, 3));
    assert_eq!(matches(&ws), [(0, 3..6), (1, 4..7)]);
    assert_eq!(status(&ws), "/abc [1/2]");
}

#[test]
fn n_and_shift_n_follow_the_search_direction_with_counts_and_wrapping() {
    let text = "x1\nx2\nx3\nx4";
    for (keys, line, message) in [
        ("/x\n", 1, "/x [2/4]"),
        ("/x\nn", 2, "/x [3/4]"),
        ("/x\nN", 0, "?x [1/4]"),
        ("/x\n2n", 3, "/x [4/4]"),
        ("/x\n3n", 0, "search hit BOTTOM, continuing at TOP [1/4]"),
        ("?x\n", 3, "search hit TOP, continuing at BOTTOM [4/4]"),
        ("?x\nn", 2, "?x [3/4]"),
        ("?x\nN", 0, "search hit BOTTOM, continuing at TOP [1/4]"),
        ("2/x\n", 2, "/x [3/4]"),
    ] {
        let ws = session(text, keys);
        assert_eq!(cursor(&ws), (line, 0), "{keys:?}");
        assert_eq!(status(&ws), message, "{keys:?}");
    }
}

#[test]
fn an_empty_search_repeats_the_last_pattern_in_the_new_direction() {
    let mut ws = session("a\nb\na\nb", "/b\n");

    press(&mut ws, "gg?\n");

    assert_eq!(cursor(&ws), (3, 0));
    press(&mut ws, "n");
    assert_eq!(cursor(&ws), (1, 0));
}

#[test]
fn searching_without_a_match_or_a_previous_pattern_keeps_the_cursor_and_says_so() {
    for (keys, message) in [
        ("l/zz\n", "Pattern not found: zz"),
        ("ln", "No previous search pattern"),
        ("l/\n", "No previous search pattern"),
    ] {
        let ws = session("abc", keys);
        assert_eq!(cursor(&ws), (0, 1), "{keys:?}");
        assert_eq!(status(&ws), message, "{keys:?}");
        assert_eq!(ws.vim().mode(), VimMode::Normal, "{keys:?}");
    }
}

#[test]
fn lowercase_patterns_ignore_case_and_uppercase_patterns_do_not() {
    let cases = [
        ("foo", "Foo fOO foo FOO", 4),
        ("Foo", "Foo fOO foo FOO", 1),
        ("éa", "ÉA éa Éa", 3),
        ("Éa", "ÉA éa Éa", 1),
        ("ａｂ", "ＡＢ ａｂ", 2),
        ("δ", "Δ δ", 2),
        ("(a.b*", "(a.b* aXb", 1),
        ("日本", "日本の日本語", 2),
    ];
    for (pattern, text, count) in cases {
        let mut ws = Workspace::from_text(text);
        press(&mut ws, "/");
        ws.commit_text_input(pattern);
        run_effects(&mut ws);
        assert_eq!(matches(&ws).len(), count, "{pattern:?} in {text:?}");
    }
}

#[test]
fn escape_restores_the_cursor_and_the_scroll_position_from_before_the_search() {
    let text: String = (0..100).map(|line| format!("line {line}\n")).collect();
    let mut ws = Workspace::from_text(&text);
    press(&mut ws, "jjl");
    ws.follow_cursor(10, 80);
    ws.scroll_by_lines(40);

    press(&mut ws, "/line 90");
    ws.follow_cursor(10, 80);
    assert_eq!(cursor(&ws), (90, 0));
    assert_eq!(ws.view().scroll_top_line(), 81);

    press(&mut ws, "\x1b");
    ws.follow_cursor(10, 80);

    assert_eq!(ws.vim().mode(), VimMode::Normal);
    assert_eq!(cursor(&ws), (2, 1));
    assert_eq!(ws.view().scroll_top_line(), 40);
    assert!(matches(&ws).is_empty());
}

#[test]
fn canceling_a_search_brings_back_the_highlights_of_the_previous_one() {
    let mut ws = session("aa bb aa bb", "/aa\n");

    press(&mut ws, "/bb\x1b");

    assert_eq!(matches(&ws), [(0, 0..2), (0, 6..8)]);
    assert_eq!(cursor(&ws), (0, 6));
}

#[test]
fn erasing_the_pattern_returns_to_the_start_and_another_backspace_leaves_the_search() {
    let mut ws = session("abc b", "/b");
    assert_eq!(cursor(&ws), (0, 1));

    press(&mut ws, "\x08");
    assert_eq!(cursor(&ws), (0, 0));
    assert!(matches(&ws).is_empty());
    assert_eq!(ws.vim().mode(), VimMode::Command);

    press(&mut ws, "\x08");
    assert_eq!(ws.vim().mode(), VimMode::Normal);
}

#[test]
fn a_composing_search_pattern_is_searched_only_once_committed() {
    let mut ws = session("abc 日本 日本", "/");

    ws.ime_replace_and_mark_text(None, "にほん", None);
    run_effects(&mut ws);
    assert_eq!(cursor(&ws), (0, 0));
    assert_eq!(
        ws.handle_key(crate::KeyEvent::escape()),
        VimOutcome::PassToIme
    );
    assert_eq!(ws.vim().mode(), VimMode::Command);

    ws.ime_replace_text(None, "日本");
    run_effects(&mut ws);

    assert_eq!(ws.command_line_text(), "日本");
    assert_eq!(cursor(&ws), (0, 4));
}

#[test]
fn star_and_hash_search_the_whole_word_under_the_cursor() {
    let text = "foo foobar Foo barfoo foo";
    for (keys, column) in [
        ("*", 11),
        ("l*", 11),
        ("2*", 22),
        ("#", 22),
        ("$#", 11),
        ("*n", 22),
        ("*N", 0),
    ] {
        let ws = session(text, keys);
        assert_eq!(cursor(&ws), (0, column), "{keys:?}");
        assert_eq!(matches(&ws).len(), 3, "{keys:?}");
    }

    // 大文字を含む単語は、`/`と同じく大文字・小文字を区別する。
    let ws = session("foo Foo foo Foo", "w*");
    assert_eq!(cursor(&ws), (0, 12));
    assert_eq!(matches(&ws).len(), 2);
}

#[test]
fn star_picks_the_next_word_or_punctuation_and_keeps_japanese_words_whole() {
    // 空白の上では後ろの単語を、単語がなければ記号の並びを検索する。
    let ws = session("  ab ab", "*");
    assert_eq!(cursor(&ws), (0, 5));

    let ws = session("== x ==", "*");
    assert_eq!(cursor(&ws), (0, 3));

    let ws = session("== ; ==", "*");
    assert_eq!(cursor(&ws), (0, 5));

    let ws = session("x ;; ;;", "w*");
    assert_eq!(cursor(&ws), (0, 5));

    // 分解された濁点は直前の文字と同じ単語に属する。
    let ws = session("か か\u{3099} か", "*");
    assert_eq!(matches(&ws).len(), 2);

    let ws = session("\n", "*");
    assert_eq!(status(&ws), "No word under cursor");
}

#[test]
fn noh_and_an_idle_escape_clear_highlights_until_n_is_pressed() {
    for clear in [":noh\n", ":nohlsearch\n", "\x1b"] {
        let mut ws = session("a b a b a", "/b\n");

        press(&mut ws, clear);
        assert!(matches(&ws).is_empty(), "{clear:?}");
        press(&mut ws, "A!\x1b0");
        assert!(matches(&ws).is_empty(), "{clear:?}");

        press(&mut ws, "n");
        assert_eq!(cursor(&ws), (0, 2), "{clear:?}");
        assert_eq!(matches(&ws).len(), 2, "{clear:?}");
    }
}

#[test]
fn escaping_a_pending_operator_keeps_the_highlights() {
    let ws = session("a b a b", "/b\nd\x1b2\x1b");

    assert_eq!(matches(&ws).len(), 2);
}

#[test]
fn highlights_follow_edits_undo_and_tab_switches() {
    let mut ws = session("foo bar foo", "/foo\n");

    press(&mut ws, "0ifoo \x1b");
    assert_eq!(matches(&ws).len(), 3);
    press(&mut ws, "u");
    assert_eq!(matches(&ws), [(0, 0..3), (0, 8..11)]);

    let dir = TempDir::new();
    let mut ws = open_all(&[&dir.file("a.txt", "foo"), &dir.file("b.txt", "x foo\nfoo")]);
    press(&mut ws, "gt/foo\n");
    press(&mut ws, "gt");

    assert_eq!(text(&ws), "x foo\nfoo");
    assert_eq!(matches(&ws), [(0, 2..5), (1, 0..3)]);
}

#[test]
fn switching_the_view_during_a_search_restores_the_previous_position() {
    let mut ws = session("abc b", "/b");

    ws.open_file_picker();
    run_effects(&mut ws);

    assert_eq!(ws.vim().mode(), VimMode::Normal);
    assert_eq!(cursor(&ws), (0, 0));
}

#[test]
fn only_typing_in_the_search_bar_may_be_delayed() {
    fn debounced(ws: &mut Workspace) -> Vec<bool> {
        ws.take_effects()
            .into_iter()
            .filter_map(|effect| match effect {
                WorkspaceEffect::SearchDocument { debounce, .. } => Some(debounce),
                _ => None,
            })
            .collect()
    }
    let mut ws = Workspace::from_text("ab ab");

    type_keys(&mut ws, "/a");
    assert_eq!(debounced(&mut ws), [true]);
    // 入力中の結果を待たずに確定した場合は、すぐに検索し直す。
    type_keys(&mut ws, "\n");
    assert_eq!(debounced(&mut ws), [false]);
    type_keys(&mut ws, "*");
    assert_eq!(debounced(&mut ws), [false]);
}

#[test]
fn moves_made_while_waiting_for_results_are_applied_together() {
    let mut ws = Workspace::from_text("a a a a a");

    type_keys(&mut ws, "/a\nnn");
    assert_eq!(cursor(&ws), (0, 0));
    run_effects(&mut ws);

    assert_eq!(cursor(&ws), (0, 6));
}

#[test]
fn an_edit_cancels_a_move_that_is_still_waiting() {
    let mut ws = Workspace::from_text("ab a");

    type_keys(&mut ws, "/a\nx");
    run_effects(&mut ws);

    assert_eq!(text(&ws), "b a");
    assert_eq!(cursor(&ws), (0, 0));
    assert_eq!(matches(&ws), [(0, 2..3)]);
}

#[test]
fn results_for_an_older_pattern_or_revision_are_discarded() {
    let mut ws = Workspace::from_text("ab ac");
    type_keys(&mut ws, "/ab");
    let older = ws.take_effects();
    type_keys(&mut ws, "\x08c");
    let newer = ws.take_effects();

    for effect in newer {
        ws.handle_event(effect.run().expect("an event"));
    }
    for effect in older {
        ws.handle_event(effect.run().expect("an event"));
    }
    assert_eq!(matches(&ws), [(0, 3..5)]);

    let mut ws = session("ab ab", "/ab\n:noh\n");
    press(&mut ws, "0");
    type_keys(&mut ws, "iab \x1b");
    type_keys(&mut ws, "n");
    let search = ws.take_effects();
    type_keys(&mut ws, "x");
    for effect in search {
        ws.handle_event(effect.run().expect("an event"));
    }
    assert!(matches(&ws).is_empty());
}

#[test]
fn matches_beyond_the_limit_are_reached_by_searching_again() {
    let text = "a\n".repeat(10_050);
    let mut ws = Workspace::from_text(&text);

    press(&mut ws, "/a\n");
    assert_eq!(status(&ws), "/a [2/10000+]");

    press(&mut ws, "10020Gn");
    assert_eq!(cursor(&ws), (10_020, 0));
    assert_eq!(status(&ws), "/a [10021/10050]");

    press(&mut ws, "Gkn");
    assert_eq!(cursor(&ws), (0, 0));
    assert!(status(&ws).starts_with("search hit BOTTOM"));

    press(&mut ws, "N");
    assert_eq!(cursor(&ws), (10_049, 0));
    assert!(status(&ws).starts_with("search hit TOP"));

    press(&mut ws, "ggN");
    assert_eq!(cursor(&ws), (10_049, 0));

    press(&mut ws, "n");
    assert_eq!(cursor(&ws), (0, 0));
}
