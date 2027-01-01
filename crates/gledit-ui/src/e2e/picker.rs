use std::time::Duration;

use gledit_core::{Overlay, ThemeColor, Workspace};
use gpui::{AppContext as _, Modifiers};

use super::harness::{E2eHarness, load_mock_go_server, temp_dir, write_mock_server};

pub(super) const GREP_SCENARIOS: &[(&str, fn())] =
    &[("e2e_project_grep_picker", e2e_project_grep_picker)];

pub(super) const DIAGNOSTICS_SCENARIOS: &[(&str, fn())] =
    &[("e2e_diagnostics_picker", e2e_diagnostics_picker)];

fn e2e_project_grep_picker() {
    let temp = temp_dir("grep");
    std::fs::create_dir_all(temp.join("src")).expect("create temp project");
    std::fs::write(
        temp.join("README.md"),
        "# gledit\n\nFind the Needle here.\n",
    )
    .expect("write README.md");
    std::fs::write(
        temp.join("src/main.rs"),
        "fn main() {\n    let needle = 1;\n\tprintln!(\"針は {needle} です\");\n}\n",
    )
    .expect("write main.rs");

    let mut workspace = Workspace::new_in_directory(&temp);
    workspace.open_path(&temp.join("README.md"), None, None);
    let mut harness = E2eHarness::open(workspace, 760.0, 420.0);
    harness.press_key("l", Some("l"), Modifiers::none());
    harness.press_key("l", Some("l"), Modifiers::none());

    harness.press_key("space", Some(" "), Modifiers::none());
    harness.press_key("/", Some("/"), Modifiers::none());
    harness.type_text("needle");
    let grep_state = |harness: &E2eHarness| {
        harness.cx.read_entity(&harness.view, |view, _| {
            let picker = view.workspace.picker().expect("grep picker");
            (
                view.workspace.overlay(),
                picker.query,
                picker.filtering,
                picker.matched,
            )
        })
    };
    // 走査はデバウンスするため、時計を進めるまで結果は出ない。
    assert_eq!(
        grep_state(&harness),
        (Some(Overlay::GrepPicker), "needle".to_string(), true, 0)
    );
    harness.cx.advance_clock(Duration::from_millis(150));
    harness.settle();
    assert_eq!(
        grep_state(&harness),
        (Some(Overlay::GrepPicker), "needle".to_string(), false, 3)
    );
    harness.capture("21_grep_picker");

    // 3件目は、タブと日本語の後ろにある。
    harness.press_key("n", None, Modifiers::control());
    harness.press_key("n", None, Modifiers::control());
    harness.press_key("enter", None, Modifiers::none());
    let active_file = |harness: &E2eHarness| {
        harness.cx.read_entity(&harness.view, |view, _| {
            let file = view.workspace.file().expect("a file is open");
            file.path
                .file_name()
                .expect("file name")
                .to_string_lossy()
                .into_owned()
        })
    };
    assert_eq!(active_file(&harness), "main.rs");
    let column = "\tprintln!(\"針は {".len();
    assert_eq!(harness.cursor(), (2, column));

    harness.press_key("o", None, Modifiers::control());
    assert_eq!(active_file(&harness), "README.md");
    assert_eq!(harness.cursor(), (0, 2));
    let _ = std::fs::remove_dir_all(&temp);
}

