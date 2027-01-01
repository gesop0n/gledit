use gledit_core::{DiffLineKind, TextStyleKind, ThemeColor, TokenKind, Workspace};
use gpui::{AppContext as _, Bounds, Modifiers, Pixels, point, px};

use super::harness::{E2eHarness, git_command, temp_dir};

pub(super) const SCENARIOS: &[(&str, fn())] = &[
    ("e2e_pane_keys", e2e_pane_keys),
    ("e2e_split_pane_rendering", e2e_split_pane_rendering),
    (
        "e2e_wheel_scrolls_the_pane_under_the_pointer",
        e2e_wheel_scrolls_the_pane_under_the_pointer,
    ),
    (
        "e2e_ime_candidates_follow_the_active_pane",
        e2e_ime_candidates_follow_the_active_pane,
    ),
    (
        "e2e_an_edit_pulls_back_the_scroll_of_an_inactive_pane",
        e2e_an_edit_pulls_back_the_scroll_of_an_inactive_pane,
    ),
    (
        "e2e_only_drawn_lines_bound_the_horizontal_scroll",
        e2e_only_drawn_lines_bound_the_horizontal_scroll,
    ),
    (
        "e2e_narrowing_the_active_pane_keeps_the_cursor_visible",
        e2e_narrowing_the_active_pane_keeps_the_cursor_visible,
    ),
];

/// `Ctrl+w` はOSやウィンドウの操作に使われず、ペインの操作としてコアに届く。
fn e2e_pane_keys() {
    let workspace = Workspace::from_text("one\ntwo\nthree");
    let mut harness = E2eHarness::open(workspace, 640.0, 300.0);
    let window_command = |harness: &mut E2eHarness, key: &str| {
        harness.press_key("w", None, Modifiers::control());
        harness.press_key(key, Some(key), Modifiers::none());
    };
    let pane_count = |harness: &E2eHarness| {
        harness.cx.read_entity(&harness.view, |view, _| {
            view.workspace.pane_tree().panes().len()
        })
    };

    window_command(&mut harness, "v");
    assert_eq!(pane_count(&harness), 2);
    harness.press_key("g", Some("G"), Modifiers::shift());
    window_command(&mut harness, "l");
    assert_eq!(harness.cursor(), (0, 0));
    window_command(&mut harness, "q");

    assert_eq!(pane_count(&harness), 1);
    assert_eq!(harness.cursor(), (2, 0));
}

