use std::time::Duration;

use gledit_core::{DiffLineKind, TextStyleKind, ThemeColor, TokenKind, Workspace};
use gpui::{AppContext as _, Bounds, Modifiers, Pixels, Rgba, point, px};

use super::harness::{
    E2eHarness, committed_repository, git_command, load_mock_go_server, run_git, temp_dir,
    write_mock_server,
};
use crate::theme::tokens::{TITLEBAR_HEIGHT_PX, TRAFFIC_LIGHT_RESERVE_PX};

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
    (
        "e2e_narrow_status_bar_with_pending_keys",
        e2e_narrow_status_bar_with_pending_keys,
    ),
    (
        "e2e_tab_badges_remain_in_narrow_tabs",
        e2e_tab_badges_remain_in_narrow_tabs,
    ),
    ("e2e_inactive_window_chrome", e2e_inactive_window_chrome),
    (
        "e2e_the_badge_of_the_last_tab_is_not_cut_off",
        e2e_the_badge_of_the_last_tab_is_not_cut_off,
    ),
    (
        "e2e_narrow_confirmations_keep_the_answer_keys",
        e2e_narrow_confirmations_keep_the_answer_keys,
    ),
    (
        "e2e_translucent_chrome_is_painted_once",
        e2e_translucent_chrome_is_painted_once,
    ),
    (
        "e2e_the_narrow_status_end_stays_clear_of_the_mode",
        e2e_the_narrow_status_end_stays_clear_of_the_mode,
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
    let bar = theme.color(ThemeColor::TabInactiveBackground);
    let background = theme.color(ThemeColor::TabActiveBackground);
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

/// 380px幅のステータスバーで、ブランチ名を隠し、長いパスやメッセージを省略して、右端の入力途中の
/// キーと位置に重ねないことを確かめる。入力途中のキーは、Escやウィンドウの切り替えで消える。
fn e2e_narrow_status_bar_with_pending_keys() {
    let long = "app/src/features/editor/components/status_bar_with_a_long_name.rs";
    let temp = committed_repository("chrome_status", &[long, "a.rs"]);
    assert!(run_git(
        &temp,
        &[
            "checkout",
            "-q",
            "-b",
            "feature/a-branch-name-that-does-not-fit"
        ]
    ));
    let mut workspace = Workspace::new();
    workspace.open_launch_file(&temp.join(long), None, None);
    let mut harness = E2eHarness::open(workspace, 380.0, 240.0);
    // 中央の表示が重なると、中央の内容によって右端の画素が変わる。
    let position = (280.0, 214.0, 380.0, 240.0);
    let keys_and_position = (220.0, 214.0, 380.0, 240.0);
    let leader_h = |harness: &mut E2eHarness| {
        harness.press_key("space", Some(" "), Modifiers::none());
        harness.press_key("h", Some("h"), Modifiers::none());
    };

    assert_eq!(harness.status_branch(), None);
    let path = harness.status_path().expect("a fitted location");
    assert!(
        path.starts_with('…') && path.ends_with("long_name.rs"),
        "{path}"
    );
    let idle = harness.capture("75_chrome_narrow_status_idle");
    leader_h(&mut harness);
    let pending = harness.capture("75_chrome_narrow_status_pending");
    assert_ne!(
        harness.region_pixels(&idle, keys_and_position),
        harness.region_pixels(&pending, keys_and_position)
    );

    harness.press_key("escape", None, Modifiers::none());
    let escaped = harness.capture("75_chrome_narrow_status_escaped");
    assert_eq!(
        harness.region_pixels(&idle, keys_and_position),
        harness.region_pixels(&escaped, keys_and_position)
    );
    leader_h(&mut harness);
    harness.deactivate();
    let blurred = harness.capture("75_chrome_narrow_status_focus_lost");
    assert_eq!(
        harness.region_pixels(&idle, keys_and_position),
        harness.region_pixels(&blurred, keys_and_position)
    );
    harness.activate();

    harness.command(&format!("e {}", temp.join("a.rs").display()));
    harness.command(&"unknown".repeat(12));
    assert!(
        harness.status().ends_with("unknown"),
        "{}",
        harness.status()
    );
    let message = harness.capture("75_chrome_narrow_status_message");
    assert_eq!(
        harness.region_pixels(&idle, position),
        harness.region_pixels(&message, position)
    );
    leader_h(&mut harness);
    let short = harness.capture("75_chrome_narrow_status_short_path");
    assert_eq!(
        harness.region_pixels(&pending, keys_and_position),
        harness.region_pixels(&short, keys_and_position)
    );
    harness.press_key("escape", None, Modifiers::none());

    harness.command(&format!("%s/a/{}end/gc", "long replacement ".repeat(4)));
    harness.capture("75_chrome_narrow_status_substitute");
    harness.resize(360.0, 240.0);
    let prompt = harness.status_path().expect("a fitted prompt");
    assert!(
        prompt.starts_with("Replace with '…") && prompt.ends_with("(y/n/a/q) [1/1]"),
        "{prompt}"
    );
    assert!(harness.status_path_fits(), "{prompt} is cut off");
    harness.capture("75_chrome_narrow_status_substitute_360");

    let _ = std::fs::remove_dir_all(&temp);
}

/// タブが多くてタイトルを省略する幅でも、未保存のドットと競合・削除のバッジが残ることを、
/// MochaとLatteで確かめる。
fn e2e_tab_badges_remain_in_narrow_tabs() {
    let names = [
        "settings_repository.rs",
        "workspace_controller.rs",
        "language_server_client.rs",
        "file_tree_renderer.rs",
        "syntax_highlighter.rs",
        "command_palette.rs",
    ];
    for (screenshot, config) in [
        ("76_chrome_tabs_conflict_deleted", ""),
        (
            "76_chrome_tabs_conflict_deleted_latte",
            "[theme]\npreset = \"catppuccin-latte\"\n",
        ),
    ] {
        let temp = temp_dir("chrome_tabs");
        for name in names {
            std::fs::write(temp.join(name), format!("// {name}\n")).expect("write a file");
        }
        let mut workspace = Workspace::new();
        workspace.load_startup_config(Ok(Some(config.to_string())));
        workspace.open_launch_file(&temp.join(names[0]), None, None);
        let mut harness = E2eHarness::open(workspace, 520.0, 240.0);
        for (index, name) in names.into_iter().enumerate().skip(1) {
            harness.command(&format!("e {}", temp.join(name).display()));
            // 2番目は未保存のままにし、3番目は未保存の状態でディスクも書き換える。
            if index <= 2 {
                harness.press_key("i", Some("i"), Modifiers::none());
                harness.type_text("x");
                harness.press_key("escape", None, Modifiers::none());
            }
        }
        std::fs::write(temp.join(names[2]), "changed\n").expect("change a file");
        std::fs::remove_file(temp.join(names[3])).expect("delete a file");
        harness.refocus();
        let states: Vec<_> = harness.cx.read_entity(&harness.view, |view, _| {
            view.workspace
                .tab_summaries()
                .into_iter()
                .map(|tab| (tab.dirty, tab.external_conflict, tab.deleted))
                .collect()
        });
        assert_eq!(states[1], (true, false, false));
        assert_eq!(states[2], (true, true, false));
        assert!(states[3].2, "{states:?}");

        let image = harness.capture(screenshot);
        let theme = harness.theme();
        let (_, bounds, _) = harness.panes()[0];
        let top = f32::from(bounds.top());
        let tab_bar = (0.0, top, 520.0, top + TITLEBAR_HEIGHT_PX);
        for color in [
            ThemeColor::DiffModified,
            ThemeColor::StatusConflict,
            ThemeColor::StatusDeleted,
        ] {
            assert!(
                harness.region_paints(&image, tab_bar, theme.color(color)),
                "{screenshot}: {color:?}"
            );
        }
        let _ = std::fs::remove_dir_all(&temp);
    }
}

/// ウィンドウが非アクティブな間は、アクティブペインの線の色を落とし、ブロックカーソルと
/// モードの表示を枠線にする。
fn e2e_inactive_window_chrome() {
    let workspace = Workspace::from_text("let value = 1;\nlet other = 2;");
    let mut harness = E2eHarness::open(workspace, 640.0, 300.0);
    harness.window_command("v");
    // カーソルは、下に文字がない空白に置く。
    for _ in 0..3 {
        harness.press_key("l", Some("l"), Modifiers::none());
    }
    assert_eq!(harness.cursor(), (0, 3));

    let [(left, left_bounds, _), _] = harness.panes()[..] else {
        panic!("{:?}", harness.panes());
    };
    let theme = harness.theme();
    let (_, _, line_height, cell_width) = harness.metrics();
    let (x, y) = harness.cell_in(left, 0, 3);
    let inside = (x + cell_width / 2.0, y + line_height / 2.0);
    let left_edge = (x - 0.5, inside.1, x + 1.5, inside.1 + 0.5);
    let accent = (
        f32::from(left_bounds.left() + left_bounds.size.width / 2.0),
        f32::from(left_bounds.top()) + 1.0,
    );
    // モードの表示の、文言の左の余白。
    let pill = (16.0, 287.0);
    let current_line = theme
        .color(ThemeColor::Background)
        .blend(theme.color(ThemeColor::CurrentLine));
    let filled_cursor = current_line.blend(theme.color(ThemeColor::CursorBlock));
    let cursor_outline = Rgba {
        a: 1.0,
        ..theme.color(ThemeColor::CursorBlock)
    };

    let assert_active = |harness: &E2eHarness, image: &(u32, u32, Vec<u8>)| {
        assert!(harness.has_accent(image, left_bounds));
        assert!(harness.is_exactly(image, inside.0, inside.1, filled_cursor));
        assert!(harness.is_exactly(image, pill.0, pill.1, theme.color(ThemeColor::ModeNormal)));
    };
    let image = harness.capture("77_chrome_active_window");
    assert_active(&harness, &image);

    harness.deactivate();
    let image = harness.capture("77_chrome_inactive_window");
    assert!(harness.is_exactly(
        &image,
        accent.0,
        accent.1,
        theme.color(ThemeColor::PaneAccentInactive)
    ));
    assert!(harness.is_exactly(&image, inside.0, inside.1, current_line));
    assert!(harness.region_paints(&image, left_edge, cursor_outline));
    assert!(harness.is_exactly(
        &image,
        pill.0,
        pill.1,
        theme.color(ThemeColor::StatusBackground)
    ));

    harness.activate();
    let image = harness.capture("77_chrome_reactivated_window");
    assert_active(&harness, &image);
}

/// 380px幅で8タブを開いても、末尾のタブの未保存のドットと削除や競合のバッジは欠けない。
fn e2e_the_badge_of_the_last_tab_is_not_cut_off() {
    let names: Vec<String> = (1..=8).map(|n| format!("component_{n}.rs")).collect();
    for (screenshot, badge) in [
        ("76_chrome_tabs_last_deleted", ThemeColor::StatusDeleted),
        ("76_chrome_tabs_last_conflict", ThemeColor::StatusConflict),
    ] {
        let temp = temp_dir("chrome_last_tab");
        for name in &names {
            std::fs::write(temp.join(name), format!("// {name}\n")).expect("write a file");
        }
        let mut workspace = Workspace::new();
        workspace.open_launch_file(&temp.join(&names[0]), None, None);
        let mut harness = E2eHarness::open(workspace, 380.0, 240.0);
        for name in &names[1..] {
            harness.command(&format!("e {}", temp.join(name).display()));
        }
        let last = temp.join(&names[7]);
        let conflict = badge == ThemeColor::StatusConflict;
        if conflict {
            harness.press_key("i", Some("i"), Modifiers::none());
            harness.type_text("x");
            harness.press_key("escape", None, Modifiers::none());
            std::fs::write(&last, "changed\n").expect("change the last file");
        } else {
            std::fs::remove_file(&last).expect("delete the last file");
        }
        harness.refocus();

        let theme = harness.theme();
        let mut marks = vec![badge];
        marks.extend(conflict.then_some(ThemeColor::DiffModified));
        let widths = |harness: &mut E2eHarness, width: f32, screenshot: &str| {
            harness.resize(width, 240.0);
            let image = harness.capture(screenshot);
            let tab_bar = (0.0, 0.0, width, TITLEBAR_HEIGHT_PX);
            marks
                .iter()
                .map(|&mark| harness.painted_width(&image, tab_bar, theme.color(mark)))
                .collect::<Vec<_>>()
        };
        let narrow = widths(&mut harness, 380.0, screenshot);
        // 欠けずに描画できる幅のウィンドウと同じ大きさで描画する。
        let wide = widths(&mut harness, 1400.0, &format!("{screenshot}_wide"));
        for (narrow, wide) in narrow.iter().zip(&wide) {
            assert!(*wide > 0.0, "{screenshot}: {wide}");
            assert!(
                (narrow - wide).abs() <= 1.0,
                "{screenshot}: {narrow} in the narrow window, {wide} in the wide window"
            );
        }
        let _ = std::fs::remove_dir_all(&temp);
    }
}

/// 360px幅で診断があり座標の表示が長くても、置換と削除の確認の回答キーと件数は欠けない。
fn e2e_narrow_confirmations_keep_the_answer_keys() {
    let temp = temp_dir("chrome_confirm");
    let temp = temp.canonicalize().expect("canonical temp project");
    let line = format!("// needle {}\n", "x".repeat(60));
    std::fs::write(
        temp.join("main.go"),
        format!("package main\n{}", line.repeat(1300)),
    )
    .expect("write main.go");
    let long_name = "a_source_file_with_a_long_name_to_be_deleted.go";
    std::fs::write(temp.join(long_name), "package main\n").expect("write a file");
    let mock = write_mock_server(&temp);
    let log = temp.join("received.log");
    let diagnostic = |line: usize, severity: u8| {
        format!(
            r#"{{"range":{{"start":{{"line":{line},"character":0}},"end":{{"line":{line},"character":2}}}},"severity":{severity},"message":"m"}}"#
        )
    };
    std::fs::write(
        temp.join("received.log.diagnostics"),
        format!("[{},{}]", diagnostic(1, 1), diagnostic(2, 2)),
    )
    .expect("write the diagnostics");
    let mut workspace = Workspace::new_in_directory(&temp);
    load_mock_go_server(&mut workspace, &mock, &log);
    workspace.open_path(&temp.join("main.go"), Some(1234), Some(45));
    let mut harness = E2eHarness::launch(workspace, true, 360.0, 240.0, None);
    harness.cx.allow_parking();
    let counts = |harness: &E2eHarness| {
        harness.cx.read_entity(&harness.view, |view, _| {
            let counts = view.workspace.diagnostic_counts();
            (counts.errors, counts.warnings)
        })
    };
    // サーバーの出力は別のスレッドから届くため、実時間で待つ。
    for _ in 0..1000 {
        if counts(&harness) == (1, 1) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
        harness.cx.advance_clock(crate::LSP_EVENT_YIELD);
        harness.settle();
    }
    assert_eq!(counts(&harness), (1, 1), "{}", harness.status());
    assert_eq!(harness.cursor(), (1233, 44));

    let error = harness.theme().color(ThemeColor::DiagnosticError);
    let status_bar = (0.0, 214.0, 360.0, 240.0);
    let image = harness.capture("75_chrome_diagnostics_360");
    assert!(harness.region_paints(&image, status_bar, error));

    harness.command("s/needle/thread/gc");
    let image = harness.capture("75_chrome_confirm_substitute_360");
    let prompt = harness.status_path().expect("a fitted prompt");
    assert!(prompt.ends_with("'? (y/n/a/q) [1/1]"), "{prompt}");
    assert!(harness.status_path_fits(), "{prompt} is cut off");
    assert!(!harness.region_paints(&image, status_bar, error));
    harness.type_text("n");

    harness.toggle_tree();
    harness.select_in_tree(long_name);
    harness.press_key("d", Some("d"), Modifiers::none());
    let image = harness.capture("75_chrome_confirm_delete_360");
    let prompt = harness.status_path().expect("a fitted prompt");
    assert!(
        prompt.starts_with("Delete …") && prompt.ends_with(".go? (y/N)"),
        "{prompt}"
    );
    assert!(harness.status_path_fits(), "{prompt} is cut off");
    assert!(!harness.region_paints(&image, status_bar, error));
    harness.press_key("n", Some("n"), Modifiers::none());
    // 確認に答えると、診断の件数をもう一度表示する。
    let image = harness.capture("75_chrome_confirm_answered_360");
    assert!(harness.region_paints(&image, status_bar, error));

    let _ = std::fs::remove_dir_all(&temp);
}

/// 半透明の色を指定しても、選択タブとアクティブなモードの表示は重ねて塗らない。
fn e2e_translucent_chrome_is_painted_once() {
    let mut workspace = Workspace::from_text("a");
    workspace.load_startup_config(Ok(Some(
        "[theme.colors]\nbackground = \"#ff000080\"\nmode_normal = \"#0000ff80\"\n".to_string(),
    )));
    let mut harness = E2eHarness::open(workspace, 640.0, 300.0);
    harness.window_command("v");

    let image = harness.capture("78_chrome_translucent");
    let [(_, bounds, _), _] = harness.panes()[..] else {
        panic!("{:?}", harness.panes());
    };
    // 選択タブの余白は、本文の何もない位置と同じ色になる。タブは信号ボタンの右から始まる。
    let tab = harness.pixel(
        &image,
        f32::from(bounds.left()) + TRAFFIC_LIGHT_RESERVE_PX + 3.0,
        f32::from(bounds.top()) + 12.0,
    );
    assert_eq!(tab, harness.pixel(&image, 200.0, 150.0));
    // モードの表示は、枠の位置と内側が同じ色になる。
    assert_eq!(
        harness.pixel(&image, 12.5, 287.0),
        harness.pixel(&image, 16.0, 287.0)
    );
}

/// 改行コードがCRLFで行番号と診断の件数が多い場合も、狭い幅で入力途中のキーと右端の表示を
/// モードの表示に重ねないことを確かめる。
fn e2e_the_narrow_status_end_stays_clear_of_the_mode() {
    let temp = temp_dir("chrome_status_end");
    let temp = temp.canonicalize().expect("canonical temp project");
    let line = format!("// {}\r\n", "x".repeat(100));
    std::fs::write(
        temp.join("main.go"),
        format!("package main\r\n{}", line.repeat(2400)),
    )
    .expect("write main.go");
    let mock = write_mock_server(&temp);
    let log = temp.join("received.log");
    let diagnostics = (1..=68)
        .map(|line| {
            let severity = if line <= 23 { 1 } else { 2 };
            format!(
                r#"{{"range":{{"start":{{"line":{line},"character":0}},"end":{{"line":{line},"character":2}}}},"severity":{severity},"message":"m"}}"#
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    std::fs::write(
        temp.join("received.log.diagnostics"),
        format!("[{diagnostics}]"),
    )
    .expect("write the diagnostics");
    // 文字の幅が広いブランチ名にする。
    run_git(
        &temp,
        &["init", "--quiet", "--initial-branch", &"W".repeat(24)],
    );
    let mut workspace = Workspace::new_in_directory(&temp);
    // 入力途中のキーの色は本文の色に近いため、画素で見分けられる色にする。
    workspace.load_startup_config(Ok(Some(format!(
        "[languages.go]\nlsp = {{ program = 'sh', args = ['{}', '{}'] }}\n\
         [theme.colors]\npending_key = \"#00ff00\"\n",
        mock.display(),
        log.display()
    ))));
    workspace.open_path(&temp.join("main.go"), Some(2345), Some(89));
    let mut harness = E2eHarness::launch(workspace, true, 1400.0, 240.0, None);
    harness.cx.allow_parking();
    let counts = |harness: &E2eHarness| {
        harness.cx.read_entity(&harness.view, |view, _| {
            let counts = view.workspace.diagnostic_counts();
            (counts.errors, counts.warnings)
        })
    };
    // サーバーの出力は別のスレッドから届くため、実時間で待つ。
    for _ in 0..1000 {
        if counts(&harness) == (23, 45) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
        harness.cx.advance_clock(crate::LSP_EVENT_YIELD);
        harness.settle();
    }
    assert_eq!(counts(&harness), (23, 45), "{}", harness.status());
    assert_eq!(harness.cursor(), (2344, 88));
    // サーバーの通知を消して、中央にブランチ名と場所を表示する。
    harness.type_text("hl");
    assert_eq!(harness.cursor(), (2344, 88));
    harness.press_key("space", Some(" "), Modifiers::none());
    harness.press_key("h", Some("h"), Modifiers::none());

    let colors = [
        ThemeColor::PendingKey,
        ThemeColor::DiagnosticError,
        ThemeColor::DiagnosticWarning,
    ]
    .map(|color| harness.theme().color(color));
    let mode_color = harness.theme().color(ThemeColor::ModeNormal);
    let wide = harness.capture("75_chrome_status_end_wide");
    assert_eq!(
        harness.status_position().as_deref(),
        Some("Ln 2345, Col 89  |  CRLF")
    );
    // モードの表示は左端の余白の12pxから始まる。右に続く余白も8pxまで調べる。
    let mode_width = harness.painted_width(&wide, (0.0, 214.0, 200.0, 240.0), mode_color);
    let mode_right = 12.0 + mode_width + 8.0;
    let mode_area = (0.0, 214.0, mode_right, 240.0);
    let mode_pixels = harness.region_pixels(&wide, mode_area);
    let end_widths =
        colors.map(|color| harness.painted_width(&wide, (mode_right, 214.0, 1400.0, 240.0), color));
    assert!(
        end_widths.iter().all(|&width| width > 0.0),
        "{end_widths:?}"
    );

    harness.resize(360.0, 240.0);
    let narrow = harness.capture("75_chrome_status_end_360");
    assert!(
        harness.region_pixels(&narrow, mode_area) == mode_pixels,
        "the right end overlaps the mode"
    );
    // 右端の表示は欠けない。
    for (color, wide_width) in colors.into_iter().zip(end_widths) {
        let width = harness.painted_width(&narrow, (mode_right, 214.0, 360.0, 240.0), color);
        assert!(
            (width - wide_width).abs() <= 1.0,
            "{width} in the narrow window, {wide_width} in the wide window"
        );
    }
    let position = harness.status_position().expect("a position");
    assert!(position.starts_with("2345:89"), "{position}");

    // ブランチ名を表示する幅でも、ブランチ名を右端の表示に重ねない。
    harness.resize(470.0, 240.0);
    let image = harness.capture("75_chrome_status_end_470");
    assert!(harness.status_branch().is_some());
    let keys_left = (0..470u16)
        .map(f32::from)
        .find(|&x| (214..240u16).any(|y| harness.is_painted(&image, x, f32::from(y), colors[0])))
        .expect("the pending keys");
    let gap = (keys_left - 8.0, 214.0, keys_left - 1.0, 240.0);
    assert!(
        !harness.region_paints(&image, gap, harness.theme().color(ThemeColor::Text)),
        "the branch overlaps the pending keys"
    );

    // 短くした位置でも収まらない幅では、右端の表示を左側から欠けさせる。
    harness.resize(240.0, 240.0);
    let narrowest = harness.capture("75_chrome_status_end_240");
    assert!(
        harness.region_pixels(&narrowest, mode_area) == mode_pixels,
        "the right end overlaps the mode"
    );

    let _ = std::fs::remove_dir_all(&temp);
}
