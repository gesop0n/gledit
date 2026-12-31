//! tree-sitterによる構文ハイライトと、非同期の構文解析（ADR-0015）の振る舞い。

use std::fs;
use std::ops::Range;
use std::path::Path;
use std::sync::atomic::Ordering;

use super::Workspace;
use super::editing_tests::{TempDir, open, press, run_effects, type_keys};
use super::lifecycle_tests::{deliver, open_all, perform};
use crate::{
    BackgroundKind, LanguageId, LanguageRegistry, TaskSlot, TextStyleKind, TokenKind, VisibleLine,
    WorkspaceEffect, WorkspaceEvent,
};

fn line(ws: &Workspace, index: usize) -> VisibleLine {
    ws.visible_lines(index..index + 1).remove(0)
}

/// `line` 行目で最初に現れる `needle` の見た目。`needle` 全体が同じ見た目でなければ失敗する。
fn style_of(ws: &Workspace, index: usize, needle: &str) -> TextStyleKind {
    let line = line(ws, index);
    let text = line.display.text();
    let start = text
        .find(needle)
        .unwrap_or_else(|| panic!("{needle:?} is not in {text:?}"));
    style_in(&line, start..start + needle.len())
}

/// 表示テキストの `range` の見た目。`range` 全体が同じ見た目でなければ失敗する。
fn style_in(line: &VisibleLine, range: Range<usize>) -> TextStyleKind {
    let mut styles = line
        .style_spans
        .iter()
        .filter(|span| span.range.start < range.end && span.range.end > range.start)
        .map(|span| span.style);
    let first = styles.next().expect("a span covers the range");
    assert!(
        styles.all(|style| style == first),
        "{range:?} has mixed styles: {:?}",
        line.style_spans
    );
    first
}

#[track_caller]
fn assert_tokens(ws: &Workspace, tokens: &[Token]) {
    for &(index, needle, kind) in tokens {
        assert_eq!(
            style_of(ws, index, needle),
            TextStyleKind::Syntax(kind),
            "line {index}: {needle:?}"
        );
    }
}

/// 1行の、表示テキストと見た目の区間。
type HighlightedLine = (String, Vec<(Range<usize>, TextStyleKind)>);

