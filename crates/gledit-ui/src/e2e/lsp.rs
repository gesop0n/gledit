use std::ops::Range;
use std::time::Duration;

use gledit_core::{LocationPickerKind, Overlay, PaneId, ThemeColor, Workspace, file_uri};
use gpui::{AppContext as _, Bounds, Modifiers, Pixels, Rgba, px};

use super::harness::{E2eHarness, load_mock_go_server, temp_dir, write_mock_server};
use crate::theme::tokens::TITLEBAR_HEIGHT_PX;

pub(super) const SCENARIOS: &[(&str, fn())] = &[
    (
        "e2e_language_server_runs_with_the_app",
        e2e_language_server_runs_with_the_app,
    ),
    ("e2e_go_to_definition", e2e_go_to_definition),
    (
        "e2e_lsp_references_type_definition_implementation",
        e2e_lsp_references_type_definition_implementation,
    ),
    ("e2e_lsp_diagnostics", e2e_lsp_diagnostics),
    ("e2e_lsp_hover", e2e_lsp_hover),
    ("e2e_lsp_document_symbols", e2e_lsp_document_symbols),
    ("e2e_lsp_workspace_symbols", e2e_lsp_workspace_symbols),
];

/// 実際のプロセスを起動して、イベントの反映と終了時の停止を通す。
fn e2e_language_server_runs_with_the_app() {
    let temp = temp_dir("lsp");
    let source = temp.join("main.go");
    let other = temp.join("other.go");
    let mock = write_mock_server(&temp);
    let log = temp.join("received.log");
    std::fs::write(&source, "package main\n").expect("write main.go");
    std::fs::write(&other, "package main\n").expect("write other.go");

    let mut workspace = Workspace::new();
    load_mock_go_server(&mut workspace, &mock, &log);
    workspace.open_path(&source, None, None);
    let mut harness = E2eHarness::launch(workspace, true, 640.0, 300.0, None);
    // サーバーの出力は別のスレッドから届くため、実時間で待つ。
    harness.cx.allow_parking();
    for _ in 0..1000 {
        if harness.status() == "sh: mock warning" {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
        // イベントを分けて反映する場合の待ち時間は、時計を進めないと終わらない。
        harness.cx.advance_clock(crate::LSP_EVENT_YIELD);
        harness.settle();
    }
    assert_eq!(harness.status(), "sh: mock warning");

    // サーバーが受け取るまで実時間で待つ。送信の待ち時間は時計を進めて終わらせる。
    let wait_for = |harness: &mut E2eHarness, method: &str| {
        let method = format!(r#""method":"textDocument/{method}""#);
        for _ in 0..1000 {
            let received = std::fs::read_to_string(&log).unwrap_or_default();
            if received.contains(&method) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
            harness.cx.advance_clock(crate::LSP_SYNC_DEBOUNCE);
            harness.settle();
        }
        panic!("the server did not receive {method}");
    };
    wait_for(&mut harness, "didOpen");
    harness.command(&format!("e {}", other.display()));
    harness.press_key("A", Some("A"), Modifiers::shift());
    harness.type_text(" // x");
    harness.press_key("escape", None, Modifiers::none());
    wait_for(&mut harness, "didChange");
    harness.command("w");
    wait_for(&mut harness, "didSave");
    harness.command("bd");
    wait_for(&mut harness, "didClose");

    harness.command("q");
    // 停止を待つ間は、入力を受け付けない。
    harness.type_text("ix");
    assert_eq!(harness.text(), "package main");

    let running = |harness: &E2eHarness| {
        harness.cx.read_entity(&harness.view, |view, _| {
            view.workspace.has_running_language_servers()
        })
    };
    for _ in 0..1000 {
        if !running(&harness) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
        harness.cx.advance_clock(crate::LSP_EVENT_YIELD);
        harness.settle();
    }
    assert!(!running(&harness));

    let received = std::fs::read_to_string(&log).expect("read the received messages");
    let position = |method: &str| {
        received
            .lines()
            .position(|line| line.contains(&format!(r#""method":"{method}""#)))
    };
    assert!(
        position("initialize") < position("initialized"),
        "{received}"
    );
    let order = [
        "initialized",
        "textDocument/didOpen",
        "textDocument/didChange",
        "textDocument/didSave",
        "textDocument/didClose",
        "shutdown",
        "exit",
    ]
    .map(&position);
    assert!(
        order.iter().all(Option::is_some) && order.is_sorted(),
        "{order:?}: {received}"
    );

    let _ = std::fs::remove_dir_all(&temp);
}

/// `gd` の応答が移動と候補の一覧の描画に反映され、応答がなければ時間切れを知らせる。
fn e2e_go_to_definition() {
    let temp = temp_dir("definition");
    let temp = temp.canonicalize().expect("canonical temp project");
    std::fs::write(
        temp.join("main.go"),
        "package main\n\nfunc main() { helper() }\n",
    )
    .expect("write main.go");
    std::fs::write(
        temp.join("helper.go"),
        "package main\n\n/* 😀 */ func helper() {}\n",
    )
    .expect("write helper.go");
    let mock = write_mock_server(&temp);
    let log = temp.join("received.log");
    let definition = temp.join("received.log.definition");
    let location = |name: &str, line: usize, character: usize| {
        let position = format!(r#"{{"line":{line},"character":{character}}}"#);
        format!(
            r#"{{"uri":"{}","range":{{"start":{position},"end":{position}}}}}"#,
            file_uri(&temp.join(name))
        )
    };

    let mut workspace = Workspace::new_in_directory(&temp);
    load_mock_go_server(&mut workspace, &mock, &log);
    workspace.open_path(&temp.join("main.go"), Some(3), Some(15));
    let mut harness = E2eHarness::launch(workspace, true, 640.0, 300.0, None);
    harness.cx.allow_parking();
    // サーバーの出力は別のスレッドから届くため、実時間で待つ。要求が時間切れにならないように、
    // 時計はイベントを分けて反映する待ち時間だけ進める。
    let wait_until = |harness: &mut E2eHarness, done: &dyn Fn(&E2eHarness) -> bool| {
        for _ in 0..1000 {
            if done(harness) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
            harness.cx.advance_clock(crate::LSP_EVENT_YIELD);
            harness.settle();
        }
        panic!("the language server did not answer: {}", harness.status());
    };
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
    let overlay = |harness: &E2eHarness| {
        harness
            .cx
            .read_entity(&harness.view, |view, _| view.workspace.overlay())
    };
    let gd = |harness: &mut E2eHarness| {
        harness.press_key("g", Some("g"), Modifiers::none());
        harness.press_key("d", Some("d"), Modifiers::none());
    };
    wait_until(&mut harness, &|harness| {
        harness.status() == "sh: mock warning"
    });

    std::fs::write(&definition, location("helper.go", 2, 14)).expect("write the definition");
    gd(&mut harness);
    wait_until(&mut harness, &|harness| active_file(harness) == "helper.go");
    let helper = "/* 😀 */ func ".len();
    assert_eq!(harness.cursor(), (2, helper));
    harness.press_key("o", None, Modifiers::control());
    assert_eq!(active_file(&harness), "main.go");
    assert_eq!(harness.cursor(), (2, 14));

    let both = format!(
        "[{},{}]",
        location("main.go", 0, 8),
        location("helper.go", 2, 14)
    );
    std::fs::write(&definition, both).expect("write the definitions");
    gd(&mut harness);
    wait_until(&mut harness, &|harness| {
        overlay(harness) == Some(Overlay::LocationPicker(LocationPickerKind::Definitions))
    });
    harness.capture("32_definition_picker");
    // 応答で開いた検索欄へ、IMEを経由して入力できる。
    harness.type_text("help");
    harness.press_key("enter", None, Modifiers::none());
    assert_eq!(overlay(&harness), None);
    assert_eq!(active_file(&harness), "helper.go");
    assert_eq!(harness.cursor(), (2, helper));

    std::fs::write(&definition, "silent").expect("write the definition");
    gd(&mut harness);
    assert_eq!(harness.status(), "");
    harness.cx.advance_clock(crate::LSP_REQUEST_TIMEOUT);
    harness.settle();
    assert_eq!(harness.status(), "LSP: definition timed out");

    let _ = std::fs::remove_dir_all(&temp);
}

/// `gr` / `gy` / `gI` の応答が、移動と位置の候補の一覧の描画に反映される。
fn e2e_lsp_references_type_definition_implementation() {
    let temp = temp_dir("locations");
    let temp = temp.canonicalize().expect("canonical temp project");
    std::fs::write(
        temp.join("main.go"),
        "package main\n\ntype Greeter interface{ Greet() }\n\nfunc use(g Greeter) { g.Greet() }\n",
    )
    .expect("write main.go");
    std::fs::write(
        temp.join("english.go"),
        "package main\n\ntype English struct{}\n\nfunc (English) Greet() {}\n",
    )
    .expect("write english.go");
    let mock = write_mock_server(&temp);
    let log = temp.join("received.log");
    let location = |name: &str, line: usize, character: usize| {
        let position = format!(r#"{{"line":{line},"character":{character}}}"#);
        format!(
            r#"{{"uri":"{}","range":{{"start":{position},"end":{position}}}}}"#,
            file_uri(&temp.join(name))
        )
    };
    let answer = |method: &str, locations: &[String]| {
        std::fs::write(
            temp.join(format!("received.log.{method}")),
            format!("[{}]", locations.join(",")),
        )
        .expect("write the locations");
    };

    let mut workspace = Workspace::new_in_directory(&temp);
    load_mock_go_server(&mut workspace, &mock, &log);
    // `g.Greet()` の `Greet` にカーソルを置く。
    workspace.open_path(&temp.join("main.go"), Some(5), Some(25));
    let mut harness = E2eHarness::launch(workspace, true, 640.0, 300.0, None);
    harness.cx.allow_parking();
    let call = harness.cursor();
    let wait_until = |harness: &mut E2eHarness, done: &dyn Fn(&E2eHarness) -> bool| {
        for _ in 0..1000 {
            if done(harness) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
            harness.cx.advance_clock(crate::LSP_EVENT_YIELD);
            harness.settle();
        }
        panic!("the language server did not answer: {}", harness.status());
    };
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
    let overlay = |harness: &E2eHarness| {
        harness
            .cx
            .read_entity(&harness.view, |view, _| view.workspace.overlay())
    };
    let picker_state = |harness: &E2eHarness| {
        harness
            .cx
            .read_entity(&harness.view, |view, _| view.workspace.picker())
            .expect("the list is open")
    };
    let press = |harness: &mut E2eHarness, key: &str, modifiers: Modifiers| {
        let typed = if modifiers.shift {
            key.to_uppercase()
        } else {
            key.to_string()
        };
        harness.press_key("g", Some("g"), Modifiers::none());
        harness.press_key(key, Some(&typed), modifiers);
    };
    let open_list = |harness: &mut E2eHarness, key: &str, kind: LocationPickerKind| {
        let modifiers = if key == "i" {
            Modifiers::shift()
        } else {
            Modifiers::none()
        };
        press(harness, key, modifiers);
        wait_until(harness, &|harness| {
            overlay(harness) == Some(Overlay::LocationPicker(kind))
        });
    };
    wait_until(&mut harness, &|harness| {
        harness.status() == "sh: mock warning"
    });

    answer("references", &[location("english.go", 4, 15)]);
    open_list(&mut harness, "r", LocationPickerKind::References);
    assert_eq!(harness.cursor(), call);
    harness.press_key("enter", None, Modifiers::none());
    assert_eq!(overlay(&harness), None);
    assert_eq!(active_file(&harness), "english.go");
    assert_eq!(harness.cursor(), (4, 15));
    harness.press_key("o", None, Modifiers::control());
    assert_eq!(active_file(&harness), "main.go");
    assert_eq!(harness.cursor(), call);

    let both = [
        location("main.go", 2, 24),
        location("main.go", 4, 24),
        location("english.go", 4, 15),
    ];
    answer("references", &both);
    open_list(&mut harness, "r", LocationPickerKind::References);
    harness.capture("55_references_picker");
    harness.type_text("english");
    harness.press_key("enter", None, Modifiers::none());
    assert_eq!(active_file(&harness), "english.go");
    assert_eq!(harness.cursor(), (4, 15));
    harness.press_key("o", None, Modifiers::control());
    assert_eq!(harness.cursor(), call);

    answer("typeDefinition", &[location("main.go", 2, 5)]);
    press(&mut harness, "y", Modifiers::none());
    wait_until(&mut harness, &|harness| harness.cursor() == (2, 5));
    assert_eq!(overlay(&harness), None);
    harness.press_key("o", None, Modifiers::control());
    assert_eq!(harness.cursor(), call);

    answer(
        "implementation",
        &[location("english.go", 4, 15), location("main.go", 2, 24)],
    );
    open_list(&mut harness, "i", LocationPickerKind::Implementations);
    harness.capture("56_implementations_picker");
    harness.press_key("escape", None, Modifiers::none());
    assert_eq!(overlay(&harness), None);
    assert_eq!(harness.cursor(), call);

    answer(
        "typeDefinition",
        &[location("main.go", 2, 5), location("english.go", 2, 5)],
    );
    open_list(&mut harness, "y", LocationPickerKind::TypeDefinitions);
    harness.capture("57_type_definitions_picker");
    harness.press_key("escape", None, Modifiers::none());

    let many: Vec<String> = (0..2_001)
        .map(|line| location("main.go", line, 0))
        .collect();
    answer("references", &many);
    open_list(&mut harness, "r", LocationPickerKind::References);
    let state = picker_state(&harness);
    assert_eq!((state.total, state.truncated), (2_000, true));
    harness.capture("58_truncated_references_picker");
    harness.type_text("go:2000");
    assert_eq!(picker_state(&harness).matched, 1);
    harness.capture("59_truncated_references_filtered");
    harness.press_key("escape", None, Modifiers::none());

    let received = std::fs::read_to_string(&log).expect("read the received messages");
    let references: Vec<&str> = received
        .lines()
        .filter(|line| line.contains(r#""method":"textDocument/references""#))
        .collect();
    assert!(!references.is_empty(), "{received}");
    assert!(
        references
            .iter()
            .all(|line| line.contains(r#""context":{"includeDeclaration":true}"#)),
        "{references:?}"
    );

    let _ = std::fs::remove_dir_all(&temp);
}

/// 言語サーバーの診断を、全ペインの波線とステータスバーに描画し、`]d` / `[d` で移動する。
fn e2e_lsp_diagnostics() {
    let temp = temp_dir("diagnostics");
    let temp = temp.canonicalize().expect("canonical temp project");
    std::fs::write(
        temp.join("main.go"),
        "package main\n\nfunc main() {\n\t_ = \"😀\"; helper(x)\n\ty := 1\n}\n",
    )
    .expect("write main.go");
    let mock = write_mock_server(&temp);
    let log = temp.join("received.log");
    // `helper` はUTF-16の列 `11..17`、バイト位置 `13..19`。
    let diagnostic = |line: usize, start: usize, end: usize, severity: u8, message: &str| {
        let position = |character| format!(r#"{{"line":{line},"character":{character}}}"#);
        format!(
            r#"{{"range":{{"start":{},"end":{}}},"severity":{severity},"message":"{message}"}}"#,
            position(start),
            position(end)
        )
    };
    std::fs::write(
        temp.join("received.log.diagnostics"),
        format!(
            "[{},{}]",
            diagnostic(3, 11, 17, 1, "undefined: helper"),
            diagnostic(4, 1, 2, 2, "declared and not used: y")
        ),
    )
    .expect("write the diagnostics");

    let mut workspace = Workspace::new_in_directory(&temp);
    load_mock_go_server(&mut workspace, &mock, &log);
    workspace.open_path(&temp.join("main.go"), None, None);
    let mut harness = E2eHarness::launch(workspace, true, 760.0, 300.0, None);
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

    let (helper, _) = harness.token(3, "helper");
    let (variable, _) = harness.token(4, "y");
    let theme = harness.theme();
    let error = theme.color(ThemeColor::DiagnosticError);
    let warning = theme.color(ThemeColor::DiagnosticWarning);
    // 文字の色と区別するため、行の下端だけを調べる。
    let underlined = |harness: &E2eHarness,
                      image: &(u32, u32, Vec<u8>),
                      pane: PaneId,
                      line: usize,
                      columns: Range<usize>,
                      color: Rgba| {
        let (left, top) = harness.cell_in(pane, line, columns.start);
        let (right, _) = harness.cell_in(pane, line, columns.end);
        let height = harness.line_height();
        harness.region_paints(
            image,
            (left, top + height * 0.7, right, top + height),
            color,
        )
    };
    let pane = harness.active_pane();
    let image = harness.capture("33_diagnostics_underline");
    assert!(underlined(&harness, &image, pane, 3, helper.clone(), error));
    assert!(underlined(
        &harness,
        &image,
        pane,
        4,
        variable.clone(),
        warning
    ));
    // UTF-16の列で指定した範囲より前の `;` と、診断のない行には引かない。
    let semicolon = helper.start - 2..helper.start - 1;
    assert!(!underlined(&harness, &image, pane, 3, semicolon, error));
    assert!(!underlined(
        &harness,
        &image,
        pane,
        2,
        helper.clone(),
        error
    ));
    let counts_area = (760.0 - 90.0, 300.0 - 26.0, 760.0, 300.0);
    assert!(harness.region_paints(&image, counts_area, error));
    assert!(harness.region_paints(&image, counts_area, warning));

    let bracket_d = |harness: &mut E2eHarness, bracket: &str| {
        harness.press_key(bracket, Some(bracket), Modifiers::none());
        harness.press_key("d", Some("d"), Modifiers::none());
    };
    let message = |harness: &E2eHarness| {
        harness.cx.read_entity(&harness.view, |view, _| {
            view.workspace.diagnostic_message().map(str::to_string)
        })
    };
    bracket_d(&mut harness, "]");
    assert_eq!(harness.cursor(), (3, 13));
    assert_eq!(message(&harness).as_deref(), Some("undefined: helper"));
    bracket_d(&mut harness, "]");
    assert_eq!(harness.cursor(), (4, 1));
    assert_eq!(
        message(&harness).as_deref(),
        Some("declared and not used: y")
    );
    bracket_d(&mut harness, "]");
    assert_eq!(harness.cursor(), (3, 13));
    harness.press_key("o", None, Modifiers::control());
    assert_eq!(harness.cursor(), (4, 1));
    bracket_d(&mut harness, "[");
    assert_eq!(harness.cursor(), (3, 13));

    // 移動した後にカーソルを動かすと、カーソル位置の診断を表示する。
    harness.press_key("l", Some("l"), Modifiers::none());
    assert_eq!(harness.status(), "");
    assert_eq!(message(&harness).as_deref(), Some("undefined: helper"));
    harness.capture("34_diagnostic_message");

    harness.command("vsplit");
    let image = harness.capture("35_diagnostics_split");
    let panes = harness.panes();
    assert_eq!(panes.len(), 2, "{panes:?}");
    for (pane, ..) in panes {
        assert!(underlined(&harness, &image, pane, 3, helper.clone(), error));
        assert!(underlined(
            &harness,
            &image,
            pane,
            4,
            variable.clone(),
            warning
        ));
    }

    let _ = std::fs::remove_dir_all(&temp);
}

/// `K` の応答がカーソル位置に合わせたポップアップとして描かれ、`Esc`、リサイズ、ホイールで消える。
fn e2e_lsp_hover() {
    let temp = temp_dir("hover");
    let temp = temp.canonicalize().expect("canonical temp project");
    let mut source = String::from(
        "package main\n\nfunc main() { helper() }\n\nvar first, second = helper, last\n",
    );
    source.push_str(&"// filler\n".repeat(40));
    source.push_str("var bottom = helper\n");
    let bottom_line = source.lines().count() - 1;
    std::fs::write(temp.join("main.go"), source).expect("write main.go");
    let mock = write_mock_server(&temp);
    let log = temp.join("received.log");
    let hover = temp.join("received.log.hover");
    let documentation = concat!(
        r#"{"contents":{"kind":"markdown","value":"```go\nfunc helper()\n```\n\n"#,
        r#"helper prints a greeting to standard output."}}"#,
    );
    std::fs::write(&hover, documentation).expect("write the hover");

    let mut workspace = Workspace::new_in_directory(&temp);
    load_mock_go_server(&mut workspace, &mock, &log);
    workspace.open_path(&temp.join("main.go"), Some(3), Some(15));
    let mut harness = E2eHarness::launch(workspace, true, 640.0, 360.0, None);
    harness.cx.allow_parking();
    for _ in 0..1000 {
        if harness.status() == "sh: mock warning" {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
        harness.cx.advance_clock(crate::LSP_EVENT_YIELD);
        harness.settle();
    }
    assert_eq!(harness.status(), "sh: mock warning");

    // 応答を受けた画面の更新を確かめるため、テストからは描画せずに待つ。
    let show_hover = |harness: &mut E2eHarness| {
        harness.press_key("k", Some("K"), Modifiers::shift());
        for _ in 0..1000 {
            if let Some(bounds) = harness.popup_bounds() {
                return bounds;
            }
            std::thread::sleep(Duration::from_millis(10));
            harness.cx.advance_clock(crate::LSP_EVENT_YIELD);
            harness.cx.run_until_parked();
        }
        panic!("no popup: {}", harness.status());
    };
    let popup_lines = |harness: &E2eHarness| {
        harness.cx.read_entity(&harness.view, |view, _| {
            let popup = view.workspace.popup()?;
            let lines = popup.lines.iter().map(|line| line.text.clone());
            Some(lines.collect::<Vec<_>>())
        })
    };
    const INSET: (f32, f32) = (9.0, 5.0);
    let close = |actual: Pixels, expected: f32| {
        assert!(
            (f32::from(actual) - expected).abs() < 0.01,
            "{actual:?} != {expected}"
        );
    };
    let row = |popup: Bounds<Pixels>, line_height: f32, row: usize| {
        let top = f32::from(popup.top()) + INSET.1 + line_height * row as f32;
        (
            f32::from(popup.left()) + INSET.0,
            top,
            f32::from(popup.right()) - INSET.0,
            top + line_height,
        )
    };
    let line_height = harness.line_height();
    let (_, _, _, cell_width) = harness.metrics();
    let theme = harness.theme();

    let popup = show_hover(&mut harness);
    let (x, y) = harness.cell_in(harness.active_pane(), 2, 14);
    close(popup.left(), x);
    close(popup.top(), y + line_height);
    close(popup.size.height, line_height * 3.0 + INSET.1 * 2.0);
    assert_eq!(
        popup_lines(&harness).expect("popup"),
        [
            "func helper()",
            "",
            "helper prints a greeting to standard output.",
        ]
    );
    assert_eq!(harness.cursor(), (2, 14));
    let image = harness.capture("62_hover_popup");
    let inside = (
        f32::from(popup.right()) - 12.0,
        f32::from(popup.top()) + 3.0,
    );
    let panel = theme.color(ThemeColor::PanelBackground);
    assert!(harness.is_exactly(&image, inside.0, inside.1, panel));
    let text = theme.color(ThemeColor::Text);
    assert!(harness.region_paints(&image, row(popup, line_height, 0), text));

    harness.press_key("escape", None, Modifiers::none());
    assert_eq!(harness.popup_bounds(), None);
    let image = harness.capture("63_hover_closed");
    assert!(!harness.is_exactly(&image, inside.0, inside.1, panel));

    // 下端の行では、カーソルの直上に出る。
    harness.press_key("g", Some("G"), Modifiers::shift());
    harness.press_key("$", Some("$"), Modifiers::shift());
    assert_eq!(harness.cursor().0, bottom_line);
    let popup = show_hover(&mut harness);
    let (_, y) = harness.cell_in(harness.active_pane(), bottom_line, 0);
    close(popup.bottom(), y);
    harness.capture("64_hover_above_cursor");

    harness.resize(640.0, 400.0);
    assert_eq!(popup_lines(&harness), None);
    assert_eq!(harness.popup_bounds(), None);
    show_hover(&mut harness);
    harness.scroll_pixels(0.0, line_height * 3.0);
    assert_eq!(popup_lines(&harness), None);
    assert_eq!(harness.popup_bounds(), None);

    // 右側の狭いペインの右端では、幅を保ったまま左のペインへ広げる。
    harness.press_key("g", Some("g"), Modifiers::none());
    harness.press_key("g", Some("g"), Modifiers::none());
    for _ in 0..4 {
        harness.press_key("j", Some("j"), Modifiers::none());
    }
    harness.press_key("$", Some("$"), Modifiers::shift());
    harness.window_command("v");
    harness.window_command("l");
    let (pane, right, _) = harness.panes()[1];
    assert_eq!(harness.active_pane(), pane);
    let wide = popup.size.width;
    let popup = show_hover(&mut harness);
    let (x, y) = harness.cell_in(pane, harness.cursor().0, harness.cursor().1);
    assert_eq!(popup.size.width, wide);
    close(popup.right(), 640.0 - 8.0);
    close(popup.top(), y + line_height);
    assert!(popup.left() < right.left() && f32::from(popup.left()) < x);
    harness.capture("65_hover_clamped_in_split");

    // 全角文字は72列で折り返し、16行を超える分は行数だけを示す。
    let long = std::iter::once("\\u3042".repeat(40))
        .chain((1..20).map(|number| format!("{number}: \\u884c")))
        .collect::<Vec<_>>()
        .join("\\n");
    std::fs::write(&hover, format!(r#"{{"contents":"{long}"}}"#)).expect("write the hover");
    harness.resize(800.0, 480.0);
    let popup = show_hover(&mut harness);
    let lines = popup_lines(&harness).expect("popup");
    assert_eq!(lines.len(), 16);
    assert_eq!(lines[0], "あ".repeat(36));
    assert_eq!(lines[1], "あ".repeat(4));
    assert_eq!(lines[15], "… (6 more lines)");
    close(popup.size.width, cell_width * 72.0 + INSET.0 * 2.0);
    close(popup.size.height, line_height * 16.0 + INSET.1 * 2.0);
    let image = harness.capture("66_hover_truncated_cjk");
    assert!(harness.region_paints(&image, row(popup, line_height, 0), text));
    let note = row(popup, line_height, 15);
    let muted = crate::popup::row_text_color(&theme, gledit_core::PopupLineKind::Omission);
    assert!(harness.region_paints(&image, note, muted));
    assert!(!harness.region_paints(&image, note, text));

    // 狭く低いウィンドウでは、収まる列数で折り返し直し、収まる行数に省略して、欠けずに描く。
    harness.resize(480.0, 200.0);
    let popup = show_hover(&mut harness);
    let editor = harness
        .cx
        .read_entity(&harness.view, |view, _| view.layout.editor_area)
        .expect("painted editor");
    assert!(popup.left() >= px(8.0) && popup.right() <= px(480.0 - 8.0));
    assert!(popup.top() >= editor.top() + px(TITLEBAR_HEIGHT_PX));
    assert!(popup.bottom() <= editor.bottom());
    // 全角の行が、収まる幅でいちばん広い。
    let columns = ((480.0 - 8.0 * 2.0 - INSET.0 * 2.0) / cell_width) as usize;
    close(
        popup.size.width,
        cell_width * (columns / 2 * 2) as f32 + INSET.0 * 2.0,
    );
    let rows = (f32::from(popup.size.height) - INSET.1 * 2.0) / line_height;
    assert!(
        (rows - rows.round()).abs() < 0.001 && rows < 16.0,
        "{rows} rows"
    );
    let image = harness.capture("66b_hover_small_window");
    assert!(harness.region_paints(&image, row(popup, line_height, 0), text));
    let note = row(popup, line_height, rows.round() as usize - 1);
    assert!(harness.region_paints(&image, note, muted));
    assert!(!harness.region_paints(&image, note, text));

    // サイドバーの上のホイール操作でも閉じる。
    harness.resize(640.0, 360.0);
    harness.toggle_tree();
    harness.window_command("l");
    show_hover(&mut harness);
    let tree = harness.tree_bounds().expect("file tree");
    harness.scroll_at(tree.center(), 0.0, -line_height);
    assert_eq!(popup_lines(&harness), None);
    assert_eq!(harness.popup_bounds(), None);

    let _ = std::fs::remove_dir_all(&temp);
}

/// `<Space>s` の応答を種別と親を添えた一覧に描き、絞り込んで確定したシンボルへ移る。
fn e2e_lsp_document_symbols() {
    let temp = temp_dir("document_symbols");
    let temp = temp.canonicalize().expect("canonical temp project");
    std::fs::write(
        temp.join("main.go"),
        concat!(
            "package main\n\n",
            "type Greeter struct {\n\tname string\n}\n\n",
            "func (g Greeter) Greet() {}\n\n",
            "func 挨拶する() {}\n\n",
            "func main() {\n\tGreeter{}.Greet()\n}\n",
        ),
    )
    .expect("write main.go");
    let mock = write_mock_server(&temp);
    let log = temp.join("received.log");
    let symbol = |name: &str, kind: u8, line: usize, character: usize, children: &str| {
        let position = |character| format!(r#"{{"line":{line},"character":{character}}}"#);
        let range = |from| {
            format!(
                r#"{{"start":{},"end":{}}}"#,
                position(from),
                position(character + 1)
            )
        };
        format!(
            r#"{{"name":"{name}","kind":{kind},"range":{},"selectionRange":{},"children":[{children}]}}"#,
            range(0),
            range(character)
        )
    };
    // 模擬サーバーはASCIIだけを送れるため、日本語の名前はエスケープする。
    let symbols = [
        symbol("Greeter", 23, 2, 5, &symbol("name", 8, 3, 1, "")),
        symbol("(Greeter).Greet", 6, 6, 17, ""),
        symbol(r"\u6328\u62f6\u3059\u308b", 12, 8, 5, ""),
        symbol("main", 12, 10, 5, ""),
    ];
    std::fs::write(
        temp.join("received.log.documentSymbol"),
        format!("[{}]", symbols.join(",")),
    )
    .expect("write the symbols");

    let mut workspace = Workspace::new_in_directory(&temp);
    load_mock_go_server(&mut workspace, &mock, &log);
    workspace.open_path(&temp.join("main.go"), None, None);
    let mut harness = E2eHarness::launch(workspace, true, 640.0, 300.0, None);
    harness.cx.allow_parking();
    let wait_until = |harness: &mut E2eHarness, done: &dyn Fn(&E2eHarness) -> bool| {
        for _ in 0..1000 {
            if done(harness) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
            harness.cx.advance_clock(crate::LSP_EVENT_YIELD);
            harness.settle();
        }
        panic!("the language server did not answer: {}", harness.status());
    };
    let picker = |harness: &E2eHarness| {
        harness.cx.read_entity(&harness.view, |view, _| {
            let overlay = view.workspace.overlay();
            let counts = view
                .workspace
                .picker()
                .map(|state| (state.matched, state.total));
            (overlay, counts)
        })
    };
    wait_until(&mut harness, &|harness| {
        harness.status() == "sh: mock warning"
    });

    harness.press_key("space", Some(" "), Modifiers::none());
    harness.press_key("s", Some("s"), Modifiers::none());
    wait_until(&mut harness, &|harness| {
        picker(harness).0 == Some(Overlay::DocumentSymbolPicker)
    });
    assert_eq!(picker(&harness).1, Some((5, 5)));
    let image = harness.capture("81_document_symbols_picker");
    let theme = harness.theme();
    let exactly = |x, y, color| harness.is_exactly(&image, x, y, theme.color(color));
    // パネルは x=16..624。見出し帯は y=33..61、候補の1行目は y=97..119。
    assert!(exactly(400.0, 36.0, ThemeColor::PopupHeaderBackground));
    assert!(exactly(17.5, 108.0, ThemeColor::PaneAccent));
    assert!(exactly(17.5, 130.0, ThemeColor::PopupBackground));

    harness.type_text("greet method");
    assert_eq!(picker(&harness).1, Some((1, 5)));
    harness.capture("81_document_symbols_picker_filtered");
    harness.press_key("enter", None, Modifiers::none());
    assert_eq!(picker(&harness), (None, None));
    assert_eq!(harness.cursor(), (6, 17));
    harness.press_key("o", None, Modifiers::control());
    assert_eq!(harness.cursor(), (0, 0));

    let _ = std::fs::remove_dir_all(&temp);
}

fn e2e_lsp_workspace_symbols() {
    let temp = temp_dir("workspace_symbols");
    let temp = temp.canonicalize().expect("canonical temp project");
    std::fs::write(temp.join("main.go"), "package main\n\nfunc main() {}\n")
        .expect("write main.go");
    let greeter = temp.join("greeter.go");
    std::fs::write(
        &greeter,
        "package main\n\ntype Greeter struct{}\n\nfunc (g Greeter) Greet() {}\n",
    )
    .expect("write greeter.go");
    let mock = write_mock_server(&temp);
    let log = temp.join("received.log");
    let symbol = |name: &str,
                  kind: u8,
                  container: &str,
                  path: &std::path::Path,
                  line: usize,
                  column| {
        let position = format!(r#"{{"line":{line},"character":{column}}}"#);
        format!(
            r#"{{"name":"{name}","kind":{kind},"containerName":"{container}","location":{{"uri":"{}","range":{{"start":{position},"end":{position}}}}}}}"#,
            file_uri(path)
        )
    };
    let deep = temp.join("internal/infrastructure/persistence/greeter_snapshot_repository.go");
    let symbols = [
        symbol("Greeter", 23, "", &greeter, 2, 5),
        symbol("Greet", 6, "Greeter", &greeter, 4, 17),
        // 行に収まらない長さにして、名前と位置が残る省略を確認する。
        symbol(
            "SaveGreeterSnapshot",
            6,
            "GreeterSnapshotRepository",
            &deep,
            41,
            0,
        ),
    ];
    std::fs::write(
        temp.join("received.log.workspaceSymbol"),
        format!("[{}]", symbols.join(",")),
    )
    .expect("write the symbols");

    let mut workspace = Workspace::new_in_directory(&temp);
    load_mock_go_server(&mut workspace, &mock, &log);
    workspace.open_path(&temp.join("main.go"), None, None);
    let mut harness = E2eHarness::launch(workspace, true, 640.0, 300.0, None);
    harness.cx.allow_parking();
    let wait_until = |harness: &mut E2eHarness, done: &dyn Fn(&E2eHarness) -> bool| {
        for _ in 0..1000 {
            if done(harness) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
            harness.cx.advance_clock(crate::LSP_EVENT_YIELD);
            harness.settle();
        }
        panic!("the language server did not answer: {}", harness.status());
    };
    // 見出しの件数と、検索中かどうか。
    let picker = |harness: &E2eHarness| {
        harness.cx.read_entity(&harness.view, |view, _| {
            let state = view.workspace.picker();
            (
                view.workspace.overlay(),
                state.map(|state| (state.total, state.filtering)),
            )
        })
    };
    let requests = || {
        std::fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .filter(|line| line.contains(r#""method":"workspace/symbol""#))
            .map(str::to_string)
            .collect::<Vec<_>>()
    };
    let searched = (Some(Overlay::WorkspaceSymbolPicker), Some((3, false)));
    wait_until(&mut harness, &|harness| {
        harness.status() == "sh: mock warning"
    });

    harness.press_key("space", Some(" "), Modifiers::none());
    harness.press_key("s", Some("S"), Modifiers::shift());
    assert_eq!(
        picker(&harness),
        (Some(Overlay::WorkspaceSymbolPicker), Some((0, true)))
    );
    harness.capture("86_workspace_symbols_searching");
    harness
        .cx
        .advance_clock(crate::WORKSPACE_SYMBOL_DEBOUNCE - Duration::from_millis(1));
    harness.settle();
    // 送信されていた場合に、記録先へ書き込まれるまで待つ。
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(requests(), Vec::<String>::new());
    wait_until(&mut harness, &|harness| picker(harness) == searched);

    let image = harness.capture("86_workspace_symbols");
    let theme = harness.theme();
    let exactly = |x, y, color| harness.is_exactly(&image, x, y, theme.color(color));
    // パネルは x=16..624。見出し帯は y=33..61、候補の1行目は y=97..119。
    assert!(exactly(400.0, 36.0, ThemeColor::PopupHeaderBackground));
    assert!(exactly(17.5, 108.0, ThemeColor::PaneAccent));
    assert!(exactly(17.5, 130.0, ThemeColor::PopupBackground));

    // 待ち時間の間に続けて打った文字は、最後の検索語だけを要求する。
    harness.type_text("gre");
    wait_until(&mut harness, &|harness| picker(harness) == searched);
    let sent = requests();
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert!(sent[1].contains(r#""query":"gre""#), "{sent:?}");

    harness.press_key("n", None, Modifiers::control());
    harness.press_key("enter", None, Modifiers::none());
    assert_eq!(picker(&harness), (None, None));
    assert!(harness.text().contains("type Greeter struct"));
    assert_eq!(harness.cursor(), (4, 17));
    harness.capture("86_workspace_symbols_jumped");
    harness.press_key("o", None, Modifiers::control());
    assert!(harness.text().contains("func main()"));
    assert_eq!(harness.cursor(), (0, 0));

    let _ = std::fs::remove_dir_all(&temp);
}
