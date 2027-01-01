//! Insertモードの補完の候補一覧（ADR-0057）のシナリオ。

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use gledit_core::{ThemeColor, Workspace};
use gpui::{AppContext as _, Bounds, Modifiers, Pixels};

use super::harness::{E2eHarness, temp_dir, write_mock_server};

pub(super) const SCENARIOS: &[(&str, fn())] = &[
    (
        "e2e_lsp_completion_accepts_and_undoes",
        e2e_lsp_completion_accepts_and_undoes,
    ),
    (
        "e2e_lsp_completion_closes_for_ime_input",
        e2e_lsp_completion_closes_for_ime_input,
    ),
    (
        "e2e_lsp_completion_redraws_when_the_response_arrives",
        e2e_lsp_completion_redraws_when_the_response_arrives,
    ),
];

const SOURCE: &str = "package main\n\nfunc main() {\n\t\n}\n";
/// 候補一覧の枠と余白の、左右と上下の幅。
const INSET: (f32, f32) = (9.0, 5.0);

/// 模擬サーバーが返す候補。12件あり、一覧は10行でスクロールする。
fn candidates() -> String {
    let functions = [
        "Errorf", "Printf", "Println", "Print", "Scan", "Scanf", "Scanln", "Sprint", "Sprintf",
        "Sprintln", "Sscan", "Sscanf",
    ];
    let items: Vec<String> = functions
        .iter()
        .enumerate()
        .map(|(index, name)| {
            format!(
                r#"{{"label":"{name}","kind":3,"detail":"func(a ...any)","sortText":"{index:02}"}}"#
            )
        })
        .collect();
    format!(r#"{{"isIncomplete":false,"items":[{}]}}"#, items.join(","))
}

const RESOLVED: &str = concat!(
    r#"{"label":"Println","additionalTextEdits":[{"range":"#,
    r#"{"start":{"line":1,"character":0},"end":{"line":1,"character":0}},"#,
    r#""newText":"import \"fmt\"\n"}]}"#,
);

/// 模擬サーバーと `preset` の配色を使い、`main.go` のインデントの末尾にカーソルを置いて開く。
fn open(temp: &Path, preset: &str) -> E2eHarness {
    std::fs::write(temp.join("main.go"), SOURCE).expect("write main.go");
    let mock = write_mock_server(temp);
    let log = temp.join("received.log");
    std::fs::write(temp.join("received.log.completion"), candidates()).expect("write items");
    std::fs::write(temp.join("received.log.completionResolve"), RESOLVED)
        .expect("write the resolved item");

    let mut workspace = Workspace::new_in_directory(temp);
    workspace.load_startup_config(Ok(Some(format!(
        "[theme]\npreset = \"{preset}\"\n\
         [languages.go]\nlsp = {{ program = 'sh', args = ['{}', '{}'] }}\n",
        mock.display(),
        log.display()
    ))));
    workspace.open_path(&temp.join("main.go"), Some(4), Some(1));
    let mut harness = E2eHarness::launch(workspace, true, 720.0, 420.0, None);
    // サーバーの出力は別のスレッドから届くため、実時間で待つ。
    harness.cx.allow_parking();
    wait_until(&mut harness, |harness| {
        harness.status() == "sh: mock warning"
    });
    harness
}

fn wait_until(harness: &mut E2eHarness, done: impl Fn(&E2eHarness) -> bool) {
    for _ in 0..1000 {
        harness.settle();
        if done(harness) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
        harness.cx.advance_clock(crate::LSP_EVENT_YIELD);
    }
    panic!("timed out: {}", harness.status());
}

fn wait_for_list(harness: &mut E2eHarness) -> Bounds<Pixels> {
    wait_until(harness, |harness| harness.completion_bounds().is_some());
    harness.completion_bounds().expect("a completion list")
}

/// 候補一覧の `row` 行目の範囲。
fn row_area(list: Bounds<Pixels>, line_height: f32, row: usize) -> (f32, f32, f32, f32) {
    let top = f32::from(list.top()) + INSET.1 + line_height * row as f32;
    (
        f32::from(list.left()) + INSET.0,
        top,
        f32::from(list.right()) - INSET.0,
        top + line_height,
    )
}

/// `row` 行目が選択の色と左端の線で、ほかの行がポップアップの背景色で描かれているか。
fn assert_selected(
    harness: &E2eHarness,
    image: &(u32, u32, Vec<u8>),
    list: Bounds<Pixels>,
    row: usize,
) {
    let theme = harness.theme();
    let surface = theme
        .color(ThemeColor::Background)
        .blend(theme.color(ThemeColor::PopupBackground));
    let selected = surface.blend(theme.color(ThemeColor::SelectedRow));
    let line_height = harness.line_height();
    // 文字が届かない、右の余白の中。
    let x = f32::from(list.right()) - INSET.0 + 2.0;
    for index in [0, 1] {
        let (_, top, _, _) = row_area(list, line_height, index);
        let expected = if index == row { selected } else { surface };
        assert!(
            harness.is_exactly(image, x, top + line_height / 2.0, expected),
            "row {index}"
        );
    }
    let (_, top, _, _) = row_area(list, line_height, row);
    assert!(harness.is_exactly(
        image,
        f32::from(list.left()) + 2.0,
        top + line_height / 2.0,
        theme.color(ThemeColor::PaneAccent),
    ));
    let text = theme.color(ThemeColor::Text);
    assert!(harness.region_paints(image, row_area(list, line_height, row), text));
}

fn cursor_column(harness: &E2eHarness) -> usize {
    harness.cx.read_entity(&harness.view, |view, _| {
        let head = view.workspace.view().selection().head;
        view.workspace
            .document()
            .buffer()
            .byte_to_display_column(head, view.workspace.tab_width())
            .0
    })
}

fn e2e_lsp_completion_accepts_and_undoes() {
    let temp = temp_dir("completion");
    let temp = temp.canonicalize().expect("canonical temp project");
    let mut harness = open(&temp, "catppuccin-mocha");
    let line_height = harness.line_height();
    let height = |rows: usize| line_height * rows as f32 + INSET.1 * 2.0;

    harness.press_key("A", Some("A"), Modifiers::shift());
    harness.type_text("fmt.");
    let list = wait_for_list(&mut harness);
    let (x, y) = harness.cell_in(harness.active_pane(), 3, cursor_column(&harness));
    assert!((f32::from(list.left()) - x).abs() < 0.01, "{list:?} {x}");
    assert!((f32::from(list.top()) - (y + line_height)).abs() < 0.01);
    assert_eq!(f32::from(list.size.height), height(10));
    let image = harness.capture("88_lsp_completion_mocha");
    assert_selected(&harness, &image, list, 0);

    harness.press_key("n", None, Modifiers::control());
    let image = harness.capture("88_lsp_completion_next");
    assert_selected(&harness, &image, list, 1);

    // 上へ移って末尾を選ぶと、一覧がスクロールする。
    harness.press_key("p", None, Modifiers::control());
    harness.press_key("up", None, Modifiers::none());
    let image = harness.capture("88_lsp_completion_scrolled");
    let list = harness.completion_bounds().expect("a completion list");
    let (_, top, _, _) = row_area(list, line_height, 9);
    let accent = harness.theme().color(ThemeColor::PaneAccent);
    assert!(harness.is_exactly(
        &image,
        f32::from(list.left()) + 2.0,
        top + line_height / 2.0,
        accent
    ));

    harness.type_text("Print");
    let list = harness.completion_bounds().expect("a completion list");
    assert_eq!(f32::from(list.size.height), height(3));
    harness.press_key("down", None, Modifiers::none());
    harness.press_key("tab", None, Modifiers::none());
    wait_until(&mut harness, |harness| harness.text().contains("Println"));
    assert_eq!(
        harness.text(),
        "package main\nimport \"fmt\"\n\nfunc main() {\n\tfmt.Println\n}"
    );
    assert_eq!(harness.completion_bounds(), None);
    harness.capture("88_lsp_completion_accepted");

    harness.press_key("escape", None, Modifiers::none());
    harness.press_key("u", Some("u"), Modifiers::none());
    assert_eq!(harness.text(), SOURCE.trim_end_matches('\n'));
}

fn e2e_lsp_completion_closes_for_ime_input() {
    let temp = temp_dir("completion_ime");
    let temp = temp.canonicalize().expect("canonical temp project");
    let mut harness = open(&temp, "catppuccin-latte");

    harness.press_key("A", Some("A"), Modifiers::shift());
    harness.press_key("space", None, Modifiers::control());
    let list = wait_for_list(&mut harness);
    let image = harness.capture("88_lsp_completion_latte");
    assert_selected(&harness, &image, list, 0);

    harness.compose("にほんご");
    assert_eq!(harness.completion_bounds(), None);
    harness.capture("88_lsp_completion_ime");
    let composing = harness.text();
    for key in ["tab", "enter", "up", "down"] {
        harness.press_key(key, None, Modifiers::none());
    }
    harness.press_key("n", None, Modifiers::control());
    harness.press_key("space", None, Modifiers::control());
    assert_eq!(harness.text(), composing);
    assert_eq!(harness.completion_bounds(), None);
}

/// 描き直しを要求した時点の、補完の番号と一覧の有無。
type Redraws = Rc<RefCell<Vec<(u64, bool)>>>;

/// `settle` は描画し直すため、描き直しの要求を確かめられない。描画せずに、`expected` の状態で
/// 要求されるまで待つ。
fn wait_for_redraw(harness: &mut E2eHarness, redraws: &Redraws, expected: (u64, bool)) {
    for _ in 0..1000 {
        harness.cx.run_until_parked();
        if redraws.borrow().contains(&expected) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
        harness.cx.advance_clock(crate::LSP_EVENT_YIELD);
    }
    panic!("no redraw for {expected:?}: {:?}", redraws.borrow());
}

fn e2e_lsp_completion_redraws_when_the_response_arrives() {
    let temp = temp_dir("completion_redraw");
    let temp = temp.canonicalize().expect("canonical temp project");
    let mut harness = open(&temp, "catppuccin-mocha");
    // 続きを打つと要求し直す一覧にして、表示したまま候補が置き換わるようにする。
    let respond_with = |labels: &[&str]| {
        let items: Vec<String> = labels
            .iter()
            .map(|label| format!(r#"{{"label":"{label}"}}"#))
            .collect();
        let list = format!(r#"{{"isIncomplete":true,"items":[{}]}}"#, items.join(","));
        std::fs::write(temp.join("received.log.completion"), list).expect("write items");
    };
    respond_with(&["Print", "Println"]);
    harness.press_key("A", Some("A"), Modifiers::shift());
    let redraws = Redraws::default();
    let recorded = redraws.clone();
    harness.cx.update(|app| {
        app.observe(&harness.view, move |view, app| {
            let workspace = &view.read(app).workspace;
            recorded.borrow_mut().push((
                workspace.completion_revision(),
                workspace.completion_menu().is_some(),
            ));
        })
        .detach();
    });

    harness.press_key_without_settling("space", None, Modifiers::control());
    wait_for_redraw(&mut harness, &redraws, (1, true));

    // 打った後の構文解析などでも描き直すため、それらを終えてから応答を受け取る。
    let hold = temp.join("received.log.completionHold");
    std::fs::write(&hold, "").expect("hold the response");
    respond_with(&["Printf"]);
    harness.type_without_settling('P');
    harness.cx.run_until_parked();
    harness.cx.advance_clock(Duration::from_secs(1));
    harness.cx.run_until_parked();
    redraws.borrow_mut().clear();
    std::fs::remove_file(&hold).expect("release the response");
    wait_for_redraw(&mut harness, &redraws, (2, true));
    harness.cx.read_entity(&harness.view, |view, _| {
        let menu = view.workspace.completion_menu().expect("a completion list");
        assert_eq!(menu.row_count(), 1);
        assert_eq!(menu.row(0).label, "Printf");
    });
}
