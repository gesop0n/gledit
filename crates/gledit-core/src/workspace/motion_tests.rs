//! 本文の画面移動と段落移動（ADR-0043）の振る舞い。

use super::Workspace;
use super::editing_tests::press;
use crate::{ByteOffset, KeyEvent, VimMode};

/// カーソルの `(行, 行内のバイト位置)`。
fn point(ws: &Workspace) -> (usize, usize) {
    let point = ws
        .document()
        .buffer()
        .byte_to_point(ws.view().selection().head);
    (point.line, point.byte_col)
}

fn text(ws: &Workspace) -> String {
    let buffer = ws.document().buffer();
    buffer.slice_to_string(ByteOffset::ZERO..buffer.byte_len())
}

fn after(content: &str, keys: &str) -> Workspace {
    let mut ws = Workspace::from_text(content);
    press(&mut ws, keys);
    ws
}

fn back(ws: &mut Workspace) {
    ws.handle_key(KeyEvent::ctrl_char('o'));
}

const COLUMNS: usize = 80;

/// 行番号（0始まり）を空白4つで字下げした `count` 行。末尾の改行はない。
fn indented(count: usize) -> String {
    (0..count)
        .map(|line| format!("    {line}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// `lines` 行の表示範囲に追従した状態で開く。
fn shown(content: &str, lines: usize) -> Workspace {
    let mut ws = Workspace::from_text(content);
    ws.follow_cursor(lines, COLUMNS);
    ws
}

/// UIと同じように、1キーごとに `lines` 行の表示範囲へ追従する。
fn act(ws: &mut Workspace, lines: usize, keys: &str) {
    for key in keys.chars() {
        press(ws, &key.to_string());
        ws.follow_cursor(lines, COLUMNS);
    }
}

fn ctrl(ws: &mut Workspace, lines: usize, ch: char) {
    ws.handle_key(KeyEvent::ctrl_char(ch));
    ws.follow_cursor(lines, COLUMNS);
}

/// カーソルの位置と、先頭に表示する行。
fn place(ws: &Workspace) -> ((usize, usize), usize) {
    (point(ws), ws.view().scroll_top_line())
}

/// 空白だけの行と、続けて並ぶ空行を含む本文。末尾の改行はない。
const PARAGRAPHS: &str = "alpha\nbeta\n   \n\ngamma\n\t\ndelta\nepsilon";

#[test]
fn braces_move_to_the_first_line_of_each_blank_block() {
    let mut ws = after(PARAGRAPHS, "ll");
    for expected in [(2, 0), (5, 0), (7, 6), (7, 6)] {
        press(&mut ws, "}");
        assert_eq!(point(&ws), expected);
    }
    for expected in [(5, 0), (2, 0), (0, 0), (0, 0)] {
        press(&mut ws, "{");
        assert_eq!(point(&ws), expected);
    }
}

#[test]
fn a_count_repeats_the_paragraph_move_and_stops_at_the_ends() {
    for (keys, expected) in [
        ("2}", (5, 0)),
        ("9}", (7, 6)),
        ("G2{", (2, 0)),
        ("G9{", (0, 0)),
    ] {
        assert_eq!(point(&after(PARAGRAPHS, keys)), expected, "{keys}");
    }
}

#[test]
fn paragraph_moves_stay_on_character_boundaries_at_document_edges() {
    let cases = [
        ("", "}", (0, 0)),
        ("", "{", (0, 0)),
        ("abc", "}", (0, 2)),
        ("abc", "ll{", (0, 0)),
        ("\n\n\n", "}", (3, 0)),
        ("\n\n\n", "G{", (0, 0)),
        ("a\n\n\n", "}", (1, 0)),
        ("  ", "l{", (0, 0)),
        ("日本語", "}", (0, "日本".len())),
        ("日本\n\n👨‍👩‍👧", "2}", (2, 0)),
        ("a\r\n\r\nbb", "}}", (2, 1)),
    ];
    for (content, keys, expected) in cases {
        let ws = after(content, keys);
        assert_eq!(point(&ws), expected, "{content:?} {keys}");
    }
}

/// 2行の段落、空行、2行の段落、空行、1行の段落。
const BLOCKS: &str = "a1\na2\n\nb1\nb2\n\nc1";

#[test]
fn operators_take_the_paragraph_motion_like_vim() {
    let cases = [
        ("d}", "\nb1\nb2\n\nc1"),
        ("ld}", "a\n\nb1\nb2\n\nc1"),
        ("d2}", "\nc1"),
        ("3Gjd}", "a1\na2\n\n\nc1"),
        ("3Gjd{", "a1\na2\nb1\nb2\n\nc1"),
        ("3Gjld{", "a1\na2\n1\nb2\n\nc1"),
        ("jd{", "a2\n\nb1\nb2\n\nc1"),
        ("Gkkd}", "a1\na2\n\nb1\n\nc1"),
        ("d}.", "\nc1"),
        ("y}Gp", "a1\na2\n\nb1\nb2\n\nc1\na1\na2"),
        ("3Gjjc{x\x1b", "a1\na2\nx\nb2\n\nc1"),
        ("c}x\x1b", "x\n\nb1\nb2\n\nc1"),
    ];
    for (keys, expected) in cases {
        assert_eq!(text(&after(BLOCKS, keys)), expected, "{keys}");
    }
}

#[test]
fn a_paragraph_operator_reaching_the_last_line_takes_its_text() {
    let cases = [
        // 削除は、行頭の空白内から複数行にわたる場合だけ行単位になる。
        ("a\n\nb1\nb2", "2jd}", "a\n"),
        ("a\n\n  b1\nb2", "2jd}", "a\n"),
        ("a\n\nb1\nb2", "2jld}", "a\n\nb"),
        ("a\n\nb1", "2jd}", "a\n\n"),
        ("a\n\nb1\nb2", "2jc}x\x1b", "a\n\nx"),
    ];
    for (content, keys, expected) in cases {
        assert_eq!(text(&after(content, keys)), expected, "{content:?} {keys}");
    }
}

#[test]
fn a_forward_paragraph_move_never_goes_back_on_a_blank_last_line() {
    let content = "abc\n   ";
    for (keys, expected) in [
        ("}", (1, 0)),
        ("}}", (1, 2)),
        ("2}", (1, 2)),
        ("G$}", (1, 2)),
        ("G0l}", (1, 2)),
    ] {
        assert_eq!(point(&after(content, keys)), expected, "{keys}");
    }
    for (keys, expected) in [("G$d}", "abc\n  "), ("G0ld}", "abc\n ")] {
        assert_eq!(text(&after(content, keys)), expected, "{keys}");
    }
}

#[test]
fn a_paragraph_delete_is_linewise_when_only_blanks_remain_after_it() {
    let content = "one\ntwo \nafter";
    assert_eq!(text(&after(content, "j$d{")), "after");
    // 行単位でレジスタに入るため、`P` で元の行の並びに戻る。
    assert_eq!(text(&after(content, "j$d{P")), content);
    // 削除以外の演算子と、後ろに文字が残る削除は文字単位になる。
    assert_eq!(text(&after(content, "j$c{X\x1b")), "X \nafter");
    assert_eq!(text(&after("one\ntwo\nafter", "j$d{")), "o\nafter");
}

#[test]
fn a_paragraph_edit_is_undone_in_one_step() {
    for keys in ["d}u", "3Gjd{u", "3Gjjc{X\x1bu", "c}X\x1bu"] {
        assert_eq!(text(&after(BLOCKS, keys)), BLOCKS, "{keys}");
    }
}

#[test]
fn deleting_from_middle_of_whitespace_only_line_by_paragraph_is_linewise() {
    let mut ws = after("before\n   \nfoo\n\nbar", "jld}");
    assert_eq!(text(&ws), "before\n\nbar");
    press(&mut ws, "P");
    assert_eq!(text(&ws), "before\n   \nfoo\n\nbar");

    let mut at_end = after("before\n   \nfoo", "jld}");
    assert_eq!(text(&at_end), "before");
    press(&mut at_end, "p");
    assert_eq!(text(&at_end), "before\n   \nfoo");
}

#[test]
fn dot_repeats_a_paragraph_change_on_another_paragraph() {
    let mut ws = after(BLOCKS, "c}X\x1b3G.");
    assert_eq!(text(&ws), "X\n\nX\n\nc1");

    press(&mut ws, "u");
    assert_eq!(text(&ws), "X\n\nb1\nb2\n\nc1");
}

#[test]
fn visual_paragraph_moves_extend_the_selection() {
    for keys in ["v}d", "V}d"] {
        assert_eq!(text(&after(BLOCKS, keys)), "b1\nb2\n\nc1", "{keys}");
    }
    let ws = after(BLOCKS, "Gv{");
    let selection = ws.view().selection();
    assert_eq!(selection.anchor.0, BLOCKS.len() - 2);
    assert_eq!(point(&ws), (5, 0));
}

#[test]
fn a_paragraph_move_in_normal_mode_is_retraced_with_ctrl_o() {
    for (start, keys, origin) in [("l", "}", (0, 1)), ("Gl", "2{", (6, 1))] {
        let mut ws = after(BLOCKS, start);
        press(&mut ws, keys);

        back(&mut ws);

        assert_eq!(point(&ws), origin, "{start} {keys}");
    }
}

#[test]
fn paragraph_moves_within_a_line_or_outside_normal_mode_leave_no_history() {
    for (content, keys) in [
        (BLOCKS, "v}\x1b"),
        (BLOCKS, "y}jj"),
        ("abcd", "lll}"),
        ("abcd", "{"),
        ("abcd\nefgh", "ll{jj"),
        ("abcd\nefgh", "j}k"),
    ] {
        let mut ws = after(content, keys);
        let before = point(&ws);

        back(&mut ws);

        assert_eq!(point(&ws), before, "{content:?} {keys:?}");
        assert_eq!(ws.status_message(), Some("Already at oldest position"));
    }
}

#[test]
fn ctrl_d_and_ctrl_u_move_the_cursor_and_viewport_by_half_the_height() {
    let mut ws = shown(&indented(50), 11);
    act(&mut ws, 11, "jj");

    for (key, expected) in [
        ('d', ((7, 4), 5)),
        ('d', ((12, 4), 10)),
        ('u', ((7, 4), 5)),
        ('u', ((2, 4), 0)),
    ] {
        ctrl(&mut ws, 11, key);
        assert_eq!(place(&ws), expected, "Ctrl+{key}");
    }
}

#[test]
fn half_page_moves_stop_at_the_ends_of_the_document() {
    let mut ws = shown(&indented(50), 10);
    for _ in 0..20 {
        ctrl(&mut ws, 10, 'd');
    }
    assert_eq!(place(&ws), ((49, 4), 40));

    ctrl(&mut ws, 10, 'u');
    assert_eq!(place(&ws), ((44, 4), 35));
    for _ in 0..20 {
        ctrl(&mut ws, 10, 'u');
    }
    assert_eq!(place(&ws), ((0, 4), 0));

    // 末尾より下まで送った表示は、下への移動で上へ戻さない。
    act(&mut ws, 10, "G");
    ws.scroll_by_lines(9);
    ctrl(&mut ws, 10, 'd');
    assert_eq!(place(&ws), ((49, 4), 49));
}

#[test]
fn a_count_before_ctrl_d_or_ctrl_u_is_used_only_once() {
    let mut ws = shown(&indented(50), 10);

    act(&mut ws, 10, "3");
    ctrl(&mut ws, 10, 'd');
    assert_eq!(place(&ws), ((3, 4), 3));
    ctrl(&mut ws, 10, 'd');
    assert_eq!(place(&ws), ((8, 4), 8));

    act(&mut ws, 10, "12");
    ctrl(&mut ws, 10, 'd');
    assert_eq!(place(&ws), ((20, 4), 20));
    act(&mut ws, 10, "2");
    ctrl(&mut ws, 10, 'u');
    assert_eq!(place(&ws), ((18, 4), 18));
    ctrl(&mut ws, 10, 'u');
    assert_eq!(place(&ws), ((13, 4), 13));
}

#[test]
fn a_half_page_move_lands_on_the_first_non_blank_and_is_at_least_one_line() {
    // 表示範囲が1行の場合と、まだ大きさを受け取っていない場合。
    for lines in [Some(1), None] {
        let mut ws = Workspace::from_text("a\n\n  \n   b");
        if let Some(lines) = lines {
            ws.follow_cursor(lines, COLUMNS);
        }
        for expected in [(1, 0), (2, 0), (3, 3)] {
            ws.handle_key(KeyEvent::ctrl_char('d'));
            assert_eq!(point(&ws), expected, "{lines:?}");
        }
    }
}

#[test]
fn each_split_pane_moves_by_half_of_its_own_height() {
    let mut ws = shown(&indented(100), 30);
    press(&mut ws, ":sp\n");
    ws.follow_cursor(20, COLUMNS);

    ctrl(&mut ws, 20, 'd');
    assert_eq!(place(&ws), ((10, 4), 10));

    ws.handle_key(KeyEvent::ctrl_char('w'));
    act(&mut ws, 8, "w");
    assert_eq!(place(&ws), ((0, 0), 0));
    ctrl(&mut ws, 8, 'd');
    assert_eq!(place(&ws), ((4, 4), 4));

    ws.handle_key(KeyEvent::ctrl_char('w'));
    act(&mut ws, 20, "w");
    assert_eq!(place(&ws), ((10, 4), 10));
}

#[test]
fn half_page_moves_extend_the_visual_selection() {
    let content = indented(20);
    let anchor = content.find("    10").unwrap() + 4;
    let mut ws = shown(&content, 10);
    act(&mut ws, 10, "11G");
    act(&mut ws, 10, "v");

    for (key, head) in [('d', (15, 4)), ('u', (10, 4)), ('u', (5, 4))] {
        ctrl(&mut ws, 10, key);
        assert_eq!(point(&ws), head, "Ctrl+{key}");
        assert_eq!(ws.view().selection().anchor.0, anchor, "Ctrl+{key}");
    }

    let mut ws = shown(&content, 10);
    act(&mut ws, 10, "jV");
    ctrl(&mut ws, 10, 'd');
    act(&mut ws, 10, "d");
    assert_eq!(text(&ws).lines().nth(1), Some("    7"));
}

#[test]
fn ctrl_d_and_ctrl_u_cancel_an_incomplete_sequence_without_moving() {
    let content = indented(40);
    for keys in ["d", "2d", "c", "y", ">", "g", "f", "di", "\"", " "] {
        for key in ['d', 'u'] {
            let mut ws = shown(&content, 10);
            act(&mut ws, 10, "20G");
            let before = place(&ws);
            act(&mut ws, 10, keys);

            ctrl(&mut ws, 10, key);

            assert_eq!(place(&ws), before, "{keys:?} Ctrl+{key}");
            assert_eq!(ws.pending_keys(), None, "{keys:?} Ctrl+{key}");
            assert_eq!(ws.vim().mode(), VimMode::Normal, "{keys:?} Ctrl+{key}");
            assert_eq!(text(&ws), content, "{keys:?} Ctrl+{key}");
        }
    }
}

#[test]
fn zt_zz_and_zb_place_the_cursor_line_without_moving_the_cursor() {
    let mut ws = shown(&indented(100), 11);
    act(&mut ws, 11, "41G0ll");

    for (keys, top) in [("zt", 40), ("zz", 35), ("zb", 30)] {
        act(&mut ws, 11, keys);
        assert_eq!(place(&ws), ((40, 2), top), "{keys}");
    }
}

#[test]
fn zt_zz_and_zb_keep_the_viewport_inside_the_document() {
    let cases = [
        ("3G", "zz", 0),
        ("3G", "zb", 0),
        ("3G", "zt", 2),
        ("G", "zt", 99),
        ("G", "zz", 94),
        ("G", "zb", 89),
    ];
    for (motion, keys, top) in cases {
        let mut ws = shown(&indented(100), 11);
        act(&mut ws, 11, motion);
        act(&mut ws, 11, keys);
        assert_eq!(ws.view().scroll_top_line(), top, "{motion} {keys}");
    }
}

#[test]
fn the_next_frame_keeps_a_repositioned_view() {
    let mut ws = shown(&vec!["x".repeat(200); 60].join("\n"), 10);
    act(&mut ws, 10, "30G");
    ws.scroll_by_lines(20);
    ws.scroll_horizontally_by(60, 10, COLUMNS);

    press(&mut ws, "zz");
    ws.follow_cursor(10, COLUMNS);

    assert_eq!(place(&ws), ((29, 0), 25));
    assert_eq!(ws.view().scroll_left_column().0, 60);
}

#[test]
fn zt_zz_and_zb_do_nothing_before_the_viewport_is_measured() {
    for keys in ["zt", "zz", "zb"] {
        let mut ws = Workspace::from_text(&indented(50));
        press(&mut ws, "30G");
        ws.scroll_by_lines(7);

        press(&mut ws, keys);

        assert_eq!(place(&ws), ((29, 4), 7), "{keys}");
    }
}

#[test]
fn z_waits_for_the_next_key_and_keeps_a_visual_selection() {
    let mut ws = shown(&indented(50), 11);
    act(&mut ws, 11, "20Gv3j");
    let selection = ws.view().selection();

    act(&mut ws, 11, "z");
    assert_eq!(ws.pending_keys().as_deref(), Some("z"));
    act(&mut ws, 11, "z");

    assert_eq!(ws.pending_keys(), None);
    assert_eq!(ws.view().scroll_top_line(), 17);
    assert_eq!(ws.view().selection(), selection);
}

#[test]
fn unsupported_z_sequences_are_canceled_without_scrolling() {
    let content = indented(50);
    // 回数を付けた `zz` などは行を指定する別の操作で、未対応。
    for keys in ["zq", "z5", "dz", "5zz", "3zt", "2zb", "z\x1b"] {
        let mut ws = shown(&content, 10);
        act(&mut ws, 10, "30G");
        let before = place(&ws);

        act(&mut ws, 10, keys);

        assert_eq!(place(&ws), before, "{keys:?}");
        assert_eq!(ws.pending_keys(), None, "{keys:?}");
        assert_eq!(text(&ws), content, "{keys:?}");
    }
}
