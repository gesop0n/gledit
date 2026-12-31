//! `%`、括弧とクォートのテキストオブジェクト、対応する括弧の強調（ADR-0014）の振る舞い。

use std::ops::Range;

use super::Workspace;
use super::editing_tests::{TempDir, open, press};
use super::lifecycle_tests::{point, text};
use crate::{BackgroundKind, VimMode};

fn session(content: &str, keys: &str) -> Workspace {
    let mut ws = Workspace::from_text(content);
    press(&mut ws, keys);
    ws
}

fn after(content: &str, keys: &str) -> String {
    text(&session(content, keys))
}

fn cursor(ws: &Workspace) -> (usize, usize) {
    let point = point(ws);
    (point.line, point.byte_col)
}

fn highlighted(ws: &Workspace) -> Vec<(usize, Range<usize>)> {
    let line_count = ws.document().buffer().line_count();
    ws.visible_lines(0..line_count)
        .into_iter()
        .flat_map(|line| {
            line.bg_highlights
                .into_iter()
                .filter(|highlight| highlight.kind == BackgroundKind::MatchingBracket)
                .map(move |highlight| (line.line_index, highlight.range))
        })
        .collect()
}

#[test]
fn percent_jumps_between_matching_brackets() {
    let cases = [
        ("a(b(c)d)e", "%", (0, 7)),
        ("a(b(c)d)e", "%%", (0, 1)),
        ("a(b(c)d)e", "2f(%", (0, 5)),
        ("x = [1, {2}]", "f{%", (0, 10)),
        ("x = [1, {2}]", "%", (0, 11)),
        ("f {\n  g()\n}", "f{%", (2, 0)),
        ("f {\n  g()\n}", "G%", (0, 2)),
        // 対象がなければ移動しない。
        ("abc\n()", "l%", (0, 1)),
        ("(abc", "%", (0, 0)),
    ];

    for (content, keys, expected) in cases {
        assert_eq!(
            cursor(&session(content, keys)),
            expected,
            "{content:?} {keys:?}"
        );
    }
}

#[test]
fn percent_extends_a_visual_selection() {
    assert_eq!(after("a(bc)d", "f(v%d"), "ad");
}

#[test]
fn percent_is_an_inclusive_operator_motion_in_both_directions() {
    assert_eq!(after("foo(a, b) x", "d%"), " x");
    assert_eq!(after("a(b)c", "ld%"), "ac");
    assert_eq!(after("x(ab)", "$c%y\x1b"), "xy");
    assert_eq!(after("(a)", "y%$p"), "(a)(a)");
    assert_eq!(after("(a)(b)", "d%."), "");
}

#[test]
fn bracket_objects_select_inside_or_around_the_enclosing_pair() {
    let cases = [
        ("f(a, b)", "f,di(", "f()"),
        ("f(a, b)", "f,di)", "f()"),
        ("f(a, b)", "f,dib", "f()"),
        ("f(a, b)", "f,da(", "f"),
        ("f(a, b)", "f,da)", "f"),
        ("f(a, b)", "f,dab", "f"),
        ("x { y }", "fydi{", "x {}"),
        ("x { y }", "fydiB", "x {}"),
        ("x { y }", "fyda}", "x "),
        ("x { y }", "fydaB", "x "),
        ("a[1]b", "f1di[", "a[]b"),
        ("a[1]b", "f1da]", "ab"),
        ("(ab)", "di(", "()"),
        ("(ab)", "$di(", "()"),
        ("(a(b)c)", "fbdi(", "(a()c)"),
        ("(a(b)c)", "fbd2i(", "()"),
        ("(a(b)c)", "fb2da(", ""),
        // 対象にできる組がなければ何もしない。
        ("(a", "ldi(", "(a"),
    ];

    for (content, keys, expected) in cases {
        let ws = session(content, keys);
        assert_eq!(text(&ws), expected, "{content:?} {keys:?}");
        assert_eq!(ws.vim().mode(), VimMode::Normal, "{content:?} {keys:?}");
    }
}

#[test]
fn bracket_objects_search_forward_when_no_pair_encloses_the_cursor() {
    let cases = [
        ("foo(x)", "ci(z\x1b", "foo(z)"),
        ("foo{x}", "ci{z\x1b", "foo{z}"),
        ("foo[x]", "ci[z\x1b", "foo[z]"),
        ("foo(x)", "da(", "foo"),
        ("foo(x)", "vi(d", "foo()"),
        ("(a) b (c)", "fbdi(", "(a) b ()"),
        // countは、後ろの組の入れ子を内側へ数える。
        ("a (b (c) d)", "d2i(", "a (b () d)"),
        ("a (b) (c (d))", "d2i(", "a (b) (c ())"),
        ("a (b) (c)", "d2i(", "a (b) (c)"),
        // 閉じていない開き括弧は、囲む組にしない。
        ("( foo(x)", "ffdi(", "( foo()"),
        // 閉じ括弧は後ろの行にあってもよいが、開き括弧は後ろの行まで探さない。
        ("a (b\nc) d", "di(", "a () d"),
        ("a\n(b)", "di(", "a\n(b)"),
        ("a ) (b)", "di(", "a ) (b)"),
    ];

    for (content, keys, expected) in cases {
        let ws = session(content, keys);
        assert_eq!(text(&ws), expected, "{content:?} {keys:?}");
        assert_eq!(ws.vim().mode(), VimMode::Normal, "{content:?} {keys:?}");
    }
}

