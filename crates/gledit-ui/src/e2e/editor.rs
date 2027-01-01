use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use gledit_core::{
    BackgroundKind, DisplayColumn, TextStyleKind, ThemeColor, TokenKind, VimMode, Workspace,
};
use gpui::{AppContext as _, EntityInputHandler, Modifiers, point, px};

use super::harness::{E2eHarness, committed_repository, file_tree_project, run_git, temp_dir};
use crate::layout::gutter_width;
use crate::theme::tokens::{SPACE_SM_PX, TITLEBAR_HEIGHT_PX};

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
    (
        "82_scroll_position_indicator",
        e2e_scroll_position_indicator,
    ),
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

/// 撮影した画像の幅、高さ、RGBAの画素。
type Image = (u32, u32, Vec<u8>);
/// 論理ピクセルの `(左, 上, 右, 下)`。
type Area = (f32, f32, f32, f32);

/// 幅 `width` のウィンドウを撮影した2枚の画像で、画素が違う範囲。
fn changed_area(before: &Image, after: &Image, width: f32) -> Option<Area> {
    assert_eq!((before.0, before.1), (after.0, after.1));
    let columns = before.0 as usize;
    let mut changed = before
        .2
        .as_chunks::<4>()
        .0
        .iter()
        .zip(after.2.as_chunks::<4>().0)
        .enumerate()
        .filter(|(_, (before, after))| before != after)
        .map(|(index, _)| (index % columns, index / columns));
    let (x, y) = changed.next()?;
    let (left, top, right, bottom) = changed
        .fold((x, y, x, y), |(left, top, right, bottom), (x, y)| {
            (left.min(x), top.min(y), right.max(x), bottom.max(y))
        });
    let scale = before.0 as f32 / width;
    Some((
        left as f32 / scale,
        top as f32 / scale,
        (right + 1) as f32 / scale,
        (bottom + 1) as f32 / scale,
    ))
}

/// 2枚の画像の、画素の値の差の合計。
fn difference(a: &Image, b: &Image) -> u64 {
    a.2.iter()
        .zip(&b.2)
        .map(|(&a, &b)| u64::from(a.abs_diff(b)))
        .sum()
}

fn advance(harness: &mut E2eHarness, milliseconds: u64) {
    harness
        .cx
        .advance_clock(Duration::from_millis(milliseconds));
    harness.settle();
}

/// サムが消えるまで、操作せずに待つ。
fn rest(harness: &mut E2eHarness) {
    advance(harness, 1100);
}

/// `name` で撮影した画面と、静止した後の画面で違う範囲。時間で変わるのはサムだけのため、
/// サムを描いていればその範囲になる。
fn vanishing_area(harness: &mut E2eHarness, width: f32, name: &str) -> (Image, Option<Area>) {
    let shown = harness.capture(name);
    rest(harness);
    let rested = harness.capture(&format!("{name}_rested"));
    let area = changed_area(&shown, &rested, width);
    (shown, area)
}

/// `area` が、右端が `right` の3pxのサムで、`top` から `bottom` の間にある。サムの上端と下端を
/// 返す。
fn assert_thumb(area: Option<Area>, right: f32, top: f32, bottom: f32) -> (f32, f32) {
    let (left, thumb_top, thumb_right, thumb_bottom) = area.expect("a scroll thumb");
    assert!(
        (left - (right - 3.0)).abs() <= 0.5 && (thumb_right - right).abs() <= 0.5,
        "thumb [{left}, {thumb_right}] is not at the right edge {right}"
    );
    assert!(
        thumb_top >= top - 0.5 && thumb_bottom <= bottom + 0.5,
        "thumb [{thumb_top}, {thumb_bottom}] escaped [{top}, {bottom}]"
    );
    (thumb_top, thumb_bottom)
}

fn e2e_scroll_position_indicator() {
    for name in ["mocha", "latte"] {
        let config = format!("[theme]\npreset = \"catppuccin-{name}\"\n");
        let themed = |mut workspace: Workspace| {
            workspace.load_startup_config(Ok(Some(config.clone())));
            workspace
        };
        scroll_thumb_in_the_editor(&themed, name);
        scroll_thumb_in_the_file_tree(&themed, name);
        scroll_thumbs_in_the_git_view(&themed, name);
    }
}