/// `<Space>d` の一覧が開いている全文書の診断を描画し、幅の狭いウィンドウでもメッセージを残す。
fn e2e_diagnostics_picker() {
    let temp = temp_dir("diagnostics_picker");
    let nested = "internal/persistence/repository/user_account_repository.go";
    std::fs::create_dir_all(temp.join("internal/persistence/repository"))
        .expect("create temp project");
    let temp = temp.canonicalize().expect("canonical temp project");
    let source = "package main\n\nfunc main() {\n\thelper(x)\n\ty := 1\n}\n";
    std::fs::write(temp.join("go.mod"), "module example\n").expect("write go.mod");
    std::fs::write(temp.join("main.go"), source).expect("write main.go");
    std::fs::write(temp.join(nested), source).expect("write the nested file");
    let mock = write_mock_server(&temp);
    let log = temp.join("received.log");
    let diagnostic = |line: usize, severity: u8, message: &str| {
        let position = |character| format!(r#"{{"line":{line},"character":{character}}}"#);
        format!(
            r#"{{"range":{{"start":{},"end":{}}},"severity":{severity},"message":"{message}"}}"#,
            position(1),
            position(2)
        )
    };
    std::fs::write(
        temp.join("received.log.diagnostics"),
        format!(
            "[{},{},{},{}]",
            diagnostic(3, 1, "undefined: helper"),
            diagnostic(
                4,
                2,
                "declared and not used: y is never read after this assignment"
            ),
            diagnostic(2, 3, "main could be simplified"),
            diagnostic(0, 4, "package comment is missing")
        ),
    )
    .expect("write the diagnostics");

    let mut workspace = Workspace::new_in_directory(&temp);
    load_mock_go_server(&mut workspace, &mock, &log);
    workspace.open_path(&temp.join("main.go"), None, None);
    let mut harness = E2eHarness::launch(workspace, true, 760.0, 360.0, None);
    harness.cx.allow_parking();
    harness.command(&format!("e {nested}"));
    harness.command("e main.go");
    let published = |harness: &E2eHarness| {
        harness.cx.read_entity(&harness.view, |view, _| {
            view.workspace.diagnostics_revision()
        })
    };
    // サーバーの出力は別のスレッドから届くため、実時間で待つ。
    for _ in 0..1000 {
        if published(&harness) == 2 {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
        harness.cx.advance_clock(crate::LSP_EVENT_YIELD);
        harness.settle();
    }
    assert_eq!(published(&harness), 2, "{}", harness.status());

    let open_list = |harness: &mut E2eHarness| {
        harness.press_key("space", Some(" "), Modifiers::none());
        harness.press_key("d", Some("d"), Modifiers::none());
    };
    let listed = |harness: &E2eHarness| {
        harness.cx.read_entity(&harness.view, |view, _| {
            let overlay = view.workspace.overlay();
            let total = view.workspace.picker().map(|state| state.total);
            (overlay, total)
        })
    };
    open_list(&mut harness);
    assert_eq!(
        listed(&harness),
        (Some(Overlay::DiagnosticsPicker), Some(8))
    );
    let image = harness.capture("69_diagnostics_picker");
    let theme = harness.theme();
    // 幅760pxではパネルが中央の640pxになる。行の先頭の重要度の文字だけを調べる。
    let severity_column = (73.0, 60.0, 82.0, 300.0);
    for color in [ThemeColor::DiagnosticError, ThemeColor::DiagnosticWarning] {
        assert!(harness.region_paints(&image, severity_column, theme.color(color)));
    }

    harness.type_text("repository helper");
    harness.press_key("enter", None, Modifiers::none());
    assert_eq!(listed(&harness), (None, None));
    assert_eq!(harness.cursor(), (3, 1));
    let active = harness.cx.read_entity(&harness.view, |view, _| {
        view.workspace.file().map(|file| file.path.clone())
    });
    assert_eq!(active, Some(temp.join(nested)));
    harness.press_key("o", None, Modifiers::control());
    assert_eq!(harness.cursor(), (0, 0));

    harness.resize(420.0, 360.0);
    open_list(&mut harness);
    harness.capture("70_diagnostics_picker_narrow");
    // 長いパスの2行目でも、メッセージの一致した文字がパネル内に描かれる。パスは `helper` に
    // 一致しないため、強調の色はメッセージだけに付く。
    harness.type_text("helper");
    let image = harness.capture("70_diagnostics_picker_narrow_filtered");
    let second_row = (45.0, 118.0, 400.0, 136.0);
    assert!(harness.region_paints(&image, second_row, theme.color(ThemeColor::PickerMatch)));

    let _ = std::fs::remove_dir_all(&temp);
}
