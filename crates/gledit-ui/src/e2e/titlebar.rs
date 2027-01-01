use std::time::Duration;

use gledit_core::{ThemeColor, Workspace};
use gpui::{AppContext as _, Modifiers, Rgba};

use super::harness::{E2eHarness, committed_repository, run_git, temp_dir};
use crate::contrast::{MIN_CONTRAST, contrast};
use crate::pane_layout::TAB_BAR_HEIGHT_PX;
use crate::theme::tokens::{ACCENT_WIDTH_PX, TITLEBAR_HEIGHT_PX, TRAFFIC_LIGHT_RESERVE_PX};

pub(super) const SCENARIOS: &[(&str, fn())] = &[
    ("e2e_unified_titlebar", e2e_unified_titlebar),
    ("e2e_unified_titlebar_popup", e2e_unified_titlebar_popup),
    (
        "e2e_unified_titlebar_git_loading",
        e2e_unified_titlebar_git_loading,
    ),
];

type Image = (u32, u32, Vec<u8>);

/// 帯の中の、文字を探す上下の範囲。上端の線と下端の線を含めない。
const TEXT_TOP: f32 = 4.0;
const TEXT_BOTTOM: f32 = TITLEBAR_HEIGHT_PX - 4.0;

/// `(左, 上, 右, 下)` の画素の位置。撮影する画像の1画素ごとに調べる。
fn points((left, top, right, bottom): (f32, f32, f32, f32)) -> impl Iterator<Item = (f32, f32)> {
    let steps = |from: f32, to: f32| ((to - from) * 2.0).floor() as usize;
    (0..steps(top, bottom)).flat_map(move |row| {
        (0..steps(left, right))
            .map(move |column| (left + column as f32 * 0.5, top + row as f32 * 0.5))
    })
}

fn paints_exactly(
    harness: &E2eHarness,
    image: &Image,
    area: (f32, f32, f32, f32),
    color: Rgba,
) -> bool {
    points(area).any(|(x, y)| harness.is_exactly(image, x, y, color))
}

/// 信号ボタンを置く左上の領域が、帯の背景だけで塗られている。`divider` は、領域を横切る
/// サイドバーの区切り線のx座標。
#[track_caller]
fn assert_traffic_light_area_is_empty(harness: &E2eHarness, image: &Image, divider: Option<f32>) {
    let background = harness.theme().color(ThemeColor::TabInactiveBackground);
    let area = (
        0.0,
        ACCENT_WIDTH_PX,
        TRAFFIC_LIGHT_RESERVE_PX,
        TITLEBAR_HEIGHT_PX - 1.0,
    );
    let painted = points(area)
        .filter(|&(x, _)| divider.is_none_or(|divider| x < divider || x >= divider + 1.0))
        .find(|&(x, y)| !harness.is_exactly(image, x, y, background));
    assert_eq!(
        painted, None,
        "something is painted under the traffic lights"
    );
}

/// 信号ボタンの右の帯に、`color` の文字や印がある。
fn band_paints(harness: &E2eHarness, image: &Image, right: f32, color: Rgba) -> bool {
    let area = (TRAFFIC_LIGHT_RESERVE_PX, TEXT_TOP, right, TEXT_BOTTOM);
    paints_exactly(harness, image, area, color)
}

/// `area` の中の `color` に近い画素が占める横幅。なければ0。ポップアップの影がかかって
/// 少し暗くなった画素も数える。
fn painted_width(
    harness: &E2eHarness,
    image: &Image,
    area: (f32, f32, f32, f32),
    color: Rgba,
) -> f32 {
    let (left, right) = points(area)
        .filter(|&(x, y)| harness.is_painted(image, x, y, color))
        .fold(
            (f32::INFINITY, f32::NEG_INFINITY),
            |(left, right), (x, _)| (left.min(x), right.max(x)),
        );
    (right - left + 0.5).max(0.0)
}

