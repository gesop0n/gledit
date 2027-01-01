//! GPUI のヘッドレス Metal レンダラと実 CoreText を使った UI E2E テスト。
//!
//! Nix サンドボックスや GPU なしの環境で普段の `cargo test` を壊さないよう、
//! `--features e2e` 指定時のみコンパイルし `#[ignore]` で明示実行する。
//! 環境変数 `GLEDIT_E2E_SCREENSHOT_DIR` を指定すると描画結果の PNG を保存する。

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use gledit_core::{
    BackgroundKind, ByteOffset, DiffLineKind, DiffRowKind, DisplayColumn, LocationPickerKind,
    LspServerState, Overlay, PaneFocus, PaneId, TextStyleKind, ThemeColor, TokenKind, VimMode,
    Workspace, file_uri,
};
use gpui::{
    Action, App, AppContext as _, Bounds, ClipboardItem, Context, Entity, EntityInputHandler,
    HeadlessAppContext, IntoElement, KeyDownEvent, Keystroke, Modifiers, OwnedMenuItem,
    PathPromptOptions, Pixels, PlatformInput, Point, Render, Rgba, ScrollDelta, ScrollEvent,
    ScrollSource, TestAppContext, TestDispatcher, TouchPhase, Window, WindowHandle, div, point, px,
    rgba, size,
};

