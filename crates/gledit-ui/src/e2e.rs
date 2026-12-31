//! GPUI のヘッドレス Metal レンダラと実 CoreText を使った UI E2E テスト。
//!
//! Nix サンドボックスや GPU なしの環境で普段の `cargo test` を壊さないよう、
//! `--features e2e` 指定時のみコンパイルし `#[ignore]` で明示実行する。
//! 環境変数 `GLEDIT_E2E_SCREENSHOT_DIR` を指定すると描画結果の PNG を保存する。

use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gledit_core::{
    BackgroundKind, ByteOffset, DiffLineKind, DiffRowKind, DisplayColumn, PaneFocus, TextStyleKind,
    TokenKind, VimMode, Workspace,
};
use gpui::{
    App, AppContext as _, ClipboardItem, Entity, EntityInputHandler, HeadlessAppContext,
    KeyBinding, KeyDownEvent, Keystroke, Modifiers, PlatformInput, Rgba, ScrollDelta, ScrollEvent,
    ScrollSource, TouchPhase, WindowHandle, point, px, size,
};

use crate::git_view::HEADER_HEIGHT_PX;
use crate::layout::{LINE_HEIGHT_PX, gutter_width};
use crate::{CopySelection, GleditAppView, OpenFilePicker, Paste, Quit, Save, theme};

struct E2eHarness {
    cx: HeadlessAppContext,
    window: WindowHandle<GleditAppView>,
    view: Entity<GleditAppView>,
    /// ウィンドウの論理幅。撮影した画像の拡大率を求める。
    width: f32,
}

impl E2eHarness {
    fn open(workspace: Workspace, width: f32, height: f32) -> Self {
        Self::open_with_clipboard(workspace, width, height, None)
    }

