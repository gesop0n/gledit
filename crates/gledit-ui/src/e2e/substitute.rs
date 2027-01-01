use std::time::Duration;

use gledit_core::{BackgroundKind, Workspace};
use gpui::{AppContext as _, Modifiers};

use super::harness::{E2eHarness, temp_dir};

pub(super) const SCENARIOS: &[(&str, fn())] = &[
    ("e2e_substitute_confirm", e2e_substitute_confirm),
    (
        "e2e_regex_search_and_grep_mode",
        e2e_regex_search_and_grep_mode,
    ),
];

fn e2e_substitute_confirm() {
    let text = "let needle = 1;\nlet other = needle + needle;\n// 日本語の needle\n";
    let mut harness = E2eHarness::open(Workspace::from_text(text), 640.0, 300.0);

    harness.command("%s/needle/thread/gc");

    assert_eq!(
        harness.status_path().as_deref(),
        Some("Replace with 'thread'? (y/n/a/q) [1/4]")
    );
    assert_eq!(
        harness.highlights(BackgroundKind::ActiveSearchMatch),
        [(0, 4..10)]
    );
    assert_eq!(harness.highlights(BackgroundKind::SearchMatch).len(), 3);
    let confirming = harness.capture("71_substitute_confirm");

    // 答えのキーは、IMEの入力欄へ渡らない。
    harness.type_text("yny");
    assert_eq!(harness.text(), text);
    assert_eq!(
        harness.status_path().as_deref(),
        Some("Replace with 'thread'? (y/n/a/q) [4/4]")
    );
    harness.type_text("q");

    assert_eq!(
        harness.text(),
        "let thread = 1;\nlet other = needle + thread;\n// 日本語の needle\n"
    );
    assert_eq!(harness.status(), "2 substitutions on 2 lines");
    assert_eq!(harness.status_path(), None);
    assert!(harness.highlights(BackgroundKind::SearchMatch).is_empty());
    let applied = harness.capture("72_substitute_applied");
    // 確認中の候補の背景は、適用した後に消える。
    assert_ne!(
        harness.cell_color(&confirming, 0, 9),
        harness.cell_color(&applied, 0, 9)
    );
    harness.type_text("u");
    assert_eq!(harness.text(), text);

    // 幅が足りなくても、置換後の文字列を省略して、答えのキーと番号を残す。
    let mut narrow = E2eHarness::open(Workspace::from_text("a"), 420.0, 200.0);
    narrow.command(&format!("s/a/{}end/c", "long replacement ".repeat(8)));
    let prompt = narrow.status_path().expect("a fitted prompt");
    assert!(prompt.starts_with("Replace with '…"), "{prompt}");
    assert!(prompt.ends_with("end'? (y/n/a/q) [1/1]"), "{prompt}");
}

/// `Ctrl+r` で切り替えた正規表現の検索を、コマンドラインの左端とGrepの見出しに示し、不正な
/// 正規表現の理由を入力欄の隣に表示する。長い検索語でも、`[re]` は入力欄と一緒にスクロール
/// しない。
fn e2e_regex_search_and_grep_mode() {
    let temp = temp_dir("regex_mode");
    std::fs::create_dir_all(&temp).expect("create temp project");
    std::fs::write(temp.join("notes.txt"), "alpha = 1\nbeta = 22\n").expect("write notes.txt");
    let mut workspace = Workspace::new_in_directory(&temp);
    workspace.open_path(&temp.join("notes.txt"), None, None);
    let mut harness = E2eHarness::open(workspace, 640.0, 300.0);
    let command_line = |harness: &E2eHarness| {
        harness.cx.read_entity(&harness.view, |view, _| {
            let line = view.layout.command_line.as_ref().expect("command line");
            (
                line.shaped.text.to_string(),
                view.workspace.search_input_error(),
            )
        })
    };

    harness.press_key("/", Some("/"), Modifiers::none());
    let fixed_left = harness.command_line_bounds().left();
    harness.press_key("r", None, Modifiers::control());
    // `[re]` の分だけ、入力欄が右へ寄る。
    let regex_left = harness.command_line_bounds().left();
    assert!(regex_left > fixed_left, "{regex_left:?} <= {fixed_left:?}");
    harness.type_text("(\\d+");
    assert_eq!(
        command_line(&harness),
        (
            "/(\\d+".to_string(),
            Some("Invalid regex: unclosed group".to_string())
        )
    );
    harness.capture("84_regex_search_error");

    // 入力欄が横へスクロールしても、`[re]` の位置は変わらない。
    let long = "x".repeat(80);
    harness.type_text(&long);
    let (bounds_left, text_left) = harness.cx.read_entity(&harness.view, |view, _| {
        let line = view.layout.command_line.as_ref().expect("command line");
        (line.bounds.left(), line.text_origin.x)
    });
    assert!(text_left < bounds_left, "{text_left:?} >= {bounds_left:?}");
    assert_eq!(bounds_left, regex_left);
    harness.capture("84_regex_search_long");
    for _ in 0..long.len() {
        harness.press_key("backspace", None, Modifiers::none());
    }

    harness.type_text(")");
    assert_eq!(command_line(&harness), ("/(\\d+)".to_string(), None));
    // 入力中の検索はデバウンスするため、時計を進めるまで一致は出ない。
    harness.cx.advance_clock(Duration::from_millis(50));
    harness.settle();
    assert_eq!(
        harness.highlights(BackgroundKind::SearchMatch),
        [(0, 8..9), (1, 7..9)]
    );
    harness.capture("84_regex_search_matches");
    harness.press_key("enter", None, Modifiers::none());
    assert_eq!(harness.cursor(), (0, 8));

    // 空の一致は、行末の文字の次の1セルを塗る。
    harness.press_key("/", Some("/"), Modifiers::none());
    harness.press_key("r", None, Modifiers::control());
    harness.type_text("$");
    harness.cx.advance_clock(Duration::from_millis(50));
    harness.settle();
    harness.press_key("enter", None, Modifiers::none());
    let zero_width = harness.capture("84_regex_zero_width");
    assert_ne!(
        harness.cell_color(&zero_width, 1, 9),
        harness.cell_color(&zero_width, 1, 10)
    );

    harness.press_key("space", Some(" "), Modifiers::none());
    harness.press_key("/", Some("/"), Modifiers::none());
    harness.press_key("r", None, Modifiers::control());
    harness.type_text("= \\d{2}$");
    harness.cx.advance_clock(Duration::from_millis(150));
    harness.settle();
    let picker = harness.cx.read_entity(&harness.view, |view, _| {
        let picker = view.workspace.picker().expect("grep picker");
        (picker.regex, picker.matched)
    });
    assert_eq!(picker, (true, 1));
    harness.capture("84_regex_grep_picker");
    let _ = std::fs::remove_dir_all(&temp);
}
