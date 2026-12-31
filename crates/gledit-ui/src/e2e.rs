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
    BackgroundKind, ByteOffset, DiffLineKind, DiffRowKind, DisplayColumn, Overlay, PaneFocus,
    TextStyleKind, ThemeColor, TokenKind, VimMode, Workspace, file_uri,
};
use gpui::{
    App, AppContext as _, ClipboardItem, Entity, EntityInputHandler, HeadlessAppContext,
    KeyBinding, KeyDownEvent, Keystroke, Modifiers, PlatformInput, Rgba, ScrollDelta, ScrollEvent,
    ScrollSource, TouchPhase, WindowHandle, point, px, rgba, size,
};

use crate::git_view::header_height;
use crate::layout::gutter_width;
use crate::theme::Theme;
use crate::{
    CopySelection, GleditAppView, OpenFilePicker, Paste, Quit, Save, config_file,
    open_received_urls,
};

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
        // テストを動かす環境の言語サーバーで結果が変わらないように、起動しない。
        Self::launch(workspace, false, width, height, clipboard)
    }

    fn launch(
        workspace: Workspace,
        language_servers: bool,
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
                app.new(|cx| GleditAppView::new(workspace, language_servers, window, cx))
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

    /// `:` に続けて `command` を入力して実行する。
    fn command(&mut self, command: &str) {
        self.press_key(":", Some(":"), Modifiers::shift());
        self.type_text(command);
        self.press_key("enter", None, Modifiers::none());
    }

    /// 反映中の配色。
    fn theme(&self) -> Theme {
        self.cx
            .read_entity(&self.view, |view, _| view.theme.clone())
    }

    /// 反映中のフォント名、文字の大きさ、行の高さ、1セルの幅。
    fn metrics(&self) -> (String, f32, f32, f32) {
        self.cx.read_entity(&self.view, |view, _| {
            let layout = &view.layout;
            (
                layout.font.family.to_string(),
                layout.font_size.into(),
                layout.line_height_px,
                layout.cell_width,
            )
        })
    }

    fn line_height(&self) -> f32 {
        self.metrics().2
    }

    /// 描画した `line` 行目の上端。
    fn line_top(&self, line: usize) -> f32 {
        self.cx.read_entity(&self.view, |view, _| {
            view.layout
                .visible_lines
                .iter()
                .find(|rendered| rendered.line_index == line)
                .expect("rendered line")
                .text_origin
                .y
                .into()
        })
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
        pixels(top, top + self.line_height()).any(|y| {
            pixels(left, right).any(|x| {
                let at = (y * image_width + x) * 4;
                raw[at..at + 3]
                    .iter()
                    .zip(target)
                    .all(|(&channel, target)| (i32::from(channel) - target).abs() <= 24)
            })
        })
    }

    /// 撮影した画像の、`line` 行目の表示列 `column` のセルから縁を除いた内側に、`color` に近い
    /// 画素があるか。
    fn paints_inside_cell(
        &self,
        image: &(u32, u32, Vec<u8>),
        line: usize,
        column: usize,
        color: Rgba,
    ) -> bool {
        let (left, top, width) = self.cx.read_entity(&self.view, |view, _| {
            let rendered = view
                .layout
                .visible_lines
                .iter()
                .find(|rendered| rendered.line_index == line)
                .expect("rendered line");
            let x: f32 = (rendered.text_origin.x + view.layout.column_x(column)).into();
            let y: f32 = rendered.text_origin.y.into();
            (x, y, view.layout.cell_width)
        });
        let mut x = left + 1.0;
        while x < left + width - 1.0 {
            let mut y = top + 1.0;
            while y < top + self.line_height() - 1.0 {
                if self.is_painted(image, x, y, color) {
                    return true;
                }
                y += 0.5;
            }
            x += 0.5;
        }
        false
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
            DiffLineKind::DeletedBelow => top + self.line_height() - 1.5,
            DiffLineKind::Added | DiffLineKind::Modified => top + self.line_height() / 2.0,
        };
        self.is_painted(image, x + 1.5, y, self.theme().diff_marker(kind))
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
            let top = f32::from(bounds.top()) + header_height(&view.layout);
            let offset = (row - scroll_top) as f32 * view.layout.line_height_px;
            (x, top + offset)
        });
        self.is_painted(
            image,
            x + 2.5,
            y + self.line_height() / 2.0,
            self.theme().diff_marker(kind),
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
    let cases: [(&str, fn()); 19] = [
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
        ("e2e_user_config_and_reload", e2e_user_config_and_reload),
        (
            "e2e_reload_keeps_the_cursor_visible",
            e2e_reload_keeps_the_cursor_visible,
        ),
        (
            "e2e_block_cursor_and_translucent_background",
            e2e_block_cursor_and_translucent_background,
        ),
        ("e2e_jump_history_keys", e2e_jump_history_keys),
        ("e2e_pane_keys", e2e_pane_keys),
        (
            "e2e_language_server_runs_with_the_app",
            e2e_language_server_runs_with_the_app,
        ),
        ("e2e_project_grep_picker", e2e_project_grep_picker),
        (
            "e2e_received_urls_open_in_order",
            e2e_received_urls_open_in_order,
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

fn e2e_jump_history_keys() {
    let workspace = Workspace::from_text("one\ntwo\nthree");
    let mut harness = E2eHarness::open(workspace, 640.0, 300.0);
    harness.press_key("g", Some("G"), Modifiers::shift());
    assert_eq!(harness.cursor(), (2, 0));

    harness.press_key("o", None, Modifiers::control());
    assert_eq!(harness.cursor(), (0, 0));
    // `Ctrl+i` は、Tabキーとは別のキーとして扱う。
    harness.press_key("tab", None, Modifiers::none());
    assert_eq!(harness.cursor(), (0, 0));
    harness.press_key("i", None, Modifiers::control());
    assert_eq!(harness.cursor(), (2, 0));
}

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

/// 実際のプロセスを起動して、イベントの反映と終了時の停止を通す。
fn e2e_language_server_runs_with_the_app() {
    let temp = std::env::temp_dir().join(format!("gledit_e2e_lsp_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&temp);
    std::fs::create_dir_all(&temp).expect("create temp project");
    let source = temp.join("main.go");
    let other = temp.join("other.go");
    let mock = temp.join("mock_server.sh");
    let log = temp.join("received.log");
    std::fs::write(&source, "package main\n").expect("write main.go");
    std::fs::write(&other, "package main\n").expect("write other.go");
    std::fs::write(&mock, include_str!("lsp/mock_server.sh")).expect("write the mock server");

    let mut workspace = Workspace::new();
    workspace.load_startup_config(Ok(Some(format!(
        "[languages.go]\nlsp = {{ program = 'sh', args = ['{}', '{}'] }}\n",
        mock.display(),
        log.display()
    ))));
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

fn e2e_project_grep_picker() {
    let temp = std::env::temp_dir().join(format!("gledit_e2e_grep_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&temp);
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
            harness.paints_color(&image, line, columns, harness.theme().text_color(style)),
            "line {line}: {needle} is not painted in its color"
        );
    }
    let (columns, _) = harness.token(4, "sum");
    assert!(
        !harness.paints_color(
            &image,
            4,
            columns,
            harness
                .theme()
                .text_color(TextStyleKind::Syntax(TokenKind::Keyword))
        )
    );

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

fn e2e_user_config_and_reload() {
    let temp = std::env::temp_dir().join(format!("gledit_e2e_config_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&temp);
    std::fs::create_dir_all(&temp).expect("create temp project");
    let source = temp.join("main.go");
    std::fs::write(
        &source,
        "package main\n\nfunc total() int {\n\treturn 1\n}\n",
    )
    .expect("write main.go");
    let config = temp.join("config.toml");
    let write_config =
        |content: &str| std::fs::write(&config, content).expect("write the config file");
    write_config(
        r##"
[editor]
font_family = "Courier New"
font_size = 18

[theme]
preset = "catppuccin-latte"

[theme.colors]
keyword = "#ff00ff"
gutter_background = "#102030"

[languages.go]
indent = { width = 8 }
formatter = { program = "sed", args = ["s/total/sum/"] }
"##,
    );

    let mut workspace = Workspace::new();
    workspace.open_path(&source, None, None);
    // `gle` の起動と同じ方法で読み込む。
    config_file::load_at_startup(&mut workspace, Some(config.clone()));
    let mut harness = E2eHarness::open(workspace, 640.0, 300.0);

    let (family, font_size, line_height, cell_width) = harness.metrics();
    assert_eq!(
        (family.as_str(), font_size, line_height),
        ("Courier New", 18.0, 28.0)
    );
    assert!(cell_width > 10.0, "{cell_width}");
    assert_eq!(harness.line_top(1) - harness.line_top(0), 28.0);
    assert_eq!(harness.token(3, "return").0, 8..14);
    assert_eq!(harness.status(), "");

    let image = harness.capture("13_config_latte_theme");
    assert!(harness.is_painted(&image, 600.0, 220.0, rgba(0xeff1f5ff)));
    assert!(harness.is_painted(&image, 5.0, 220.0, rgba(0x102030ff)));
    let (columns, _) = harness.token(2, "func");
    assert!(harness.paints_color(&image, 2, columns, rgba(0xff00ffff)));

    harness.command("fmt");
    assert_eq!(harness.status(), "Formatted");
    assert!(harness.text().contains("func sum() int {"));

    write_config(
        r#"
[editor]
font_size = 12
line_height = 18
tab_size = 2

[languages.go]
formatter = { enabled = false }
"#,
    );
    harness.command("reload-config");

    assert_eq!(harness.status(), "Config: unknown key editor.tab_size");
    let (family, font_size, line_height, cell_width) = harness.metrics();
    assert_eq!(
        (family.as_str(), font_size, line_height),
        ("Menlo", 12.0, 18.0)
    );
    assert!(cell_width < 8.0, "{cell_width}");
    assert_eq!(harness.line_top(1) - harness.line_top(0), 18.0);
    assert_eq!(harness.token(3, "return").0, 4..10);

    let image = harness.capture("14_config_reloaded_mocha_theme");
    assert!(harness.is_painted(&image, 600.0, 220.0, rgba(0x1e1e2eff)));
    let (columns, _) = harness.token(2, "func");
    let keyword = harness.theme().color(ThemeColor::Keyword);
    assert_eq!(keyword, rgba(0xcba6f7ff));
    assert!(harness.paints_color(&image, 2, columns, keyword));

    harness.command("fmt");
    assert_eq!(harness.status(), "No formatter configured for main.go");

    write_config("[editor\n");
    harness.command("reload-config");
    let status = harness.status();
    assert!(status.starts_with("Config error: line 1: "), "{status}");
    assert_eq!(harness.metrics().1, 12.0);

    write_config("[editor]\nfont_family = \"Gledit No Such Font\"\n");
    harness.command("reload-config");
    assert_eq!(
        harness.status(),
        "Config: font \"Gledit No Such Font\" is not installed; using Menlo"
    );
    assert_eq!(harness.metrics().0, "Menlo");

    write_config("[editor]\nfont_family = \"Helvetica\"\n");
    harness.command("reload-config");
    assert_eq!(
        harness.status(),
        "Config: font \"Helvetica\" is not monospace; using Menlo"
    );
    assert_eq!(harness.metrics().0, "Menlo");

    let _ = std::fs::remove_dir_all(&temp);
}

fn e2e_reload_keeps_the_cursor_visible() {
    let temp = std::env::temp_dir().join(format!("gledit_e2e_reload_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&temp);
    std::fs::create_dir_all(&temp).expect("create temp project");
    let config = temp.join("config.toml");
    let write_config =
        |content: &str| std::fs::write(&config, content).expect("write the config file");
    write_config("[editor]\nfont_family = \"Gledit No Such Font\"\n");
    let long_lines = format!("{}\n", "x".repeat(60)).repeat(100);
    let scroll = |harness: &E2eHarness| {
        harness.cx.read_entity(&harness.view, |view, _| {
            let view = view.workspace.view();
            (view.scroll_top_line(), view.scroll_left_column().0)
        })
    };
    let assert_cursor_line_shown = |harness: &E2eHarness| {
        let capacity = harness.cx.read_entity(&harness.view, |view, _| {
            view.layout.viewport_line_capacity()
        });
        let (top, line) = (scroll(harness).0, harness.cursor().0);
        assert!(
            (top..top + capacity).contains(&line),
            "line {line} is outside {top}..+{capacity}"
        );
    };

    let mut workspace = Workspace::from_text(&long_lines);
    config_file::load_at_startup(&mut workspace, Some(config.clone()));
    let mut harness = E2eHarness::open(workspace, 640.0, 300.0);
    assert_eq!(
        harness.status(),
        "Config: font \"Gledit No Such Font\" is not installed; using Menlo"
    );

    for _ in 0..11 {
        harness.press_key("j", Some("j"), Modifiers::none());
    }
    write_config("[editor]\nfont_size = 40\n");
    harness.command("reload-config");

    assert_eq!(harness.status(), "Config reloaded");
    assert_cursor_line_shown(&harness);
    harness.capture("15_config_large_font");

    // 配色だけの変更では、カーソルから離れて読んでいる位置を動かさない。
    harness.scroll_pixels(-300.0, 0.0);
    let position = scroll(&harness);
    assert!(position.1 > 0, "{position:?}");
    write_config("[editor]\nfont_size = 40\n\n[theme]\npreset = \"catppuccin-latte\"\n");
    harness.command("reload-config");

    assert_eq!(
        harness.theme().color(ThemeColor::Background),
        rgba(0xeff1f5ff)
    );
    assert_eq!(scroll(&harness), position);

    // 別のタブを表示している間に文字を大きくしても、戻ったタブはカーソルを表示する。
    write_config("");
    harness.command("reload-config");
    let other = temp.join("other.txt");
    std::fs::write(&other, &long_lines).expect("write other.txt");
    harness.command(&format!("e {}", other.display()));
    for _ in 0..8 {
        harness.press_key("j", Some("j"), Modifiers::none());
    }
    let switch_tab = |harness: &mut E2eHarness| {
        harness.press_key("g", Some("g"), Modifiers::none());
        harness.press_key("t", Some("t"), Modifiers::none());
    };
    switch_tab(&mut harness);
    write_config("[editor]\nfont_size = 40\n");
    harness.command("reload-config");
    switch_tab(&mut harness);

    assert_eq!(harness.cursor().0, 8);
    assert_cursor_line_shown(&harness);

    let _ = std::fs::remove_dir_all(&temp);
}

fn e2e_block_cursor_and_translucent_background() {
    let temp = std::env::temp_dir().join(format!("gledit_e2e_colors_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&temp);
    std::fs::create_dir_all(&temp).expect("create temp project");
    let source = temp.join("a.txt");
    std::fs::write(&source, "MMMM\n").expect("write a.txt");
    let config = temp.join("config.toml");
    let write_config =
        |content: &str| std::fs::write(&config, content).expect("write the config file");
    write_config("");

    // Gitビューがテストを実行するディレクトリの変更を表示しないように、作業ディレクトリを指定する。
    let mut workspace = Workspace::new_in_directory(&temp);
    workspace.open_path(&source, None, None);
    config_file::load_at_startup(&mut workspace, Some(config.clone()));
    let mut harness = E2eHarness::open(workspace, 640.0, 300.0);

    for (name, content) in [
        ("16_cursor_mocha", ""),
        (
            "17_cursor_latte",
            "[theme]\npreset = \"catppuccin-latte\"\n",
        ),
        (
            "18_cursor_opaque_red",
            "[theme.colors]\ncursor_block = \"#ff0000\"\n",
        ),
    ] {
        write_config(content);
        harness.command("reload-config");
        let image = harness.capture(name);
        let theme = harness.theme();
        let cursor = theme
            .color(ThemeColor::Background)
            .blend(theme.color(ThemeColor::CurrentLine))
            .blend(theme.color(ThemeColor::CursorBlock));

        // カーソルの色と、その上に描いた文字の色の両方がある。
        assert!(harness.paints_inside_cell(&image, 0, 0, cursor), "{name}");
        let text = theme.block_cursor_text_color();
        assert!(harness.paints_inside_cell(&image, 0, 0, text), "{name}");
    }

    // 透過する背景を重ねて塗ると、赤が濃くなる。
    write_config("[theme.colors]\nbackground = \"#ff000080\"\n");
    harness.command("reload-config");
    let painted_once = rgba(0x800000ff);
    let image = harness.capture("19_translucent_background");
    assert!(harness.is_painted(&image, 600.0, 220.0, painted_once));

    harness.press_key("space", Some(" "), Modifiers::none());
    harness.press_key("g", Some("g"), Modifiers::none());
    let git_view_open = harness
        .cx
        .read_entity(&harness.view, |view, _| view.workspace.git_view().is_some());
    assert!(git_view_open);
    let image = harness.capture("20_translucent_background_git_view");
    assert!(harness.is_painted(&image, 600.0, 220.0, painted_once));

    let _ = std::fs::remove_dir_all(&temp);
}

fn e2e_received_urls_open_in_order() {
    let temp = std::env::temp_dir().join(format!("gledit_e2e_urls_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&temp);
    std::fs::create_dir_all(&temp).expect("create temp directory");
    let [first, second, later] = ["a.txt", "日本語 の b.txt", "c.txt"].map(|name| {
        std::fs::write(temp.join(name), name).expect("write file");
        file_uri(&temp.join(name))
    });
    let mut harness = E2eHarness::open(Workspace::new(), 760.0, 420.0);
    harness.press_key("i", Some("i"), Modifiers::none());
    harness.type_text("draft");
    harness.press_key("escape", None, Modifiers::none());

    // 受信を始める前に届いていた2件と、始めた後に届く1件を、届いた順に開く。
    let (sender, receiver) = async_channel::unbounded();
    sender.try_send(vec![first]).expect("queue the first url");
    sender.try_send(vec![second]).expect("queue the second url");
    let window = harness.window;
    harness.cx.update(|app| {
        app.spawn(async move |cx| open_received_urls(receiver, window, cx).await)
            .detach();
    });
    sender.try_send(vec![later]).expect("send a later url");
    harness.settle();

    let tabs = harness
        .cx
        .read_entity(&harness.view, |view, _| view.workspace.tab_summaries());
    let shown: Vec<_> = tabs
        .iter()
        .map(|tab| (tab.title.as_str(), tab.dirty, tab.active))
        .collect();
    assert_eq!(
        shown,
        [
            ("[No Name]", true, false),
            ("a.txt", false, false),
            ("日本語 の b.txt", false, false),
            ("c.txt", false, true),
        ]
    );
    assert_eq!(harness.text(), "c.txt");
    harness.capture("19_opened_urls");

    let _ = std::fs::remove_dir_all(&temp);
}
