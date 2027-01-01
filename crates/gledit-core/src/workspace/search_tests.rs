//! 文書内検索（ADR-0013）の振る舞い。

use std::ops::Range;

use super::Workspace;
use super::editing_tests::{TempDir, press, run_effects, type_keys};
use super::lifecycle_tests::{open_all, status, text};
use crate::{
    BackgroundKind, REGEX_LINE_LIMIT, REGEX_PATTERN_LIMIT, VimMode, VimOutcome, WorkspaceEffect,
};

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

/// 検索欄に `pattern` を正規表現として入力する。`\x12` はモードを切り替える `Ctrl+r`。
fn type_regex(ws: &mut Workspace, prompt: &str, pattern: &str) {
    press(ws, prompt);
    press(ws, "\x12");
    ws.commit_text_input(pattern);
    run_effects(ws);
}

#[test]
fn ctrl_r_in_the_search_bar_switches_between_fixed_strings_and_regexes() {
    let mut ws = session("abc a.c axc", "/a.c");
    assert!(!ws.is_regex_search_input());
    assert_eq!(matches(&ws), [(0, 4..7)]);

    press(&mut ws, "\x12");
    assert!(ws.is_regex_search_input());
    assert_eq!(matches(&ws), [(0, 0..3), (0, 4..7), (0, 8..11)]);
    assert_eq!(cursor(&ws), (0, 4));

    press(&mut ws, "\x12");
    assert_eq!(matches(&ws), [(0, 4..7)]);

    press(&mut ws, "\x12\n");
    assert_eq!(cursor(&ws), (0, 4));
    press(&mut ws, "n");
    assert_eq!(cursor(&ws), (0, 8));
    press(&mut ws, "N");
    assert_eq!(cursor(&ws), (0, 4));

    // 次の検索は固定文字列から始める。
    press(&mut ws, "/");
    assert!(!ws.is_regex_search_input());
}

#[test]
fn ctrl_r_is_left_to_the_input_method_while_composing_a_pattern() {
    let mut ws = session("abc", "/");
    ws.ime_replace_and_mark_text(None, "あ", None);

    let outcome = ws.handle_key(crate::KeyEvent::ctrl_char('r'));

    assert_eq!(outcome, VimOutcome::PassToIme);
    assert!(!ws.is_regex_search_input());
}

#[test]
fn a_regex_search_ignores_case_unless_the_pattern_has_an_uppercase_literal() {
    let cases = [
        ("fo+", "FOO foo", 2),
        ("Fo+", "FOO foo Foo", 1),
        ("[A-Z]x", "ax Ax", 1),
        // エスケープと、グループの名前の大文字は、検索する文字ではない。
        (r"\Dfoo", "xFOO xfoo", 2),
        (r"\W\S\Bab", " xAB  xab", 2),
        (r"\x41\pLb", "axb AXB", 2),
        (r"\u{41}\P{Greek}", "ax AX", 2),
        (r"(?P<Name>a)(?<Other>b)", "ab AB", 2),
        (r"(?-i)a", "a A", 1),
        (r"\\A", r"\a \A", 1),
        // 文字クラス内の `(?` はグループの始まりではないため、`A-Z` は大文字の指定になる。
        ("[(?A-Z]x", "ax Ax", 1),
        ("[](?A]x", "ax Ax", 1),
        ("[[:digit:](?A]x", "ax Ax", 1),
        (r"[\](?A]x", "ax Ax", 1),
        // 範囲の終端の `[` は、入れ子のクラスの始まりではない。
        ("[0-[](?P<word>foo)", "0FOO 0foo", 2),
        (r"[\x30 - \[](?P<word>foo)", "0FOO 0foo", 2),
        (r"(?x)[\x30 - [ ](?P<word>foo)", "0FOO 0foo", 2),
        ("[0-Z]x", "ax Ax", 1),
        ("(?x)foo # TODO", "FOO foo", 2),
        ("(?x)( ?U)foo", "FOO foo", 2),
        (r"(?x)\x 4 1 b", "ab AB", 2),
        // `x` フラグはグループの中だけで有効なため、後ろの `#` は文字になる。
        ("(?x:a) # B", "a # B a # b", 1),
        ("(?x)(?-x)# B", "# B # b", 1),
    ];
    for (pattern, text, count) in cases {
        let mut ws = Workspace::from_text(text);

        type_regex(&mut ws, "/", pattern);

        assert_eq!(ws.search_input_error(), None, "{pattern:?}");
        assert_eq!(matches(&ws).len(), count, "{pattern:?} in {text:?}");
    }
}

#[test]
fn an_invalid_regex_says_why_while_typing_and_enter_does_not_search() {
    let mut ws = session("x (a) y", "");

    type_regex(&mut ws, "/", "(a");
    assert_eq!(
        ws.search_input_error().as_deref(),
        Some("Invalid regex: unclosed group")
    );
    assert_eq!(cursor(&ws), (0, 0));
    assert!(matches(&ws).is_empty());

    press(&mut ws, ")");
    assert_eq!(ws.search_input_error(), None);
    assert_eq!(cursor(&ws), (0, 3));

    press(&mut ws, "(\n");
    assert_eq!(ws.vim().mode(), VimMode::Normal);
    assert_eq!(cursor(&ws), (0, 0));
    assert!(matches(&ws).is_empty());
    assert_eq!(status(&ws), "Invalid regex: unclosed group");
    press(&mut ws, "n");
    assert_eq!(status(&ws), "No previous search pattern");
}