/// 信号ボタンの下に置いた左上のペインの帯に、`color` のバッジが `whole` の幅で全部描かれている。
#[track_caller]
fn assert_badge_is_whole_below_traffic_lights(
    harness: &E2eHarness,
    image: &Image,
    right: f32,
    color: Rgba,
    whole: f32,
) {
    let area = (
        0.0,
        TITLEBAR_HEIGHT_PX + TEXT_TOP,
        right,
        TITLEBAR_HEIGHT_PX + TAB_BAR_HEIGHT_PX - TEXT_TOP,
    );
    let width = painted_width(harness, image, area, color);
    assert!(
        whole > 0.0 && (width - whole).abs() <= 1.0,
        "{width} of {whole}"
    );
}

fn e2e_unified_titlebar() {
    for (preset, config) in [
        ("mocha", ""),
        ("latte", "[theme]\npreset = \"catppuccin-latte\"\n"),
    ] {
        check_unified_titlebar(preset, config);
    }
}

fn check_unified_titlebar(preset: &str, config: &str) {
    let temp = committed_repository(&format!("titlebar_{preset}"), &["main.rs", "lib.rs"]);
    let lines: String = (1..=60).map(|n| format!("// line {n}\n")).collect();
    std::fs::write(temp.join("main.rs"), lines).expect("change main.rs");

    let mut workspace = Workspace::new();
    workspace.load_startup_config(Ok(Some(config.to_string())));
    workspace.open_launch_file(&temp.join("main.rs"), None, None);
    let mut harness = E2eHarness::open(workspace, 900.0, 400.0);
    let theme = harness.theme();
    let text = theme.color(ThemeColor::Text);
    let muted = theme.inactive_tab_text();
    let band = theme.color(ThemeColor::TabInactiveBackground);
    for color in [text, muted] {
        assert!(contrast(color, band) >= MIN_CONTRAST, "{preset}");
    }

    // 単一タブでは、帯にファイル名の見出しを置き、本文は帯の下から始める。
    let image = harness.capture(&format!("83_unified_titlebar_single_tab_{preset}"));
    assert_eq!(harness.line_top(0), TITLEBAR_HEIGHT_PX);
    assert_traffic_light_area_is_empty(&harness, &image, None);
    assert!(band_paints(&harness, &image, 200.0, text));
    assert!(harness.is_exactly(&image, 500.0, 5.0, band));
    assert!(harness.is_exactly(
        &image,
        500.0,
        TITLEBAR_HEIGHT_PX - 0.5,
        theme.color(ThemeColor::PanelBorder)
    ));

    harness.deactivate();
    let image = harness.capture(&format!("83_unified_titlebar_inactive_{preset}"));
    assert_traffic_light_area_is_empty(&harness, &image, None);
    assert!(band_paints(&harness, &image, 200.0, muted));
    assert!(!band_paints(&harness, &image, 200.0, text));
    harness.activate();

    // 全画面には信号ボタンがないため、見出しを左端に寄せる。
    harness.toggle_fullscreen();
    let image = harness.capture(&format!("83_unified_titlebar_fullscreen_{preset}"));
    let corner = (0.0, TEXT_TOP, TRAFFIC_LIGHT_RESERVE_PX, TEXT_BOTTOM);
    assert!(paints_exactly(&harness, &image, corner, text));
    harness.toggle_fullscreen();
    let image = harness.capture(&format!("83_unified_titlebar_windowed_again_{preset}"));
    assert_traffic_light_area_is_empty(&harness, &image, None);

    // 帯の分だけ低い本文に合わせて、カーソルへスクロールし、IMEの候補もカーソルに出す。
    harness.press_key("g", Some("G"), Modifiers::shift());
    harness.assert_cursor_in_active_pane();
    harness.press_key("a", Some("A"), Modifiers::shift());
    harness.compose("にほんご");
    let (line, _) = harness.cursor();
    assert_eq!(
        f32::from(harness.candidate_bounds().top()),
        harness.line_top(line)
    );
    harness.cancel_composition();
    harness.press_key("escape", None, Modifiers::none());
    harness.press_key("g", Some("g"), Modifiers::none());
    harness.press_key("g", Some("g"), Modifiers::none());

    // Gitビューは、変更一覧の見出しが帯を兼ねる。
    harness.press_key("space", Some(" "), Modifiers::none());
    harness.press_key("g", Some("g"), Modifiers::none());
    harness.cx.advance_clock(Duration::from_millis(50));
    harness.settle();
    let image = harness.capture(&format!("83_unified_titlebar_git_view_{preset}"));
    assert_traffic_light_area_is_empty(&harness, &image, None);
    assert!(band_paints(&harness, &image, 220.0, text));
    // 一覧の1行目は区分の見出しで、選択行は2行目。
    let selected_row = TITLEBAR_HEIGHT_PX + harness.line_height() * 1.5;
    assert!(harness.is_exactly(
        &image,
        5.0,
        selected_row,
        theme.color(ThemeColor::SelectedRow)
    ));
    harness.press_key("q", Some("q"), Modifiers::none());

    // 単一タブの見出しにも、未保存のドットを出す。
    let unsaved = theme.color(ThemeColor::DiffModified);
    harness.press_key("i", Some("i"), Modifiers::none());
    harness.type_text("x");
    harness.press_key("escape", None, Modifiers::none());
    let image = harness.capture(&format!("83_unified_titlebar_single_tab_unsaved_{preset}"));
    assert_traffic_light_area_is_empty(&harness, &image, None);
    assert!(band_paints(&harness, &image, 200.0, unsaved));
    harness.press_key("u", Some("u"), Modifiers::none());

    // 複数タブは同じ帯に置くため、本文の位置は変わらない。
    harness.command(&format!("e {}", temp.join("lib.rs").display()));
    let image = harness.capture(&format!("83_unified_titlebar_tabs_{preset}"));
    assert_eq!(harness.line_top(0), TITLEBAR_HEIGHT_PX);
    assert_traffic_light_area_is_empty(&harness, &image, None);
    let selected = theme.color(ThemeColor::TabActiveBackground);
    assert!(band_paints(&harness, &image, 300.0, selected));
    assert!(band_paints(&harness, &image, 300.0, text));

    // タブ一覧でも、非アクティブなウィンドウでは選択中のタブの名前を控えめにする。
    assert!(contrast(muted, selected) >= MIN_CONTRAST, "{preset}");
    let row = (TRAFFIC_LIGHT_RESERVE_PX, TEXT_TOP, 300.0, TEXT_TOP + 0.5);
    let columns: Vec<f32> = points(row)
        .filter(|&(x, y)| harness.is_exactly(&image, x, y, selected))
        .map(|(x, _)| x)
        .collect();
    let selected_tab = (
        columns[0],
        TEXT_TOP,
        columns[columns.len() - 1],
        TEXT_BOTTOM,
    );
    harness.deactivate();
    let image = harness.capture(&format!("83_unified_titlebar_tabs_inactive_{preset}"));
    assert!(paints_exactly(&harness, &image, selected_tab, muted));
    assert!(!band_paints(&harness, &image, 300.0, text));
    harness.activate();
    let image = harness.capture(&format!("83_unified_titlebar_tabs_active_again_{preset}"));
    assert!(paints_exactly(&harness, &image, selected_tab, text));

    // Gitビューのタブ一覧も帯に置き、見出しは帯の下で左端から始める。
    harness.press_key("space", Some(" "), Modifiers::none());
    harness.press_key("g", Some("g"), Modifiers::none());
    harness.cx.advance_clock(Duration::from_millis(50));
    harness.settle();
    let image = harness.capture(&format!("83_unified_titlebar_git_view_tabs_{preset}"));
    assert_traffic_light_area_is_empty(&harness, &image, None);
    let header = (
        4.0,
        TITLEBAR_HEIGHT_PX + 4.0,
        TRAFFIC_LIGHT_RESERVE_PX,
        TITLEBAR_HEIGHT_PX + 20.0,
    );
    assert!(paints_exactly(&harness, &image, header, text));
    harness.press_key("q", Some("q"), Modifiers::none());

    // サイドバーを開くと、サイドバーの見出しが信号ボタンを避け、タブ一覧は左端から始まる。
    harness.toggle_tree();
    let image = harness.capture(&format!("83_unified_titlebar_sidebar_{preset}"));
    assert_traffic_light_area_is_empty(&harness, &image, None);
    assert!(band_paints(&harness, &image, 232.0, text));
    let tabs = (244.0, TEXT_TOP, 244.0 + TRAFFIC_LIGHT_RESERVE_PX, 24.0);
    assert!(paints_exactly(&harness, &image, tabs, muted));

    // 開閉の途中は、サイドバーが覆っていない分だけタブ一覧の左を空ける。
    harness.cx.update(|cx| cx.set_reduce_motion(false));
    harness.toggle_tree();
    harness.cx.advance_clock(Duration::from_millis(80));
    harness.settle();
    let sidebar_width = f32::from(harness.panes()[0].1.left());
    assert!(
        sidebar_width > 0.0 && sidebar_width < TRAFFIC_LIGHT_RESERVE_PX,
        "{sidebar_width}"
    );
    let image = harness.capture(&format!("83_unified_titlebar_sidebar_closing_{preset}"));
    assert_traffic_light_area_is_empty(&harness, &image, Some(sidebar_width - 1.0));
    assert!(band_paints(&harness, &image, 300.0, muted));
    harness.cx.advance_clock(Duration::from_millis(300));
    harness.settle();
    harness.cx.update(|cx| cx.set_reduce_motion(true));

    // 分割では、左上のペインの帯だけが信号ボタンを避ける。
    harness.window_command("v");
    harness.window_command("s");
    let image = harness.capture(&format!("83_unified_titlebar_split_{preset}"));
    assert_traffic_light_area_is_empty(&harness, &image, None);
    let [(_, upper, _), (_, lower, _), (_, right, _)] = harness.panes()[..] else {
        panic!("{:?}", harness.panes());
    };
    assert_eq!(f32::from(upper.top()), 0.0);
    for pane in [lower, right] {
        let (left, top) = (f32::from(pane.left()), f32::from(pane.top()));
        let start = (left, top + 4.0, left + TRAFFIC_LIGHT_RESERVE_PX, top + 20.0);
        assert!(paints_exactly(&harness, &image, start, muted), "{pane:?}");
    }
    harness.window_command("o");
    assert_eq!(harness.panes().len(), 1);

    // 狭いウィンドウでも、タブの文字とバッジは信号ボタンに重ならない。
    harness.press_key("i", Some("i"), Modifiers::none());
    harness.type_text("y");
    harness.press_key("escape", None, Modifiers::none());
    std::fs::write(temp.join("lib.rs"), "changed\n").expect("change lib.rs");
    harness.refocus();
    harness.resize(360.0, 300.0);
    let conflict = theme.color(ThemeColor::StatusConflict);
    let image = harness.capture(&format!("83_unified_titlebar_narrow_{preset}"));
    assert_traffic_light_area_is_empty(&harness, &image, None);
    assert_eq!(harness.line_top(0), TITLEBAR_HEIGHT_PX);
    let band_area = (TRAFFIC_LIGHT_RESERVE_PX, TEXT_TOP, 360.0, TEXT_BOTTOM);
    let conflict_width = painted_width(&harness, &image, band_area, conflict);

    harness.window_command("v");
    let image = harness.capture(&format!("83_unified_titlebar_narrow_two_panes_{preset}"));
    assert_traffic_light_area_is_empty(&harness, &image, None);
    assert_eq!(harness.line_top(0), TITLEBAR_HEIGHT_PX);
    let left_pane = f32::from(harness.panes()[0].1.right());
    assert!(band_paints(&harness, &image, left_pane, conflict));

    // 3列では左上のペインの信号ボタンの右にバッジが収まらないため、帯を信号ボタンの下に置く。
    harness.window_command("v");
    assert_eq!(harness.panes().len(), 3);
    let image = harness.capture(&format!("83_unified_titlebar_narrow_split_{preset}"));
    assert_traffic_light_area_is_empty(&harness, &image, None);
    let below_traffic_lights = TITLEBAR_HEIGHT_PX + TAB_BAR_HEIGHT_PX;
    assert_eq!(harness.line_top(0), below_traffic_lights);
    let left_pane = f32::from(harness.panes()[0].1.right());
    assert_badge_is_whole_below_traffic_lights(
        &harness,
        &image,
        left_pane,
        conflict,
        conflict_width,
    );

    // 帯を下げたペインでも、スクロールの追従とIMEの候補は本文の位置に合う。
    harness.command(&format!("e {}", temp.join("main.rs").display()));
    harness.press_key("g", Some("G"), Modifiers::shift());
    harness.assert_cursor_in_active_pane();
    harness.press_key("a", Some("A"), Modifiers::shift());
    harness.compose("に");
    let (line, _) = harness.cursor();
    assert_eq!(
        f32::from(harness.candidate_bounds().top()),
        harness.line_top(line)
    );
    harness.cancel_composition();
    harness.press_key("escape", None, Modifiers::none());
    harness.command("only!");
    assert_eq!(harness.panes().len(), 1);

    // Gitビューのタブ一覧も、バッジが収まらなければ信号ボタンの下に置く。
    harness.resize(150.0, 300.0);
    harness.press_key("space", Some(" "), Modifiers::none());
    harness.press_key("g", Some("g"), Modifiers::none());
    harness.cx.advance_clock(Duration::from_millis(50));
    harness.settle();
    let image = harness.capture(&format!("83_unified_titlebar_narrow_git_view_{preset}"));
    assert_traffic_light_area_is_empty(&harness, &image, None);
    assert_badge_is_whole_below_traffic_lights(&harness, &image, 150.0, conflict, conflict_width);
    harness.press_key("q", Some("q"), Modifiers::none());

    // 削除のバッジも同じように残る。
    harness.resize(360.0, 300.0);
    harness.command(&format!("e {}", temp.join("lib.rs").display()));
    std::fs::remove_file(temp.join("lib.rs")).expect("remove lib.rs");
    harness.refocus();
    let deleted = theme.color(ThemeColor::StatusDeleted);
    let image = harness.capture(&format!("83_unified_titlebar_narrow_deleted_{preset}"));
    let deleted_width = painted_width(&harness, &image, band_area, deleted);
    harness.window_command("v");
    harness.window_command("v");
    let image = harness.capture(&format!(
        "83_unified_titlebar_narrow_split_deleted_{preset}"
    ));
    assert_traffic_light_area_is_empty(&harness, &image, None);
    let left_pane = f32::from(harness.panes()[0].1.right());
    assert_badge_is_whole_below_traffic_lights(&harness, &image, left_pane, deleted, deleted_width);
    harness.command("only!");
    assert_eq!(harness.panes().len(), 1);

    harness.toggle_tree();
    let image = harness.capture(&format!("83_unified_titlebar_narrow_sidebar_{preset}"));
    assert_traffic_light_area_is_empty(&harness, &image, None);
    assert!(band_paints(&harness, &image, 172.0, text));

    let _ = std::fs::remove_dir_all(&temp);
}

