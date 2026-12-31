//! 文書ごとのインデント方式、自動インデント、行のインデント操作（ADR-0014）の振る舞い。

use super::Workspace;
use super::editing_tests::{TempDir, open, press};
use super::lifecycle_tests::{edit, point, read, text};
use crate::{Point, VimMode};

fn file(name: &str, content: &str) -> (TempDir, Workspace) {
    let dir = TempDir::new();
    let ws = open(&dir.file(name, content), None, None);
    (dir, ws)
}

fn after(name: &str, content: &str, keys: &str) -> String {
    let (_dir, mut ws) = file(name, content);
    press(&mut ws, keys);
    text(&ws)
}

#[test]
fn tab_and_its_display_width_follow_the_file_type() {
    let cases = [
        ("main.go", "\tx", 4),
        ("Makefile", "\tx", 4),
        ("makefile", "\tx", 4),
        ("GNUmakefile", "\tx", 4),
        ("lib.rs", "    x", 4),
        ("Cargo.toml", "    x", 4),
        ("flake.nix", "  x", 2),
        ("a.json", "  x", 2),
        ("a.yaml", "  x", 2),
        ("a.yml", "  x", 2),
        ("a.md", "  x", 2),
        ("a.ts", "  x", 2),
        ("a.tsx", "  x", 2),
        ("a.js", "  x", 2),
        ("a.jsx", "  x", 2),
        ("notes.txt", "    x", 4),
    ];

    for (name, expected, width) in cases {
        let (_dir, mut ws) = file(name, "");

        press(&mut ws, "i\tx");

        assert_eq!(text(&ws), expected, "{name}");
        assert_eq!(ws.tab_width(), width, "{name}");
    }
}

#[test]
fn a_space_indented_tab_advances_to_the_next_stop() {
    assert_eq!(after("a.rs", "ab", "A\tx"), "ab  x");
}

#[test]
fn each_tab_keeps_its_own_indent_style() {
    let dir = TempDir::new();
    let go = dir.file("main.go", "");
    let nix = dir.file("flake.nix", "");
    let mut ws = open(&go, None, None);
    edit(&mut ws, &nix);

    press(&mut ws, "i\t\x1b");
    edit(&mut ws, &go);
    press(&mut ws, "i\t\x1b");

    assert_eq!(text(&ws), "\t");
    edit(&mut ws, &nix);
    assert_eq!(text(&ws), "  ");
}

#[test]
fn naming_an_unnamed_buffer_switches_to_the_indent_of_the_new_name() {
    let dir = TempDir::new();
    let mut ws = Workspace::new();

    press(&mut ws, &format!(":w {}\n", dir.0.join("new.go").display()));
    press(&mut ws, "i\t");

    assert_eq!(text(&ws), "\t");
}

#[test]
fn enter_and_o_keep_the_indent_and_deepen_it_after_an_opening_bracket() {
    let cases = [
        ("a.go", "\tif ok {", "A\nx", "\tif ok {\n\t\tx"),
        ("a.go", "\tcall(", "ox", "\tcall(\n\t\tx"),
        ("a.go", "\tarr := [", "ox", "\tarr := [\n\t\tx"),
        ("a.go", "\tif ok {  ", "ox", "\tif ok {  \n\t\tx"),
        ("a.go", "\tx := 1", "ox", "\tx := 1\n\tx"),
        ("a.go", "\tx := 1", "A\ny", "\tx := 1\n\ty"),
        ("a.go", "\tif ok {", "Ox", "\tx\n\tif ok {"),
        ("a.nix", "  a = {", "ox", "  a = {\n    x"),
        ("a.go", "ab  cd", "0lli\n", "ab\ncd"),
        ("a.go", "    x", "0i\n", "\n    x"),
    ];

    for (name, content, keys, expected) in cases {
        assert_eq!(after(name, content, keys), expected, "{content:?} {keys:?}");
    }
}