use crate::command_env::{CommandEnv, CommandEnvSource, ShellGuard, resolve_in_background};
use crate::git_view::header_height;
use crate::layout::{RenderedLine, gutter_width};
use crate::open_dialog::Chosen;
use crate::pane_layout::TAB_BAR_HEIGHT_PX;
use crate::theme::Theme;
use crate::{
    GleditAppView, OpenFileDialog, OpenFolderDialog, app_menu, config_file, open_received_urls,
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
        let command_env = CommandEnvSource::Ready(CommandEnv::inherit());
        Self::launch_with_env(
            workspace,
            language_servers,
            command_env,
            width,
            height,
            clipboard,
        )
    }

    fn launch_with_env(
        workspace: Workspace,
        language_servers: bool,
        command_env: CommandEnvSource,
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
            app_menu::install(app);
            if let Some(text) = clipboard {
                app.write_to_clipboard(ClipboardItem::new_string(text.to_string()));
            }
        });

        let window = cx
            .open_window(size(px(width), px(height)), |window, app| {
                app.new(|cx| {
                    GleditAppView::new(workspace, language_servers, command_env, window, cx)
                })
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

    /// ステータスバーに描画したブランチ。
    fn status_branch(&self) -> Option<String> {
        self.cx
            .read_entity(&self.view, |view, _| view.layout.status_branch.clone())
    }

    /// ほかのウィンドウへ移ってから、このウィンドウへ戻る。
    fn refocus(&mut self) {
        let other = self
            .cx
            .open_window(size(px(120.0), px(80.0)), |_, app| app.new(|_| BlankWindow))
            .expect("open another window");
        for window in [other.into(), self.window.into()] {
            self.cx
                .update_window(window, |_, window, _| window.activate_window())
                .expect("activate a window");
            self.settle();
        }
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
            rendered(view, line).text_origin.y.into()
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
            let rendered = rendered(view, line);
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
            let rendered = rendered(view, line);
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
            let rendered = rendered(view, line);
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
            let rendered = rendered(view, line);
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
        self.scroll_at(point(px(200.0), px(120.0)), dx, dy);
    }

    /// ポインタを `position` に置いて、ホイールやトラックパッドで動かす。
    fn scroll_at(&mut self, position: Point<Pixels>, dx: f32, dy: f32) {
        let event = PlatformInput::Scroll(ScrollEvent {
            position,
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

    fn resize(&mut self, width: f32, height: f32) {
        self.cx
            .update_window(self.window.into(), |_, window, app| {
                window.resize(size(px(width), px(height)));
                window.bounds_changed(app);
            })
            .expect("resize window");
        self.width = width;
        self.settle();
    }

    /// `Ctrl+w` に続けて `key` を押す。
    fn window_command(&mut self, key: &str) {
        self.press_key("w", None, Modifiers::control());
        self.press_key(key, Some(key), Modifiers::none());
    }

    /// サイドバーの各行の名前。
    fn tree_rows(&self) -> Vec<String> {
        self.cx.read_entity(&self.view, |view, _| {
            view.workspace
                .file_tree()
                .expect("file tree")
                .rows
                .iter()
                .map(|row| row.name.clone())
                .collect()
        })
    }

    fn tree_selected_path(&self) -> String {
        self.cx.read_entity(&self.view, |view, _| {
            view.workspace
                .file_tree()
                .and_then(|tree| tree.selected_path)
                .unwrap_or_default()
        })
    }

    /// サイドバーの各行の、Gitの印を含む表示。
    fn tree_labels(&self) -> Vec<String> {
        self.cx.read_entity(&self.view, |view, _| {
            view.workspace
                .file_tree()
                .expect("file tree")
                .rows
                .iter()
                .map(|row| row.label().into_owned())
                .collect()
        })
    }

    /// サイドバーの、`label` の行を描画した領域の `(左, 上, 右, 下)`。区切り線は含まない。
    fn tree_row_area(&self, label: &str) -> (f32, f32, f32, f32) {
        let index = self
            .tree_labels()
            .iter()
            .position(|row| row == label)
            .unwrap_or_else(|| panic!("no row {label:?} in {:?}", self.tree_labels()));
        self.cx.read_entity(&self.view, |view, _| {
            let tree = view.workspace.file_tree().expect("file tree");
            let bounds = view.layout.file_tree_bounds.expect("painted file tree");
            let line_height = view.layout.line_height_px;
            let top = f32::from(bounds.top())
                + header_height(&view.layout)
                + line_height * (index - tree.scroll_top) as f32;
            (
                f32::from(bounds.left()),
                top,
                f32::from(bounds.right()) - 2.0,
                top + line_height,
            )
        })
    }

    /// 描画したサイドバーの領域。
    fn tree_bounds(&self) -> Option<Bounds<Pixels>> {
        self.cx
            .read_entity(&self.view, |view, _| view.layout.file_tree_bounds)
    }

    /// サイドバーの、選択中の行の左端の位置。文字と重ならない。
    fn selected_tree_row(&self) -> (f32, f32) {
        self.cx.read_entity(&self.view, |view, _| {
            let tree = view.workspace.file_tree().expect("file tree");
            let line = tree.selected.expect("selected row") - tree.scroll_top;
            let bounds = view.layout.file_tree_bounds.expect("painted file tree");
            let y = f32::from(bounds.top())
                + header_height(&view.layout)
                + view.layout.line_height_px * line as f32;
            (f32::from(bounds.left()) + 2.0, y + 1.0)
        })
    }

    /// サイドバーで `path` の行を選ぶ。
    /// 直近に描画した、ステータスバーの省略したパス。
    fn status_path(&self) -> Option<String> {
        self.cx
            .read_entity(&self.view, |view, _| view.layout.status_path.clone())
    }

    fn select_in_tree(&mut self, path: &str) {
        self.press_key("g", Some("g"), Modifiers::none());
        self.press_key("g", Some("g"), Modifiers::none());
        for _ in 0..self.tree_rows().len() {
            if self.tree_selected_path() == path {
                return;
            }
            self.press_key("j", Some("j"), Modifiers::none());
        }
        panic!("no row {path:?} in {:?}", self.tree_rows());
    }

    /// `<Space>e`。
    fn toggle_tree(&mut self) {
        self.press_key("space", Some(" "), Modifiers::none());
        self.press_key("e", Some("e"), Modifiers::none());
    }

    /// 描画した各ペインの `(ペイン, 本文の領域を含むペイン全体, 本文)`。左上から順に並ぶ。
    fn panes(&self) -> Vec<(PaneId, Bounds<Pixels>, Bounds<Pixels>)> {
        self.cx.read_entity(&self.view, |view, _| {
            view.layout
                .panes
                .iter()
                .map(|area| (area.pane, area.bounds, area.body))
                .collect()
        })
    }

    fn active_pane(&self) -> PaneId {
        self.cx
            .read_entity(&self.view, |view, _| view.workspace.active_pane())
    }

    /// `pane` が表示しているビューの `(先頭の行, 左端の表示列)`。
    fn pane_scroll(&self, pane: PaneId) -> (usize, usize) {
        self.cx.read_entity(&self.view, |view, _| {
            let shown = view.workspace.pane_active_view(pane).expect("an open pane");
            let shown = view.workspace.view_by_id(shown).expect("the shown view");
            (shown.scroll_top_line(), shown.scroll_left_column().0)
        })
    }

    /// `pane` の `line` 行目の表示列 `column` のセルの左上。
    fn cell_in(&self, pane: PaneId, line: usize, column: usize) -> (f32, f32) {
        self.cx.read_entity(&self.view, |view, _| {
            let rendered = view
                .layout
                .pane(pane)
                .expect("painted pane")
                .lines
                .iter()
                .find(|rendered| rendered.line_index == line)
                .expect("rendered line");
            (
                (rendered.text_origin.x + view.layout.column_x(column)).into(),
                rendered.text_origin.y.into(),
            )
        })
    }

    /// アクティブペインのカーソルのセルが、そのペインの本文に欠けずに入っているか。文書の行には、
    /// タブと全角文字がないこと。
    fn assert_cursor_in_active_pane(&self) {
        let (line, column) = self.cursor();
        let pane = self.active_pane();
        let (x, y) = self.cell_in(pane, line, column);
        let (_, _, _, cell_width) = self.metrics();
        let (_, _, body) = self
            .panes()
            .into_iter()
            .find(|(id, ..)| *id == pane)
            .expect("painted pane");
        assert!(
            x >= f32::from(body.left()) && x + cell_width <= f32::from(body.right()),
            "column {column} at {x} is outside {body:?}"
        );
        assert!(
            y >= f32::from(body.top()) && y + self.line_height() <= f32::from(body.bottom()),
            "line {line} at {y} is outside {body:?}"
        );
    }

    /// 撮影した画像の、ウィンドウ上の位置 `(x, y)` の色。
    fn pixel(&self, image: &(u32, u32, Vec<u8>), x: f32, y: f32) -> [u8; 3] {
        let (image_width, _, raw) = image;
        let scale = *image_width as f32 / self.width;
        let at = ((y * scale) as usize * *image_width as usize + (x * scale) as usize) * 4;
        raw[at..at + 3].try_into().expect("RGB pixel")
    }

    /// 撮影した画像の `(x, y)` が、丸め以外の差なく `color` で塗られているか。[`Self::is_painted`]
    /// では区別できない、近い背景色を見分ける。
    fn is_exactly(&self, image: &(u32, u32, Vec<u8>), x: f32, y: f32, color: Rgba) -> bool {
        let target = [color.r, color.g, color.b].map(|channel| (channel * 255.0).round() as i32);
        self.pixel(image, x, y)
            .iter()
            .zip(target)
            .all(|(&channel, target)| (i32::from(channel) - target).abs() <= 2)
    }

    /// 撮影した画像の、左上 `(left, top)` から右下 `(right, bottom)` に、`color` に近い画素があるか。
    fn region_paints(
        &self,
        image: &(u32, u32, Vec<u8>),
        (left, top, right, bottom): (f32, f32, f32, f32),
        color: Rgba,
    ) -> bool {
        let step = 0.5;
        let count = |from: f32, to: f32| ((to - from) / step).floor() as usize;
        (0..count(top, bottom)).any(|row| {
            (0..count(left, right)).any(|column| {
                self.is_painted(
                    image,
                    left + column as f32 * step,
                    top + row as f32 * step,
                    color,
                )
            })
        })
    }

    /// 撮影した画像で、`pane` の上端の中央に、アクティブペインの線があるか。
    fn has_accent(&self, image: &(u32, u32, Vec<u8>), pane: Bounds<Pixels>) -> bool {
        self.is_exactly(
            image,
            f32::from(pane.left() + pane.size.width / 2.0),
            f32::from(pane.top()) + 1.0,
            self.theme().color(ThemeColor::CursorBar),
        )
    }

    /// 日本語入力の変換中の文字列を置く。
    fn compose(&mut self, text: &str) {
        self.cx
            .update_window(self.window.into(), |_, window, app| {
                self.view.update(app, |view, cx| {
                    view.replace_and_mark_text_in_range(None, text, None, window, cx);
                });
            })
            .expect("mark IME preedit");
        self.settle();
    }

    fn cancel_composition(&mut self) {
        self.cx
            .update_window(self.window.into(), |_, window, app| {
                self.view
                    .update(app, |view, cx| view.unmark_text(window, cx));
            })
            .expect("cancel IME preedit");
        self.settle();
    }

    /// 直近に描画したコマンド欄の範囲。
    fn command_line_bounds(&mut self) -> Bounds<Pixels> {
        self.cx
            .read_entity(&self.view, |view, _| {
                view.layout.command_line.as_ref().map(|line| line.bounds)
            })
            .expect("painted command line")
    }

    /// 変換中の文字列全体に対して、IMEの候補ウィンドウを出す位置。
    fn candidate_bounds(&mut self) -> Bounds<Pixels> {
        self.cx
            .update_window(self.window.into(), |_, window, app| {
                self.view.update(app, |view, cx| {
                    let marked = view.marked_text_range(window, cx).expect("IME preedit");
                    view.bounds_for_range(marked, Bounds::default(), window, cx)
                        .expect("candidate bounds")
                })
            })
            .expect("compute IME candidate bounds")
    }

    /// 直近に描画した読み取り専用ポップアップの範囲。
    fn popup_bounds(&self) -> Option<Bounds<Pixels>> {
        self.cx
            .read_entity(&self.view, |view, _| view.layout.popup_bounds)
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

/// フォーカスを移す先にする、何も表示しないウィンドウ。
struct BlankWindow;

impl Render for BlankWindow {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// アクティブペインで描画した `line` 行目。
fn rendered(view: &GleditAppView, line: usize) -> &RenderedLine {
    view.layout
        .pane(view.workspace.active_pane())
        .expect("painted pane")
        .lines
        .iter()
        .find(|rendered| rendered.line_index == line)
        .expect("rendered line")
}

/// ヘッドレス Metal E2E シナリオを macOS メインスレッド上で順に実行する。
pub fn run_all() {
    let cases: [(&str, fn()); 42] = [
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
        (
            "e2e_git_branch_in_the_status_bar",
            e2e_git_branch_in_the_status_bar,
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
        (
            "e2e_commands_wait_for_the_command_environment",
            e2e_commands_wait_for_the_command_environment,
        ),
        (
            "e2e_quitting_stops_the_login_shell",
            e2e_quitting_stops_the_login_shell,
        ),
        ("e2e_project_grep_picker", e2e_project_grep_picker),
        (
            "e2e_received_urls_open_in_order",
            e2e_received_urls_open_in_order,
        ),
        (
            "e2e_file_tree_beside_split_panes",
            e2e_file_tree_beside_split_panes,
        ),
        (
            "e2e_file_tree_deep_folders_and_file_operations",
            e2e_file_tree_deep_folders_and_file_operations,
        ),
        ("e2e_file_tree_git_status", e2e_file_tree_git_status),
        ("e2e_file_tree_focus_refresh", e2e_file_tree_focus_refresh),
        (
            "e2e_menu_bar_and_open_dialogs",
            e2e_menu_bar_and_open_dialogs,
        ),
        (
            "e2e_opened_folder_replaces_the_file_tree",
            e2e_opened_folder_replaces_the_file_tree,
        ),
        (
            "e2e_open_file_dialog_leaves_directories_out",
            e2e_open_file_dialog_leaves_directories_out,
        ),
        ("e2e_diagnostics_picker", e2e_diagnostics_picker),
        ("e2e_hunk_preview", e2e_hunk_preview),
        ("e2e_substitute_confirm", e2e_substitute_confirm),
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

/// 左右と上下の分割で、区切り線、ペインごとのタブ一覧と本文の切り抜き、アクティブペインの
/// 識別、表示していないペインの装飾を確かめる。
fn e2e_split_pane_rendering() {
    let temp = std::env::temp_dir().join(format!("gledit_e2e_split_{}", std::process::id()));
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
    let bar = theme.color(ThemeColor::StatusBackground);
    let background = theme.color(ThemeColor::Background);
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

/// `gd` の応答が移動と候補の一覧の描画に反映され、応答がなければ時間切れを知らせる。
fn e2e_go_to_definition() {
    let temp = std::env::temp_dir().join(format!("gledit_e2e_definition_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&temp);
    std::fs::create_dir_all(&temp).expect("create temp project");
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
    let mock = temp.join("mock_server.sh");
    let log = temp.join("received.log");
    let definition = temp.join("received.log.definition");
    std::fs::write(&mock, include_str!("lsp/mock_server.sh")).expect("write the mock server");
    let location = |name: &str, line: usize, character: usize| {
        let position = format!(r#"{{"line":{line},"character":{character}}}"#);
        format!(
            r#"{{"uri":"{}","range":{{"start":{position},"end":{position}}}}}"#,
            file_uri(&temp.join(name))
        )
    };

    let mut workspace = Workspace::new_in_directory(&temp);
    workspace.load_startup_config(Ok(Some(format!(
        "[languages.go]\nlsp = {{ program = 'sh', args = ['{}', '{}'] }}\n",
        mock.display(),
        log.display()
    ))));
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
    let temp = std::env::temp_dir().join(format!("gledit_e2e_locations_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&temp);
    std::fs::create_dir_all(&temp).expect("create temp project");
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
    let mock = temp.join("mock_server.sh");
    let log = temp.join("received.log");
    std::fs::write(&mock, include_str!("lsp/mock_server.sh")).expect("write the mock server");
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
    workspace.load_startup_config(Ok(Some(format!(
        "[languages.go]\nlsp = {{ program = 'sh', args = ['{}', '{}'] }}\n",
        mock.display(),
        log.display()
    ))));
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
    let temp = std::env::temp_dir().join(format!("gledit_e2e_diagnostics_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&temp);
    std::fs::create_dir_all(&temp).expect("create temp project");
    let temp = temp.canonicalize().expect("canonical temp project");
    std::fs::write(
        temp.join("main.go"),
        "package main\n\nfunc main() {\n\t_ = \"😀\"; helper(x)\n\ty := 1\n}\n",
    )
    .expect("write main.go");
    let mock = temp.join("mock_server.sh");
    let log = temp.join("received.log");
    std::fs::write(&mock, include_str!("lsp/mock_server.sh")).expect("write the mock server");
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
    workspace.load_startup_config(Ok(Some(format!(
        "[languages.go]\nlsp = {{ program = 'sh', args = ['{}', '{}'] }}\n",
        mock.display(),
        log.display()
    ))));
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
    let temp = std::env::temp_dir().join(format!("gledit_e2e_hover_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&temp);
    std::fs::create_dir_all(&temp).expect("create temp project");
    let temp = temp.canonicalize().expect("canonical temp project");
    let mut source = String::from(
        "package main\n\nfunc main() { helper() }\n\nvar first, second = helper, last\n",
    );
    source.push_str(&"// filler\n".repeat(40));
    source.push_str("var bottom = helper\n");
    let bottom_line = source.lines().count() - 1;
    std::fs::write(temp.join("main.go"), source).expect("write main.go");
    let mock = temp.join("mock_server.sh");
    let log = temp.join("received.log");
    let hover = temp.join("received.log.hover");
    std::fs::write(&mock, include_str!("lsp/mock_server.sh")).expect("write the mock server");
    let documentation = concat!(
        r#"{"contents":{"kind":"markdown","value":"```go\nfunc helper()\n```\n\n"#,
        r#"helper prints a greeting to standard output."}}"#,
    );
    std::fs::write(&hover, documentation).expect("write the hover");

    let mut workspace = Workspace::new_in_directory(&temp);
    workspace.load_startup_config(Ok(Some(format!(
        "[languages.go]\nlsp = {{ program = 'sh', args = ['{}', '{}'] }}\n",
        mock.display(),
        log.display()
    ))));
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
            view.workspace.popup().map(|popup| popup.lines.clone())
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
    let muted = theme.color(ThemeColor::GutterForeground);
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
    assert!(popup.top() >= editor.top() + px(TAB_BAR_HEIGHT_PX));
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

/// 起動環境の取得中に出した外部コマンドは、取得した `PATH` で起動するまで保留する。置き換えた
/// ものと、閉じた文書のもの、終了した後のものは起動しない。
fn e2e_commands_wait_for_the_command_environment() {
    let temp = std::env::temp_dir().join(format!("gledit_e2e_command_env_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&temp);
    for directory in ["bin", "closed", "rs"] {
        std::fs::create_dir_all(temp.join(directory)).expect("create temp project");
    }
    let temp = temp.canonicalize().expect("canonical temp project");
    let [main, closed, lib] = [
        ("main.go", "package main\n\nfunc total() {}\n"),
        ("closed/closed.go", "package closed\n"),
        ("rs/lib.rs", "fn main() {}\n"),
    ]
    .map(|(name, content)| {
        std::fs::write(temp.join(name), content).expect("write a source file");
        temp.join(name)
    });
    let mock = temp.join("mock_server.sh");
    std::fs::write(&mock, include_str!("lsp/mock_server.sh")).expect("write the mock server");
    let [go_log, rs_log, format_log, git_log] =
        ["go.log", "rs.log", "format.log", "git.log"].map(|name| temp.join(name));
    let [go_starts, rs_starts] = ["go.log.starts", "rs.log.starts"].map(|name| temp.join(name));
    // 取得した `PATH` にだけあるコマンドは、起動したことをファイルに記録する。
    let git_script = format!(
        "echo \"$*\" >>'{}'\necho 'fatal: not a git repository' >&2\nexit 128",
        git_log.display()
    );
    for (name, body) in [
        ("git", git_script.as_str()),
        (
            "gledit-e2e-lsp",
            "echo start >>\"$2.starts\"\nexec /bin/sh \"$@\"",
        ),
        (
            "gledit-e2e-format",
            "input=$(cat)\nprintf '%s\\n' \"$input\" | head -n 1 >>\"$1\"\n\
             printf '%s\\n' \"$input\" | sed s/total/sum/",
        ),
    ] {
        let path = temp.join("bin").join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("write a command");
        let executable = std::os::unix::fs::PermissionsExt::from_mode(0o755);
        std::fs::set_permissions(&path, executable).expect("make the command executable");
    }
    let command_env = || {
        let parent = std::env::var_os("PATH").unwrap_or_default();
        let dirs = std::iter::once(temp.join("bin")).chain(std::env::split_paths(&parent));
        let path = std::env::join_paths(dirs).expect("join PATH");
        CommandEnv::new([("PATH".into(), path)].into())
    };
    let workspace = |first: &PathBuf| {
        let server = |log: &PathBuf| {
            format!(
                "lsp = {{ program = 'gledit-e2e-lsp', args = ['{}', '{}'] }}",
                mock.display(),
                log.display()
            )
        };
        let mut workspace = Workspace::new_in_directory(&temp);
        workspace.load_startup_config(Ok(Some(format!(
            "[languages.go]\n{}\n\
             formatter = {{ program = 'gledit-e2e-format', args = ['{}'] }}\n\
             [languages.rust]\n{}\n",
            server(&go_log),
            format_log.display(),
            server(&rs_log)
        ))));
        workspace.open_path(first, None, None);
        workspace
    };
    let read = |path: &PathBuf| std::fs::read_to_string(path).unwrap_or_default();
    let server_state = |harness: &E2eHarness| {
        harness.cx.read_entity(&harness.view, |view, _| {
            view.workspace
                .language_server_state(view.workspace.document().id())
        })
    };

    let (resolved, receiver) = async_channel::bounded(1);
    let mut harness = E2eHarness::launch_with_env(
        workspace(&lib),
        true,
        CommandEnvSource::Resolving {
            env: receiver,
            shell: ShellGuard::default(),
        },
        640.0,
        300.0,
        None,
    );
    harness.command(&format!("e {}", closed.display()));
    harness.command("fmt");
    harness.command("bd");
    harness.command(&format!("e {}", main.display()));
    harness.command("fmt");
    harness.command("fmt");
    harness.command(&format!("e {}", lib.display()));
    harness.command("bd");
    assert_eq!(harness.text(), "package main\n\nfunc total() {}");
    assert_eq!(server_state(&harness), Some(LspServerState::Starting));
    for log in [&go_starts, &rs_starts, &format_log, &git_log] {
        assert!(
            !log.exists(),
            "{} ran before the environment",
            log.display()
        );
    }

    harness.cx.allow_parking();
    resolved
        .try_send(command_env())
        .expect("send the environment");
    for _ in 0..1000 {
        harness.settle();
        if server_state(&harness) == Some(LspServerState::Ready)
            && read(&go_log).contains("textDocument/didOpen")
        {
            break;
        }
        // サーバーの出力は別のスレッドから届くため、実時間で待つ。
        std::thread::sleep(Duration::from_millis(10));
        harness.cx.advance_clock(crate::LSP_EVENT_YIELD);
    }
    assert_eq!(server_state(&harness), Some(LspServerState::Ready));
    assert_eq!(harness.text(), "package main\n\nfunc sum() {}");
    assert_eq!(read(&format_log), "package main\n");
    assert_eq!(read(&go_starts), "start\n");
    assert!(!rs_starts.exists(), "the closed document started a server");
    let git_calls = read(&git_log);
    let from_main = format!("-C {} -c ", temp.display());
    assert!(
        !git_calls.is_empty() && git_calls.lines().all(|call| call.starts_with(&from_main)),
        "{git_calls}"
    );
    drop(harness);

    for log in [&go_starts, &format_log, &git_log] {
        std::fs::remove_file(log).expect("clear a log");
    }
    let (resolved, receiver) = async_channel::bounded(1);
    let mut harness = E2eHarness::launch_with_env(
        workspace(&main),
        true,
        CommandEnvSource::Resolving {
            env: receiver,
            shell: ShellGuard::default(),
        },
        640.0,
        300.0,
        None,
    );
    harness.command("fmt");
    harness.command("q");
    // 起動していないサーバーの停止は待たない。
    harness.cx.read_entity(&harness.view, |view, _| {
        assert!(!view.closing);
        assert!(!view.workspace.has_running_language_servers());
    });
    resolved
        .try_send(command_env())
        .expect("send the environment");
    harness.settle();
    for log in [&go_starts, &format_log, &git_log] {
        assert!(!log.exists(), "{} ran after quitting", log.display());
    }

    let _ = std::fs::remove_dir_all(&temp);
}

/// 起動環境の取得中に終了すると、ログインシェルが起動したプロセスも強制終了する。
fn e2e_quitting_stops_the_login_shell() {
    let temp = std::env::temp_dir().join(format!("gledit_e2e_login_shell_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&temp);
    std::fs::create_dir_all(&temp).expect("create temp directory");
    let shell = temp.join("shell");
    let script = "#!/bin/sh\nsh -c 'echo $$ >\"$GLEDIT_CHILD_PID\"; exec sleep 60'\n:\n";
    std::fs::write(&shell, script).expect("write the shell");
    let executable = std::os::unix::fs::PermissionsExt::from_mode(0o755);
    std::fs::set_permissions(&shell, executable).expect("make the shell executable");
    let is_running = |pid: &str| {
        std::process::Command::new("/bin/sh")
            .args(["-c", "kill -0 \"$1\" 2>/dev/null", "sh", pid])
            .status()
            .expect("run sh")
            .success()
    };

    let by_command: fn(&mut E2eHarness) = |harness| harness.command("q");
    // Dockの終了やログアウトは、終了の確認を通らずにアプリを終了する。
    let by_system: fn(&mut E2eHarness) = |harness| harness.cx.update(|app| app.shutdown());
    for (name, quit) in [("command", by_command), ("system", by_system)] {
        let pid_file = temp.join(name);
        let parent = [
            ("SHELL", shell.clone().into_os_string()),
            ("GLEDIT_CHILD_PID", pid_file.clone().into_os_string()),
            ("PATH", std::env::var_os("PATH").unwrap_or_default()),
        ]
        .map(|(name, value)| (name.into(), value))
        .into();
        // 時間切れで終了した場合と区別できるように、取得の時間切れを長くする。
        let command_env = resolve_in_background(parent, Duration::from_secs(60));
        let mut harness =
            E2eHarness::launch_with_env(Workspace::new(), false, command_env, 640.0, 300.0, None);
        let mut pid = String::new();
        for _ in 0..1000 {
            pid = std::fs::read_to_string(&pid_file).unwrap_or_default();
            if pid.ends_with('\n') {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let pid = pid.trim();
        assert!(!pid.is_empty() && is_running(pid), "{name}: {pid:?}");

        quit(&mut harness);

        for _ in 0..500 {
            if !is_running(pid) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!is_running(pid), "{name}: process {pid} is still running");
    }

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

fn e2e_git_branch_in_the_status_bar() {
    let temp = std::env::temp_dir().join(format!("gledit_e2e_git_branch_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&temp);
    let (repository, plain) = (temp.join("repository"), temp.join("plain"));
    for directory in [&repository, &plain] {
        std::fs::create_dir_all(directory).expect("create temp directory");
    }
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(&repository)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(["-c", "user.name=gle", "-c", "user.email=gle@example.com"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .output()
            .expect("run git");
        assert!(output.status.success(), "git {args:?}");
        String::from_utf8(output.stdout).expect("UTF-8 output")
    };
    git(&["init", "-q"]);
    git(&["symbolic-ref", "HEAD", "refs/heads/main"]);
    std::fs::write(repository.join("a.txt"), "a\n").expect("write a.txt");

    // コミットがなくても、最初のコミットを作るブランチの名前を表示する。起動直後のメッセージを
    // 表示している間は隠す。
    let workspace = Workspace::new_in_directory(&repository);
    let mut harness = E2eHarness::open(workspace, 720.0, 240.0);
    assert_eq!(harness.status_branch(), None);
    harness.press_key("j", Some("j"), Modifiers::none());
    assert_eq!(harness.status_branch().as_deref(), Some("main"));

    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "initial"]);
    git(&[
        "checkout",
        "-q",
        "-b",
        "feature/ステータスバーの長いブランチ名",
    ]);
    assert_eq!(harness.status_branch().as_deref(), Some("main"));
    harness.refocus();
    assert_eq!(
        harness.status_branch().as_deref(),
        Some("feature/ステータスバー…")
    );
    harness.capture("60_status_bar_branch");

    // 640px以上では24表示列まで表示し、狭いと短くする。
    harness.resize(640.0, 240.0);
    assert_eq!(
        harness.status_branch().as_deref(),
        Some("feature/ステータスバー…")
    );
    harness.resize(520.0, 240.0);
    assert_eq!(harness.status_branch().as_deref(), Some("feature/ステー…"));

    // 保存の失敗、入力欄、削除確認を表示する間は、ブランチ名の幅も使う。
    harness.press_key("s", None, Modifiers::command());
    assert_eq!(harness.status(), "No file name");
    assert_eq!(harness.status_branch(), None);
    harness.press_key(":", Some(":"), Modifiers::shift());
    assert_eq!(harness.status_branch(), None);
    harness.press_key("escape", None, Modifiers::none());
    assert!(harness.status_branch().is_some());
    harness.toggle_tree();
    harness.select_in_tree("a.txt");
    harness.press_key("d", Some("d"), Modifiers::none());
    assert_eq!(harness.status_branch(), None);
    harness.press_key("n", Some("n"), Modifiers::none());
    assert!(harness.status_branch().is_some());
    harness.toggle_tree();

    // 360pxでは通常もブランチ名を隠し、保存の失敗、入力欄、削除確認が欠けない。
    harness.resize(360.0, 240.0);
    assert_eq!(harness.status_branch(), None);
    harness.press_key("s", None, Modifiers::command());
    assert_eq!(harness.status(), "No file name");
    harness.capture("60_status_bar_narrow_save_error");
    harness.press_key(":", Some(":"), Modifiers::shift());
    harness.type_text("e a.txt");
    harness.capture("60_status_bar_narrow_command_line");
    let (typed, field) = harness.cx.read_entity(&harness.view, |view, _| {
        let line = view.layout.command_line.as_ref().expect("command line");
        (line.shaped.width(), line.bounds.size.width)
    });
    assert!(typed <= field, "{typed:?} is cut off in {field:?}");
    harness.press_key("escape", None, Modifiers::none());
    harness.toggle_tree();
    harness.select_in_tree("a.txt");
    harness.press_key("d", Some("d"), Modifiers::none());
    harness.capture("60_status_bar_narrow_delete_confirmation");
    assert_eq!(
        harness.status_path().as_deref(),
        Some("Delete a.txt? (y/N)")
    );
    harness.press_key("n", Some("n"), Modifiers::none());
    harness.toggle_tree();
    harness.resize(720.0, 240.0);

    git(&["checkout", "-q", "--detach"]);
    harness.refocus();
    let head = git(&["rev-parse", "HEAD"]);
    assert_eq!(
        harness.status_branch(),
        Some(format!("HEAD@{}", &head[..7]))
    );
    harness.capture("61_status_bar_detached_head");
    drop(harness);

    // Gitの管理外では表示せず、取得の失敗も知らせない。
    let workspace = Workspace::new_in_directory(&plain);
    let mut harness = E2eHarness::open(workspace, 720.0, 240.0);
    assert_eq!(harness.status(), format!("[Directory] {}", plain.display()));
    harness.press_key("j", Some("j"), Modifiers::none());
    assert_eq!(harness.status(), "");
    assert_eq!(harness.status_branch(), None);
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
            view.pane_capacity(view.workspace.active_pane()).lines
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

/// ファイルツリーのシナリオで使う一時プロジェクトを作る。
fn file_tree_project(name: &str, files: &[&str]) -> PathBuf {
    let temp = std::env::temp_dir().join(format!("gledit_e2e_{name}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&temp);
    std::fs::create_dir_all(temp.join(".git")).expect("create temp project");
    for file in files {
        let path = temp.join(file);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("create directory");
        std::fs::write(path, format!("// {file}\n").repeat(3)).expect("write file");
    }
    temp
}

fn e2e_file_tree_beside_split_panes() {
    let temp = file_tree_project(
        "tree_split",
        &[
            "crates/gledit-core/src/effect.rs",
            "crates/gledit-core/src/lib.rs",
            "docs/adr/0026.md",
            "docs/adr/README.md",
            "docs/index.md",
            "README.md",
        ],
    );
    let mut harness = E2eHarness::open(Workspace::new_in_directory(&temp), 900.0, 520.0);
    assert_eq!(harness.tree_bounds(), None);

    harness.toggle_tree();
    assert_eq!(harness.tree_rows(), ["crates", "docs", "README.md"]);
    let tree = harness.tree_bounds().expect("painted file tree");
    assert_eq!(
        (f32::from(tree.left()), f32::from(tree.size.width)),
        (0.0, 240.0)
    );
    let [(_, pane, _)] = harness.panes()[..] else {
        panic!("{:?}", harness.panes());
    };
    assert_eq!(f32::from(pane.left()), 240.0);

    // 単一の子だけが続くディレクトリは、1行に連結する。
    harness.press_key("enter", None, Modifiers::none());
    assert_eq!(
        harness.tree_rows(),
        [
            "crates/gledit-core/src",
            "effect.rs",
            "lib.rs",
            "docs",
            "README.md"
        ]
    );
    let image = harness.capture("40_file_tree_compact_folders");
    let theme = harness.theme();
    let (x, y) = harness.selected_tree_row();
    assert!(harness.is_exactly(&image, x, y, theme.color(ThemeColor::SelectedRow)));

    harness.select_in_tree("crates/gledit-core/src/effect.rs");
    harness.press_key("enter", None, Modifiers::none());
    assert!(
        harness
            .text()
            .starts_with("// crates/gledit-core/src/effect.rs")
    );
    harness.toggle_tree();
    harness.select_in_tree("crates/gledit-core/src/lib.rs");
    harness.press_key("v", Some("v"), Modifiers::none());
    assert!(
        harness
            .text()
            .starts_with("// crates/gledit-core/src/lib.rs")
    );

    let [(left, left_bounds, _), (_, right_bounds, _)] = harness.panes()[..] else {
        panic!("{:?}", harness.panes());
    };
    assert_eq!(harness.active_pane(), left);
    assert_eq!(f32::from(left_bounds.left()), 240.0);
    assert_eq!(f32::from(right_bounds.right()), 900.0);
    let image = harness.capture("41_file_tree_beside_split_panes");
    // 本文にフォーカスがある間は、サイドバーの選択行を透過する非アクティブの色にする。
    let (x, y) = harness.selected_tree_row();
    assert_ne!(harness.pixel(&image, x, y), harness.pixel(&image, x, 480.0));
    assert!(!harness.is_exactly(&image, x, y, theme.color(ThemeColor::SelectedRow)));

    // ホイールは、サイドバーの分だけ右にあるペインを動かす。サイドバーがなければ、
    // 区切り線のすぐ左の位置は右のペインに入る。
    let right = harness.panes()[1].0;
    let line_height = harness.line_height();
    let beside_divider = point(left_bounds.right() - px(20.0), px(300.0));
    let scrolled =
        |harness: &E2eHarness| (harness.pane_scroll(left).0, harness.pane_scroll(right).0);
    harness.scroll_at(beside_divider, 0.0, -line_height);
    assert_eq!(scrolled(&harness), (1, 0));
    harness.scroll_at(beside_divider, 0.0, line_height);
    harness.scroll_at(point(px(100.0), px(300.0)), 0.0, -line_height);
    assert_eq!(scrolled(&harness), (0, 0));

    // IMEの候補ウィンドウは、サイドバーの分だけ右にある本文のカーソルに出す。
    harness.press_key("a", Some("A"), Modifiers::shift());
    harness.compose("にほんご");
    let candidate = harness.candidate_bounds();
    let (line, column) = harness.cursor();
    let (x, y) = harness.cell_in(left, line, column);
    assert_eq!(
        (f32::from(candidate.left()), f32::from(candidate.top())),
        (x, y)
    );
    assert!(x > 240.0, "{x}");
    harness.capture("42_file_tree_ime_candidates");
    harness.cancel_composition();
    harness.press_key("escape", None, Modifiers::none());

    // 左端のペインからさらに左へ移ると、サイドバーへ移る。
    harness.window_command("h");
    let focused = harness.cx.read_entity(&harness.view, |view, _| {
        view.workspace.file_tree().is_some_and(|tree| tree.focused)
    });
    assert!(focused);
    // サイドバーを広げると、ペインが右へ寄る。
    harness.press_key(".", Some(">"), Modifiers::shift());
    harness.press_key(".", Some(">"), Modifiers::shift());
    assert_eq!(f32::from(harness.panes()[0].1.left()), 288.0);
    harness.capture("43_file_tree_wider");

    // ウィンドウを狭めると、幅はウィンドウの半分に収まる。
    harness.resize(480.0, 520.0);
    assert_eq!(f32::from(harness.panes()[0].1.left()), 240.0);
    harness.resize(900.0, 520.0);

    // Gitビューは全画面で表示し、閉じるとサイドバーが戻る。
    harness.press_key("space", Some(" "), Modifiers::none());
    harness.press_key("g", Some("g"), Modifiers::none());
    assert_eq!(harness.tree_bounds(), None);
    harness.press_key("q", Some("q"), Modifiers::none());
    assert_eq!(f32::from(harness.panes()[0].1.left()), 288.0);

    harness.toggle_tree();
    harness.press_key("q", Some("q"), Modifiers::none());
    assert_eq!(harness.tree_bounds(), None);
    assert_eq!(f32::from(harness.panes()[0].1.left()), 0.0);

    let _ = std::fs::remove_dir_all(&temp);
}

fn e2e_file_tree_deep_folders_and_file_operations() {
    let long = "a_very_long_module_name_that_does_not_fit_in_the_sidebar.rs";
    let deep = format!("app/src/features/editor/panes/{long}");
    let mut files = vec![
        deep.clone(),
        "app/src/features/editor/mod.rs".to_string(),
        "app/src/main.rs".to_string(),
        "app/build.rs".to_string(),
    ];
    files.extend((0..30).map(|index| format!("item_{index:02}.txt")));
    let files: Vec<&str> = files.iter().map(String::as_str).collect();
    let temp = file_tree_project("tree_deep", &files);
    let mut harness = E2eHarness::open(Workspace::new_in_directory(&temp), 900.0, 420.0);
    harness.toggle_tree();
    // `features` は展開すると、子の `editor` と1行に連結する。
    for path in [
        "app/",
        "app/src/",
        "app/src/features/",
        "app/src/features/editor/panes/",
    ] {
        harness.select_in_tree(path);
        harness.press_key("enter", None, Modifiers::none());
    }
    harness.select_in_tree(&deep);
    harness.capture("44_file_tree_deep_folders");

    // 横のホイールと `zl` で、フォーカスや選択を変えずに名前の続きを表示する。
    let scroll_left = |harness: &E2eHarness| {
        harness.cx.read_entity(&harness.view, |view, _| {
            view.workspace.file_tree().expect("file tree").scroll_left
        })
    };
    let inside = point(px(100.0), px(200.0));
    let pane_scroll = harness.pane_scroll(harness.active_pane());
    harness.scroll_at(inside, -400.0, 0.0);
    assert!(scroll_left(&harness) > 0.0);
    assert_eq!(harness.tree_selected_path(), deep);
    let image = harness.capture("45_file_tree_horizontal_scroll");
    // 横へスクロールした名前は、本文の側にはみ出さない。
    let tree = harness.tree_bounds().expect("painted file tree");
    let theme = harness.theme();
    let right = f32::from(tree.right());
    assert!(!harness.region_paints(
        &image,
        (
            right + 1.0,
            4.0,
            right + 7.0,
            f32::from(tree.bottom()) - 4.0
        ),
        theme.color(ThemeColor::Text)
    ));
    harness.scroll_at(inside, 400.0, 0.0);
    assert_eq!(scroll_left(&harness), 0.0);
    harness.press_key("z", Some("z"), Modifiers::none());
    harness.press_key("l", Some("l"), Modifiers::none());
    assert_eq!(scroll_left(&harness), harness.metrics().3);
    harness.press_key("z", Some("z"), Modifiers::none());
    harness.press_key("h", Some("h"), Modifiers::none());

    // 縦のホイールは、選択を変えずに一覧を動かす。
    let scroll_top = |harness: &E2eHarness| {
        harness.cx.read_entity(&harness.view, |view, _| {
            view.workspace.file_tree().expect("file tree").scroll_top
        })
    };
    let top = scroll_top(&harness);
    let line_height = harness.line_height();
    harness.scroll_at(inside, 0.0, -line_height * 3.0);
    assert_eq!(scroll_top(&harness), top + 3);
    assert_eq!(harness.tree_selected_path(), deep);
    assert_eq!(harness.pane_scroll(harness.active_pane()), pane_scroll);
    // キーでの移動は、選択中の行まで戻る。
    harness.press_key("g", Some("G"), Modifiers::shift());
    assert_eq!(harness.tree_selected_path(), "item_29.txt");
    let image = harness.capture("46_file_tree_scrolled_to_the_bottom");
    let (x, y) = harness.selected_tree_row();
    assert!(harness.is_exactly(&image, x, y, theme.color(ThemeColor::SelectedRow)));

    // 一時ルートにすると、深いディレクトリを左端から表示する。
    harness.select_in_tree("app/src/features/editor/");
    harness.press_key("]", Some("]"), Modifiers::none());
    assert_eq!(harness.tree_rows(), ["panes", long, "mod.rs"]);
    harness.capture("47_file_tree_temporary_root");

    // 作成、リネーム、削除は非同期に実行され、一覧と画面に反映される。
    harness.press_key("a", Some("a"), Modifiers::none());
    harness.type_text("notes.txt");
    let image = harness.capture("48_file_tree_new_entry_input");
    assert!(!harness.is_exactly(&image, 100.0, 420.0 - 13.0, theme.color(ThemeColor::Text)));
    harness.press_key("enter", None, Modifiers::none());
    let editor = temp.join("app/src/features/editor");
    // 選択はディレクトリ `panes` にあるため、その中に作る。
    assert!(editor.join("panes/notes.txt").is_file());
    assert_eq!(
        harness.tree_selected_path(),
        "app/src/features/editor/panes/notes.txt"
    );

    harness.press_key("r", Some("R"), Modifiers::shift());
    for _ in 0..3 {
        harness.press_key("backspace", None, Modifiers::none());
    }
    harness.type_text("md");
    harness.capture("49_file_tree_rename_input");
    harness.press_key("enter", None, Modifiers::none());
    assert!(editor.join("panes/notes.md").is_file());
    assert!(!editor.join("panes/notes.txt").exists());
    assert_eq!(
        harness.tree_selected_path(),
        "app/src/features/editor/panes/notes.md"
    );

    harness.press_key("d", Some("d"), Modifiers::none());
    harness.capture("50_file_tree_delete_confirmation");
    harness.press_key("y", Some("y"), Modifiers::none());
    assert!(!editor.join("panes/notes.md").exists());
    assert_eq!(harness.tree_rows(), ["panes", long, "mod.rs"]);
    harness.capture("51_file_tree_after_delete");

    // 狭いウィンドウでは、ファイル名と `(y/N)` が残るようにパスの左側を省略する。
    harness.resize(360.0, 420.0);
    harness.select_in_tree(&deep);
    harness.capture("52_file_tree_narrow_path");
    let path = harness.status_path().expect("a fitted path");
    assert!(path.starts_with('…') && path.ends_with(".rs"), "{path}");
    harness.press_key("d", Some("d"), Modifiers::none());
    harness.capture("53_file_tree_narrow_delete_confirmation");
    let prompt = harness.status_path().expect("a fitted path");
    assert!(
        prompt.starts_with("Delete …") && prompt.ends_with(".rs? (y/N)"),
        "{prompt}"
    );
    harness.press_key("n", Some("n"), Modifiers::none());
    assert!(temp.join(&deep).is_file());

    // 入力欄より長い名前でも、変換中の文字と候補ウィンドウをウィンドウ内に出す。
    harness.press_key("r", Some("R"), Modifiers::shift());
    harness.compose("にほんご");
    let candidate = harness.candidate_bounds();
    harness.capture("54_file_tree_narrow_rename_input");
    let field = harness.command_line_bounds();
    assert!(field.right() <= px(360.0), "{field:?}");
    assert!(
        candidate.left() >= field.left() && candidate.right() <= field.right(),
        "{candidate:?} outside {field:?}"
    );
    harness.cancel_composition();
    harness.press_key("escape", None, Modifiers::none());

    let _ = std::fs::remove_dir_all(&temp);
}

/// `repository` で `git` を実行する。マージの競合のような失敗は、呼び出し側が確かめる。
fn run_git(repository: &Path, args: &[&str]) -> bool {
    std::process::Command::new("git")
        .arg("-C")
        .arg(repository)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(["-c", "user.name=gle", "-c", "user.email=gle@example.com"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .expect("run git")
        .status
        .success()
}

/// `files` をコミットした `main` ブランチのリポジトリを作る。
fn committed_repository(name: &str, files: &[&str]) -> PathBuf {
    let temp = std::env::temp_dir().join(format!("gledit_e2e_{name}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&temp);
    for file in files {
        let path = temp.join(file);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("create directory");
        std::fs::write(path, format!("// {file}\n")).expect("write file");
    }
    assert!(run_git(&temp, &["init", "-q"]));
    assert!(run_git(&temp, &["symbolic-ref", "HEAD", "refs/heads/main"]));
    assert!(run_git(&temp, &["add", "-A"]));
    assert!(run_git(&temp, &["commit", "-q", "-m", "initial"]));
    temp
}

fn e2e_file_tree_git_status() {
    let long = "z_a_very_long_file_name_that_does_not_fit_in_the_sidebar.rs";
    let temp = committed_repository(
        "tree_git",
        &[
            "docs/a.md",
            "src/core/gone.rs",
            "src/core/lib.rs",
            "clean.txt",
            "conflict.txt",
            "modified.txt",
            "removed.txt",
            long,
        ],
    );
    let write = |name: &str, content: &str| {
        let path = temp.join(name);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("create directory");
        std::fs::write(path, content).expect("write file");
    };
    assert!(run_git(&temp, &["checkout", "-q", "-b", "other"]));
    write("conflict.txt", "theirs\n");
    assert!(run_git(&temp, &["commit", "-q", "-am", "theirs"]));
    assert!(run_git(&temp, &["checkout", "-q", "main"]));
    write("conflict.txt", "ours\n");
    assert!(run_git(&temp, &["commit", "-q", "-am", "ours"]));
    assert!(!run_git(&temp, &["merge", "-q", "other"]));

    write("modified.txt", "changed\n");
    write(long, "changed\n");
    write("added.txt", "added\n");
    assert!(run_git(&temp, &["add", "added.txt"]));
    assert!(run_git(&temp, &["rm", "-q", "--cached", "removed.txt"]));
    write("notes/new.md", "new\n");
    write("untracked.txt", "untracked\n");
    std::fs::remove_file(temp.join("src/core/gone.rs")).expect("delete gone.rs");

    let mut harness = E2eHarness::open(Workspace::new_in_directory(&temp), 900.0, 520.0);
    harness.toggle_tree();
    let long_label = format!("{long} M");
    assert_eq!(
        harness.tree_labels(),
        [
            "docs",
            "notes ?",
            "src M",
            "added.txt A",
            "clean.txt",
            "conflict.txt U",
            "modified.txt M",
            "removed.txt D",
            "untracked.txt ?",
            long_label.as_str(),
        ]
    );
    let image = harness.capture("67_file_tree_git_status");
    let theme = harness.theme();
    for (label, color) in [
        ("notes ?", ThemeColor::DiffAdded),
        ("src M", ThemeColor::DiffModified),
        ("added.txt A", ThemeColor::DiffAdded),
        ("conflict.txt U", ThemeColor::DiagnosticError),
        ("modified.txt M", ThemeColor::DiffModified),
        ("removed.txt D", ThemeColor::DiffDeleted),
        ("untracked.txt ?", ThemeColor::DiffAdded),
        ("clean.txt", ThemeColor::Text),
    ] {
        assert!(
            harness.region_paints(&image, harness.tree_row_area(label), theme.color(color)),
            "{label} is not painted with {color:?}"
        );
    }
    let clean = harness.tree_row_area("clean.txt");
    for color in [
        ThemeColor::DiffAdded,
        ThemeColor::DiffModified,
        ThemeColor::DiffDeleted,
    ] {
        assert!(!harness.region_paints(&image, clean, theme.color(color)));
    }

    // 展開して連結した行にも、削除したファイルの分の印が付く。
    harness.select_in_tree("src/");
    harness.press_key("enter", None, Modifiers::none());
    assert_eq!(harness.tree_labels()[2..4], ["src/core M", "lib.rs"]);

    // 右端まで横へスクロールすると、長い名前の末尾の印が見える。
    harness.scroll_at(point(px(100.0), px(200.0)), -2000.0, 0.0);
    let image = harness.capture("67_file_tree_git_status_scrolled");
    let (_, top, right, bottom) = harness.tree_row_area(&long_label);
    let cell = harness.metrics().3;
    let mark_left = right - gledit_core::FILE_TREE_PADDING - cell;
    assert!(harness.region_paints(
        &image,
        (mark_left, top, right, bottom),
        theme.color(ThemeColor::DiffModified)
    ));

    let _ = std::fs::remove_dir_all(&temp);
}

fn e2e_file_tree_focus_refresh() {
    let temp = committed_repository("tree_refresh", &["docs/a.md", "docs/b.md", "z.txt"]);
    let mut harness = E2eHarness::open(Workspace::new_in_directory(&temp), 900.0, 420.0);
    harness.toggle_tree();
    harness.press_key("enter", None, Modifiers::none());
    harness.select_in_tree("docs/b.md");
    assert_eq!(harness.tree_labels(), ["docs", "a.md", "b.md", "z.txt"]);

    // 別のアプリが変更した後にウィンドウへ戻ると、`r` を押さなくても一覧と印が変わる。
    std::fs::write(temp.join("docs/a.md"), "changed\n").expect("change a.md");
    std::fs::write(temp.join("docs/added.md"), "added\n").expect("write added.md");
    std::fs::remove_file(temp.join("z.txt")).expect("delete z.txt");
    assert_eq!(harness.tree_labels(), ["docs", "a.md", "b.md", "z.txt"]);
    harness.refocus();

    assert_eq!(
        harness.tree_labels(),
        ["docs M", "a.md M", "added.md ?", "b.md"]
    );
    assert_eq!(harness.tree_selected_path(), "docs/b.md");
    harness.capture("68_file_tree_focus_refresh");

    let _ = std::fs::remove_dir_all(&temp);
}

/// 選択ダイアログに応答するためのハーネス。応答を返せるのはGPUIの [`TestAppContext`] だけで、
/// 画面は撮影できない。
struct DialogHarness {
    cx: TestAppContext,
    window: WindowHandle<GleditAppView>,
}

impl DialogHarness {
    fn open(workspace: Workspace) -> Self {
        let text_system = gpui_platform::current_platform(true).text_system();
        let mut cx =
            TestAppContext::build_with_text_system(TestDispatcher::new(0), None, text_system);
        cx.update(app_menu::install);
        let command_env = CommandEnvSource::Ready(CommandEnv::inherit());
        let window = cx.open_window(size(px(760.0), px(420.0)), |window, cx| {
            GleditAppView::new(workspace, false, command_env, window, cx)
        });
        let mut harness = Self { cx, window };
        harness.settle();
        harness
    }

    fn settle(&mut self) {
        self.cx.run_until_parked();
        self.cx
            .update_window(self.window.into(), |_, window, app| {
                let _ = window.draw(app);
            })
            .expect("draw window");
    }

    fn press(&mut self, keystroke: &'static str) {
        let keystroke = Keystroke::parse(keystroke).expect("valid keystroke");
        self.cx.dispatch_keystroke(self.window.into(), keystroke);
        self.settle();
    }

    /// メニューの項目を選んだときと同じように、アクションを送る。
    fn choose_menu_item(&mut self, action: impl Action) {
        self.cx.dispatch_action(self.window.into(), action);
        self.settle();
    }

    /// 表示中のダイアログに `paths` を返す。`None` はキャンセル。ダイアログの設定を返す。
    fn answer(&mut self, paths: Option<Vec<PathBuf>>) -> PathPromptOptions {
        let mut shown = None;
        self.cx.simulate_path_prompt_response(|options| {
            shown = Some(options.clone());
            paths
        });
        self.settle();
        shown.expect("a dialog was shown")
    }

    fn read<R>(&mut self, read: impl FnOnce(&GleditAppView) -> R) -> R {
        self.window
            .update(&mut self.cx, |view, _, _| read(view))
            .expect("read the window")
    }

    /// `(タイトル, 未保存, 表示中)`。
    fn tabs(&mut self) -> Vec<(String, bool, bool)> {
        self.read(|view| {
            view.workspace
                .tab_summaries()
                .into_iter()
                .map(|tab| (tab.title, tab.dirty, tab.active))
                .collect()
        })
    }

    fn working_directory(&mut self) -> Option<PathBuf> {
        self.read(|view| view.workspace.working_directory().map(PathBuf::from))
    }

    fn status(&mut self) -> String {
        self.read(|view| {
            view.workspace
                .status_message()
                .unwrap_or_default()
                .to_string()
        })
    }
}

fn e2e_menu_bar_and_open_dialogs() {
    let project = file_tree_project("menu_open", &["src/lib.rs", "a.txt", "b.txt"]);
    let project = project.canonicalize().expect("canonical project");
    let mut workspace = Workspace::new();
    for ch in "idraft".chars() {
        let key = gledit_core::KeyEvent::new(gledit_core::KeyCode::Char(ch), Default::default());
        if workspace.handle_key(key) == gledit_core::VimOutcome::ExpectTextInput {
            workspace.commit_text_input(&ch.to_string());
        }
    }
    workspace.handle_key(gledit_core::KeyEvent::escape());
    let mut harness = DialogHarness::open(workspace);

    let menus = harness.cx.update(|app| app.get_menus()).expect("menus");
    let menus: Vec<_> = menus
        .iter()
        .map(|menu| {
            let items: Vec<_> = menu
                .items
                .iter()
                .map(|item| match item {
                    OwnedMenuItem::Action { name, action, .. } => (name.as_str(), action.name()),
                    _ => panic!("unexpected menu item"),
                })
                .collect();
            (menu.name.as_ref(), items)
        })
        .collect();
    assert_eq!(
        menus,
        [
            ("Gledit", vec![("Quit Gledit", "gledit::Quit")]),
            (
                "File",
                vec![
                    ("Open File…", "gledit::OpenFileDialog"),
                    ("Open Folder…", "gledit::OpenFolderDialog"),
                    ("Save", "gledit::Save"),
                ]
            ),
        ]
    );

    // 表示中に重ねて呼んでも、ダイアログは1つだけ。キャンセルでは何も変わらない。
    let before = (harness.tabs(), harness.status());
    harness.press("cmd-o");
    harness.press("cmd-o");
    harness.press("cmd-shift-o");
    harness.choose_menu_item(OpenFolderDialog);
    let options = harness.answer(None);
    assert!(options.files && !options.directories && options.multiple);
    assert!(!harness.cx.did_prompt_for_paths());
    assert_eq!((harness.tabs(), harness.status()), before);
    assert_eq!(harness.working_directory(), None);

    // 空の選択も、何も変えない。
    harness.choose_menu_item(OpenFileDialog);
    harness.answer(Some(Vec::new()));
    assert_eq!((harness.tabs(), harness.status()), before);

    harness.press("cmd-o");
    harness.answer(Some(vec![project.join("a.txt"), project.join("b.txt")]));
    assert_eq!(
        harness.tabs(),
        [
            ("[No Name]".to_string(), true, false),
            ("a.txt".to_string(), false, false),
            ("b.txt".to_string(), false, true),
        ]
    );

    harness.press("cmd-shift-o");
    let options = harness.answer(Some(vec![project.join("src")]));
    assert!(!options.files && options.directories && !options.multiple);
    assert_eq!(harness.working_directory(), Some(project.join("src")));
    assert!(harness.status().starts_with("[Directory] "));
    assert_eq!(harness.tabs().len(), 3);
    assert!(harness.tabs()[0].1, "the unsaved buffer is kept");

    harness.choose_menu_item(OpenFolderDialog);
    harness.answer(Some(vec![project.join("a.txt")]));
    assert!(
        harness.status().starts_with("Not a folder: "),
        "{}",
        harness.status()
    );
    assert_eq!(harness.working_directory(), Some(project.join("src")));

    // 終了の処理を始めた後は、結果を反映せず、新しいダイアログも開かない。
    harness.press("cmd-shift-o");
    harness
        .window
        .update(&mut harness.cx, |view, _, _| view.closing = true)
        .expect("start closing");
    harness.answer(Some(vec![project.clone()]));
    assert_eq!(harness.working_directory(), Some(project.join("src")));
    harness
        .window
        .update(&mut harness.cx, |view, window, cx| {
            view.on_open_folder_dialog(&OpenFolderDialog, window, cx);
        })
        .expect("choose the menu item while closing");
    assert!(!harness.cx.did_prompt_for_paths());

    harness.cx.quit();
    let _ = std::fs::remove_dir_all(&project);
}

fn e2e_opened_folder_replaces_the_file_tree() {
    let old = file_tree_project("open_folder_old", &["old.rs"]);
    let new = file_tree_project("open_folder_new", &["docs/guide.md", "new.rs"]);
    let mut harness = E2eHarness::open(Workspace::new_in_directory(&old), 760.0, 420.0);
    harness.toggle_tree();
    assert_eq!(harness.tree_rows(), ["old.rs"]);

    harness
        .cx
        .update_window(harness.window.into(), |_, window, app| {
            harness.view.update(app, |view, cx| {
                view.open_chosen(Chosen::Folder(new.clone()), window, cx);
            });
        })
        .expect("open the folder");
    harness.settle();

    assert_eq!(harness.tree_rows(), ["docs", "new.rs"]);
    assert!(harness.status().starts_with("[Directory] "));
    harness.capture("54_opened_folder_file_tree");

    let _ = std::fs::remove_dir_all(&old);
    let _ = std::fs::remove_dir_all(&new);
}

fn e2e_open_file_dialog_leaves_directories_out() {
    let project = file_tree_project("open_package", &["Sample.app/Info.plist", "a.txt"]);
    let project = project.canonicalize().expect("canonical project");
    let package = project.join("Sample.app");
    // 空の無名バッファだけの状態では、`open` コマンドならディレクトリを作業ディレクトリにする。
    let mut harness = DialogHarness::open(Workspace::new());

    harness.choose_menu_item(OpenFileDialog);
    harness.answer(Some(vec![package.clone()]));
    let status = harness.status();
    assert!(status.starts_with("Not a file: "), "{status}");
    assert!(status.ends_with("Sample.app"), "{status}");
    assert_eq!(harness.working_directory(), None);
    assert_eq!(harness.tabs(), [("[No Name]".to_string(), false, true)]);

    harness.choose_menu_item(OpenFileDialog);
    harness.answer(Some(vec![package, project.join("a.txt")]));
    assert_eq!(harness.working_directory(), None);
    assert_eq!(harness.tabs(), [("a.txt".to_string(), false, true)]);

    harness.cx.quit();
    let _ = std::fs::remove_dir_all(&project);
}

/// `<Space>d` の一覧が開いている全文書の診断を描画し、幅の狭いウィンドウでもメッセージを残す。
fn e2e_diagnostics_picker() {
    let temp = std::env::temp_dir().join(format!(
        "gledit_e2e_diagnostics_picker_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&temp);
    let nested = "internal/persistence/repository/user_account_repository.go";
    std::fs::create_dir_all(temp.join("internal/persistence/repository"))
        .expect("create temp project");
    let temp = temp.canonicalize().expect("canonical temp project");
    let source = "package main\n\nfunc main() {\n\thelper(x)\n\ty := 1\n}\n";
    std::fs::write(temp.join("go.mod"), "module example\n").expect("write go.mod");
    std::fs::write(temp.join("main.go"), source).expect("write main.go");
    std::fs::write(temp.join(nested), source).expect("write the nested file");
    let mock = temp.join("mock_server.sh");
    let log = temp.join("received.log");
    std::fs::write(&mock, include_str!("lsp/mock_server.sh")).expect("write the mock server");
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
    workspace.load_startup_config(Ok(Some(format!(
        "[languages.go]\nlsp = {{ program = 'sh', args = ['{}', '{}'] }}\n",
        mock.display(),
        log.display()
    ))));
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

/// `]c` でハンクへ移り、`<Space>hp` の変更前の内容がカーソル位置のポップアップに描かれる。
fn e2e_hunk_preview() {
    let temp = std::env::temp_dir().join(format!("gledit_e2e_hunk_preview_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&temp);
    std::fs::create_dir_all(&temp).expect("create temp project");
    let path = temp.join("values.txt");
    let mut lines: Vec<String> = (1..=30).map(|n| format!("value{n:02} := {n}")).collect();
    lines[4] = "\tvalue05 := 5 // 変更前の日本語コメント".to_string();
    std::fs::write(&path, format!("{}\n", lines.join("\n"))).expect("write values.txt");
    assert!(run_git(&temp, &["init", "-q"]));
    assert!(run_git(&temp, &["add", "-A"]));
    assert!(run_git(&temp, &["commit", "-q", "-m", "initial"]));
    lines[4] = "\tvalue05 := 500".to_string();
    lines.remove(19);
    std::fs::write(&path, format!("{}\n", lines.join("\n"))).expect("change values.txt");

    // テストを実行するディレクトリもリポジトリのため、作成したリポジトリを検索ルートにする。
    let mut workspace = Workspace::new();
    workspace.open_launch_file(&path, None, None);
    let mut harness = E2eHarness::open(workspace, 760.0, 520.0);

    let next_hunk = |harness: &mut E2eHarness| {
        harness.press_key("]", Some("]"), Modifiers::none());
        harness.press_key("c", Some("c"), Modifiers::none());
    };
    let preview = |harness: &mut E2eHarness| {
        harness.press_key("space", Some(" "), Modifiers::none());
        harness.press_key("h", Some("h"), Modifiers::none());
        harness.press_key("p", Some("p"), Modifiers::none());
        let bounds = harness.popup_bounds().expect("a hunk preview");
        let lines = harness.cx.read_entity(&harness.view, |view, _| {
            view.workspace.popup().expect("a popup").lines.clone()
        });
        (bounds, lines)
    };
    const INSET: (f32, f32) = (9.0, 5.0);
    let line_height = harness.line_height();
    let row = |popup: Bounds<Pixels>, row: usize| {
        let top = f32::from(popup.top()) + INSET.1 + line_height * row as f32;
        (
            f32::from(popup.left()) + INSET.0,
            top,
            f32::from(popup.right()) - INSET.0,
            top + line_height,
        )
    };
    let theme = harness.theme();
    let text = theme.color(ThemeColor::Text);
    let panel = theme.color(ThemeColor::PanelBackground);

    next_hunk(&mut harness);
    assert_eq!(harness.cursor(), (4, 1));
    assert_eq!(harness.status(), "Hunk 1/2");

    let (popup, shown) = preview(&mut harness);
    assert_eq!(
        shown,
        [
            "Hunk 1/2 (Modified -1 +1) [saved]",
            "-     value05 := 5 // 変更前の日本語コメント",
        ]
    );
    // タブの後ろのカーソルは、4表示列目にある。
    let (x, y) = harness.cell_in(harness.active_pane(), 4, 4);
    assert!((f32::from(popup.left()) - x).abs() < 0.01);
    assert!((f32::from(popup.top()) - (y + line_height)).abs() < 0.01);
    let image = harness.capture("73_hunk_preview_popup");
    let inside = (
        f32::from(popup.right()) - 12.0,
        f32::from(popup.top()) + 3.0,
    );
    assert!(harness.is_exactly(&image, inside.0, inside.1, panel));
    assert!(harness.region_paints(&image, row(popup, 0), text));
    assert!(harness.region_paints(&image, row(popup, 1), text));

    harness.press_key("escape", None, Modifiers::none());
    assert_eq!(harness.popup_bounds(), None);

    // 削除のみのハンクは、削除した位置の直前の行に停止する。
    next_hunk(&mut harness);
    assert_eq!(harness.cursor(), (18, 0));
    assert_eq!(harness.status(), "Hunk 2/2");
    harness.press_key("a", Some("A"), Modifiers::shift());
    harness.type_text(" // edited");
    harness.press_key("escape", None, Modifiers::none());
    let (popup, shown) = preview(&mut harness);
    assert_eq!(
        shown,
        [
            "Hunk 2/2 (Deleted -1 +0) [saved; unsaved edits]",
            "- value20 := 20",
        ]
    );
    let image = harness.capture("74_hunk_preview_unsaved");
    assert!(harness.region_paints(&image, row(popup, 0), text));
    assert!(harness.region_paints(&image, row(popup, 1), text));

    let _ = std::fs::remove_dir_all(&temp);
}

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
