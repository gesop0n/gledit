use std::time::Duration;

use gledit_core::{BackgroundKind, DisplayColumn, TextStyleKind, TokenKind, VimMode, Workspace};
use gpui::{AppContext as _, EntityInputHandler, Modifiers};

use super::harness::{E2eHarness, temp_dir};
use crate::layout::gutter_width;

pub(super) const SCENARIOS: &[(&str, fn())] = &[
    (
        "e2e_horizontal_scroll_and_gutter_clipping",
        e2e_horizontal_scroll_and_gutter_clipping,
    ),
    (
        "e2e_cjk_tabs_emoji_selection_and_ime_bounds",
        e2e_cjk_tabs_emoji_selection_and_ime_bounds,
    ),
    (
        "e2e_wide_gutter_over_10000_lines",
        e2e_wide_gutter_over_10000_lines,
    ),
    (
        "e2e_multi_tab_scroll_persistence_and_file_picker",
        e2e_multi_tab_scroll_persistence_and_file_picker,
    ),
    ("e2e_search_highlights", e2e_search_highlights),
    ("e2e_system_clipboard", e2e_system_clipboard),
    (
        "e2e_delete_after_startup_wins_over_the_clipboard",
        e2e_delete_after_startup_wins_over_the_clipboard,
    ),
    (
        "e2e_delete_after_cmd_v_wins_over_the_clipboard",
        e2e_delete_after_cmd_v_wins_over_the_clipboard,
    ),
    (
        "e2e_go_indent_and_matching_bracket",
        e2e_go_indent_and_matching_bracket,
    ),
    ("e2e_syntax_highlighting", e2e_syntax_highlighting),
];

pub(super) const JUMP_SCENARIOS: &[(&str, fn())] =
    &[("e2e_jump_history_keys", e2e_jump_history_keys)];

fn e2e_horizontal_scroll_and_gutter_clipping() {
    let long_line = format!("{}日本語テスト🚀\tEND", "0123456789".repeat(16));
    let text = format!("{long_line}\nshort second line\n\tindented\tline");
    let mut harness = E2eHarness::open(Workspace::from_text(&text), 720.0, 320.0);

    // 水平スクロールで右へ送り、カーソルは動かさず横オフセットだけ増えることを確認する。
    harness.scroll_pixels(-260.0, 0.0);
    let (scroll_left, cursor_byte) = harness.cx.read_entity(&harness.view, |view, _| {
        (
            view.workspace.view().scroll_left_column(),
            view.workspace.view().selection().head.0,
        )
    });
    assert!(
        scroll_left > DisplayColumn(0),
        "expected horizontal scroll right"
    );
    assert_eq!(cursor_byte, 0, "wheel scroll must not move Vim cursor");

    let (w, h, raw) = harness.capture("01_horizontal_scroll");
    assert!(w > 0 && h > 0 && !raw.is_empty());

    // `$` で行末へ移動し、さらに右端まで追従した描画も撮影する。
    harness.press_key("$", Some("$"), Modifiers::shift());
    let after_end = harness.cx.read_entity(&harness.view, |view, _| {
        view.workspace.view().scroll_left_column()
    });
    assert!(after_end > scroll_left);
    harness.capture("02_end_of_long_line");
}

fn e2e_cjk_tabs_emoji_selection_and_ime_bounds() {
    let line = format!("\ta\t日本語👨‍👩‍👧‍👦テスト\t{}", "あいうえお".repeat(18));
    let mut harness = E2eHarness::open(Workspace::from_text(&line), 640.0, 300.0);

    // Visual 選択でタブ・日本語・絵文字をまたぐ選択範囲を描画する。
    harness.press_key("v", Some("v"), Modifiers::none());
    for _ in 0..8 {
        harness.press_key("l", Some("l"), Modifiers::none());
    }
    harness.capture("03_cjk_visual_selection");

    // Normal へ戻してから行末 Insert へ入り、横スクロール状態で日本語 IME 未確定文字を差し込む。
    harness.press_key("escape", None, Modifiers::none());
    harness.press_key("a", Some("A"), Modifiers::shift());
    let body_bounds = harness
        .cx
        .update_window(harness.window.into(), |_, window, app| {
            harness.view.update(app, |view, cx| {
                view.replace_and_mark_text_in_range(None, "変換中の日本語テスト", None, window, cx);
                let viewport = view.layout.last_viewport_bounds.expect("viewport measured");
                view.layout.body_bounds(viewport, 1)
            })
        })
        .expect("mark IME preedit");
    harness.settle();

    let candidate_bounds = harness
        .cx
        .update_window(harness.window.into(), |_, window, app| {
            harness.view.update(app, |view, cx| {
                let selected = view
                    .selected_text_range(false, window, cx)
                    .expect("selected UTF-16 range");
                view.bounds_for_range(selected.range, body_bounds, window, cx)
                    .expect("candidate bounds")
            })
        })
        .expect("compute IME candidate bounds");

    let left: f32 = candidate_bounds.left().into();
    let right: f32 = candidate_bounds.right().into();
    let body_left: f32 = body_bounds.left().into();
    let body_right: f32 = body_bounds.right().into();
    assert!(
        left >= body_left && right <= body_right,
        "IME candidate bounds [{left}, {right}] escaped body [{body_left}, {body_right}]"
    );
    harness.capture("04_cjk_ime_preedit_scrolled");
}