#[test]
fn brackets_inside_a_string_do_not_extend_a_match_over_other_lines() {
    let content = "fmt.Println(\"(\", a)\nkeep()\nfmt.Println(\")\", b)";
    let rest = "\nkeep()\nfmt.Println(\")\", b)";

    assert_eq!(after(content, "f(di("), format!("fmt.Println(){rest}"));
    assert_eq!(after(content, "f(d%"), format!("fmt.Println{rest}"));
    assert_eq!(after(content, "d%"), rest);
    assert_eq!(
        highlighted(&session(content, "f(")),
        [(0, 11..12), (0, 18..19)]
    );
}

#[test]
fn brackets_inside_char_literals_and_escaped_strings_are_not_counted() {
    assert_eq!(cursor(&session("if c == '(' {\n\treturn\n}", "%")), (2, 0));
    assert_eq!(
        after("if c == '}' {\n\treturn\n}", "jdi{"),
        "if c == '}' {\n}"
    );

    // 中に相手がない括弧では、Vimと同じく移動しない。
    for (content, keys) in [("if c == '(' {\n}", "f(d%"), (r#"f("a)", b)"#, "fad%")] {
        assert_eq!(after(content, keys), content, "{content:?} {keys:?}");
    }

    for content in [
        "f(')', a)",
        r"f('\'', ')')",
        r"f('\\', ')')",
        r"f('\x29', ')')",
        r"f('\u0029', ')')",
        r"f('\u{29}', ')')",
        "f('あ', ')')",
        r#"f("a\")", x)"#,
        "f( // )\nx)",
    ] {
        assert_eq!(after(content, "f(di("), "f()", "{content:?}");
    }
}

#[test]
fn lifetimes_apostrophes_and_unclosed_quotes_do_not_hide_brackets() {
    let signature = "fn foo<'a>(x: &'a str) {}";
    assert_eq!(cursor(&session(signature, "%")), (0, 21));
    assert_eq!(after(signature, "f(di("), "fn foo<'a>() {}");

    assert_eq!(cursor(&session("don't (stop) can't", "%")), (0, 11));
    assert_eq!(after("f(\"abc,\n  x)", "f(di("), "f()");
    assert_eq!(after("(see http://a.example) b", "d%"), " b");
}

#[test]
fn bracket_operations_still_work_inside_strings_and_comments() {
    let call = r#"fmt.Println("(hi)")"#;
    let cases = [
        (call, "fhci(x\x1b", r#"fmt.Println("(x)")"#),
        (call, "f)d%", r#"fmt.Println("")"#),
        // 中に組がなければ、外のコードの組を対象にする。
        (r#"f("x", y)"#, "fxdi(", "f()"),
        // 中の組が足りなければ、続けて外の組を数える。
        (call, "fhd2i(", "fmt.Println()"),
        ("// see (a)", "fadi(", "// see ()"),
    ];

    for (content, keys, expected) in cases {
        assert_eq!(after(content, keys), expected, "{content:?} {keys:?}");
    }
    assert_eq!(cursor(&session(call, "2f(%")), (0, 16));
    assert_eq!(
        highlighted(&session(call, "2f(")),
        [(0, 13..14), (0, 16..17)]
    );
}

#[test]
fn comment_and_raw_string_syntax_follows_the_file_type() {
    assert_eq!(go_after("f(`)\n(`, /* ) */ x)", "f(di("), "f()");
    // Nixの `//` は属性の更新演算子。
    assert_eq!(file_after("a.nix", "(a // { b = 1; })", "d%"), "");
}

#[test]
fn single_quoted_strings_and_template_literals_of_javascript_are_skipped() {
    let content = "log('open (', a);\nkeep();\nlog('close )', b);";
    let expected = "log();\nkeep();\nlog('close )', b);";
    for name in ["a.ts", "a.tsx", "a.js", "a.jsx"] {
        assert_eq!(file_after(name, content, "f(di("), expected, "{name}");
    }

    assert_eq!(
        file_after("a.ts", "f(`\\`\n(`, x)\nkeep()", "f(di("),
        "f()\nkeep()"
    );
}

#[test]
fn block_comments_are_skipped_in_languages_that_have_them() {
    let content = "f(/* ( */ x);\nkeep();\ng(/* ) */ y);";
    let expected = "f();\nkeep();\ng(/* ) */ y);";
    for name in ["a.rs", "a.c", "a.cpp", "a.java", "a.ts", "a.go", "a.nix"] {
        assert_eq!(file_after(name, content, "f(di("), expected, "{name}");
    }
    assert_eq!(after(content, "f(di("), expected);
}

#[test]
fn quotes_and_slashes_that_are_not_delimiters_do_not_hide_brackets() {
    let cases = [
        (
            "a.rs",
            "fn foo<'a>(x: &'a str) {}",
            "f(di(",
            "fn foo<'a>() {}",
        ),
        // 正規表現の `\/*` はコメントの始まりではない。
        ("a.js", "f(s.split(/\\/*$/), x)", "f(di(", "f()"),
        // Nixの文字列やコメントにある `/*` はコメントの始まりではない。
        ("a.nix", "{\n  s = ''\n    rm $out/*\n  '';\n}", "d%", ""),
        ("a.nix", "{\n  # src/*\n}", "d%", ""),
        ("a.nix", "{ a = f x''; }", "d%", ""),
    ];

    for (name, content, keys, expected) in cases {
        assert_eq!(file_after(name, content, keys), expected, "{content:?}");
    }
}

#[test]
fn a_raw_string_closing_below_the_visible_lines_still_hides_its_brackets() {
    for name in ["a.go", "a.ts"] {
        let dir = TempDir::new();
        let content = "fmt.Println(`text )\nmore text`)";
        let mut ws = open(&dir.file(name, content), None, None);

        press(&mut ws, "f)");

        let first_line = &ws.visible_lines(0..1)[0];
        assert!(
            first_line
                .bg_highlights
                .iter()
                .all(|highlight| highlight.kind != BackgroundKind::MatchingBracket),
            "{name}"
        );
    }
}

#[test]
fn repeating_a_bracket_object_in_visual_mode_selects_the_next_outer_pair() {
    let nested = "if a {\n  if b {\n    x()\n  }\n}";
    let cases = [
        (nested, "2jvi{i{d", "if a {\n}"),
        (nested, "2jva{a{d", "if a "),
        (nested, "2jva{i{d", "if a {\n}"),
        ("{\n{\nfoo()\n}\n}", "2jvi{i{d", "{\n}"),
        ("a (b (cc) d) e", "fcvi(i(d", "a () e"),
        ("a (b (c) d) e", "fcva(a(d", "a  e"),
        ("(a (b (cc) b) a)", "fcvi(2i(d", "(a () a)"),
        ("[aa (bb) cc] z", "fbvi)i]d", "[] z"),
        // 開き括弧まで選択していれば、その組より外側へ広げる。
        ("(aa (bb) cc) z", "fbhvlli(d", "() z"),
        // 外側の組がなければ、選択を保つ。
        ("(abc)", "lvi(i(d", "()"),
        // 1文字の選択は、Vimと同じく選択がないものとして扱う。
        ("a (b (c) d) e", "fcvi(i(d", "a (b () d) e"),
    ];

    for (content, keys, expected) in cases {
        let ws = session(content, keys);
        assert_eq!(text(&ws), expected, "{content:?} {keys:?}");
        assert_eq!(ws.vim().mode(), VimMode::Normal, "{content:?} {keys:?}");
    }
}

#[test]
fn an_inner_block_over_several_lines_keeps_the_bracket_lines() {
    let content = "func f() {\n\ta()\n\tb()\n}";

    assert_eq!(after(content, "jdi{"), "func f() {\n}");
    assert_eq!(after(content, "jci{x\x1b"), "func f() {\nx\n}");
    assert_eq!(after(content, "jda{"), "func f() ");
    assert_eq!(after(content, "jvi{d"), "func f() {\n}");
}

#[test]
fn quote_objects_skip_escaped_quotes_and_search_forward_on_the_line() {
    let cases = [
        (r#"say("a\"b") x"#, r#"fadi""#, r#"say("") x"#),
        (r"'it\'s'", "di'", "''"),
        (r#"x = "ab""#, r#"di""#, r#"x = """#),
        (r#"x "ab" y"#, r#"fada""#, "x y"),
        (r#"x "ab""#, r#"fada""#, "x"),
        (r#""a" + "b""#, r#"fbdi""#, r#""a" + """#),
        // Goのraw stringはバックスラッシュをエスケープとして扱わない。
        (r#"`a\` + "b""#, "di`", r#"`` + "b""#),
        (r#""""#, r#"ci"x"#, r#""x""#),
        ("a b", r#"di""#, "a b"),
    ];

    for (content, keys, expected) in cases {
        assert_eq!(after(content, keys), expected, "{content:?} {keys:?}");
    }
}

fn file_after(name: &str, content: &str, keys: &str) -> String {
    let dir = TempDir::new();
    let mut ws = open(&dir.file(name, content), None, None);
    press(&mut ws, keys);
    text(&ws)
}

fn go_after(content: &str, keys: &str) -> String {
    file_after("a.go", content, keys)
}

#[test]
fn backtick_objects_in_go_follow_raw_strings_across_lines() {
    let content = "s := `a\nb` + `c`\n";
    let cases = [
        ("jdi`", "s := `` + `c`"),
        ("jda`", "s := + `c`"),
        ("di`", "s := `` + `c`"),
        ("jvi`d", "s := `` + `c`"),
        ("jf+di`", "s := `a\nb` + ``"),
        ("jfcdi`", "s := `a\nb` + ``"),
        // 後ろにraw stringがなければ、文字列の外は消さない。
        ("j$a \x1bdi`", "s := `a\nb` + `c` "),
    ];

    for (keys, expected) in cases {
        assert_eq!(go_after(content, keys), expected, "{keys:?}");
    }
}

#[test]
fn backtick_objects_in_javascript_follow_escapes_and_template_literals_across_lines() {
    let expected = "const a = `` + suffix + `c`;";
    let escaped = "const a = `a\\`b` + suffix + `c`;";
    let multiline = "const a = `x\ny` + suffix + `c`;";

    for name in ["a.js", "a.jsx", "a.ts", "a.tsx"] {
        assert_eq!(file_after(name, escaped, "fbdi`"), expected, "{name}");
        assert_eq!(file_after(name, multiline, "jdi`"), expected, "{name}");
        assert_eq!(file_after(name, multiline, "di`"), expected, "{name}");
    }
}

#[test]
fn backticks_in_go_strings_runes_and_comments_do_not_open_raw_strings() {
    let before = "// a ` b\n/* ` */\nq := \"\\\"`\"\nr := '`'\ns := ";

    assert_eq!(
        go_after(&format!("{before}`x`"), "Gfxdi`"),
        format!("{before}``")
    );
    assert_eq!(go_after("// run `go test` now", "di`"), "// run `` now");
}

#[test]
fn visual_mode_selects_text_objects() {
    assert_eq!(after("f(ab)c", "favi(d"), "f()c");
    assert_eq!(after("f(ab)c", "fava(d"), "fc");
    assert_eq!(after("x 'ab'", "fava'd"), "x");
}

#[test]
fn dot_repeats_a_change_of_a_text_object_on_another_pair() {
    assert_eq!(after("f(a) g(b)", "f(ci(x\x1bf(."), "f(x) g(x)");
    assert_eq!(after("f(a)\ng(b)", "ci(x\x1bj0."), "f(x)\ng(x)");
    assert_eq!(after(r#""a" "b""#, "ci\"x\x1bf\"l."), r#""x" "x""#);
}

#[test]
fn the_pair_under_the_cursor_is_highlighted() {
    assert_eq!(highlighted(&session("(a[b]c)", "")), [(0, 0..1), (0, 6..7)]);
    assert_eq!(
        highlighted(&session("(a[b]c)", "f]")),
        [(0, 2..3), (0, 4..5)]
    );
    assert_eq!(highlighted(&session("{\n}", "")), [(0, 0..1), (1, 0..1)]);
    assert_eq!(highlighted(&session("(a)", "l")), []);
    assert_eq!(highlighted(&session("(a", "")), []);
}

#[test]
fn insert_mode_highlights_the_bracket_just_typed() {
    let ws = session("f(x)", "A");
    assert_eq!(highlighted(&ws), [(0, 1..2), (0, 3..4)]);

    let ws = session("f(x)", "f(a");
    assert_eq!(highlighted(&ws), [(0, 1..2), (0, 3..4)]);
}

#[test]
fn highlight_positions_follow_the_expanded_tabs() {
    let dir = TempDir::new();
    let mut ws = open(&dir.file("a.go", "\t()"), None, None);

    press(&mut ws, "l");

    assert_eq!(highlighted(&ws), [(0, 4..5), (0, 5..6)]);
}

#[test]
fn the_highlight_is_hidden_while_the_command_line_has_focus() {
    let ws = session("()", ":");

    assert_eq!(highlighted(&ws), []);
}

#[test]
fn the_selection_is_painted_over_the_matching_bracket() {
    let ws = session("()", "v");

    let kinds: Vec<_> = ws.visible_lines(0..1)[0]
        .bg_highlights
        .iter()
        .map(|highlight| highlight.kind)
        .collect();

    assert_eq!(
        kinds,
        [
            BackgroundKind::CurrentLine,
            BackgroundKind::MatchingBracket,
            BackgroundKind::MatchingBracket,
            BackgroundKind::Selection,
        ]
    );
}