#[test]
fn backreferences_lookarounds_and_oversized_regexes_are_rejected() {
    for (pattern, message) in [
        (
            r"(a)\1".to_string(),
            "Invalid regex: backreferences are not supported".to_string(),
        ),
        (
            "a(?=b)".to_string(),
            "Invalid regex: look-around, including look-ahead and look-behind, is not supported"
                .to_string(),
        ),
        (
            "a".repeat(REGEX_PATTERN_LIMIT + 1),
            format!("Regex is longer than {REGEX_PATTERN_LIMIT} bytes"),
        ),
        (
            r"\w{1000}{1000}".to_string(),
            "Regex is too large".to_string(),
        ),
    ] {
        let mut ws = Workspace::from_text("aab");

        type_regex(&mut ws, "/", &pattern);
        press(&mut ws, "\n");

        assert!(status(&ws).starts_with(&message), "{}", status(&ws));
        assert_eq!(cursor(&ws), (0, 0), "{message}");
    }
}

#[test]
fn a_regex_search_does_not_scan_a_line_longer_than_the_limit() {
    let text = format!("ab\n{}", "a".repeat(REGEX_LINE_LIMIT + 1));
    let message = format!("Line 2 is too long for regex search (limit: {REGEX_LINE_LIMIT} bytes)");
    let mut ws = Workspace::from_text(&text);

    type_regex(&mut ws, "/", "b");
    assert_eq!(ws.search_input_error(), Some(message.clone()));
    assert!(matches(&ws).is_empty());

    press(&mut ws, "\n");
    assert_eq!(cursor(&ws), (0, 0));
    assert_eq!(status(&ws), message);
    press(&mut ws, "n");
    assert_eq!(status(&ws), message);

    // 固定文字列の検索には、行の長さの上限がない。
    press(&mut ws, "/b\n");
    assert_eq!(cursor(&ws), (0, 1));
}

#[test]
fn zero_width_matches_move_the_cursor_one_line_at_a_time() {
    let text = "日本\n語\n\nab";
    for (prompt, pattern, stops) in [
        ("/", "$", [(0, 3), (1, 0), (2, 0), (3, 1), (0, 3)]),
        ("/", "^", [(1, 0), (2, 0), (3, 0), (0, 0), (1, 0)]),
        ("?", "$", [(3, 1), (2, 0), (1, 0), (0, 3), (3, 1)]),
        ("?", "^", [(3, 0), (2, 0), (1, 0), (0, 0), (3, 0)]),
    ] {
        let mut ws = Workspace::from_text(text);

        type_regex(&mut ws, prompt, pattern);
        press(&mut ws, "\n");

        let mut visited = vec![cursor(&ws)];
        for _ in 1..stops.len() {
            press(&mut ws, "n");
            visited.push(cursor(&ws));
        }
        assert_eq!(visited, stops, "{prompt}{pattern}");
    }
}

#[test]
fn empty_matches_advance_by_whole_characters_and_are_counted_once_at_the_end_of_a_line() {
    let mut ws = session("日a本", "");

    type_regex(&mut ws, "/", "a*");
    press(&mut ws, "\n");
    assert_eq!(cursor(&ws), (0, 3));
    assert_eq!(status(&ws), "/a* [2/3]");

    press(&mut ws, "n");
    assert_eq!(cursor(&ws), (0, 4));
    assert_eq!(status(&ws), "/a* [3/3]");

    press(&mut ws, "n");
    assert_eq!(cursor(&ws), (0, 0));
    assert_eq!(status(&ws), "search hit BOTTOM, continuing at TOP [1/3]");
}

#[test]
fn zero_width_matches_are_highlighted_where_they_are() {
    let mut ws = session("ab\n\ncd", "");

    type_regex(&mut ws, "/", "^");
    press(&mut ws, "\n");
    assert_eq!(cursor(&ws), (1, 0));
    assert_eq!(matches(&ws), [(0, 0..0), (1, 0..0), (2, 0..0)]);
    assert_eq!(active(&ws), [(1, 0..0)]);
    // 表示する最初の行の先頭にある一致も強調する。
    assert!(
        ws.visible_lines(1..3)[0]
            .bg_highlights
            .iter()
            .any(|highlight| highlight.kind == BackgroundKind::SearchMatch)
    );

    press(&mut ws, "gg");
    type_regex(&mut ws, "/", "$");
    press(&mut ws, "\n");
    // `$` はカーソルを行の最後の文字に置き、行末を現在の一致として強調する。
    assert_eq!(cursor(&ws), (0, 1));
    assert_eq!(matches(&ws), [(0, 2..2), (1, 0..0), (2, 2..2)]);
    assert_eq!(active(&ws), [(0, 2..2)]);

    press(&mut ws, "gg");
    type_regex(&mut ws, "/", r"\b");
    assert_eq!(matches(&ws), [(0, 0..0), (0, 2..2), (2, 0..0), (2, 2..2)]);
}