/// 左右と上下の分割で、区切り線、ペインごとのタブ一覧と本文の切り抜き、アクティブペインの
/// 識別、表示していないペインの装飾を確かめる。
fn e2e_split_pane_rendering() {
    let temp = temp_dir("split");
    let git = |args: &[&str]| {
        let status = git_command(&temp).args(args).status().expect("run git");
        assert!(status.success(), "git {args:?}");
    };
    let source = temp.join("main.go");
    let code = "package main\n\n// 合計を表示する。\nfunc total(values []int) string {\n\tsum := 42\n\treturn \"total\"\n}\n";
    std::fs::write(&source, code).expect("write main.go");
    git(&["init", "-q"]);
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "initial"]);
    // 5行目を変更し、行の差分の印を出す。
    std::fs::write(&source, code.replace("42", "43")).expect("change main.go");
    let notes = temp.join("notes.txt");
    std::fs::write(&notes, format!("{}\n", "M".repeat(300)).repeat(40)).expect("write notes.txt");

    let mut workspace = Workspace::new();
    workspace.open_launch_file(&source, None, None);
    let mut harness = E2eHarness::open(workspace, 900.0, 520.0);
    harness.press_key("6", Some("6"), Modifiers::none());
    harness.press_key("g", Some("G"), Modifiers::shift());
    harness.window_command("v");
    harness.press_key("g", Some("g"), Modifiers::none());
    harness.press_key("g", Some("g"), Modifiers::none());
    harness.press_key("/", Some("/"), Modifiers::none());
    harness.type_text("total");
    harness.press_key("enter", None, Modifiers::none());
    assert_eq!(harness.cursor(), (3, 5));

    let [(left, ..), (right, right_bounds, right_body)] = harness.panes()[..] else {
        panic!("{:?}", harness.panes());
    };
    assert_eq!(harness.active_pane(), left);
    let image = harness.capture("22_split_vertical_same_document");
    let theme = harness.theme();
    let line_height = harness.line_height();
    let (_, _, _, cell_width) = harness.metrics();
    let color_of_cell = |image: &(u32, u32, Vec<u8>), pane, line, column| {
        let (x, y) = harness.cell_in(pane, line, column);
        harness.pixel(image, x + cell_width / 2.0, y + 1.0)
    };
    // 表示していないペインには、分割時の位置のカーソルと現在行を描かない。
    assert_eq!(
        color_of_cell(&image, right, 5, 4),
        color_of_cell(&image, right, 5, 40)
    );
    assert_eq!(
        color_of_cell(&image, right, 5, 40),
        color_of_cell(&image, right, 1, 40)
    );
    assert_ne!(
        color_of_cell(&image, left, 3, 5),
        color_of_cell(&image, left, 3, 40)
    );
    assert_ne!(
        color_of_cell(&image, left, 3, 40),
        color_of_cell(&image, left, 1, 40)
    );
    // 同じ文書の検索の一致、行の差分の印、構文ハイライトは、両方のペインに描く。
    for pane in [left, right] {
        assert_ne!(
            color_of_cell(&image, pane, 5, 13),
            color_of_cell(&image, pane, 5, 40),
            "{pane:?}: search match"
        );
        let (_, y) = harness.cell_in(pane, 4, 0);
        let (_, bounds, _) = harness.panes()[usize::from(pane == right)];
        assert!(
            harness.is_painted(
                &image,
                f32::from(bounds.left()) + 1.5,
                y + line_height / 2.0,
                theme.diff_marker(DiffLineKind::Modified)
            ),
            "{pane:?}: diff marker"
        );
        let (x, y) = harness.cell_in(pane, 3, 0);
        assert!(
            harness.region_paints(
                &image,
                (x, y, x + 4.0 * cell_width, y + line_height),
                theme.text_color(TextStyleKind::Syntax(TokenKind::Keyword))
            ),
            "{pane:?}: syntax color"
        );
    }

    harness.command(&format!("e {}", notes.display()));
    harness.press_key("j", Some("j"), Modifiers::none());
    let image = harness.capture("23_split_vertical_two_documents");
    let [(_, left_bounds, left_body), _] = harness.panes()[..] else {
        panic!("{:?}", harness.panes());
    };
    let divider_x = f32::from(left_bounds.right()) + 0.5;
    assert_eq!(
        f32::from(right_bounds.left()),
        f32::from(left_bounds.right()) + 1.0
    );
    assert!(harness.is_exactly(
        &image,
        divider_x,
        300.0,
        theme.color(ThemeColor::PanelBorder)
    ));
    // 長い行は本文の右端まで描くが、区切り線と隣のペインのガターには出ない。
    let (_, row) = harness.cell_in(left, 0, 0);
    let text = theme.color(ThemeColor::Text);
    assert!(harness.region_paints(
        &image,
        (
            f32::from(left_body.right()) - 2.0 * cell_width,
            row,
            f32::from(left_body.right()),
            row + line_height
        ),
        text
    ));
    assert!(!harness.region_paints(
        &image,
        (
            f32::from(left_bounds.right()),
            row,
            f32::from(right_body.left()),
            row + line_height
        ),
        text
    ));
    // ペインごとのタブ一覧と、アクティブペインの上端の線。
    let bar = theme.color(ThemeColor::StatusBackground);
    let background = theme.color(ThemeColor::Background);
    for bounds in [left_bounds, right_bounds] {
        let top = f32::from(bounds.top());
        assert!(harness.is_exactly(&image, f32::from(bounds.right()) - 4.0, top + 12.0, bar));
    }
    // 左のペインは2つ目の、右のペインは1つ目のタブを表示している。
    let tab_top = f32::from(left_bounds.top()) + 4.0;
    let first_tab = |bounds: Bounds<Pixels>| f32::from(bounds.left()) + 4.0;
    assert!(harness.is_exactly(&image, first_tab(left_bounds), tab_top, bar));
    assert!((0..200).any(|x| harness.is_exactly(&image, x as f32, tab_top, background)));
    assert!(harness.is_exactly(&image, first_tab(right_bounds), tab_top, background));
    assert!(harness.has_accent(&image, left_bounds));
    assert!(!harness.has_accent(&image, right_bounds));
    let tabs: Vec<Vec<String>> = harness.cx.read_entity(&harness.view, |view, _| {
        view.workspace
            .pane_tree()
            .panes()
            .into_iter()
            .map(|pane| {
                let tabs = view.workspace.pane_tab_summaries(pane).expect("open pane");
                tabs.into_iter().map(|tab| tab.title).collect()
            })
            .collect()
    });
    assert_eq!(tabs, [vec!["main.go", "notes.txt"], vec!["main.go"]]);

    // 右のペインを上下に分け、下のペインへ移る。
    harness.window_command("l");
    harness.window_command("s");
    harness.command(&format!("e {}", notes.display()));
    harness.window_command("j");
    let image = harness.capture("24_split_nested");
    let [
        (_, left_bounds, _),
        (_, top_bounds, _),
        (bottom, bottom_bounds, _),
    ] = harness.panes()[..]
    else {
        panic!("{:?}", harness.panes());
    };
    assert_eq!(harness.active_pane(), bottom);
    assert!(harness.has_accent(&image, bottom_bounds));
    assert!(!harness.has_accent(&image, left_bounds));
    assert!(!harness.has_accent(&image, top_bounds));
    assert_eq!(
        f32::from(bottom_bounds.top()),
        f32::from(top_bounds.bottom()) + 1.0
    );
    assert!(harness.is_exactly(
        &image,
        f32::from(bottom_bounds.right()) - 4.0,
        f32::from(top_bounds.bottom()) + 0.5,
        theme.color(ThemeColor::PanelBorder)
    ));
    // 上のペインの本文は、下のペインのタブ一覧に重ならない。
    assert!(harness.is_exactly(
        &image,
        f32::from(bottom_bounds.right()) - 4.0,
        f32::from(bottom_bounds.top()) + 4.0,
        bar
    ));

    harness.window_command("q");
    harness.window_command("o");
    assert_eq!(harness.panes().len(), 1);
    harness.capture("25_split_closed");

    let _ = std::fs::remove_dir_all(&temp);
}

