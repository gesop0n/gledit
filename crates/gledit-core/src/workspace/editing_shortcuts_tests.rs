//! `D` / `C` / `S`、`r`、`J`、`~` とコメントの切り替え（ADR-0044）の振る舞い。

use super::Workspace;
use super::editing_tests::{TempDir, open, press, type_keys};
use super::lifecycle_tests::{status, text};
use super::lsp_sync_tests::{Server, Session, incremental};
use crate::vim::{KeyEvent, VimMode};
use crate::{ByteOffset, Selection, TextStyleKind, TokenKind, WorkspaceEffect};

/// `(本文, キー, 操作後の本文, 操作後のカーソルのバイト位置)`。
type Case = (&'static str, &'static str, &'static str, usize);

fn session(content: &str, keys: &str) -> Workspace {
    let mut ws = Workspace::from_text(content);
    press(&mut ws, keys);
    ws
}

/// `name` のファイルを開いて `keys` を押す。
fn file_session(name: &str, content: &str, keys: &str) -> (Workspace, TempDir) {
    let dir = TempDir::new();
    let path = dir.file(name, content);
    let mut ws = open(&path, None, None);
    press(&mut ws, keys);
    (ws, dir)
}

fn rust(content: &str, keys: &str) -> (Workspace, TempDir) {
    file_session("main.rs", content, keys)
}

fn cursor(ws: &Workspace) -> usize {
    ws.view().selection().head.0
}

#[track_caller]
fn assert_cases(cases: &[Case]) {
    for &(content, keys, expected, at) in cases {
        let ws = session(content, keys);
        assert_eq!(
            (text(&ws).as_str(), cursor(&ws)),
            (expected, at),
            "{content:?} {keys:?}"
        );
        assert_eq!(ws.vim().mode(), VimMode::Normal, "{content:?} {keys:?}");
    }
}

/// `keys` の編集が、1回の `u` で元に戻る。
#[track_caller]
fn assert_one_undo(content: &str, keys: &str) {
    let mut ws = session(content, keys);
    assert_ne!(text(&ws), content, "{keys:?} changes nothing");
    press(&mut ws, "u");
    assert_eq!(text(&ws), content, "{keys:?}");
}

#[test]
fn big_d_deletes_to_the_end_of_the_line_and_the_counted_lines_below() {
    assert_cases(&[
        ("abc def\nghi", "llllD", "abc \nghi", 3),
        ("abc def\nghi\njkl", "llll2D", "abc \njkl", 3),
        // 始点の前が空白だけで複数行にわたる場合は、行単位になる。
        ("  abc def\nghi\njkl", "ll2D", "jkl", 0),
        ("abc\n\nx", "2D", "x", 0),
        ("abc\ndef", "l9D", "a", 0),
        // 最終行からは、下の行を指定できない。
        ("abc\ndef", "jl2D", "abc\ndef", 5),
        ("\nghi", "D", "\nghi", 0),
    ]);
    assert_one_undo("abc def\nghi\njkl", "llll2D");
}

#[test]
fn big_d_stores_the_deleted_text_and_repeats() {
    assert_eq!(text(&session("abc def", "llllDp")), "abc def");
    assert_eq!(text(&session("abc\nghi\njkl", "2Dp")), "jkl\nabc\nghi");
    assert_eq!(text(&session("abc\ndef", "lDjl.")), "a\nd");

    let mut ws = Workspace::from_text("abc def");
    type_keys(&mut ws, "\"+D");
    let copied = ws
        .take_effects()
        .into_iter()
        .find_map(|effect| match effect {
            WorkspaceEffect::WriteClipboard(text) => Some(text),
            _ => None,
        });
    assert_eq!(copied.as_deref(), Some("abc def"));
}

#[test]
fn counted_dollar_moves_and_yanks_to_the_end_of_a_line_below() {
    assert_eq!(cursor(&session("abc\ndef\ng", "2$")), 6);
    assert_eq!(cursor(&session("abc\ndef", "j2$")), 4);
    assert_eq!(text(&session("abc\ndef\ng", "ly2$P")), "abc\ndefbc\ndef\ng");
}

#[test]
fn big_c_changes_to_the_end_of_the_line_as_one_undo_step_and_repeats() {
    let mut ws = session("abc def\nghi jkl", "llllCX\x1b");
    assert_eq!(text(&ws), "abc X\nghi jkl");
    press(&mut ws, "j0.");
    assert_eq!(text(&ws), "abc X\nX");

    assert_eq!(
        text(&session("abc def\nghi\njkl", "llll2CX\x1b")),
        "abc X\njkl"
    );
    assert_one_undo("abc def\nghi\njkl", "llll2CX\x1b");
    assert_eq!(text(&session("\nb", "CX\x1b")), "X\nb");

    let ws = session("abc", "2C");
    assert_eq!(ws.vim().mode(), VimMode::Normal);
    assert!(!ws.document().history().has_open_transaction());
    assert_eq!(text(&ws), "abc");
}

#[test]
fn big_s_and_cc_change_whole_lines_keeping_the_indent() {
    for keys in ["6lSX\x1b", "6lccX\x1b"] {
        assert_eq!(
            text(&session("    abc\ndef", keys)),
            "    X\ndef",
            "{keys:?}"
        );
    }
    assert_eq!(text(&session("  abc\n      def\ng", "2SX\x1b")), "  X\ng");
    assert_one_undo("  abc\n      def\ng", "2SX\x1b");
    assert_eq!(
        text(&session("    abc\ndef", "S\x1bp")),
        "    \n    abc\ndef"
    );

    let mut ws = session("  abc\n    def", "SX\x1b");
    press(&mut ws, "j.");
    assert_eq!(text(&ws), "  X\n    X");
}

#[test]
fn r_replaces_the_counted_graphemes_under_the_cursor() {
    assert_cases(&[
        ("abc", "lrz", "azc", 1),
        ("abcd", "l3rz", "azzz", 3),
        // 行末を超える数を指定した場合は、何も置き換えない。
        ("abcd", "l4rz", "abcd", 1),
        ("日本語", "2rあ", "ああ語", 3),
        ("a👨‍👩‍👧b", "lrx", "axb", 1),
        ("abc", "r😀", "😀bc", 0),
        ("abc", "r5", "5bc", 0),
        ("abc", "r ", " bc", 0),
        ("abc", "rf", "fbc", 0),
        ("abc", "r\t", "\tbc", 0),
        ("", "rz", "", 0),
        // Escは置き換えを取り消すため、続く `x` は通常の削除になる。
        ("abc", "r\x1bx", "bc", 0),
    ]);
    assert_one_undo("abcd", "3rz");
}

#[test]
fn r_with_enter_puts_one_line_break_in_place_of_the_graphemes() {
    assert_cases(&[
        ("abcdef", "l3r\n", "a\nef", 2),
        ("    abcd", "5lr\n", "    a\n    cd", 9),
        ("abc\r\nx", "lr\n", "a\r\nc\r\nx", 3),
        ("abc", "llr\n", "ab\n", 3),
    ]);
    assert_one_undo("abcdef", "l3r\n");
}

#[test]
fn r_repeats_with_the_same_count_and_character() {
    let mut ws = session("abcdefgh", "3rx");
    press(&mut ws, "l.");
    assert_eq!((text(&ws).as_str(), cursor(&ws)), ("xxxxxxgh", 5));

    // 置き換えられない位置の `.` は、何も変えない。
    assert_eq!(text(&session("abc", "2rx$.")), "xxc");
}

#[test]
fn r_waits_for_a_key_without_accepting_text_input() {
    let mut ws = Workspace::from_text("abc");

    press(&mut ws, "2r");
    assert_eq!(ws.pending_keys().as_deref(), Some("2r"));
    assert!(!ws.accepts_text_input());
    ws.ime_replace_and_mark_text(None, "にほ", None);
    ws.commit_text_input("日本");
    assert!(ws.composition().is_none());
    assert_eq!(text(&ws), "abc");

    press(&mut ws, "z");
    assert_eq!(ws.pending_keys(), None);
    assert_eq!(text(&ws), "zzc");

    // 待ちの間の `Ctrl+r` は、Redoにならずに置き換えを取り消す。
    press(&mut ws, "ur\x12");
    assert_eq!(ws.pending_keys(), None);
    assert_eq!(text(&ws), "abc");
}

#[test]
fn big_j_joins_lines_with_a_single_space_between_words() {
    assert_cases(&[
        ("foo\n   bar", "J", "foo bar", 3),
        ("foo  \nbar", "J", "foo  bar", 5),
        ("foo\t\n\tbar", "J", "foo\tbar", 4),
        ("\n  bar", "J", "bar", 0),
        ("foo\n\nx", "J", "foo\nx", 2),
        ("foo\n   \nx", "3J", "foo x", 3),
        ("a\n\nc\nd", "3J", "a c\nd", 1),
        ("a\nb\nc\nd", "3J", "a b c\nd", 3),
        ("a\nb\nc", "1J", "a b\nc", 1),
        ("a\nb\nc", "2J", "a b\nc", 1),
        ("a\nb\nc", "9J", "a b c", 3),
        ("a\nb", "jJ", "a\nb", 2),
        ("日本\n  語", "J", "日本 語", 6),
        ("a\r\nb\r\nc", "J", "a b\r\nc", 1),
    ]);
    assert_one_undo("a\n  b\n  c", "3J");

    let mut ws = session("a\nb\nc\nd\ne\nf", "3J");
    press(&mut ws, "j.");
    assert_eq!(text(&ws), "a b c\nd e f");
}

#[test]
fn tilde_swaps_the_case_of_the_counted_graphemes() {
    assert_cases(&[
        ("aBc", "~", "ABc", 1),
        ("aBc\nx", "9~", "AbC\nx", 2),
        ("a日🎉b", "9~", "A日🎉B", 8),
        ("éÀßσ", "9~", "ÉàẞΣ", 7),
        ("ßẞ", "2~", "ẞß", 3),
        ("", "~", "", 0),
    ]);
    assert_one_undo("abc", "3~");
    assert_eq!(text(&session("ßẞ", "2~02~")), "ßẞ");

    let mut ws = session("abcdef", "2~");
    press(&mut ws, ".");
    assert_eq!((text(&ws).as_str(), cursor(&ws)), ("ABCDef", 4));
}

#[test]
fn tilde_in_visual_mode_swaps_the_case_of_the_selection() {
    assert_cases(&[
        ("aBc\ndEf", "lvj~", "abC\nDef", 1),
        ("aBc\ndEf", "lVj~", "AbC\nDeF", 0),
    ]);
    assert_one_undo("aBc\ndEf", "Vj~");

    let mut ws = session("abcd\nefgh", "vl~");
    press(&mut ws, "j0.");
    assert_eq!(text(&ws), "ABcd\nEFgh");
}

#[test]
fn gcc_toggles_the_comment_of_the_counted_lines() {
    let (mut ws, _dir) = rust("    let x = 1;\ny", "gcc");
    assert_eq!(
        (text(&ws).as_str(), cursor(&ws)),
        ("    // let x = 1;\ny", 4)
    );
    press(&mut ws, "gcc");
    assert_eq!(text(&ws), "    let x = 1;\ny");

    let cases = [
        ("  //let x;", "gcc", "  let x;"),
        ("  //  x", "gcc", "   x"),
        // 空白だけの行は変えず、追加する桁にも数えない。
        ("    a\n\n  // b\nc", "3gcc", "  //   a\n\n  // // b\nc"),
        ("  a\n \n    b", "3gcc", "  // a\n \n  //   b"),
        ("  // a\n\n    // b", "3gcc", "  a\n\n    b"),
        ("    \ny", "gcc", "    \ny"),
        ("\tx\n\t\ty", "2gcc", "\t// x\n\t// \ty"),
        ("a\nb\nc", "gc2c", "// a\n// b\nc"),
    ];
    for (content, keys, expected) in cases {
        let (ws, _dir) = rust(content, keys);
        assert_eq!(text(&ws), expected, "{content:?} {keys:?}");
        assert_eq!(ws.vim().mode(), VimMode::Normal, "{content:?} {keys:?}");
    }
}

#[test]
fn gc_puts_the_comment_in_one_column_even_inside_a_tab() {
    // `(本文, コメントにした本文, コメントを外した本文)`。タブ幅は4。
    let cases = [
        ("  a\n\tb", "  // a\n  //   b", "  a\n    b"),
        ("   a\n \tb", "   // a\n   //  b", "   a\n    b"),
        ("\ta\n      b", "\t// a\n    //   b", "\ta\n      b"),
    ];
    for (content, commented, uncommented) in cases {
        let (mut ws, _dir) = rust(content, "2gcc");
        assert_eq!(text(&ws), commented, "{content:?}");
        press(&mut ws, "2gcc");
        assert_eq!(text(&ws), uncommented, "{content:?}");
        press(&mut ws, "uu");
        assert_eq!(text(&ws), content);
    }
}

#[test]
fn gc_keeps_a_byte_order_mark_in_front_of_the_comment() {
    let cases = [
        ("\u{feff}let x;\ny", "gcc", "\u{feff}// let x;\ny"),
        ("\u{feff}    a\n  b", "2gcc", "\u{feff}  //   a\n  // b"),
    ];
    for (content, keys, commented) in cases {
        let (mut ws, _dir) = rust(content, keys);
        assert_eq!(text(&ws), commented, "{content:?}");
        press(&mut ws, keys);
        assert_eq!(text(&ws), content);
    }
}

#[test]
fn gc_toggles_the_lines_covered_by_a_motion_or_text_object() {
    let cases = [
        ("a\nb\n\nc", "gc}", "// a\n// b\n\nc"),
        ("x\n\na\nb", "3jgc{", "x\n\n// a\nb"),
        ("a\nb\nc\nd", "gcj", "// a\n// b\nc\nd"),
        ("a\nb\nc\nd", "2gcj", "// a\n// b\n// c\nd"),
        ("a\nb\nc\nd", "gc2j", "// a\n// b\n// c\nd"),
        ("a\nb\nc", "jjgck", "a\n// b\n// c"),
        ("a\nb\nc", "jgcG", "a\n// b\n// c"),
        ("a\nb\nc", "jgcgg", "// a\n// b\nc"),
        ("a b\nc", "llgciw", "// a b\nc"),
        ("a\nb", "gcw", "// a\nb"),
        (
            "f {\n    a;\n    b;\n}",
            "jgci{",
            "f {\n    // a;\n    // b;\n}",
        ),
        ("abc", "gcfz", "abc"),
    ];
    for (content, keys, expected) in cases {
        let (ws, _dir) = rust(content, keys);
        assert_eq!(text(&ws), expected, "{content:?} {keys:?}");
        assert_eq!(ws.vim().mode(), VimMode::Normal, "{content:?} {keys:?}");
    }
}

#[test]
fn gc_in_visual_mode_toggles_whole_lines() {
    for (keys, expected) in [
        ("Vjgc", "// aa\n// bb\ncc"),
        ("lvjgc", "// aa\n// bb\ncc"),
        ("vgc", "// aa\nbb\ncc"),
    ] {
        let (ws, _dir) = rust("aa\nbb\ncc", keys);
        assert_eq!(text(&ws), expected, "{keys:?}");
        assert_eq!(ws.vim().mode(), VimMode::Normal, "{keys:?}");
        let selection = ws.view().selection();
        assert_eq!(selection, Selection::cursor(ByteOffset::ZERO), "{keys:?}");
    }
}

#[test]
fn a_comment_toggle_is_one_undo_step_and_repeats() {
    let (mut ws, _dir) = rust("a\nb\nc\nd", "2gcc");
    press(&mut ws, "u");
    assert_eq!(text(&ws), "a\nb\nc\nd");

    let cases = [
        ("2gcc", "jj.", "// a\n// b\n// c\n// d"),
        ("gcj", "jj.", "// a\n// b\n// c\n// d"),
        ("Vjgc", "jj.", "// a\n// b\n// c\n// d"),
        ("gcc", ".", "a\nb\nc\nd"),
    ];
    for (first, then, expected) in cases {
        let (mut ws, _dir) = rust("a\nb\nc\nd", first);
        press(&mut ws, then);
        assert_eq!(text(&ws), expected, "{first:?} {then:?}");
    }
}

#[test]
fn a_comment_toggle_that_changes_nothing_keeps_the_previous_dot_repeat() {
    for keys in ["xgcc.", "xVgc."] {
        let (ws, _dir) = file_session("notes.txt", "abcd", keys);
        assert_eq!(text(&ws), "cd", "{keys:?}");
    }
    for keys in ["xjgcck.", "xjVgck."] {
        let (ws, _dir) = rust("abcd\n\nz", keys);
        assert_eq!(text(&ws), "cd\n\nz", "{keys:?}");
    }

    // `.` で繰り返した `gc` が何も変えなくても、`.` の対象は `gc` のままにする。
    let (ws, _dir) = rust("abc\n\ndef", "xjjgcck.j.");
    assert_eq!(text(&ws), "bc\n\ndef");
}

#[test]
fn each_language_uses_its_own_comment_prefix() {
    for (name, expected) in [
        ("main.go", "// x"),
        ("a.h", "// x"),
        ("a.tsx", "// x"),
        ("flake.nix", "# x"),
        ("run.sh", "# x"),
        ("a.py", "# x"),
        ("init.lua", "-- x"),
    ] {
        let (ws, _dir) = file_session(name, "x", "gcc");
        assert_eq!(text(&ws), expected, "{name}");
    }
}

#[test]
fn gc_does_nothing_where_the_language_has_no_line_comment() {
    for name in ["notes.txt", "a.json", "README.md"] {
        let (mut ws, _dir) = file_session(name, "ab\ncd", "lgcc");
        assert_eq!((text(&ws).as_str(), cursor(&ws)), ("ab\ncd", 1), "{name}");
        assert_eq!(status(&ws), "", "{name}");
        press(&mut ws, "Vjgc");
        assert_eq!(text(&ws), "ab\ncd", "{name}");
        assert_eq!(ws.vim().mode(), VimMode::Normal, "{name}");
        assert!(ws.view().selection().is_empty(), "{name}");
        assert!(!ws.document().history().can_undo(), "{name}");
    }

    let ws = session("x", "gcc");
    assert_eq!(text(&ws), "x");
}

#[test]
fn gc_is_shown_as_pending_until_its_target() {
    let cases = [
        ("gc", "gc", "c"),
        ("2gc", "2gc", "c"),
        ("gc2", "gc2", "j"),
        ("gci", "gci", "w"),
        ("gcg", "gcg", "g"),
    ];
    for (keys, shown, last) in cases {
        let mut ws = Workspace::from_text("a\nb\nc");
        press(&mut ws, keys);
        assert_eq!(ws.pending_keys().as_deref(), Some(shown), "{keys:?}");
        press(&mut ws, last);
        assert_eq!(ws.pending_keys(), None, "{keys:?} + {last:?}");
    }

    let mut ws = Workspace::from_text("abc");
    press(&mut ws, "gc");
    ws.handle_key(KeyEvent::escape());
    assert_eq!(ws.pending_keys(), None);
}

#[test]
fn a_toggled_comment_is_highlighted_as_a_comment() {
    let (ws, _dir) = rust("let x = 1;", "gcc");

    let line = ws.visible_lines(0..1).remove(0);

    assert!(
        line.style_spans
            .iter()
            .all(|span| span.style == TextStyleKind::Syntax(TokenKind::Comment)),
        "{:?}",
        line.style_spans
    );
    assert!(!line.style_spans.is_empty());
}

#[test]
fn a_view_of_the_same_document_in_another_pane_follows_the_edits() {
    let (mut ws, _dir) = rust("one\n  two\nthree", "G");
    let other = ws.active_view_id();
    press(&mut ws, ":vsp\n");

    press(&mut ws, "ggJgcc");

    assert_eq!(text(&ws), "// one two\nthree");
    let head = ws.view_by_id(other).unwrap().selection().head;
    assert_eq!(ws.document().buffer().byte_to_point(head).line, 1);
}

#[test]
fn the_language_server_receives_the_same_text() {
    let (mut session, _dir, commands) = Session::ready(
        Some(incremental()),
        &[("main.rs", "fn main() {\n    let a = 1;\n    let b = 2;\n}")],
    );
    let mut server = Server::default();
    server.receive(&commands);

    for keys in [
        "jgcj", "gcc", "J", "fl~", "3rx", "r\n", "CX\x1b", "SY\x1b", "D", "u",
    ] {
        server.receive(&session.press(keys));
        server.receive(&session.elapse());
        assert_eq!(server.text(&session.uri()), session.text(), "{keys:?}");
    }
}