fn e2e_wide_gutter_over_10000_lines() {
    let text = (1..=10_050)
        .map(|n| format!("line {n:05}: hello gledit"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut harness = E2eHarness::open(Workspace::from_text(&text), 640.0, 320.0);

    harness.press_key("g", Some("G"), Modifiers::shift());
    let (cell_width, line_count) = harness.cx.read_entity(&harness.view, |view, _| {
        (
            view.layout.cell_width,
            view.workspace.document().buffer().line_count(),
        )
    });
    assert_eq!(line_count, 10_050);
    assert!(gutter_width(line_count, cell_width) > gutter_width(9_999, cell_width));
    harness.capture("05_10000_lines_gutter");
}

fn e2e_multi_tab_scroll_persistence_and_file_picker() {
    let temp = temp_dir("tabs");
    std::fs::create_dir_all(temp.join("src")).expect("create temp project");
    std::fs::write(
        temp.join("README.md"),
        format!("# README\n{}\n", "abcdefghij".repeat(20)),
    )
    .expect("write README");
    std::fs::write(
        temp.join("src/main.rs"),
        "fn main() {\n    println!(\"hi\");\n}\n",
    )
    .expect("write main.rs");

    let mut workspace = Workspace::new_in_directory(&temp);
    workspace.open_path(&temp.join("README.md"), None, None);
    let mut harness = E2eHarness::open(workspace, 760.0, 420.0);

    // 2つ目のファイルを開く。
    harness
        .cx
        .update_window(harness.window.into(), |_, window, app| {
            harness.view.update(app, |view, cx| {
                view.workspace
                    .open_path(&temp.join("src/main.rs"), None, None);
                view.dispatch_effects(window, cx);
            });
        })
        .expect("open second tab");
    harness.settle();

    // 1つ目のタブ（README.md）へ戻り、横スクロールした後に gt -> gT で往復して維持を確認する。
    harness.press_key("g", Some("g"), Modifiers::none());
    harness.press_key("t", Some("t"), Modifiers::none());
    harness.scroll_pixels(-220.0, 0.0);
    let saved_scroll: DisplayColumn = harness.cx.read_entity(&harness.view, |view, _| {
        view.workspace.view().scroll_left_column()
    });
    assert!(saved_scroll > DisplayColumn(0));

    harness.press_key("g", Some("g"), Modifiers::none());
    harness.press_key("t", Some("t"), Modifiers::none());
    harness.press_key("g", Some("g"), Modifiers::none());
    harness.press_key("t", Some("T"), Modifiers::shift());
    let restored_scroll: DisplayColumn = harness.cx.read_entity(&harness.view, |view, _| {
        view.workspace.view().scroll_left_column()
    });
    assert_eq!(restored_scroll, saved_scroll);

    // `<Space>f` でファイル検索ピッカーを開き、非同期列挙と絞り込みを描画する。
    harness.press_key("space", Some(" "), Modifiers::none());
    harness.press_key("f", Some("f"), Modifiers::none());
    harness.cx.advance_clock(Duration::from_millis(50));
    harness.settle();
    harness.capture("06_file_picker");

    let _ = std::fs::remove_dir_all(&temp);
}

fn e2e_search_highlights() {
    let text = "let needle = 1;\nlet other = needle + needle;\n// 日本語の needle\n";
    let mut harness = E2eHarness::open(Workspace::from_text(text), 640.0, 300.0);

    harness.press_key("/", Some("/"), Modifiers::none());
    harness.type_text("needle");
    // 入力中の検索はデバウンスするため、時計を進める。
    harness.cx.advance_clock(Duration::from_millis(50));
    harness.settle();
    assert_eq!(harness.cursor(), (0, 4));
    assert_eq!(harness.highlights(BackgroundKind::SearchMatch).len(), 4);

    harness.press_key("enter", None, Modifiers::none());
    harness.press_key("n", Some("n"), Modifiers::none());
    harness.press_key("n", Some("n"), Modifiers::none());
    assert_eq!(harness.cursor(), (1, 21));
    harness.press_key("n", Some("N"), Modifiers::shift());
    assert_eq!(harness.cursor(), (1, 12));
    assert_eq!(
        harness.highlights(BackgroundKind::ActiveSearchMatch),
        [(1, 12..18)]
    );
    let highlighted = harness.capture("07_search_highlights");

    harness.press_key(":", Some(":"), Modifiers::shift());
    harness.type_text("noh");
    harness.press_key("enter", None, Modifiers::none());
    assert!(harness.highlights(BackgroundKind::SearchMatch).is_empty());
    let cleared = harness.capture("08_search_highlights_cleared");

    // 一致の末尾のセルは、ブロックカーソルと重ならない。
    let active = |image| harness.cell_color(image, 1, 17);
    let other = |image| harness.cell_color(image, 1, 26);
    let plain = |image| harness.cell_color(image, 1, 10);
    assert_ne!(active(&highlighted), active(&cleared));
    assert_ne!(other(&highlighted), other(&cleared));
    assert_ne!(active(&highlighted), other(&highlighted));
    assert_eq!(plain(&highlighted), plain(&cleared));

    harness.press_key("n", Some("n"), Modifiers::none());
    assert_eq!(
        harness.highlights(BackgroundKind::ActiveSearchMatch),
        [(1, 21..27)]
    );
    harness.press_key("escape", None, Modifiers::none());
    assert!(harness.highlights(BackgroundKind::SearchMatch).is_empty());
}

fn e2e_system_clipboard() {
    let mut harness = E2eHarness::open(Workspace::from_text("abc\ndef"), 480.0, 200.0);

    harness.press_key("y", Some("y"), Modifiers::none());
    harness.press_key("y", Some("y"), Modifiers::none());
    assert_eq!(harness.clipboard().as_deref(), Some("abc\n"));

    harness.set_clipboard("XY");
    harness.press_key("p", Some("p"), Modifiers::none());
    assert_eq!(harness.text(), "aXYbc\ndef");

    harness.press_key("v", Some("v"), Modifiers::none());
    harness.press_key("l", Some("l"), Modifiers::none());
    harness.press_key("c", None, Modifiers::command());
    assert_eq!(harness.clipboard().as_deref(), Some("Yb"));
    let mode = harness
        .cx
        .read_entity(&harness.view, |view, _| view.workspace.vim().mode());
    assert_eq!(mode, VimMode::Normal);

    harness.set_clipboard("def");
    harness.press_key("?", Some("?"), Modifiers::shift());
    harness.press_key("v", None, Modifiers::command());
    let search = harness.cx.read_entity(&harness.view, |view, _| {
        (
            view.workspace.command_line_text(),
            view.layout
                .command_line
                .as_ref()
                .map(|line| line.prompt_len),
        )
    });
    assert_eq!(search, ("def".to_string(), Some(1)));
    harness.press_key("enter", None, Modifiers::none());
    assert_eq!(harness.cursor(), (1, 0));
}

fn e2e_delete_after_startup_wins_over_the_clipboard() {
    let workspace = Workspace::from_text("abc\ndef");
    let mut harness = E2eHarness::open_with_clipboard(workspace, 480.0, 200.0, Some("outside"));

    harness.press_key("d", Some("d"), Modifiers::none());
    harness.press_key("d", Some("d"), Modifiers::none());
    harness.press_key("p", Some("p"), Modifiers::none());

    assert_eq!(harness.text(), "def\nabc");
}

fn e2e_delete_after_cmd_v_wins_over_the_clipboard() {
    let mut harness = E2eHarness::open(Workspace::from_text("abc\ndef"), 480.0, 200.0);
    // ウィンドウがアクティブなままコピーされ、`Cmd+V` で初めて読む場合。
    harness.set_clipboard("outside");

    harness.press_key("i", Some("i"), Modifiers::none());
    harness.press_key("v", None, Modifiers::command());
    harness.press_key("escape", None, Modifiers::none());
    assert_eq!(harness.text(), "outsideabc\ndef");

    harness.press_key("d", Some("d"), Modifiers::none());
    harness.press_key("d", Some("d"), Modifiers::none());
    harness.press_key("p", Some("p"), Modifiers::none());
    assert_eq!(harness.text(), "def\noutsideabc");
}

fn e2e_go_indent_and_matching_bracket() {
    let temp = temp_dir("go");
    let path = temp.join("main.go");
    std::fs::write(&path, "package main\n\n").expect("write main.go");

    let mut workspace = Workspace::new();
    workspace.open_path(&path, None, None);
    let mut harness = E2eHarness::open(workspace, 640.0, 300.0);

    harness.press_key("g", Some("G"), Modifiers::shift());
    harness.press_key("i", Some("i"), Modifiers::none());
    harness.type_text("func main() {");
    harness.press_key("enter", None, Modifiers::none());
    harness.type_text("println(1)");
    harness.press_key("enter", None, Modifiers::none());
    harness.type_text("}");
    harness.press_key("escape", None, Modifiers::none());
    assert_eq!(
        harness.text(),
        "package main\nfunc main() {\n\tprintln(1)\n}"
    );
    assert_eq!(harness.cursor(), (3, 0));
    assert_eq!(
        harness.highlights(BackgroundKind::MatchingBracket),
        [(1, 12..13), (3, 0..1)]
    );

    // 行2の `println` はタブの4列の後ろから始まる。
    harness.press_key("%", Some("%"), Modifiers::shift());
    assert_eq!(harness.cursor(), (1, 12));
    harness.press_key("%", Some("%"), Modifiers::shift());
    assert_eq!(harness.cursor(), (3, 0));

    let image = harness.capture("09_matching_bracket_and_indent");
    // カーソルがない側の `{` は、同じ行の空白より明るい背景になる。
    assert_ne!(
        harness.cell_color(&image, 1, 12),
        harness.cell_color(&image, 1, 11)
    );

    // 整形はUIが実行する。`gofmt` の有無でどちらかの結果が返る。
    harness.press_key(":", Some(":"), Modifiers::shift());
    harness.type_text("fmt");
    harness.press_key("enter", None, Modifiers::none());
    let status = harness.status();
    assert!(
        status == "Formatted" || status == "gofmt not found in PATH",
        "{status}"
    );

    let _ = std::fs::remove_dir_all(&temp);
}

fn e2e_jump_history_keys() {
    let workspace = Workspace::from_text("one\ntwo\nthree");
    let mut harness = E2eHarness::open(workspace, 640.0, 300.0);
    harness.press_key("g", Some("G"), Modifiers::shift());
    assert_eq!(harness.cursor(), (2, 0));

    harness.press_key("o", None, Modifiers::control());
    assert_eq!(harness.cursor(), (0, 0));
    // `Ctrl+i` は、Tabキーとは別のキーとして扱う。
    harness.press_key("tab", None, Modifiers::none());
    assert_eq!(harness.cursor(), (0, 0));
    harness.press_key("i", None, Modifiers::control());
    assert_eq!(harness.cursor(), (2, 0));
}

fn e2e_syntax_highlighting() {
    let temp = temp_dir("syntax");
    let path = temp.join("main.go");
    std::fs::write(
        &path,
        "package main\n\n// 合計を表示する。\nfunc total(values []int) string {\n\tsum := 42\n\treturn \"total\"\n}\n",
    )
    .expect("write main.go");

    let mut workspace = Workspace::new();
    workspace.open_path(&path, None, None);
    let mut harness = E2eHarness::open(workspace, 640.0, 300.0);
    let image = harness.capture("10_syntax_highlighting");

    for (line, needle, kind) in [
        (0, "package", TokenKind::Keyword),
        (2, "合計を表示する。", TokenKind::Comment),
        (3, "func", TokenKind::Keyword),
        (3, "total", TokenKind::Function),
        (3, "string", TokenKind::Type),
        (4, "42", TokenKind::Number),
        (5, "return", TokenKind::Keyword),
        (5, "\"total\"", TokenKind::String),
    ] {
        let style = TextStyleKind::Syntax(kind);
        let (columns, actual) = harness.token(line, needle);
        assert_eq!(actual, style, "line {line}: {needle}");
        assert!(
            harness.paints_color(&image, line, columns, harness.theme().text_color(style)),
            "line {line}: {needle} is not painted in its color"
        );
    }
    let (columns, _) = harness.token(4, "sum");
    assert!(
        !harness.paints_color(
            &image,
            4,
            columns,
            harness
                .theme()
                .text_color(TextStyleKind::Syntax(TokenKind::Keyword))
        )
    );

    // 入力後の解析はデバウンスするため、時計を進める。
    harness.press_key("g", Some("G"), Modifiers::shift());
    harness.press_key("o", Some("o"), Modifiers::none());
    harness.type_text("func two() {}");
    harness.cx.advance_clock(Duration::from_millis(50));
    harness.settle();
    assert_eq!(
        harness.token(7, "func").1,
        TextStyleKind::Syntax(TokenKind::Keyword)
    );
    assert_eq!(
        harness.token(7, "two").1,
        TextStyleKind::Syntax(TokenKind::Function)
    );

    let _ = std::fs::remove_dir_all(&temp);
}