/// 200文字の行が100行ある文書。
fn long_document() -> String {
    let lines: Vec<String> = (0..100)
        .map(|n| format!("line {n:03} {}", "abcdefghij".repeat(20)))
        .collect();
    lines.join("\n")
}

fn e2e_wheel_scrolls_the_pane_under_the_pointer() {
    let mut harness = E2eHarness::open(Workspace::from_text(&long_document()), 900.0, 520.0);
    harness.window_command("v");
    let [(left, left_bounds, _), (right, right_bounds, _)] = harness.panes()[..] else {
        panic!("{:?}", harness.panes());
    };
    assert_eq!(harness.active_pane(), left);
    let center = |bounds: Bounds<Pixels>| {
        point(
            bounds.left() + bounds.size.width / 2.0,
            bounds.top() + bounds.size.height / 2.0,
        )
    };
    let line_height = harness.line_height();
    let (_, _, _, cell_width) = harness.metrics();

    harness.scroll_at(center(right_bounds), 0.0, -5.0 * line_height);
    harness.scroll_at(center(right_bounds), -10.5 * cell_width, 0.0);
    assert_eq!(harness.pane_scroll(right), (5, 10));
    // タブ一覧の上も、そのペインに含める。
    let tab_bar = point(
        right_bounds.left() + px(100.0),
        right_bounds.top() + px(10.0),
    );
    harness.scroll_at(tab_bar, 0.0, -line_height);
    assert_eq!(harness.pane_scroll(right), (6, 10));
    assert_eq!(harness.pane_scroll(left), (0, 0));
    assert_eq!(harness.active_pane(), left);
    assert_eq!(harness.cursor(), (0, 0));
    harness.capture("26_wheel_on_inactive_pane");

    // 1行に満たない量は、ペインごとにためる。
    harness.scroll_at(center(left_bounds), 0.0, -0.6 * line_height);
    harness.scroll_at(center(right_bounds), 0.0, -0.6 * line_height);
    assert_eq!(
        (harness.pane_scroll(left).0, harness.pane_scroll(right).0),
        (0, 6)
    );
    harness.scroll_at(center(left_bounds), 0.0, -0.6 * line_height);
    assert_eq!(
        (harness.pane_scroll(left).0, harness.pane_scroll(right).0),
        (1, 6)
    );

    // 区切り線とステータスバーの上では、どのペインも動かさない。
    let divider = point(left_bounds.right() + px(0.5), left_bounds.top() + px(100.0));
    harness.scroll_at(divider, 0.0, -3.0 * line_height);
    harness.scroll_at(point(px(200.0), px(510.0)), 0.0, -3.0 * line_height);
    assert_eq!(
        (harness.pane_scroll(left), harness.pane_scroll(right)),
        ((1, 0), (6, 10))
    );

    // 移った後も、読んでいた位置を保つ。
    harness.window_command("l");
    assert_eq!(harness.active_pane(), right);
    assert_eq!(harness.pane_scroll(right), (6, 10));
    assert_eq!(harness.cursor(), (0, 0));
}

