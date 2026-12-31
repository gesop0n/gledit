//! GPUI のヘッドレス Metal レンダラと実 CoreText を使った UI E2E テスト。
//!
//! Nix サンドボックスや GPU なしの環境で普段の `cargo test` を壊さないよう、
//! `--features e2e` 指定時のみコンパイルし `#[ignore]` で明示実行する。
//! 環境変数 `GLEDIT_E2E_SCREENSHOT_DIR` を指定すると描画結果の PNG を保存する。

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gledit_core::{DisplayColumn, Workspace};
use gpui::{
    App, AppContext as _, Entity, EntityInputHandler, HeadlessAppContext, KeyBinding, KeyDownEvent,
    Keystroke, Modifiers, PlatformInput, ScrollDelta, ScrollEvent, ScrollSource, TouchPhase,
    WindowHandle, point, px, size,
};

use crate::layout::gutter_width;
use crate::{GleditAppView, OpenFilePicker, Paste, Quit, Save};

struct E2eHarness {
    cx: HeadlessAppContext,
    window: WindowHandle<GleditAppView>,
    view: Entity<GleditAppView>,
}

impl E2eHarness {
    fn open(workspace: Workspace, width: f32, height: f32) -> Self {
        let text_system = gpui_platform::current_platform(true).text_system();
        let mut cx = HeadlessAppContext::with_platform(
            text_system,
            Arc::new(()),
            gpui_platform::current_headless_renderer,
        );
        cx.update(|app: &mut App| {
            app.bind_keys([
                KeyBinding::new("cmd-q", Quit, None),
                KeyBinding::new("cmd-s", Save, Some("Gledit")),
                KeyBinding::new("cmd-v", Paste, Some("Gledit")),
                KeyBinding::new("cmd-p", OpenFilePicker, Some("Gledit")),
            ]);
        });

        let window = cx
            .open_window(size(px(width), px(height)), |window, app| {
                app.new(|cx| GleditAppView::new(workspace, window, cx))
            })
            .expect("open headless Metal window");
        let view = window.entity(&cx).expect("root GleditAppView");
        let mut harness = Self { cx, window, view };
        harness.settle();
        harness
    }

    fn settle(&mut self) {
        self.cx.run_until_parked();
        self.draw();
    }

    fn draw(&mut self) {
        self.cx
            .update_window(self.window.into(), |_, window, app| {
                let _ = window.draw(app);
            })
            .expect("draw window");
    }

    fn press_key(&mut self, key: &str, key_char: Option<&str>, modifiers: Modifiers) {
        let event = PlatformInput::KeyDown(KeyDownEvent {
            keystroke: Keystroke {
                modifiers,
                key: key.to_string(),
                key_char: key_char.map(str::to_string),
            },
            is_held: false,
            prefer_character_input: false,
        });
        self.cx
            .update_window(self.window.into(), |_, window, app| {
                let _ = window.dispatch_event(event, app);
            })
            .expect("dispatch key event");
        self.settle();
    }

    fn scroll_pixels(&mut self, dx: f32, dy: f32) {
        let event = PlatformInput::Scroll(ScrollEvent {
            position: point(px(200.0), px(120.0)),
            delta: ScrollDelta::Pixels(point(px(dx), px(dy))),
            modifiers: Modifiers::none(),
            touch_phase: TouchPhase::Moved,
            source: ScrollSource::Pointer,
        });
        self.cx
            .update_window(self.window.into(), |_, window, app| {
                let _ = window.dispatch_event(event, app);
            })
            .expect("dispatch scroll event");
        self.settle();
    }

    fn capture(&mut self, name: &str) -> (u32, u32, Vec<u8>) {
        self.draw();
        let image = self
            .cx
            .capture_screenshot(self.window.into())
            .expect("capture Metal headless screenshot");
        if let Ok(dir) = std::env::var("GLEDIT_E2E_SCREENSHOT_DIR") {
            let dir = PathBuf::from(dir);
            std::fs::create_dir_all(&dir).expect("create screenshot directory");
            image
                .save(dir.join(format!("{name}.png")))
                .expect("save E2E screenshot PNG");
        }
        let (w, h) = image.dimensions();
        (w, h, image.into_raw())
    }
}

/// ヘッドレス Metal E2E シナリオを macOS メインスレッド上で順に実行する。
pub fn run_all() {
    let cases: [(&str, fn()); 4] = [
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
    ];

    for (name, case) in cases {
        eprint!("e2e::{name} ... ");
        case();
        eprintln!("ok");
    }
}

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
    let temp = std::env::temp_dir().join(format!("gledit_e2e_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&temp);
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
