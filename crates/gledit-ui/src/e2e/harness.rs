use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gledit_core::{
    BackgroundKind, ByteOffset, DiffLineKind, PaneId, TextStyleKind, ThemeColor, Workspace,
};
use gpui::{
    AnyWindowHandle, App, AppContext as _, Bounds, ClipboardItem, Context, Entity,
    EntityInputHandler, HeadlessAppContext, IntoElement, KeyDownEvent, Keystroke, Modifiers,
    Pixels, PlatformInput, Point, Render, Rgba, ScrollDelta, ScrollEvent, ScrollSource, TouchPhase,
    Window, WindowHandle, div, point, px, size,
};

use crate::GleditAppView;
use crate::app_menu;
use crate::command_env::{CommandEnv, CommandEnvSource};
use crate::icons::Assets;
use crate::layout::RenderedLine;
use crate::pane_layout::header_height;
use crate::theme::Theme;
use crate::theme::tokens::TITLEBAR_HEIGHT_PX;

pub(super) struct E2eHarness {
    pub(super) cx: HeadlessAppContext,
    pub(super) window: WindowHandle<GleditAppView>,
    pub(super) view: Entity<GleditAppView>,
    /// ウィンドウの論理幅。撮影した画像の拡大率を求める。
    width: f32,
}

impl E2eHarness {
    pub(super) fn open(workspace: Workspace, width: f32, height: f32) -> Self {
        Self::open_with_clipboard(workspace, width, height, None)
    }

    /// 起動する前にクリップボードへ `clipboard` を入れておく。
    pub(super) fn open_with_clipboard(
        workspace: Workspace,
        width: f32,
        height: f32,
        clipboard: Option<&str>,
    ) -> Self {
        // テストを動かす環境の言語サーバーで結果が変わらないように、起動しない。
        Self::launch(workspace, false, width, height, clipboard)
    }

    pub(super) fn launch(
        workspace: Workspace,
        language_servers: bool,
        width: f32,
        height: f32,
        clipboard: Option<&str>,
    ) -> Self {
        let command_env = CommandEnvSource::Ready(CommandEnv::inherit());
        let mut harness = Self::launch_with_env(
            workspace,
            language_servers,
            command_env,
            width,
            height,
            clipboard,
        );
        // ヘッドレスのウィンドウは非アクティブで開くため、起動したアプリと同じ状態にする。
        harness.activate();
        harness
    }

