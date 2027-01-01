use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use gledit_core::{Overlay, ThemeColor, Workspace};
use gpui::{AppContext as _, Modifiers, Rgba, point, px};

use super::harness::{E2eHarness, temp_dir};
use crate::contrast::{MIN_CONTRAST, contrast};
use crate::pane_layout::TAB_BAR_HEIGHT_PX;
use crate::replace_preview::PreviewTheme;
use crate::theme::tokens::TITLEBAR_HEIGHT_PX;

pub(super) const SCENARIOS: &[(&str, fn())] = &[
    (
        "e2e_project_replace_from_the_grep_picker",
        e2e_project_replace_from_the_grep_picker,
    ),
    (
        "e2e_project_replace_command_in_latte_and_narrow_window",
        e2e_project_replace_command_in_latte_and_narrow_window,
    ),
    (
        "e2e_project_replacement_input_in_a_narrow_window",
        e2e_project_replacement_input_in_a_narrow_window,
    ),
    (
        "e2e_project_replace_preview_below_a_two_row_titlebar",
        e2e_project_replace_preview_below_a_two_row_titlebar,
    ),
];

const SOURCE: &str = "fn greet(name: &str) {\n    let greeting = format!(\"hello {name}\");\n    println!(\"{greeting}\");\n}\n";
const NOTES: &str = "# greeting\n\n挨拶の greeting を画面に出す。\n";

/// 開いている `src/app.rs` と、開いていない `notes.md` を持つプロジェクト。
fn project(name: &str) -> (PathBuf, Workspace) {
    let temp = temp_dir(name);
    fs::create_dir_all(temp.join(".git")).expect("create temp repository");
    fs::create_dir_all(temp.join("src")).expect("create temp project");
    fs::write(temp.join("src/app.rs"), SOURCE).expect("write app.rs");
    fs::write(temp.join("notes.md"), NOTES).expect("write notes.md");
    let mut workspace = Workspace::new_in_directory(&temp);
    workspace.open_path(&temp.join("src/app.rs"), None, None);
    (temp, workspace)
}

fn overlay(harness: &E2eHarness) -> Option<Overlay> {
    harness
        .cx
        .read_entity(&harness.view, |view, _| view.workspace.overlay())
}

/// プレビューの `(ラベル, 置き換えの数, 開いている文書)`。
fn previewed(harness: &E2eHarness) -> Vec<(String, usize, bool)> {
    harness.cx.read_entity(&harness.view, |view, _| {
        let preview = view.workspace.replace_preview().expect("replace preview");
        preview
            .files
            .iter()
            .map(|file| (file.label.clone(), file.changes, file.open))
            .collect()
    })
}

/// プレビューの文字が、描く背景のすべてで読める明暗差であること。
fn assert_preview_is_readable(harness: &E2eHarness) {
    let theme = harness.cx.read_entity(&harness.view, |view, _| {
        PreviewTheme::new(&view.theme, &view.workspace.config().theme)
    });
    let check = |name: &str, color: Rgba, background: Rgba| {
        let ratio = contrast(color, background);
        assert!(ratio >= MIN_CONTRAST, "{name}: {ratio}");
    };
    check("text", theme.text, theme.panel);
    check("header text", theme.text, theme.header);
    check("muted", theme.muted, theme.panel);
    check("header count", theme.muted, theme.header);
    check("warning", theme.warning, theme.panel);
    for (side, colors) in [("removed", theme.removed), ("added", theme.added)] {
        check(side, theme.text, colors.row);
        check(side, theme.text, colors.highlight);
        check(side, theme.muted, colors.row);
        check(side, colors.marker, colors.row);
        assert_ne!(
            colors.highlight, colors.row,
            "{side}: highlight is invisible"
        );
    }
}

fn e2e_project_replace_from_the_grep_picker() {
    let (temp, workspace) = project("replace_grep");
    let mut harness = E2eHarness::open(workspace, 760.0, 420.0);
    harness.press_key("space", Some(" "), Modifiers::none());
    harness.press_key("/", Some("/"), Modifiers::none());
    harness.type_text("greeting");
    harness.cx.advance_clock(Duration::from_millis(150));
    harness.settle();

    harness.press_key("h", None, Modifiers::control());

    assert_eq!(overlay(&harness), None);
    let command_line = |harness: &E2eHarness| {
        harness.cx.read_entity(&harness.view, |view, _| {
            let line = view.layout.command_line.as_ref().expect("command line");
            line.shaped.text.to_string()
        })
    };
    assert_eq!(command_line(&harness), "with: ");
    // 置換後の文字列は、IMEを経由して入力欄へ渡る。
    harness.type_text("welcome");
    assert_eq!(command_line(&harness), "with: welcome");
    harness.capture("89_project_replace_input");

    harness.press_key("enter", None, Modifiers::none());
    // 確定した `Enter` を押し続けても、表示したプレビューは適用しない。
    harness.repeat_key("enter", None);
    harness.repeat_key("y", Some("y"));

    assert_eq!(overlay(&harness), Some(Overlay::ReplacePreview));
    assert_eq!(
        previewed(&harness),
        [
            ("notes.md".to_string(), 2, false),
            ("src/app.rs".to_string(), 2, true)
        ]
    );
    assert_preview_is_readable(&harness);
    harness.capture("89_project_replace_preview_mocha");

    // プレビュー中の打鍵は、本文へ届かない。
    harness.type_text("ix");
    assert_eq!(harness.text(), SOURCE.trim_end());
    harness.press_key("y", Some("y"), Modifiers::none());

    assert_eq!(overlay(&harness), None);
    assert_eq!(harness.status(), "Edited 2 files (1 saved, 1 unsaved)");
    assert_eq!(
        harness.text(),
        SOURCE.replace("greeting", "welcome").trim_end()
    );
    assert_eq!(
        fs::read_to_string(temp.join("notes.md")).expect("read notes.md"),
        NOTES.replace("greeting", "welcome")
    );
    assert_eq!(
        fs::read_to_string(temp.join("src/app.rs")).expect("read app.rs"),
        SOURCE
    );
    harness.capture("89_project_replace_applied");
    let _ = fs::remove_dir_all(&temp);
}