fn e2e_unified_titlebar_popup() {
    let temp = temp_dir("titlebar_popup");
    let path = temp.join("values.txt");
    let lines: Vec<String> = (1..=30)
        .map(|n| format!("value{n:02} := a line long enough to widen the popup {n}\n"))
        .collect();
    std::fs::write(&path, lines.concat()).expect("write values.txt");
    assert!(run_git(&temp, &["init", "-q"]));
    assert!(run_git(&temp, &["add", "-A"]));
    assert!(run_git(&temp, &["commit", "-q", "-m", "initial"]));
    // 20行を削除して、ペインの本文より高いハンクのプレビューを作る。
    let changed = [&lines[..1], &lines[21..]].concat().concat();
    std::fs::write(&path, changed).expect("change values.txt");

    let mut workspace = Workspace::new();
    workspace.open_launch_file(&path, None, None);
    let mut harness = E2eHarness::open(workspace, 360.0, 300.0);
    // 未保存のまま外部で書き換えて、競合のバッジを出す。
    harness.press_key("i", Some("i"), Modifiers::none());
    harness.type_text("x");
    harness.press_key("escape", None, Modifiers::none());
    std::fs::write(&path, "changed\n").expect("rewrite values.txt");
    harness.refocus();
    let conflict = harness.theme().color(ThemeColor::StatusConflict);
    let image = harness.capture("83_unified_titlebar_popup_single");
    let band_area = (TRAFFIC_LIGHT_RESERVE_PX, TEXT_TOP, 360.0, TEXT_BOTTOM);
    let conflict_width = painted_width(&harness, &image, band_area, conflict);
    harness.window_command("v");
    harness.window_command("v");
    let below_traffic_lights = TITLEBAR_HEIGHT_PX + TAB_BAR_HEIGHT_PX;
    assert_eq!(harness.line_top(0), below_traffic_lights);
    let left_pane = f32::from(harness.panes()[0].1.right());

    // 帯を下げた左のペインと、帯が低い右のペインのどちらで開いても、左の帯に重ねない。
    for (name, moves_right) in [("left", 0), ("right", 2)] {
        for _ in 0..moves_right {
            harness.window_command("l");
        }
        harness.press_key("space", Some(" "), Modifiers::none());
        harness.press_key("h", Some("h"), Modifiers::none());
        harness.press_key("p", Some("p"), Modifiers::none());
        let popup = harness.popup_bounds().expect("a hunk preview");
        let lines = harness.cx.read_entity(&harness.view, |view, _| {
            view.workspace.popup().expect("a popup").lines.len()
        });
        assert!(lines >= 10, "{lines}");
        // 帯より下の高さを使い切る長さのため、上端の制限が誤っていれば帯に重なる。
        let room = f32::from(harness.panes()[0].1.bottom()) - below_traffic_lights;
        let height = f32::from(popup.size.height);
        assert!(
            height > room - 2.0 * harness.line_height(),
            "{name}: {popup:?}"
        );
        assert!(f32::from(popup.left()) < left_pane, "{name}: {popup:?}");
        assert!(
            f32::from(popup.top()) >= below_traffic_lights,
            "{name}: {popup:?}"
        );
        let image = harness.capture(&format!("83_unified_titlebar_popup_{name}"));
        assert_traffic_light_area_is_empty(&harness, &image, None);
        assert_badge_is_whole_below_traffic_lights(
            &harness,
            &image,
            left_pane,
            conflict,
            conflict_width,
        );
    }

    let _ = std::fs::remove_dir_all(&temp);
}