fn scroll_thumb_in_the_editor(themed: &impl Fn(Workspace) -> Workspace, name: &str) {
    const WIDTH: f32 = 640.0;
    let open = |text: &str| E2eHarness::open(themed(Workspace::from_text(text)), WIDTH, 400.0);

    // 1画面に収まる文書は、末尾より下まで送ってもサムを描かない。
    let mut harness = open("one\ntwo\nthree");
    harness.scroll_pixels(0.0, -44.0);
    assert_eq!(harness.pane_scroll(harness.active_pane()), (2, 0));
    let short = format!("82_scroll_short_{name}");
    assert_eq!(vanishing_area(&mut harness, WIDTH, &short).1, None);

    // 本文の右端まで届く行で、サムが文字に重なっても読めるかを撮影して確かめる。
    let text = (1..=200)
        .map(|n| format!("line {n:03} {}", "abcdefghij ".repeat(8)))
        .collect::<Vec<_>>()
        .join("\n");
    let mut harness = open(&text);
    let pane = harness.active_pane();
    let panes = harness.panes();
    let body = panes[0].2;
    let (top, right, bottom): (f32, f32, f32) =
        (body.top().into(), body.right().into(), body.bottom().into());

    harness.press_key("d", None, Modifiers::control());
    let (_, area) = vanishing_area(&mut harness, WIDTH, &format!("82_scroll_editor_{name}"));
    let (thumb_top, thumb_bottom) = assert_thumb(area, right, top, bottom);
    assert!(thumb_top > top && thumb_bottom < bottom);
    assert_eq!(harness.panes(), panes);

    harness.press_key("g", Some("G"), Modifiers::shift());
    let (_, area) = vanishing_area(&mut harness, WIDTH, &format!("82_scroll_end_{name}"));
    let (_, thumb_bottom) = assert_thumb(area, right, top, bottom);
    assert!((thumb_bottom - bottom).abs() <= 0.5, "{thumb_bottom}");
    harness.press_key("g", Some("g"), Modifiers::none());
    harness.press_key("g", Some("g"), Modifiers::none());
    let (_, area) = vanishing_area(&mut harness, WIDTH, &format!("82_scroll_start_{name}"));
    let (thumb_top, _) = assert_thumb(area, right, top, bottom);
    assert!((thumb_top - top).abs() <= 0.5, "{thumb_top}");

    // 8行目でInsertモードに入り、ホイールで送る。サムの上のホイールも本文へ届く。
    harness.press_key("8", Some("8"), Modifiers::none());
    harness.press_key("g", Some("G"), Modifiers::shift());
    harness.press_key("i", Some("i"), Modifiers::none());
    harness.scroll_pixels(0.0, -44.0);
    harness.scroll_at(point(px(right - 1.5), px(top + 12.0)), 0.0, -22.0);
    assert_eq!(harness.pane_scroll(pane), (3, 0));
    harness.compose("にほんご");
    let candidate = harness.candidate_bounds();
    let (shown, area) = vanishing_area(&mut harness, WIDTH, &format!("82_scroll_ime_{name}"));
    let (thumb_top, thumb_bottom) = assert_thumb(area, right, top, bottom);
    assert_eq!(harness.candidate_bounds(), candidate);
    assert_eq!(harness.panes(), panes);
    assert_eq!(harness.pane_scroll(pane), (3, 0));
    let theme = harness.theme();
    let thumb = theme
        .color(ThemeColor::Background)
        .blend(theme.color(ThemeColor::ScrollbarThumb));
    assert!(
        (0..((thumb_bottom - thumb_top) * 2.0) as usize).any(|step| {
            let y = thumb_top + step as f32 / 2.0;
            harness.is_exactly(&shown, right - 1.5, y, thumb)
        }),
        "the thumb is not painted in ScrollbarThumb"
    );
    harness.cancel_composition();
    harness.press_key("escape", None, Modifiers::none());

    // 操作がなくても、静止の時間が過ぎると1回だけ描き直しを要求する。
    let redraws = Rc::new(Cell::new(0));
    let counted = redraws.clone();
    harness.scroll_pixels(0.0, -44.0);
    harness.cx.update(|app| {
        app.observe(&harness.view, move |_, _| counted.set(counted.get() + 1))
            .detach();
    });
    harness.cx.advance_clock(Duration::from_millis(900));
    harness.cx.run_until_parked();
    assert_eq!(redraws.get(), 0);
    harness.cx.advance_clock(Duration::from_millis(5000));
    harness.cx.run_until_parked();
    assert_eq!(redraws.get(), 1);
    harness.settle();

    // 分割したペインは、スクロールしたペインだけにサムを描く。
    harness.window_command("v");
    rest(&mut harness);
    let active = harness.active_pane();
    let (_, _, other) = harness
        .panes()
        .into_iter()
        .find(|&(id, ..)| id != active)
        .expect("another pane");
    harness.scroll_at(other.center(), 0.0, -44.0);
    let (_, area) = vanishing_area(&mut harness, WIDTH, &format!("82_scroll_split_{name}"));
    assert_thumb(
        area,
        other.right().into(),
        other.top().into(),
        other.bottom().into(),
    );

    // モーションが有効なら、静止の後に薄くなってから消える。
    harness.cx.update(|cx| cx.set_reduce_motion(false));
    harness.scroll_at(other.center(), 0.0, -44.0);
    let shown = harness.capture(&format!("82_scroll_before_fade_{name}"));
    advance(&mut harness, 1040);
    let fading = harness.capture(&format!("82_scroll_fading_{name}"));
    advance(&mut harness, 300);
    let gone = harness.capture(&format!("82_scroll_faded_{name}"));
    assert_thumb(
        changed_area(&shown, &gone, WIDTH),
        other.right().into(),
        other.top().into(),
        other.bottom().into(),
    );
    let (full, partial) = (difference(&shown, &gone), difference(&fading, &gone));
    assert!(0 < partial && partial < full, "{partial} of {full}");
}