fn e2e_project_replace_command_in_latte_and_narrow_window() {
    let (temp, mut workspace) = project("replace_command");
    workspace.load_startup_config(Ok(Some(
        "[theme]\npreset = 'catppuccin-latte'\n".to_string(),
    )));
    let mut harness = E2eHarness::open(workspace, 760.0, 420.0);

    harness.command(r"replace/gree(\w+)/wel$1/r");

    assert_eq!(overlay(&harness), Some(Overlay::ReplacePreview));
    assert_preview_is_readable(&harness);
    harness.capture("89_project_replace_preview_latte");

    // 一覧が収まらない大きさでは、ホイールで残りを表示する。
    harness.resize(420.0, 260.0);
    let top = harness.capture("89_project_replace_preview_narrow");
    harness.scroll_at(point(px(210.0), px(150.0)), 0.0, -110.0);
    let scrolled = harness.capture("89_project_replace_preview_scrolled");
    let list = (24.0, 110.0, 396.0, 190.0);
    assert_ne!(
        harness.region_pixels(&top, list),
        harness.region_pixels(&scrolled, list)
    );

    harness.press_key("escape", None, Modifiers::none());

    assert_eq!(overlay(&harness), None);
    assert_eq!(harness.status(), "Replace canceled, nothing changed");
    assert_eq!(
        fs::read_to_string(temp.join("notes.md")).expect("read notes.md"),
        NOTES
    );
    assert_eq!(harness.text(), SOURCE.trim_end());
    let _ = fs::remove_dir_all(&temp);
}

fn e2e_project_replacement_input_in_a_narrow_window() {
    let (temp, workspace) = project("replace_narrow_input");
    let mut harness = E2eHarness::open(workspace, 360.0, 320.0);
    harness.press_key("space", Some(" "), Modifiers::none());
    harness.press_key("/", Some("/"), Modifiers::none());
    harness.type_text(r#"let\s+greeting\s*=\s*format!\("hello"#);
    harness.press_key("r", None, Modifiers::control());
    harness.press_key("h", None, Modifiers::control());
    harness.type_text("welcome");
    harness.compose("にほんご");

    let input = harness.command_line_bounds();
    assert!(input.size.width >= px(140.0), "{input:?}");
    assert!(input.right() <= px(360.0), "{input:?}");
    harness.capture("89_project_replace_input_narrow");
    let _ = fs::remove_dir_all(&temp);
}

fn e2e_project_replace_preview_below_a_two_row_titlebar() {
    let (temp, mut workspace) = project("replace_titlebar");
    fs::write(temp.join("other.txt"), "other\n").expect("write other.txt");
    workspace.open_path(&temp.join("other.txt"), None, None);
    let mut harness = E2eHarness::open(workspace, 760.0, 360.0);
    // 未保存のまま外部で書き換えて競合のバッジを出し、3列に分割する。
    harness.press_key("i", Some("i"), Modifiers::none());
    harness.type_text("x");
    harness.press_key("escape", None, Modifiers::none());
    fs::write(temp.join("other.txt"), "changed\n").expect("rewrite other.txt");
    harness.refocus();
    harness.window_command("v");
    harness.window_command("v");
    let conflict = harness.theme().color(ThemeColor::StatusConflict);
    let headers = TITLEBAR_HEIGHT_PX + TAB_BAR_HEIGHT_PX;

    // 狭い幅では、帯を信号ボタンの下に置く。
    harness.resize(360.0, 360.0);
    assert_eq!(harness.line_top(0), headers);
    let tabs = (
        0.0,
        TITLEBAR_HEIGHT_PX,
        f32::from(harness.panes()[0].1.right()),
        headers,
    );
    let reference = harness.capture("89_project_replace_titlebar");
    let badge = harness.painted_width(&reference, tabs, conflict);
    assert!(badge > 0.0);

    // 帯が1段の幅で開いたプレビューは、幅を縮めた直後の描画から、下がった帯の下に置く。
    harness.resize(760.0, 360.0);
    assert_eq!(harness.line_top(0), TITLEBAR_HEIGHT_PX);
    harness.command("replace/greeting/welcome");
    assert_eq!(overlay(&harness), Some(Overlay::ReplacePreview));
    let image = harness.capture_first_frame_after_resize(
        360.0,
        360.0,
        "89_project_replace_preview_two_row_titlebar",
    );
    assert_eq!(harness.painted_width(&image, tabs, conflict), badge);
    let _ = fs::remove_dir_all(&temp);
}