fn e2e_an_edit_pulls_back_the_scroll_of_an_inactive_pane() {
    let rest = format!("{}\n", "b".repeat(60)).repeat(10);
    let text = format!("{}\n{rest}", "a".repeat(200));
    let mut harness = E2eHarness::open(Workspace::from_text(&text), 900.0, 520.0);
    harness.window_command("v");
    let [(left, ..), (right, right_bounds, _)] = harness.panes()[..] else {
        panic!("{:?}", harness.panes());
    };
    harness.scroll_at(right_bounds.center(), -4000.0, 0.0);
    assert!(harness.pane_scroll(right).1 > 100);

    for _ in 0..2 {
        harness.press_key("d", Some("d"), Modifiers::none());
    }

    assert_eq!(harness.active_pane(), left);
    let (top, column) = harness.pane_scroll(right);
    assert!((1..60).contains(&column), "({top}, {column})");
    harness.capture("31_inactive_pane_after_delete");
}

fn e2e_only_drawn_lines_bound_the_horizontal_scroll() {
    // 6行目だけが長い。
    let text = format!("{}{}", "short\n".repeat(5), "a".repeat(200));
    let mut harness = E2eHarness::open(Workspace::from_text(&text), 900.0, 520.0);
    harness.window_command("v");
    let [_, (right, _, body)] = harness.panes()[..] else {
        panic!("{:?}", harness.panes());
    };
    // 本文の高さをちょうど5行にするために、ウィンドウから削る高さ。
    let excess = f32::from(body.size.height) - 5.0 * harness.line_height();
    let wheel_to_the_end = |harness: &mut E2eHarness, height: f32| {
        harness.resize(900.0, height);
        let (_, bounds, _) = harness.panes()[1];
        harness.scroll_at(bounds.center(), -4000.0, 0.0);
        harness.pane_scroll(right)
    };

    assert_eq!(wheel_to_the_end(&mut harness, 520.0 - excess), (0, 0));
    // 6行目が1ピクセルでも見えれば、その行末まで進める。
    let (_, column) = wheel_to_the_end(&mut harness, 520.0 - excess + 1.0);
    assert!(column > 100, "{column}");
}