fn scroll_thumb_in_the_file_tree(themed: &impl Fn(Workspace) -> Workspace, name: &str) {
    const WIDTH: f32 = 720.0;
    let files: Vec<String> = (0..60).map(|n| format!("file_{n:02}.rs")).collect();
    let files: Vec<&str> = files.iter().map(String::as_str).collect();
    let temp = file_tree_project(&format!("scroll_tree_{name}"), &files);
    let workspace = themed(Workspace::new_in_directory(&temp));
    let mut harness = E2eHarness::open(workspace, WIDTH, 360.0);
    harness.toggle_tree();
    let tree = harness.tree_bounds().expect("file tree");
    rest(&mut harness);

    harness.scroll_at(tree.center(), 0.0, -220.0);
    let (_, area) = vanishing_area(&mut harness, WIDTH, &format!("82_scroll_tree_{name}"));
    // 右端の区切り線の内側に描く。
    assert_thumb(
        area,
        f32::from(tree.right()) - 1.0,
        f32::from(tree.top()) + TITLEBAR_HEIGHT_PX,
        tree.bottom().into(),
    );
    assert_eq!(harness.tree_bounds(), Some(tree));

    let _ = std::fs::remove_dir_all(&temp);
}

fn scroll_thumbs_in_the_git_view(themed: &impl Fn(Workspace) -> Workspace, name: &str) {
    const WIDTH: f32 = 900.0;
    let files: Vec<String> = (0..40).map(|n| format!("file_{n:02}.txt")).collect();
    let paths: Vec<&str> = files.iter().map(String::as_str).collect();
    let temp = committed_repository(&format!("scroll_git_{name}"), &paths);
    // 先頭のファイルの差分を、1画面に収まらない長さにする。
    for (index, file) in files.iter().enumerate() {
        let lines = if index == 0 { 120 } else { 1 };
        let text: String = (1..=lines).map(|n| format!("changed line {n}\n")).collect();
        std::fs::write(temp.join(file), text).expect("change a file");
    }
    let workspace = themed(Workspace::new_in_directory(&temp));
    let mut harness = E2eHarness::open(workspace, WIDTH, 440.0);
    harness.press_key("space", Some(" "), Modifiers::none());
    harness.press_key("g", Some("g"), Modifiers::none());
    // 差分の取得は、選択を続けて動かす場合に備えて遅らせる。
    advance(&mut harness, 50);
    rest(&mut harness);
    let (divider, bounds) = harness.cx.read_entity(&harness.view, |view, _| {
        let bounds = view.layout.last_viewport_bounds.expect("painted git view");
        (view.git_layout.divider_x, bounds)
    });
    let top = f32::from(bounds.top()) + TITLEBAR_HEIGHT_PX;
    let bottom = f32::from(bounds.bottom());

    harness.scroll_at(point(divider + px(200.0), px(200.0)), 0.0, -220.0);
    let (_, area) = vanishing_area(&mut harness, WIDTH, &format!("82_scroll_diff_{name}"));
    assert_thumb(area, bounds.right().into(), top, bottom);

    harness.scroll_at(point(px(50.0), px(200.0)), 0.0, -220.0);
    let (_, area) = vanishing_area(&mut harness, WIDTH, &format!("82_scroll_changes_{name}"));
    assert_thumb(area, divider.into(), top, bottom);

    // 確認の帯を表示している間のサムは、末尾まで送っても帯の上端で止まる。
    assert!(run_git(&temp, &["add", "file_00.txt"]));
    let text: String = (1..=120).map(|n| format!("again line {n}\n")).collect();
    std::fs::write(temp.join("file_00.txt"), text).expect("change a file");
    for key in ["r", "s"] {
        harness.press_key(key, Some(key), Modifiers::none());
        advance(&mut harness, 50);
    }
    rest(&mut harness);
    // 帯は、質問と理由の2行と、上下の余白。
    let band_top = bottom - (harness.line_height() * 2.0 + SPACE_SM_PX * 2.0);
    for (x, right, pane) in [
        (divider + px(200.0), f32::from(bounds.right()), "diff"),
        (px(50.0), divider.into(), "changes"),
    ] {
        harness.scroll_at(point(x, px(200.0)), 0.0, -10_000.0);
        let name = format!("85_git_staging_thumb_{pane}_{name}");
        let (_, area) = vanishing_area(&mut harness, WIDTH, &name);
        let (_, thumb_bottom) = assert_thumb(area, right, top, band_top);
        assert!(
            (thumb_bottom - band_top).abs() <= 0.5,
            "{pane}: {thumb_bottom}"
        );
    }

    let _ = std::fs::remove_dir_all(&temp);
}