    /// 起動する前にクリップボードへ `clipboard` を入れておく。
    fn open_with_clipboard(
        workspace: Workspace,
        width: f32,
        height: f32,
        clipboard: Option<&str>,
    ) -> Self {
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
                KeyBinding::new("cmd-c", CopySelection, Some("Gledit")),
                KeyBinding::new("cmd-v", Paste, Some("Gledit")),
                KeyBinding::new("cmd-p", OpenFilePicker, Some("Gledit")),
            ]);
            if let Some(text) = clipboard {
                app.write_to_clipboard(ClipboardItem::new_string(text.to_string()));
            }
        });

        let window = cx
            .open_window(size(px(width), px(height)), |window, app| {
                app.new(|cx| GleditAppView::new(workspace, window, cx))
            })
            .expect("open headless Metal window");
        let view = window.entity(&cx).expect("root GleditAppView");
        let mut harness = Self {
            cx,
            window,
            view,
            width,
        };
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

    /// テキスト入力を受け付ける状態で文字を打つ。`press_key` と違い、IMEを経由して入力欄へ
    /// 渡る。
    fn type_text(&mut self, text: &str) {
        for ch in text.chars() {
            let keystroke = Keystroke {
                modifiers: Modifiers::none(),
                key: ch.to_string(),
                key_char: Some(ch.to_string()),
            };
            self.cx
                .update_window(self.window.into(), |_, window, app| {
                    window.dispatch_keystroke(keystroke, app);
                })
                .expect("type text");
            self.settle();
        }
    }

    fn cursor(&self) -> (usize, usize) {
        self.cx.read_entity(&self.view, |view, _| {
            let head = view.workspace.view().selection().head;
            let point = view.workspace.document().buffer().byte_to_point(head);
            (point.line, point.byte_col)
        })
    }

    fn text(&self) -> String {
        self.cx.read_entity(&self.view, |view, _| {
            let buffer = view.workspace.document().buffer();
            buffer.slice_to_string(ByteOffset::ZERO..buffer.byte_len())
        })
    }

    fn status(&self) -> String {
        self.cx.read_entity(&self.view, |view, _| {
            view.workspace
                .status_message()
                .unwrap_or_default()
                .to_string()
        })
    }

    /// 描画する行にある、`kind` の背景の行と範囲。
    fn highlights(&self, kind: BackgroundKind) -> Vec<(usize, Range<usize>)> {
        self.cx.read_entity(&self.view, |view, _| {
            let line_count = view.workspace.document().buffer().line_count();
            view.workspace
                .visible_lines(0..line_count)
                .into_iter()
                .flat_map(|line| {
                    line.bg_highlights
                        .into_iter()
                        .filter(|highlight| highlight.kind == kind)
                        .map(move |highlight| (line.line_index, highlight.range))
                })
                .collect()
        })
    }

    fn clipboard(&mut self) -> Option<String> {
        self.cx
            .update(|app| app.read_from_clipboard().and_then(|item| item.text()))
    }

    /// テストプラットフォームのクリップボードはメモリ上にあり、OSのものは変わらない。
    fn set_clipboard(&mut self, text: &str) {
        let item = ClipboardItem::new_string(text.to_string());
        self.cx.update(|app| app.write_to_clipboard(item));
    }

    /// 撮影した画像の、`line` 行目の表示列 `column` のセルの色。文字と重ならない上端を読む。
    fn cell_color(&self, image: &(u32, u32, Vec<u8>), line: usize, column: usize) -> [u8; 4] {
        let (x, y) = self.cx.read_entity(&self.view, |view, _| {
            let rendered = view
                .layout
                .visible_lines
                .iter()
                .find(|rendered| rendered.line_index == line)
                .expect("rendered line");
            let x: f32 = (rendered.text_origin.x + view.layout.column_x(column)).into();
            let y: f32 = rendered.text_origin.y.into();
            (x + view.layout.cell_width / 2.0, y + 1.0)
        });
        let (image_width, _, raw) = image;
        let scale = *image_width as f32 / self.width;
        let index = ((y * scale) as usize * *image_width as usize + (x * scale) as usize) * 4;
        raw[index..index + 4].try_into().expect("RGBA pixel")
    }

    /// `line` 行目で最初に現れる `needle` の、表示列の範囲と見た目。
    fn token(&self, line: usize, needle: &str) -> (Range<usize>, TextStyleKind) {
        self.cx.read_entity(&self.view, |view, _| {
            let visible = view.workspace.visible_lines(line..line + 1).remove(0);
            let text = visible.display.text();
            let start = text.find(needle).expect("needle in line");
            let style = visible
                .style_spans
                .iter()
                .find(|span| span.range.contains(&start))
                .expect("styled span")
                .style;
            let columns =
                visible.display.column_of(start)..visible.display.column_of(start + needle.len());
            (columns, style)
        })
    }

    /// 撮影した画像の、`line` 行目の表示列 `columns` に、`color` に近い画素があるか。
    fn paints_color(
        &self,
        image: &(u32, u32, Vec<u8>),
        line: usize,
        columns: Range<usize>,
        color: Rgba,
    ) -> bool {
        let (left, right, top) = self.cx.read_entity(&self.view, |view, _| {
            let rendered = view
                .layout
                .visible_lines
                .iter()
                .find(|rendered| rendered.line_index == line)
                .expect("rendered line");
            let x =
                |column| -> f32 { (rendered.text_origin.x + view.layout.column_x(column)).into() };
            let top: f32 = rendered.text_origin.y.into();
            (x(columns.start), x(columns.end), top)
        });
        let (image_width, _, raw) = image;
        let image_width = *image_width as usize;
        let scale = image_width as f32 / self.width;
        let pixels = |from: f32, to: f32| (from * scale) as usize..(to * scale) as usize;
        let target = [color.r, color.g, color.b].map(|channel| (channel * 255.0).round() as i32);
        pixels(top, top + LINE_HEIGHT_PX).any(|y| {
            pixels(left, right).any(|x| {
                let at = (y * image_width + x) * 4;
                raw[at..at + 3]
                    .iter()
                    .zip(target)
                    .all(|(&channel, target)| (i32::from(channel) - target).abs() <= 24)
            })
        })
    }

    /// 撮影した画像の、ウィンドウ上の位置 `(x, y)` の色が `color` に近いか。
    fn is_painted(&self, image: &(u32, u32, Vec<u8>), x: f32, y: f32, color: Rgba) -> bool {
        let (image_width, _, raw) = image;
        let scale = *image_width as f32 / self.width;
        let at = ((y * scale) as usize * *image_width as usize + (x * scale) as usize) * 4;
        let target = [color.r, color.g, color.b].map(|channel| (channel * 255.0).round() as i32);
        raw[at..at + 3]
            .iter()
            .zip(target)
            .all(|(&channel, target)| (i32::from(channel) - target).abs() <= 24)
    }

    /// 撮影した画像の、`line` 行目のガターに `kind` の差分の印があるか。
    fn has_diff_marker(
        &self,
        image: &(u32, u32, Vec<u8>),
        line: usize,
        kind: DiffLineKind,
    ) -> bool {
        let (x, top) = self.cx.read_entity(&self.view, |view, _| {
            let bounds = view.layout.last_viewport_bounds.expect("painted viewport");
            let rendered = view
                .layout
                .visible_lines
                .iter()
                .find(|rendered| rendered.line_index == line)
                .expect("rendered line");
            (f32::from(bounds.left()), f32::from(rendered.text_origin.y))
        });
        let y = match kind {
            DiffLineKind::DeletedBelow => top + LINE_HEIGHT_PX - 1.5,
            DiffLineKind::Added | DiffLineKind::Modified => top + LINE_HEIGHT_PX / 2.0,
        };
        self.is_painted(image, x + 1.5, y, theme::diff_marker(kind))
    }

    /// 差分ビューの `row` 行目の左端に、`kind` の色の印があるか。
    fn has_diff_row_marker(
        &self,
        image: &(u32, u32, Vec<u8>),
        row: usize,
        kind: DiffLineKind,
    ) -> bool {
        let (x, y) = self.cx.read_entity(&self.view, |view, _| {
            let bounds = view.layout.last_viewport_bounds.expect("painted viewport");
            let scroll_top = view.workspace.git_view().expect("git view").scroll_top;
            let x: f32 = view.git_layout.divider_x.into();
            let top = f32::from(bounds.top()) + HEADER_HEIGHT_PX;
            (x, top + (row - scroll_top) as f32 * LINE_HEIGHT_PX)
        });
        self.is_painted(
            image,
            x + 2.5,
            y + LINE_HEIGHT_PX / 2.0,
            theme::diff_marker(kind),
        )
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
    let cases: [(&str, fn()); 11] = [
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
            "e2e_git_changes_diff_view_and_gutter",
            e2e_git_changes_diff_view_and_gutter,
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
    let temp = std::env::temp_dir().join(format!("gledit_e2e_go_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&temp);
    std::fs::create_dir_all(&temp).expect("create temp project");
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

fn e2e_syntax_highlighting() {
    let temp = std::env::temp_dir().join(format!("gledit_e2e_syntax_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&temp);
    std::fs::create_dir_all(&temp).expect("create temp project");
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
            harness.paints_color(&image, line, columns, theme::text_color(style)),
            "line {line}: {needle} is not painted in its color"
        );
    }
    let (columns, _) = harness.token(4, "sum");
    assert!(!harness.paints_color(
        &image,
        4,
        columns,
        theme::text_color(TextStyleKind::Syntax(TokenKind::Keyword))
    ));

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

fn e2e_git_changes_diff_view_and_gutter() {
    let temp = std::env::temp_dir().join(format!("gledit_e2e_git_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&temp);
    std::fs::create_dir_all(&temp).expect("create temp project");
    let git = |args: &[&str]| {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(&temp)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(["-c", "user.name=gle", "-c", "user.email=gle@example.com"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .status()
            .expect("run git");
        assert!(status.success(), "git {args:?}");
    };
    let path = temp.join("values.txt");
    let original: Vec<String> = (1..=30).map(|n| format!("value{n:02} := {n}")).collect();
    std::fs::write(&path, format!("{}\n", original.join("\n"))).expect("write values.txt");
    git(&["init", "-q"]);
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "initial"]);

    // 3行目を変更し、12行目を削除して、22行目の後に追加する。
    let mut changed = original;
    changed.insert(22, "value22b := 22".to_string());
    changed.remove(11);
    changed[2] = "value03 := 300\t// 日本語のコメント".to_string();
    std::fs::write(&path, format!("{}\n", changed.join("\n"))).expect("change values.txt");
    std::fs::write(temp.join("notes.txt"), "untracked\n").expect("write notes.txt");

    // テストを実行するディレクトリもリポジトリのため、`gle <file>` と同じ起動方法で、
    // 作成したリポジトリを検索ルートにする。
    let mut workspace = Workspace::new();
    workspace.open_launch_file(&path, None, None);
    let mut harness = E2eHarness::open(workspace, 900.0, 520.0);

    let marks = harness.cx.read_entity(&harness.view, |view, _| {
        view.workspace
            .document()
            .line_diffs()
            .clone()
            .into_iter()
            .collect::<Vec<_>>()
    });
    assert_eq!(
        marks,
        [
            (2, DiffLineKind::Modified),
            (10, DiffLineKind::DeletedBelow),
            (21, DiffLineKind::Added),
        ]
    );

    harness.press_key("space", Some(" "), Modifiers::none());
    harness.press_key("g", Some("g"), Modifiers::none());
    // 差分の取得は、選択を続けて動かす場合に備えて遅らせる。
    harness.cx.advance_clock(Duration::from_millis(50));
    harness.settle();

    let git_view = |harness: &E2eHarness| {
        harness.cx.read_entity(&harness.view, |view, _| {
            let state = view.workspace.git_view().expect("git view");
            let entries: Vec<String> = state
                .entries
                .iter()
                .map(|entry| format!("{}{} {}", entry.index, entry.worktree, entry.path.display()))
                .collect();
            let headers: Vec<usize> = state
                .diff
                .and_then(Result::ok)
                .map_or(&[][..], |diff| diff.rows())
                .iter()
                .enumerate()
                .filter(|(_, row)| row.kind == DiffRowKind::HunkHeader)
                .map(|(index, _)| index)
                .collect();
            (state.focus, entries, headers, state.cursor)
        })
    };
    let (focus, entries, headers, _) = git_view(&harness);
    assert_eq!(focus, PaneFocus::GitChanges);
    assert_eq!(entries, [" M values.txt", "?? notes.txt"]);
    assert_eq!(headers, [0, 8, 16]);

    harness.press_key("tab", None, Modifiers::none());
    harness.press_key("]", Some("]"), Modifiers::none());
    harness.press_key("c", Some("c"), Modifiers::none());
    let (focus, _, _, cursor) = git_view(&harness);
    assert_eq!((focus, cursor), (PaneFocus::DiffView, 8));

    let image = harness.capture("11_git_diff_view");
    assert!(harness.has_diff_row_marker(&image, 3, DiffLineKind::DeletedBelow));
    assert!(harness.has_diff_row_marker(&image, 4, DiffLineKind::Added));

    harness.press_key("enter", None, Modifiers::none());
    let closed = harness
        .cx
        .read_entity(&harness.view, |view, _| view.workspace.git_view().is_none());
    assert!(closed);
    // 2番目のハンクは、変更後の9行目から始まる。
    assert_eq!(harness.cursor(), (8, 0));

    let image = harness.capture("12_editor_gutter_diff");
    for (line, kind) in marks {
        assert!(
            harness.has_diff_marker(&image, line, kind),
            "line {line}: {kind:?} is not marked"
        );
    }

    let _ = std::fs::remove_dir_all(&temp);
}