    /// ウィンドウを非アクティブのまま開く。アクティブにするとGitの状態を取り直すため、起動時に
    /// 出る外部コマンドを調べるシナリオが使う。
    pub(super) fn launch_with_env(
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
            Arc::new(Assets),
            gpui_platform::current_headless_renderer,
        );
        cx.update(|app: &mut App| {
            app_menu::install(app);
            // E2Eは装飾のモーションを止めて実行する（ADR-0040）。
            app.set_reduce_motion(true);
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

    pub(super) fn settle(&mut self) {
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

    pub(super) fn press_key(&mut self, key: &str, key_char: Option<&str>, modifiers: Modifiers) {
        self.press_key_without_settling(key, key_char, modifiers);
        self.settle();
    }

    /// バックグラウンドの処理を進めずにキーを送る。外部コマンドの結果を待つ間の表示を撮影する。
    pub(super) fn press_key_without_settling(
        &mut self,
        key: &str,
        key_char: Option<&str>,
        modifiers: Modifiers,
    ) {
        self.key_down(key, key_char, modifiers, false);
    }

    /// キーを押し続けて繰り返し届くキーを送る。
    pub(super) fn repeat_key(&mut self, key: &str, key_char: Option<&str>) {
        self.key_down(key, key_char, Modifiers::none(), true);
        self.settle();
    }

    fn key_down(&mut self, key: &str, key_char: Option<&str>, modifiers: Modifiers, is_held: bool) {
        let event = PlatformInput::KeyDown(KeyDownEvent {
            keystroke: Keystroke {
                modifiers,
                key: key.to_string(),
                key_char: key_char.map(str::to_string),
            },
            is_held,
            prefer_character_input: false,
        });
        self.cx
            .update_window(self.window.into(), |_, window, app| {
                let _ = window.dispatch_event(event, app);
            })
            .expect("dispatch key event");
    }

    /// テキスト入力を受け付ける状態で文字を打つ。`press_key` と違い、IMEを経由して入力欄へ
    /// 渡る。
    pub(super) fn type_text(&mut self, text: &str) {
        for ch in text.chars() {
            self.type_without_settling(ch);
            self.settle();
        }
    }

    /// [`Self::type_text`] と同じ経路で1文字を打つ。バックグラウンドの処理は進めない。
    pub(super) fn type_without_settling(&mut self, ch: char) {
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
    }

    pub(super) fn cursor(&self) -> (usize, usize) {
        self.cx.read_entity(&self.view, |view, _| {
            let head = view.workspace.view().selection().head;
            let point = view.workspace.document().buffer().byte_to_point(head);
            (point.line, point.byte_col)
        })
    }

    pub(super) fn text(&self) -> String {
        self.cx.read_entity(&self.view, |view, _| {
            let buffer = view.workspace.document().buffer();
            buffer.slice_to_string(ByteOffset::ZERO..buffer.byte_len())
        })
    }

    pub(super) fn status(&self) -> String {
        self.cx.read_entity(&self.view, |view, _| {
            view.workspace
                .status_message()
                .unwrap_or_default()
                .to_string()
        })
    }

    /// ステータスバーに描画したブランチ。
    pub(super) fn status_branch(&self) -> Option<String> {
        self.cx
            .read_entity(&self.view, |view, _| view.layout.status_branch.clone())
    }

    pub(super) fn status_position(&self) -> Option<String> {
        self.cx
            .read_entity(&self.view, |view, _| view.layout.status_position.clone())
    }

    /// ネイティブの全画面との間を切り替える。
    pub(super) fn toggle_fullscreen(&mut self) {
        self.cx
            .update_window(self.window.into(), |_, window, _| {
                window.toggle_fullscreen()
            })
            .expect("toggle fullscreen");
        self.settle();
    }

    /// ほかのウィンドウへ移ってから、このウィンドウへ戻る。
    pub(super) fn refocus(&mut self) {
        self.deactivate();
        self.activate();
    }

    /// ウィンドウをアクティブにする。ヘッドレスのウィンドウは、非アクティブの状態で開く。
    pub(super) fn activate(&mut self) {
        self.activate_window(self.window.into());
    }

    /// ほかのウィンドウへ移り、このウィンドウを非アクティブにする。
    pub(super) fn deactivate(&mut self) {
        let other = self
            .cx
            .open_window(size(px(120.0), px(80.0)), |_, app| app.new(|_| BlankWindow))
            .expect("open another window");
        self.activate_window(other.into());
    }
    fn activate_window(&mut self, window: AnyWindowHandle) {
        self.cx
            .update_window(window, |_, window, _| window.activate_window())
            .expect("activate a window");
        self.settle();
    }

    /// 描画する行にある、`kind` の背景の行と範囲。
    pub(super) fn highlights(&self, kind: BackgroundKind) -> Vec<(usize, Range<usize>)> {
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

    pub(super) fn clipboard(&mut self) -> Option<String> {
        self.cx
            .update(|app| app.read_from_clipboard().and_then(|item| item.text()))
    }

    /// `:` に続けて `command` を入力して実行する。
    pub(super) fn command(&mut self, command: &str) {
        self.press_key(":", Some(":"), Modifiers::shift());
        self.type_text(command);
        self.press_key("enter", None, Modifiers::none());
    }

    /// [`Self::command`] と同じ入力をするが、背景の処理を進めない。外部処理が終わる前の操作を
    /// 調べる。
    pub(super) fn command_without_settling(&mut self, command: &str) {
        let keystroke = |key: &str, key_char: Option<String>| Keystroke {
            modifiers: Modifiers::none(),
            key: key.to_string(),
            key_char,
        };
        let typed = std::iter::once(':').chain(command.chars());
        let keystrokes = typed
            .map(|ch| keystroke(&ch.to_string(), Some(ch.to_string())))
            .chain([keystroke("enter", None)]);
        for keystroke in keystrokes {
            self.cx
                .update_window(self.window.into(), |_, window, app| {
                    window.dispatch_keystroke(keystroke, app);
                })
                .expect("type command");
            self.draw();
        }
    }

    /// 反映中の配色。
    pub(super) fn theme(&self) -> Theme {
        self.cx
            .read_entity(&self.view, |view, _| view.theme.clone())
    }

    /// 反映中のフォント名、文字の大きさ、行の高さ、1セルの幅。
    pub(super) fn metrics(&self) -> (String, f32, f32, f32) {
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

    pub(super) fn line_height(&self) -> f32 {
        self.metrics().2
    }

    /// 描画した `line` 行目の上端。
    pub(super) fn line_top(&self, line: usize) -> f32 {
        self.cx.read_entity(&self.view, |view, _| {
            rendered(view, line).text_origin.y.into()
        })
    }

    /// テストプラットフォームのクリップボードはメモリ上にあり、OSのものは変わらない。
    pub(super) fn set_clipboard(&mut self, text: &str) {
        let item = ClipboardItem::new_string(text.to_string());
        self.cx.update(|app| app.write_to_clipboard(item));
    }

    /// 撮影した画像の、`line` 行目の表示列 `column` のセルの色。文字と重ならない上端を読む。
    pub(super) fn cell_color(
        &self,
        image: &(u32, u32, Vec<u8>),
        line: usize,
        column: usize,
    ) -> [u8; 4] {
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
    pub(super) fn token(&self, line: usize, needle: &str) -> (Range<usize>, TextStyleKind) {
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
    pub(super) fn paints_color(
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
    pub(super) fn paints_inside_cell(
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
    pub(super) fn is_painted(
        &self,
        image: &(u32, u32, Vec<u8>),
        x: f32,
        y: f32,
        color: Rgba,
    ) -> bool {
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
    pub(super) fn has_diff_marker(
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
    pub(super) fn has_diff_row_marker(
        &self,
        image: &(u32, u32, Vec<u8>),
        row: usize,
        kind: DiffLineKind,
    ) -> bool {
        let (x, y) = self.cx.read_entity(&self.view, |view, _| {
            let bounds = view.layout.last_viewport_bounds.expect("painted viewport");
            let scroll_top = view.workspace.git_view().expect("git view").scroll_top;
            let x: f32 = view.git_layout.divider_x.into();
            // タブ一覧がある場合、差分ビューの見出しは統合タイトルバー帯より低い。
            let top = f32::from(bounds.top() + header_height(bounds.top()));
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

    pub(super) fn scroll_pixels(&mut self, dx: f32, dy: f32) {
        self.scroll_at(point(px(200.0), px(120.0)), dx, dy);
    }

    /// ポインタを `position` に置いて、ホイールやトラックパッドで動かす。
    pub(super) fn scroll_at(&mut self, position: Point<Pixels>, dx: f32, dy: f32) {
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

    pub(super) fn resize(&mut self, width: f32, height: f32) {
        self.resize_without_settling(width, height);
        self.settle();
    }

    fn resize_without_settling(&mut self, width: f32, height: f32) {
        self.cx
            .update_window(self.window.into(), |_, window, app| {
                window.resize(size(px(width), px(height)));
                window.bounds_changed(app);
            })
            .expect("resize window");
        self.width = width;
    }

    /// `Ctrl+w` に続けて `key` を押す。
    pub(super) fn window_command(&mut self, key: &str) {
        self.press_key("w", None, Modifiers::control());
        self.press_key(key, Some(key), Modifiers::none());
    }

    /// サイドバーの各行の名前。
    pub(super) fn tree_rows(&self) -> Vec<String> {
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

    pub(super) fn tree_selected_path(&self) -> String {
        self.cx.read_entity(&self.view, |view, _| {
            view.workspace
                .file_tree()
                .and_then(|tree| tree.selected_path)
                .unwrap_or_default()
        })
    }

    /// サイドバーの各行の、Gitの印を含む表示。
    pub(super) fn tree_labels(&self) -> Vec<String> {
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
    pub(super) fn tree_row_area(&self, label: &str) -> (f32, f32, f32, f32) {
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
                + TITLEBAR_HEIGHT_PX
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
    pub(super) fn tree_bounds(&self) -> Option<Bounds<Pixels>> {
        self.cx
            .read_entity(&self.view, |view, _| view.layout.file_tree_bounds)
    }

    /// サイドバーの、選択中の行の左端の位置。文字と重ならない。
    pub(super) fn selected_tree_row(&self) -> (f32, f32) {
        self.cx.read_entity(&self.view, |view, _| {
            let tree = view.workspace.file_tree().expect("file tree");
            let line = tree.selected.expect("selected row") - tree.scroll_top;
            let bounds = view.layout.file_tree_bounds.expect("painted file tree");
            let y = f32::from(bounds.top())
                + TITLEBAR_HEIGHT_PX
                + view.layout.line_height_px * line as f32;
            (f32::from(bounds.left()) + 2.0, y + 1.0)
        })
    }

    /// サイドバーで `path` の行を選ぶ。
    /// 直近に描画した、ステータスバーの省略したパス。
    pub(super) fn status_path(&self) -> Option<String> {
        self.cx
            .read_entity(&self.view, |view, _| view.layout.status_path.clone())
    }

    /// [`Self::status_path`] の文字列が、描画できる領域とウィンドウの幅に収まっているか。
    pub(super) fn status_path_fits(&self) -> bool {
        let (bounds, text_width) = self
            .cx
            .read_entity(&self.view, |view, _| view.layout.status_path_area)
            .expect("a painted status path");
        text_width <= bounds.size.width && f32::from(bounds.right()) <= self.width
    }

    pub(super) fn select_in_tree(&mut self, path: &str) {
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
    pub(super) fn toggle_tree(&mut self) {
        self.press_key("space", Some(" "), Modifiers::none());
        self.press_key("e", Some("e"), Modifiers::none());
    }

    /// 描画した各ペインの `(ペイン, 本文の領域を含むペイン全体, 本文)`。左上から順に並ぶ。
    pub(super) fn panes(&self) -> Vec<(PaneId, Bounds<Pixels>, Bounds<Pixels>)> {
        self.cx.read_entity(&self.view, |view, _| {
            view.layout
                .panes
                .iter()
                .map(|area| (area.pane, area.bounds, area.body))
                .collect()
        })
    }

    pub(super) fn active_pane(&self) -> PaneId {
        self.cx
            .read_entity(&self.view, |view, _| view.workspace.active_pane())
    }

    /// `pane` が表示しているビューの `(先頭の行, 左端の表示列)`。
    pub(super) fn pane_scroll(&self, pane: PaneId) -> (usize, usize) {
        self.cx.read_entity(&self.view, |view, _| {
            let shown = view.workspace.pane_active_view(pane).expect("an open pane");
            let shown = view.workspace.view_by_id(shown).expect("the shown view");
            (shown.scroll_top_line(), shown.scroll_left_column().0)
        })
    }

    /// `pane` の `line` 行目の表示列 `column` のセルの左上。
    pub(super) fn cell_in(&self, pane: PaneId, line: usize, column: usize) -> (f32, f32) {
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
    pub(super) fn assert_cursor_in_active_pane(&self) {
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
    pub(super) fn pixel(&self, image: &(u32, u32, Vec<u8>), x: f32, y: f32) -> [u8; 3] {
        let (image_width, _, raw) = image;
        let scale = *image_width as f32 / self.width;
        let at = ((y * scale) as usize * *image_width as usize + (x * scale) as usize) * 4;
        raw[at..at + 3].try_into().expect("RGB pixel")
    }

    /// 撮影した画像の `(x, y)` が、丸め以外の差なく `color` で塗られているか。[`Self::is_painted`]
    /// では区別できない、近い背景色を見分ける。
    pub(super) fn is_exactly(
        &self,
        image: &(u32, u32, Vec<u8>),
        x: f32,
        y: f32,
        color: Rgba,
    ) -> bool {
        let target = [color.r, color.g, color.b].map(|channel| (channel * 255.0).round() as i32);
        self.pixel(image, x, y)
            .iter()
            .zip(target)
            .all(|(&channel, target)| (i32::from(channel) - target).abs() <= 2)
    }

    /// 撮影した画像の、左上 `(left, top)` から右下 `(right, bottom)` に、`color` に近い画素があるか。
    pub(super) fn region_paints(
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
    pub(super) fn has_accent(&self, image: &(u32, u32, Vec<u8>), pane: Bounds<Pixels>) -> bool {
        self.is_exactly(
            image,
            f32::from(pane.left() + pane.size.width / 2.0),
            f32::from(pane.top()) + 1.0,
            self.theme().color(ThemeColor::PaneAccent),
        )
    }

    /// 撮影した画像の、左上 `(left, top)` から右下 `(right, bottom)` の画素。表示が同じかを比べる。
    pub(super) fn region_pixels(
        &self,
        image: &(u32, u32, Vec<u8>),
        (left, top, right, bottom): (f32, f32, f32, f32),
    ) -> Vec<u8> {
        let (image_width, _, raw) = image;
        let scale = *image_width as f32 / self.width;
        let pixels = |from: f32, to: f32| (from * scale) as usize..(to * scale) as usize;
        pixels(top, bottom)
            .flat_map(|y| {
                let row = y * *image_width as usize;
                let columns = pixels(left, right);
                raw[(row + columns.start) * 4..(row + columns.end) * 4].to_vec()
            })
            .collect()
    }

    /// 撮影した画像の、左上 `(left, top)` から右下 `(right, bottom)` で `color` に近い画素の、
    /// 左端から右端までの幅。ない場合は0。
    pub(super) fn painted_width(
        &self,
        image: &(u32, u32, Vec<u8>),
        (left, top, right, bottom): (f32, f32, f32, f32),
        color: Rgba,
    ) -> f32 {
        let scale = image.0 as f32 / self.width;
        let columns = (left * scale) as usize..(right * scale) as usize;
        let rows = (top * scale) as usize..(bottom * scale) as usize;
        let painted: Vec<usize> = columns
            .filter(|&x| {
                rows.clone()
                    .any(|y| self.is_painted(image, x as f32 / scale, y as f32 / scale, color))
            })
            .collect();
        match (painted.first(), painted.last()) {
            (Some(first), Some(last)) => (last + 1 - first) as f32 / scale,
            _ => 0.0,
        }
    }

    /// 日本語入力の変換中の文字列を置く。
    pub(super) fn compose(&mut self, text: &str) {
        self.cx
            .update_window(self.window.into(), |_, window, app| {
                self.view.update(app, |view, cx| {
                    view.replace_and_mark_text_in_range(None, text, None, window, cx);
                });
            })
            .expect("mark IME preedit");
        self.settle();
    }

    pub(super) fn cancel_composition(&mut self) {
        self.cx
            .update_window(self.window.into(), |_, window, app| {
                self.view
                    .update(app, |view, cx| view.unmark_text(window, cx));
            })
            .expect("cancel IME preedit");
        self.settle();
    }

    /// 直近に描画したコマンド欄の範囲。
    pub(super) fn command_line_bounds(&mut self) -> Bounds<Pixels> {
        self.cx
            .read_entity(&self.view, |view, _| {
                view.layout.command_line.as_ref().map(|line| line.bounds)
            })
            .expect("painted command line")
    }

    /// 変換中の文字列全体に対して、IMEの候補ウィンドウを出す位置。
    pub(super) fn candidate_bounds(&mut self) -> Bounds<Pixels> {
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
    pub(super) fn popup_bounds(&self) -> Option<Bounds<Pixels>> {
        self.cx
            .read_entity(&self.view, |view, _| view.layout.popup_bounds)
    }

    /// 直近に描画した補完の候補一覧の範囲。
    pub(super) fn completion_bounds(&self) -> Option<Bounds<Pixels>> {
        self.cx
            .read_entity(&self.view, |view, _| view.layout.completion_bounds)
    }

    pub(super) fn capture(&mut self, name: &str) -> (u32, u32, Vec<u8>) {
        self.draw();
        self.screenshot(name)
    }

    /// 大きさを変えた直後の、最初の描画を撮影する。[`Self::resize`] と [`Self::capture`] は描き
    /// 直すため、実際の画面と同じ1回の描画で表示がそろうかは、こちらで確かめる。
    pub(super) fn capture_first_frame_after_resize(
        &mut self,
        width: f32,
        height: f32,
        name: &str,
    ) -> (u32, u32, Vec<u8>) {
        self.resize_without_settling(width, height);
        self.screenshot(name)
    }

    /// 直近に描画した内容を撮影する。
    fn screenshot(&mut self, name: &str) -> (u32, u32, Vec<u8>) {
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

/// シナリオ用の空の一時ディレクトリを作る。同じ名前のディレクトリに残った内容は削除する。
pub(super) fn temp_dir(name: &str) -> PathBuf {
    let temp = std::env::temp_dir().join(format!("gledit_e2e_{name}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&temp);
    std::fs::create_dir_all(&temp).expect("create temp directory");
    temp
}

/// `directory` に模擬言語サーバーのスクリプトを置き、そのパスを返す。
pub(super) fn write_mock_server(directory: &Path) -> PathBuf {
    let mock = directory.join("mock_server.sh");
    std::fs::write(&mock, include_str!("../lsp/mock_server.sh")).expect("write the mock server");
    mock
}

/// Goの言語サーバーに模擬サーバー `mock` を使う設定を読み込ませる。模擬サーバーは受け取った
/// メッセージを `log` に記録する。
pub(super) fn load_mock_go_server(workspace: &mut Workspace, mock: &Path, log: &Path) {
    workspace.load_startup_config(Ok(Some(format!(
        "[languages.go]\nlsp = {{ program = 'sh', args = ['{}', '{}'] }}\n",
        mock.display(),
        log.display()
    ))));
}

/// 利用者とシステムのGit設定に左右されず、コミットに署名しない `git -C repository`。
pub(super) fn git_command(repository: &Path) -> std::process::Command {
    let mut command = std::process::Command::new("git");
    command
        .arg("-C")
        .arg(repository)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(["-c", "user.name=gle", "-c", "user.email=gle@example.com"])
        .args(["-c", "commit.gpgsign=false"]);
    command
}

/// ファイルツリーのシナリオで使う一時プロジェクトを作る。
pub(super) fn file_tree_project(name: &str, files: &[&str]) -> PathBuf {
    let temp = temp_dir(name);
    std::fs::create_dir_all(temp.join(".git")).expect("create temp project");
    for file in files {
        let path = temp.join(file);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("create directory");
        std::fs::write(path, format!("// {file}\n").repeat(3)).expect("write file");
    }
    temp
}

/// `repository` で `git` を実行する。マージの競合のような失敗は、呼び出し側が確かめる。
pub(super) fn run_git(repository: &Path, args: &[&str]) -> bool {
    git_command(repository)
        .args(args)
        .output()
        .expect("run git")
        .status
        .success()
}

/// `files` をコミットした `main` ブランチのリポジトリを作る。
pub(super) fn committed_repository(name: &str, files: &[&str]) -> PathBuf {
    let temp = temp_dir(name);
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