#[test]
fn a_closing_bracket_typed_on_a_blank_line_dedents_it_by_one_level() {
    let cases = [
        ("a.go", "func f() {", "A\n}", "func f() {\n}"),
        ("a.go", "\tif x {", "A\ny\n}", "\tif x {\n\t\ty\n\t}"),
        ("a.rs", "f(", "A\n)", "f(\n)"),
        ("a.nix", "  a = [", "A\n]", "  a = [\n  ]"),
        // 手前か後ろに文字がある行は変更しない。
        ("a.go", "\t\tfoo(", "A)", "\t\tfoo()"),
        ("a.rs", "    foo();", "I}", "    }foo();"),
    ];

    for (name, content, keys, expected) in cases {
        assert_eq!(after(name, content, keys), expected, "{content:?} {keys:?}");
    }
}

#[test]
fn enter_and_o_insert_the_line_break_of_the_document() {
    let cases = [
        ("func f() {\r\n}\r\n", "ox", "func f() {\r\n\tx\r\n}"),
        ("a\r\nb\r\n", "jOx", "a\r\nx\r\nb"),
        ("a {\r\nb\r\n", "A\nx", "a {\r\n\tx\r\nb"),
        ("a\r\nb\r\n", "Gox", "a\r\nb\r\nx"),
        // 改行のない本文では、ファイルの改行コードを使う。
        ("a\r\n", "ox", "a\r\nx"),
    ];

    for (content, keys, expected) in cases {
        assert_eq!(
            after("a.go", content, keys),
            expected,
            "{content:?} {keys:?}"
        );
    }
}

#[test]
fn new_lines_use_the_line_ending_of_the_file_even_next_to_a_pasted_lf() {
    for (keys, expected) in [
        ("oy", "x\r\ny\na\r\nb"),
        ("Oy", "y\r\nx\na\r\nb"),
        ("A\ny", "x\r\ny\na\r\nb"),
    ] {
        let (_dir, mut ws) = file("a.txt", "a\r\nb\r\n");
        press(&mut ws, "i");
        ws.paste_text("x\n");
        press(&mut ws, "\x1bk");

        press(&mut ws, keys);

        assert_eq!(text(&ws), expected, "{keys:?}");
    }
}

#[test]
fn an_unnamed_buffer_keeps_the_line_ending_of_its_text() {
    let mut ws = Workspace::from_text("a\r\nb");

    press(&mut ws, "ox");

    assert_eq!(text(&ws), "a\r\nx\r\nb");
}

#[test]
fn the_first_save_of_an_unnamed_buffer_keeps_its_line_ending() {
    let dir = TempDir::new();
    let path = dir.0.join("new.txt");
    let mut ws = Workspace::from_text("a\r\nb");

    press(&mut ws, &format!(":w {}\n", path.display()));
    assert_eq!(read(&path), "a\r\nb\r\n");

    press(&mut ws, "ox");
    assert_eq!(text(&ws), "a\r\nx\r\nb");
}

#[test]
fn pasting_a_closing_bracket_keeps_the_indent() {
    let (_dir, mut ws) = file("a.go", "\t\t");

    press(&mut ws, "A");
    ws.paste_text("}");

    assert_eq!(text(&ws), "\t\t}");
}

#[test]
fn an_auto_indented_block_is_one_undo_unit() {
    let (_dir, mut ws) = file("a.go", "if a {");

    press(&mut ws, "A\nx\n}\x1b");
    assert_eq!(text(&ws), "if a {\n\tx\n}");

    press(&mut ws, "u");
    assert_eq!(text(&ws), "if a {");
}

#[test]
fn dot_repeat_recomputes_the_indent_at_the_new_line() {
    let (_dir, mut ws) = file("a.go", "if a {\n\t\tif b {");

    press(&mut ws, "A\nx\n}\x1b");
    press(&mut ws, "G.");

    assert_eq!(text(&ws), "if a {\n\tx\n}\n\t\tif b {\n\t\t\tx\n\t\t}");
}