/// `(行, 文字列, 期待する種類)`。
type Token = (usize, &'static str, TokenKind);

fn highlighted(ws: &Workspace) -> Vec<HighlightedLine> {
    ws.visible_lines(0..ws.document().buffer().line_count())
        .into_iter()
        .map(|line| {
            (
                line.display.text().to_string(),
                line.style_spans
                    .into_iter()
                    .map(|span| (span.range, span.style))
                    .collect(),
            )
        })
        .collect()
}

fn has_syntax(ws: &Workspace) -> bool {
    highlighted(ws).iter().any(|(_, spans)| {
        spans
            .iter()
            .any(|(_, style)| matches!(style, TextStyleKind::Syntax(_)))
    })
}

fn contents(ws: &Workspace) -> String {
    let buffer = ws.document().buffer();
    buffer.slice_to_string(crate::ByteOffset::ZERO..buffer.byte_len())
}

fn open_source(name: &str, source: &str) -> (TempDir, Workspace) {
    let dir = TempDir::new();
    let path = dir.file(name, source);
    let ws = open(&path, None, None);
    (dir, ws)
}

/// ファイルを読み込むが、構文解析の要求は実行せず残す。
fn open_without_parsing(path: &Path) -> Workspace {
    let mut ws = Workspace::new();
    ws.open_path(path, None, None);
    let load = perform(ws.take_effects());
    deliver(&mut ws, load);
    ws
}

/// 構文解析の要求だけを取り出す。読み込みのたびに出るGit差分の要求は対象外とする。
fn take_parse_effects(ws: &mut Workspace) -> Vec<WorkspaceEffect> {
    ws.take_effects()
        .into_iter()
        .filter(|effect| matches!(effect, WorkspaceEffect::ParseSyntax { .. }))
        .collect()
}

fn parse_effects(effects: &[WorkspaceEffect]) -> Vec<&WorkspaceEffect> {
    effects
        .iter()
        .filter(|effect| matches!(effect, WorkspaceEffect::ParseSyntax { .. }))
        .collect()
}

#[test]
fn bundled_languages_are_selected_by_file_name_and_compile_their_queries() {
    let registry = LanguageRegistry::builtin();
    for (name, id) in [
        ("main.go", "go"),
        ("a.cpp", "cpp"),
        ("a.cc", "cpp"),
        ("a.cxx", "cpp"),
        ("a.hpp", "cpp"),
        ("a.hh", "cpp"),
        ("a.hxx", "cpp"),
        ("a.h", "cpp"),
        ("a.c", "cpp"),
        ("lib.rs", "rust"),
        ("flake.nix", "nix"),
        ("a.json", "json"),
        ("Cargo.toml", "toml"),
        ("Cargo.lock", "toml"),
    ] {
        let language = registry
            .language_for_path(Path::new(name))
            .unwrap_or_else(|| panic!("{name} has no language"));
        assert_eq!(language.id().as_str(), id, "{name}");
        if let Err(err) = language.query() {
            panic!("{name}: {err}");
        }
    }

    for name in ["a.txt", "a.md", "Makefile", "go", ".gitignore"] {
        assert!(
            registry.language_for_path(Path::new(name)).is_none(),
            "{name}"
        );
    }
}

#[test]
fn representative_tokens_of_each_language_are_colored() {
    use TokenKind::{
        Comment, Constant, Function, Keyword, Number, Operator, Punctuation, String, Type,
    };

    let cases: [(&str, &str, &[Token]); 7] = [
        (
            "main.go",
            "package main\n\n// greet は挨拶する。\nfunc greet(name string) string {\n\tcount := 42\n\treturn \"hello\\n\" + name\n}\n",
            &[
                (0, "package", Keyword),
                (2, "// greet は挨拶する。", Comment),
                (3, "func", Keyword),
                (3, "greet", Function),
                (3, "string", Type),
                (4, "42", Number),
                (5, "return", Keyword),
                (5, "\"hello\\n\"", String),
                (5, "+", Operator),
            ],
        ),
        (
            "solver.cpp",
            "#include <vector>\n// 合計を求める。\nclass Solver {\n    int solve(const std::vector<int>& values) {\n        int total = 0;\n        for (auto v : values) total += v;\n        return std::max(total, MAX_SIZE);\n    }\n};\n",
            &[
                (0, "#include", Keyword),
                (0, "<vector>", String),
                (1, "// 合計を求める。", Comment),
                (2, "class", Keyword),
                (2, "Solver", Type),
                (3, "int", Type),
                (3, "solve", Function),
                (3, "const", Keyword),
                (3, "vector", Type),
                (4, "0", Number),
                (5, "auto", Type),
                (6, "return", Keyword),
                (6, "max", Function),
                (6, "MAX_SIZE", Constant),
            ],
        ),
        (
            "main.c",
            "/* C */\n#define LIMIT 10\nstatic char *name = \"a\";\nint main(void) {\n    printf(\"%d\\n\", LIMIT);\n    return 0;\n}\n",
            &[
                (0, "/* C */", Comment),
                (1, "#define", Keyword),
                (2, "static", Keyword),
                (2, "char", Type),
                (2, "\"a\"", String),
                (3, "main", Function),
                (4, "printf", Function),
                (4, "LIMIT", Constant),
                (5, "0", Number),
            ],
        ),
        (
            "lib.rs",
            "//! 概要\nstruct Point { x: i32 }\nfn origin() -> Point {\n    let label = \"o\";\n    println!(\"{label}\");\n    Point { x: 42 }\n}\n",
            &[
                (0, "//! 概要", Comment),
                (1, "struct", Keyword),
                (1, "Point", Type),
                (1, "i32", Type),
                (2, "fn", Keyword),
                (2, "origin", Function),
                (3, "let", Keyword),
                (3, "\"o\"", String),
                (4, "println!", Function),
                (5, "42", Number),
            ],
        ),
        (
            "flake.nix",
            "# 開発環境\n{ pkgs, ... }:\nlet\n  name = \"gledit\";\nin\n  pkgs.mkShell { count = 3; inherit name; }\n",
            &[
                (0, "# 開発環境", Comment),
                (2, "let", Keyword),
                (3, "\"gledit\"", String),
                (4, "in", Keyword),
                (5, "mkShell", Function),
                (5, "3", Number),
                (5, "inherit", Keyword),
            ],
        ),
        (
            "a.json",
            "{\n  \"name\": \"gledit\",\n  \"count\": 3,\n  \"on\": true\n}\n",
            &[
                (1, "\"name\"", String),
                (1, "\"gledit\"", String),
                (2, "3", Number),
                (3, "true", Constant),
            ],
        ),
        (
            "Cargo.toml",
            "# manifest\n[package]\nname = \"gledit\"\nedition = 2024\npublish = false\n",
            &[
                (0, "# manifest", Comment),
                (1, "[", Punctuation),
                (1, "package", Type),
                (2, "=", Operator),
                (2, "\"gledit\"", String),
                (3, "2024", Number),
                (4, "false", Constant),
            ],
        ),
    ];

    for (name, source, tokens) in cases {
        let (_dir, ws) = open_source(name, source);
        assert_tokens(&ws, tokens);
    }
}

#[test]
fn rust_constants_are_colored_apart_from_types_and_functions() {
    use TokenKind::{Constant, Function, Type};

    let (_dir, ws) = open_source(
        "lib.rs",
        "const SEARCH_MATCH_LIMIT: usize = 10_000;\nconst N: usize = 1;\nstatic mut S: u8 = 1;\nfn limit<T>(found: Option<String>) -> usize {\n    let none: Option<T> = None;\n    if let Some(name) = found {\n        libc::WEXITSTATUS(name);\n    }\n    MAX_DEPTH(String::new());\n    let _: DFA = DFA::new();\n    SEARCH_MATCH_LIMIT.min(usize::MAX)\n}\n",
    );

    assert_tokens(
        &ws,
        &[
            (0, "SEARCH_MATCH_LIMIT", Constant),
            (1, "N", Constant),
            (2, "S", Constant),
            (3, "T", Type),
            (3, "Option", Type),
            (3, "String", Type),
            (4, "None", Type),
            (5, "Some", Type),
            // 大文字の名前でも、呼び出しは関数のままにする。
            (6, "WEXITSTATUS", Function),
            (8, "MAX_DEPTH", Function),
            (8, "String", Type),
            (10, "SEARCH_MATCH_LIMIT", Constant),
            (10, "MAX", Constant),
        ],
    );
    // 大文字だけの型名は、型の位置でもパスの先頭でも型にする。
    let line = line(&ws, 9);
    let acronyms: Vec<_> = line
        .display
        .text()
        .match_indices("DFA")
        .map(|(start, name)| style_in(&line, start..start + name.len()))
        .collect();
    assert_eq!(acronyms, [TextStyleKind::Syntax(Type); 2]);
}

#[test]
fn unnamed_and_unsupported_documents_are_not_highlighted() {
    let mut ws = Workspace::from_text("func main() {}");
    assert!(ws.take_effects().is_empty());
    assert!(!has_syntax(&ws));

    let dir = TempDir::new();
    let path = dir.file("a.txt", "func main() {}");
    let mut ws = open_without_parsing(&path);
    assert!(take_parse_effects(&mut ws).is_empty());
    assert!(!has_syntax(&ws));
}

#[test]
fn colors_stay_on_their_tokens_before_the_text_is_parsed_again() {
    let (_dir, mut ws) = open_source(
        "main.go",
        "package main\n\nfunc main() {\n\ts := \"日本語\"\n\t// note\n}\n",
    );

    // 行の追加と、文字列の手前への挿入。解析の要求は実行しない。
    type_keys(&mut ws, "ggO\x1b3jIfoo(); \x1b");

    assert_tokens(
        &ws,
        &[
            (1, "package", TokenKind::Keyword),
            (3, "func", TokenKind::Keyword),
            (3, "main", TokenKind::Function),
            (4, "\"日本語\"", TokenKind::String),
            (5, "// note", TokenKind::Comment),
        ],
    );
}

#[test]
fn an_incremental_parse_matches_a_parse_of_the_same_text_from_scratch() {
    let source = "package main\n\nimport \"fmt\"\n\n// 説明👨‍👩‍👧\nfunc main() {\n\tname := \"é日本語\"\n\tfmt.Println(name, 42)\n}\n";
    let steps = [
        "ggdd",
        "u",
        "\x12",
        "u",
        "4jA 追記🚀\x1b",
        "jA /* 開始\x1b",
        "u",
        "jj0ce値\x1b",
        "xxx",
        "ddkP",
        "J",
        "u",
        "ggO// 先頭\x1b",
        "Go`raw\n文字列`\x1b",
        "kkvjd",
        "gg>>",
        "3dd",
        "u",
        "Vjjd",
        "p",
        "ggdG",
        "u",
    ];

    // 編集のたびに解析する場合と、編集をまとめてから解析する場合。
    for parse_each_step in [true, false] {
        let (dir, mut ws) = open_source("main.go", source);
        for (number, step) in steps.iter().enumerate() {
            for ch in step.chars() {
                type_keys(&mut ws, &ch.to_string());
                // 解析の前の構文木でも、描画データを組み立てられる。
                highlighted(&ws);
            }
            if !parse_each_step && number + 1 < steps.len() {
                continue;
            }
            run_effects(&mut ws);
            let path = dir.0.join(format!("fresh{number}.go"));
            fs::write(&path, contents(&ws)).unwrap();
            let fresh = open(&path, None, None);
            assert_eq!(
                highlighted(&ws),
                highlighted(&fresh),
                "after {:?} (parse_each_step: {parse_each_step})",
                &steps[..=number]
            );
        }
    }
}

#[test]
fn a_crlf_file_stays_aligned_after_edits() {
    let (dir, mut ws) = open_source("main.go", "package main\r\n\r\nfunc a() {\r\n}\r\n");

    press(&mut ws, "ggOvar x = 1\x1bjjAz := \"s\"\x1b");

    let path = dir.0.join("fresh.go");
    fs::write(&path, format!("{}\r\n", contents(&ws))).unwrap();
    assert_eq!(highlighted(&ws), highlighted(&open(&path, None, None)));
}

#[test]
fn the_first_parse_runs_immediately_and_edits_are_debounced() {
    let dir = TempDir::new();
    let path = dir.file("main.go", "func a() {}\n".repeat(3).as_str());
    let mut ws = open_without_parsing(&path);
    let document = ws.document().id();

    let effects = take_parse_effects(&mut ws);
    let [
        WorkspaceEffect::ParseSyntax {
            debounce: false,
            old_tree: None,
            ..
        },
    ] = effects.as_slice()
    else {
        panic!("unexpected effects: {effects:?}");
    };
    assert_eq!(effects[0].slot(), Some(TaskSlot::SyntaxParse(document)));
    assert!(ws.take_effects().is_empty());
    let parsed = perform(effects);
    deliver(&mut ws, parsed);

    type_keys(&mut ws, "x");
    let first = ws.take_effects();
    type_keys(&mut ws, "x");
    let second = ws.take_effects();

    for effects in [&first, &second] {
        assert!(
            matches!(
                effects.as_slice(),
                [WorkspaceEffect::ParseSyntax {
                    debounce: true,
                    old_tree: Some(_),
                    ..
                }]
            ),
            "{effects:?}"
        );
    }
    let [WorkspaceEffect::ParseSyntax { cancel, .. }] = first.as_slice() else {
        unreachable!();
    };
    assert!(cancel.load(Ordering::Relaxed));
}

#[test]
fn a_canceled_parse_of_a_large_file_returns_no_result() {
    let dir = TempDir::new();
    let path = dir.file("main.go", "func a() { b(1, 2) }\n".repeat(5_000).as_str());
    let mut ws = open_without_parsing(&path);
    let effects = take_parse_effects(&mut ws);
    let [WorkspaceEffect::ParseSyntax { cancel, .. }] = effects.as_slice() else {
        panic!("unexpected effects: {effects:?}");
    };

    cancel.store(true, Ordering::Relaxed);

    assert!(perform(effects).is_empty());
}

#[test]
fn switching_tabs_does_not_parse_an_unchanged_document_again() {
    let dir = TempDir::new();
    let a = dir.file("a.go", "func a() {}\n");
    let b = dir.file("b.rs", "fn b() {}\n");
    let mut ws = open_all(&[&a, &b]);

    assert_tokens(&ws, &[(0, "fn", TokenKind::Keyword)]);
    type_keys(&mut ws, "gt");

    assert!(parse_effects(&ws.take_effects()).is_empty());
    assert_tokens(&ws, &[(0, "func", TokenKind::Keyword)]);
}

#[test]
fn a_result_for_older_text_or_a_closed_document_is_discarded() {
    let dir = TempDir::new();
    let path = dir.file("main.go", "func a() {}\n");

    let mut ws = open_without_parsing(&path);
    let stale = perform(ws.take_effects());
    type_keys(&mut ws, "O// c\x1b");
    deliver(&mut ws, stale);
    assert!(!has_syntax(&ws));

    // 新しい要求を出した後に届いた、古い要求の結果。
    let mut ws = open_without_parsing(&path);
    let stale = perform(ws.take_effects());
    type_keys(&mut ws, "x");
    let latest = ws.take_effects();
    deliver(&mut ws, stale);
    assert!(!has_syntax(&ws));
    deliver(&mut ws, perform(latest));
    assert!(has_syntax(&ws));

    let mut ws = open_without_parsing(&path);
    let parsed = perform(ws.take_effects());
    type_keys(&mut ws, ":bd\n");
    deliver(&mut ws, parsed);
    assert!(!has_syntax(&ws));
}

#[test]
fn a_result_parsed_with_another_language_is_discarded() {
    let dir = TempDir::new();
    let path = dir.file("main.go", "func a() {}\n");
    let mut ws = open_without_parsing(&path);
    let mut parsed = perform(ws.take_effects());
    let Some(WorkspaceEvent::SyntaxParsed {
        request,
        document,
        revision,
        tree,
        ..
    }) = parsed.first()
    else {
        panic!("unexpected events: {parsed:?}");
    };
    let mislabeled = WorkspaceEvent::SyntaxParsed {
        request: *request,
        document: *document,
        revision: *revision,
        language: LanguageId::new("rust"),
        tree: tree.clone(),
    };

    ws.handle_event(mislabeled);
    assert!(!has_syntax(&ws));

    ws.handle_event(parsed.remove(0));
    assert!(has_syntax(&ws));
}

#[test]
fn a_reload_parses_the_new_content_from_scratch() {
    let dir = TempDir::new();
    let path = dir.file("main.go", "var a = 1\n");
    let mut ws = open(&path, None, None);

    fs::write(&path, "// changed\nfunc b() {}\n").unwrap();
    type_keys(&mut ws, ":e!\n");
    let reload = perform(ws.take_effects());
    deliver(&mut ws, reload);
    let effects = take_parse_effects(&mut ws);
    assert!(
        matches!(
            effects.as_slice(),
            [WorkspaceEffect::ParseSyntax {
                debounce: false,
                old_tree: None,
                ..
            }]
        ),
        "{effects:?}"
    );
    let parsed = perform(effects);
    deliver(&mut ws, parsed);

    assert_tokens(
        &ws,
        &[
            (0, "// changed", TokenKind::Comment),
            (1, "func", TokenKind::Keyword),
        ],
    );

    // ウィンドウがフォーカスを得たときの、自動の再読み込み。
    fs::write(&path, "const c = \"external\"\n").unwrap();
    ws.check_external_changes();
    run_effects(&mut ws);

    assert_tokens(
        &ws,
        &[
            (0, "const", TokenKind::Keyword),
            (0, "\"external\"", TokenKind::String),
        ],
    );
}

#[test]
fn naming_an_unnamed_buffer_starts_highlighting() {
    let dir = TempDir::new();
    let mut ws = Workspace::from_text("package main\nfunc main() {}");

    press(
        &mut ws,
        &format!(":w {}\n", dir.0.join("main.go").display()),
    );

    assert_tokens(
        &ws,
        &[
            (0, "package", TokenKind::Keyword),
            (1, "main", TokenKind::Function),
        ],
    );
}

#[test]
fn a_construct_that_starts_above_the_visible_lines_keeps_its_color() {
    let (_dir, ws) = open_source("main.go", "/* 一\n二\n三\n*/\nfunc f() {}\n");

    let lines = ws.visible_lines(2..5);

    assert_eq!(
        lines.iter().map(|line| line.line_index).collect::<Vec<_>>(),
        [2, 3, 4]
    );
    assert_tokens(
        &ws,
        &[
            (2, "三", TokenKind::Comment),
            (3, "*/", TokenKind::Comment),
            (4, "func", TokenKind::Keyword),
        ],
    );
}

#[test]
fn text_being_composed_is_styled_over_the_syntax_color() {
    let (_dir, mut ws) = open_source("main.go", "x := \"abc\"\n");
    type_keys(&mut ws, "$i");

    ws.update_composition("にほん", 0..9);

    assert_eq!(style_of(&ws, 0, "にほん"), TextStyleKind::Composition);
    assert_tokens(&ws, &[(0, "\"abc", TokenKind::String)]);
    assert_eq!(
        line(&ws, 0).style_spans.last().unwrap().style,
        TextStyleKind::Syntax(TokenKind::String)
    );
}

#[test]
fn search_and_selection_backgrounds_keep_the_syntax_color() {
    let (_dir, mut ws) = open_source("main.go", "func alpha() {}\nfunc beta() {}\n");

    press(&mut ws, "/func\nvlll");

    let line = line(&ws, 1);
    let kinds: Vec<_> = line.bg_highlights.iter().map(|h| h.kind).collect();
    assert!(kinds.contains(&BackgroundKind::Selection), "{kinds:?}");
    assert!(
        kinds.contains(&BackgroundKind::ActiveSearchMatch),
        "{kinds:?}"
    );
    assert_tokens(&ws, &[(1, "func", TokenKind::Keyword)]);
}