#[test]
fn an_empty_document_has_one_empty_line_to_search() {
    for pattern in ["^", "$", "^$"] {
        let mut ws = Workspace::from_text("");

        type_regex(&mut ws, "/", pattern);
        press(&mut ws, "\n");

        assert_eq!(matches(&ws), [(0, 0..0)], "{pattern}");
        assert_eq!(active(&ws), [(0, 0..0)], "{pattern}");
        assert!(status(&ws).ends_with("[1/1]"), "{}", status(&ws));
    }
}

#[test]
fn the_empty_line_after_the_final_newline_is_not_searched() {
    let mut ws = session("a\n", "");

    type_regex(&mut ws, "/", "^");
    press(&mut ws, "\n");

    assert_eq!(matches(&ws), [(0, 0..0)]);
}

/// カーソルの列、現在の一致の位置、件数の表示の番号。
#[track_caller]
fn assert_selected(ws: &Workspace, column: usize, start: usize, number: usize) {
    assert_eq!(cursor(ws), (0, column));
    assert_eq!(active(ws), [(0, start..start)]);
    assert!(
        status(ws).ends_with(&format!("[{number}/3]")),
        "{}",
        status(ws)
    );
}

#[test]
fn zero_width_matches_shown_at_the_same_cursor_position_are_all_visited() {
    let mut ws = session("ab", "");
    type_regex(&mut ws, "/", "z*");
    press(&mut ws, "\n");

    // `b` の前と行末の一致は、どちらもカーソルを `b` に置くが、順に移り、別の位置を強調する。
    assert_selected(&ws, 1, 1, 2);
    for (keys, column, start, number) in [
        ("n", 1, 2, 3),
        ("n", 0, 0, 1),
        ("n", 1, 1, 2),
        ("N", 0, 0, 1),
        ("N", 1, 2, 3),
        ("N", 1, 1, 2),
        ("N", 0, 0, 1),
        ("2n", 1, 2, 3),
        // 空の検索語で繰り返す場合も、選んでいる一致から進む。
        ("N/\n", 1, 2, 3),
    ] {
        press(&mut ws, keys);
        assert_selected(&ws, column, start, number);
    }

    // 検索欄を取り消すと、選んでいた一致に戻る。
    press(&mut ws, "/a\x1b");
    assert_eq!(active(&ws), [(0, 2..2)]);

    // カーソルを動かした後は、カーソル位置の一致を強調して、そこから探す。
    press(&mut ws, "hl");
    assert_eq!(active(&ws), [(0, 1..1)]);
    press(&mut ws, "N");
    assert_selected(&ws, 0, 0, 1);
}

#[test]
fn zero_width_matches_are_all_visited_by_a_backward_search_and_previewed_where_they_are() {
    let mut ws = session("ab", "");
    type_regex(&mut ws, "?", "z*");
    assert_eq!(active(&ws), [(0, 2..2)]);
    press(&mut ws, "\n");
    assert_selected(&ws, 1, 2, 3);
    for (keys, column, start, number) in [
        ("n", 1, 1, 2),
        ("n", 0, 0, 1),
        ("n", 1, 2, 3),
        ("N", 0, 0, 1),
    ] {
        press(&mut ws, keys);
        assert_selected(&ws, column, start, number);
    }

    // 回数を指定した検索は、入力中の候補も行末の一致になる。
    type_regex(&mut ws, "2/", "z*");
    assert_eq!(active(&ws), [(0, 2..2)]);
    press(&mut ws, "\n");
    assert_selected(&ws, 1, 2, 3);
}

#[test]
fn search_history_restores_regex_and_literal_modes_distinctly() {
    let up = crate::KeyEvent::new(crate::KeyCode::Up, crate::KeyModifiers::NONE);
    let mut ws = session("zz axc a.c", "");
    press(&mut ws, "/a.c\n");
    assert_eq!(cursor(&ws), (0, 7));

    press(&mut ws, "0");
    type_regex(&mut ws, "/", "a.c");
    press(&mut ws, "\n");
    assert_eq!(cursor(&ws), (0, 3));

    press(&mut ws, "0/");
    assert!(!ws.is_regex_search_input());

    // 最新の正規表現履歴を復元すると正規表現としてプレビューされる。
    ws.handle_key(up);
    run_effects(&mut ws);
    assert!(ws.is_regex_search_input());
    assert_eq!(active(&ws), [(0, 3..6)]);

    // 同じ文字列の固定文字列履歴は別項目として残り、切り替えると固定文字列に戻る。
    ws.handle_key(up);
    run_effects(&mut ws);
    assert!(!ws.is_regex_search_input());
    assert_eq!(active(&ws), [(0, 7..10)]);

    press(&mut ws, "\n");
    assert_eq!(cursor(&ws), (0, 7));
}