#[test]
fn dot_repeat_replays_backspace_over_the_automatic_indent() {
    let (_dir, mut ws) = file("a.go", "\tif a {\n\t\tif b {");

    press(&mut ws, "A\n\x08x\x1b");
    press(&mut ws, "G.");

    assert_eq!(text(&ws), "\tif a {\n\tx\n\t\tif b {\n\t\tx");
}

#[test]
fn shifting_lines_takes_a_count_skips_empty_lines_and_undoes_at_once() {
    let (_dir, mut ws) = file("a.rs", "a\n\nb\nc");

    press(&mut ws, "3>>");
    assert_eq!(text(&ws), "    a\n\n    b\nc");
    assert_eq!(point(&ws), Point::new(0, 4));

    press(&mut ws, "u");
    assert_eq!(text(&ws), "a\n\nb\nc");
}

#[test]
fn shifting_rewrites_the_indent_in_the_style_of_the_file() {
    let cases = [
        ("a.rs", "        a", "<<", "    a"),
        ("a.rs", "  a", "<<", "a"),
        ("a.rs", "a", "<<", "a"),
        ("a.go", "a", ">>", "\ta"),
        ("a.go", "    a", ">>", "\t\ta"),
        ("a.go", "\t\ta", "<<", "\ta"),
        ("a.go", "      a", "<<", "  a"),
    ];

    for (name, content, keys, expected) in cases {
        assert_eq!(after(name, content, keys), expected, "{content:?} {keys:?}");
    }
}

#[test]
fn dot_repeats_a_line_shift_with_its_count() {
    let text = after("a.rs", "a\nb\nc\nd", "2>>2j.");

    assert_eq!(text, "    a\n    b\n    c\n    d");
}

#[test]
fn a_count_before_dot_replaces_the_line_count_of_a_shift() {
    let cases = [
        ("a\nb\nc", ">>j2.", "    a\n    b\n    c"),
        // 指定したcountは後の `.` にも引き継ぐ。
        ("a\nb\nc\nd", ">>j2.j.", "    a\n    b\n        c\n    d"),
        ("a\nb\nc", "3>>1.", "        a\n    b\n    c"),
        ("    a\n    b\n    c", "<<j2.", "a\nb\nc"),
    ];

    for (content, keys, expected) in cases {
        assert_eq!(
            after("a.rs", content, keys),
            expected,
            "{content:?} {keys:?}"
        );
    }
}

#[test]
fn visual_shift_indents_every_selected_line_by_the_count() {
    let cases = [
        ("a\nb\nc", "Vj>", "    a\n    b\nc"),
        ("a\nb\nc", "vj>", "    a\n    b\nc"),
        ("a\nb\nc", "Vj2>", "        a\n        b\nc"),
        ("    a\n    b\nc", "vj<", "a\nb\nc"),
    ];

    for (content, keys, expected) in cases {
        let (_dir, mut ws) = file("a.rs", content);

        press(&mut ws, keys);

        assert_eq!(text(&ws), expected, "{keys:?}");
        assert_eq!(ws.vim().mode(), VimMode::Normal, "{keys:?}");
    }
}

#[test]
fn dot_repeats_a_visual_shift_over_as_many_lines() {
    let text = after("a.rs", "a\nb\nc\nd", "Vj>2j.");

    assert_eq!(text, "    a\n    b\n    c\n    d");
}

#[test]
fn shift_operators_apply_only_to_the_doubled_form() {
    for keys in [">j", "<j", ">w"] {
        let (_dir, mut ws) = file("a.rs", "    a\n    b");

        press(&mut ws, keys);

        assert_eq!(text(&ws), "    a\n    b", "{keys:?}");
        assert_eq!(ws.vim().mode(), VimMode::Normal, "{keys:?}");
    }
}