fn e2e_ime_candidates_follow_the_active_pane() {
    let text: Vec<String> = (0..100).map(|n| format!("line {n:03}")).collect();
    let mut harness = E2eHarness::open(Workspace::from_text(&text.join("\n")), 900.0, 520.0);
    harness.window_command("v");
    harness.window_command("l");
    // 変換中の文字列の先頭は、8列目になる。
    let start_insert = |harness: &mut E2eHarness| {
        harness.press_key("1", Some("1"), Modifiers::none());
        harness.press_key("0", Some("0"), Modifiers::none());
        harness.press_key("g", Some("G"), Modifiers::shift());
        harness.press_key("a", Some("A"), Modifiers::shift());
    };
    let end_insert = |harness: &mut E2eHarness| {
        harness.cancel_composition();
        harness.press_key("escape", None, Modifiers::none());
    };
    let assert_at_preedit = |harness: &mut E2eHarness| {
        let pane = harness.active_pane();
        let (x, y) = harness.cell_in(pane, 9, 8);
        let candidates = harness.candidate_bounds();
        assert!(
            (f32::from(candidates.left()) - x).abs() < 0.5,
            "{candidates:?}"
        );
        assert!(
            (f32::from(candidates.top()) - y).abs() < 0.5,
            "{candidates:?}"
        );
        let (_, _, body) = harness
            .panes()
            .into_iter()
            .find(|(id, ..)| *id == pane)
            .expect("painted pane");
        assert!(
            candidates.left() >= body.left()
                && candidates.right() <= body.right()
                && candidates.top() >= body.top()
                && candidates.bottom() <= body.bottom(),
            "{candidates:?} is outside {body:?}"
        );
        candidates
    };

    start_insert(&mut harness);
    harness.compose("にほんご");
    let right = assert_at_preedit(&mut harness);
    assert!(f32::from(right.left()) > 450.0, "{right:?}");
    harness.capture("27_ime_in_right_pane");
    end_insert(&mut harness);

    // 右のペインを上下に分け、下のペインへ移る。
    harness.window_command("s");
    harness.window_command("j");
    start_insert(&mut harness);
    harness.compose("にほんご");
    let bottom = assert_at_preedit(&mut harness);
    assert!(
        f32::from(bottom.left()) > 450.0 && f32::from(bottom.top()) > 260.0,
        "{bottom:?}"
    );
    harness.capture("28_ime_in_bottom_right_pane");
    end_insert(&mut harness);

    // 左のペインの長い変換は、ウィンドウではなくペインの右端で切る。
    harness.window_command("h");
    harness.press_key("a", Some("A"), Modifiers::shift());
    harness.compose(&"あ".repeat(60));
    let candidates = harness.candidate_bounds();
    let [(left, _, body), ..] = harness.panes()[..] else {
        panic!("{:?}", harness.panes());
    };
    assert_eq!(harness.active_pane(), left);
    assert!(
        candidates.left() >= body.left() && candidates.right() <= body.right(),
        "{candidates:?} is outside {body:?}"
    );
}

fn e2e_narrowing_the_active_pane_keeps_the_cursor_visible() {
    let mut harness = E2eHarness::open(Workspace::from_text(&long_document()), 900.0, 520.0);
    for key in ["2", "0"] {
        harness.press_key(key, Some(key), Modifiers::none());
    }
    harness.press_key("g", Some("G"), Modifiers::shift());
    for key in ["9", "0", "l"] {
        harness.press_key(key, Some(key), Modifiers::none());
    }
    assert_eq!(harness.cursor(), (19, 90));
    harness.assert_cursor_in_active_pane();

    harness.window_command("v");
    harness.assert_cursor_in_active_pane();
    harness.window_command("s");
    harness.assert_cursor_in_active_pane();
    harness.capture("29_cursor_in_narrow_pane");
    // 分割元の右のペインは、移ったときの大きさに合わせる。
    harness.window_command("l");
    harness.assert_cursor_in_active_pane();

    harness.resize(600.0, 300.0);
    harness.assert_cursor_in_active_pane();
    harness.capture("30_cursor_after_window_shrink");
}