fn e2e_unified_titlebar_git_loading() {
    let temp = committed_repository("titlebar_loading", &["main.rs"]);
    std::fs::write(temp.join("main.rs"), "changed\n").expect("change main.rs");
    let mut workspace = Workspace::new();
    workspace.open_launch_file(&temp.join("main.rs"), None, None);
    let mut harness = E2eHarness::open(workspace, 360.0, 300.0);
    let text = harness.theme().color(ThemeColor::Text);
    let open_without_loading = |harness: &mut E2eHarness| {
        harness.press_key_without_settling("space", Some(" "), Modifiers::none());
        harness.press_key_without_settling("g", Some("g"), Modifiers::none());
    };

    // 幅があれば、変更一覧の見出しの右端に取得中の表示を置く。
    let trailing = (170.0, TEXT_TOP, 212.0, TEXT_BOTTOM);
    open_without_loading(&mut harness);
    let image = harness.capture("83_unified_titlebar_git_loading");
    assert!(paints_exactly(&harness, &image, trailing, text));
    harness.settle();
    let image = harness.capture("83_unified_titlebar_git_loaded");
    assert!(!paints_exactly(&harness, &image, trailing, text));
    harness.press_key("q", Some("q"), Modifiers::none());

    // 信号ボタンの右に収まらないウィンドウでは、取得中の表示を省く。
    harness.resize(120.0, 300.0);
    open_without_loading(&mut harness);
    let image = harness.capture("83_unified_titlebar_git_loading_narrow");
    assert_traffic_light_area_is_empty(&harness, &image, None);

    let _ = std::fs::remove_dir_all(&temp);
}
