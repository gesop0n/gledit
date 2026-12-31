mod layout;
mod picker;

use std::collections::HashMap;
use std::ops::Range;
use std::time::Duration;

use gledit_core::{
    ByteOffset, DisplayLine, Focus, KeyCode, KeyEvent, KeyModifiers, LaunchTarget, RequestId,
    Selection, SelectionGranularity, TaskSlot, ViewId, VimMode, VimOutcome, Workspace,
    WorkspaceEffect, WorkspaceEvent, parse_launch_args,
};
use gpui::{
    App, Bounds, Canvas, ClipboardItem, Context, Element, ElementId, ElementInputHandler, Entity,
    EntityInputHandler, FocusHandle, Focusable, Font, GlobalElementId, Hsla, KeyBinding,
    KeyDownEvent, LayoutId, PaintQuad, Pixels, QuitMode, ScrollDelta, ScrollEvent, ShapedLine,
    SharedString, Style, Subscription, Task, TextRun, UTF16Selection, UnderlineStyle, Window,
    WindowBounds, WindowOptions, actions, canvas, div, fill, point, prelude::*, px, rgb, rgba,
    size,
};
use gpui_platform::application;

use crate::layout::{
    EditorLayout, FONT_SIZE_PX, GUTTER_WIDTH_PX, InputLine, LINE_HEIGHT_PX, RenderedLine,
};

// OS-level application shortcuts only (ADR-0006). All Vim grammar lives in `gledit-core`.
actions!(gledit, [Quit, Save, Paste, OpenFilePicker]);

const BG_COLOR: u32 = 0x1e1e2e;
const GUTTER_BG_COLOR: u32 = 0x181825;
const GUTTER_FG_COLOR: u32 = 0x6c7086;
const ACTIVE_LINE_NUMBER_COLOR: u32 = 0xcdd6f4;
const TEXT_COLOR: u32 = 0xcdd6f4;
const STATUS_BG_COLOR: u32 = 0x11111b;
const TAB_BAR_HEIGHT_PX: f32 = 24.0;
const CURSOR_NORMAL_COLOR: u32 = 0xf5e0dc;
const CURSOR_INSERT_COLOR: u32 = 0x89b4fa;
const SELECTION_BG_RGBA: u32 = 0x45475acc;
const COMPOSITION_FG_COLOR: u32 = 0xf9e2af;
const COMMAND_FONT_SIZE_PX: f32 = 12.0;
const COMMAND_LINE_HEIGHT_PX: f32 = 18.0;
/// 検索欄への入力が続く間は絞り込みを始めないための待ち時間（ADR-0009）。
const FILTER_DEBOUNCE: Duration = Duration::from_millis(25);

struct GleditAppView {
    focus_handle: FocusHandle,
    workspace: Workspace,
    layout: EditorLayout,
    /// 置き換え可能な外部処理の、実行中のタスク。破棄するとキャンセルされる。
    tasks: HashMap<TaskSlot, (RequestId, Task<()>)>,
    _activation_sub: Subscription,
}

impl GleditAppView {
    fn new(workspace: Workspace, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle, cx);
        let activation_sub = cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.workspace.check_external_changes();
                this.dispatch_effects(window, cx);
                window.notify_text_input_changed(&this.focus_handle);
            } else {
                this.workspace.on_focus_lost();
            }
            cx.notify();
        });

        // Closing the window drops the workspace, so it needs the same guard as `Cmd+Q`.
        let view = cx.entity().downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            view.update(cx, |this, cx| this.confirm_close(window, cx))
                .unwrap_or(true)
        });

        let mut view = Self {
            focus_handle,
            workspace,
            layout: EditorLayout::default(),
            tasks: HashMap::new(),
            _activation_sub: activation_sub,
        };
        // 起動引数で指定したファイルを読み込む。
        view.dispatch_effects(window, cx);
        view.sync_scroll();
        view
    }

    /// Workspaceが要求した外部処理をバックグラウンドで実行し、結果をUIスレッドで反映する
    /// （ADR-0009）。
    fn dispatch_effects(&mut self, window: &Window, cx: &mut Context<Self>) {
        for effect in self.workspace.take_effects() {
            let request = effect.request();
            let slot = effect.slot();
            let delay =
                matches!(effect, WorkspaceEffect::FilterFiles { .. }).then_some(FILTER_DEBOUNCE);
            let executor = cx.background_executor().clone();
            // 待っている間に次の要求が来ると、タスクごと破棄されて絞り込みは実行されない。
            let work = cx.background_executor().spawn(async move {
                if let Some(delay) = delay {
                    executor.timer(delay).await;
                }
                effect.run()
            });
            let task = cx.spawn_in(window, async move |this, cx| {
                let event = work.await;
                // ウィンドウを閉じた後は反映先がないため、エラーは無視する。
                let _ = this.update_in(cx, |this, window, cx| {
                    if let Some(slot) = slot {
                        this.remove_finished_task(slot, request);
                    }
                    this.apply_event(event, window, cx);
                });
            });
            match slot {
                Some(slot) => {
                    self.tasks.insert(slot, (request, task));
                }
                // 保存は途中で破棄しない。
                None => task.detach(),
            }
        }
        // 閉じた文書の処理は、結果を反映する先がないためキャンセルする。
        self.tasks.retain(|slot, _| match slot {
            // ファイルの列挙は、Workspaceが立てる打ち切りフラグで停止する。
            TaskSlot::OpenFile | TaskSlot::FileIndex => true,
            TaskSlot::FileFilter => self.workspace.overlay().is_some(),
            TaskSlot::Reload(document) | TaskSlot::ExternalCheck(document) => {
                self.workspace.is_open(*document)
            }
        });
    }

    /// 完了したタスクを取り除く。同じスロットの新しい要求のタスクは残す。
    fn remove_finished_task(&mut self, slot: TaskSlot, request: RequestId) {
        if self
            .tasks
            .get(&slot)
            .is_some_and(|(current, _)| *current == request)
        {
            self.tasks.remove(&slot);
        }
    }

    fn apply_event(&mut self, event: WorkspaceEvent, window: &mut Window, cx: &mut Context<Self>) {
        let before = self.cursor_position();
        self.workspace.handle_event(event);
        self.dispatch_effects(window, cx);
        if self.workspace.should_quit() {
            cx.quit();
            return;
        }
        // ホイールで別の位置を読んでいる場合があるため、カーソルが動いたときだけ追従する。
        if self.cursor_position() != before {
            self.sync_scroll();
        }
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    fn cursor_position(&self) -> (ViewId, Selection) {
        (
            self.workspace.active_view_id(),
            self.workspace.view().selection(),
        )
    }

    /// タブが2つ以上あるときに表示するタブ一覧。
    fn tab_bar(&self) -> Option<impl IntoElement + use<>> {
        let tabs = self.workspace.tab_summaries();
        (tabs.len() > 1).then(|| {
            div()
                .flex()
                .h(px(TAB_BAR_HEIGHT_PX))
                .overflow_hidden()
                .bg(rgb(STATUS_BG_COLOR))
                .text_xs()
                .children(tabs.into_iter().map(|tab| {
                    let dirty_flag = if tab.dirty { " [+]" } else { "" };
                    let disk_flag = disk_flag(tab.external_conflict, tab.deleted);
                    let (bg, fg) = if tab.active {
                        (BG_COLOR, TEXT_COLOR)
                    } else {
                        (STATUS_BG_COLOR, GUTTER_FG_COLOR)
                    };
                    div()
                        .flex()
                        .items_center()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .px_3()
                        .bg(rgb(bg))
                        .text_color(rgb(fg))
                        .child(format!("{}{dirty_flag}{disk_flag}", tab.title))
                }))
        })
    }

    fn confirm_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let may_close = self.workspace.request_quit();
        if !may_close {
            // 終了を断るとコマンドラインを閉じるため、テキスト入力を受け付けるかが変わる。
            window.notify_text_input_changed(&self.focus_handle);
            cx.notify();
        }
        may_close
    }

    fn on_quit(&mut self, _: &Quit, window: &mut Window, cx: &mut Context<Self>) {
        if self.confirm_close(window, cx) {
            cx.quit();
        }
    }

    fn on_save(&mut self, _: &Save, window: &mut Window, cx: &mut Context<Self>) {
        self.workspace.save(false);
        self.dispatch_effects(window, cx);
        cx.notify();
    }

    fn on_paste(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        if self.workspace.accepts_text_input()
            && let Some(item) = cx.read_from_clipboard()
            && let Some(text) = item.text()
        {
            self.workspace.commit_text_input(&text);
            self.after_text_input(window, cx);
        }
    }

    fn on_open_file_picker(
        &mut self,
        _: &OpenFilePicker,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.workspace.open_file_picker();
        self.dispatch_effects(window, cx);
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    fn after_text_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dispatch_effects(window, cx);
        self.sync_scroll_unless_overlaid();
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    /// オーバーレイ内の操作では、ホイールで読んでいる本文の位置を動かさない。
    fn sync_scroll_unless_overlaid(&mut self) {
        if self.workspace.overlay().is_none() {
            self.sync_scroll();
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // Let OS shortcuts (Cmd+Q / Cmd+S / Cmd+V, etc.) pass through to GPUI actions.
        if event.keystroke.modifiers.platform {
            return;
        }

        let Some(core_key) = gpui_key_to_core(event) else {
            return;
        };

        let was_overlaid = self.workspace.overlay().is_some();
        let before = self.cursor_position();
        let outcome = self.workspace.handle_key(core_key);
        self.dispatch_effects(window, cx);
        if self.workspace.should_quit() {
            cx.quit();
            return;
        }

        match outcome {
            VimOutcome::PassToIme | VimOutcome::ExpectTextInput => {
                // Do not intercept; allow GPUI / macOS IME to deliver text via EntityInputHandler.
            }
            VimOutcome::Command(_)
            | VimOutcome::Pending
            | VimOutcome::Ignored
            | VimOutcome::Consumed => {
                cx.stop_propagation();
                // 入力途中のキーやピッカーの取り消しでは、ホイールで読んでいた位置を保つ。
                let moved_by_picker = was_overlaid && self.cursor_position() != before;
                if matches!(outcome, VimOutcome::Command(_)) || moved_by_picker {
                    self.sync_scroll_unless_overlaid();
                }
                window.notify_text_input_changed(&self.focus_handle);
                cx.notify();
            }
        }
    }

    fn on_scroll(&mut self, event: &ScrollEvent, _window: &mut Window, cx: &mut Context<Self>) {
        if self.workspace.overlay().is_some() {
            return;
        }
        // Mouse wheel scrolls the viewport for reading without moving the Vim cursor (ADR-0006).
        let delta_px: f32 = match event.delta {
            ScrollDelta::Lines(delta) => delta.y * LINE_HEIGHT_PX,
            ScrollDelta::Pixels(delta) => delta.y.into(),
        };
        let lines = self.layout.consume_scroll_px(-delta_px);
        if lines != 0 {
            self.workspace.scroll_by_lines(lines);
            cx.notify();
        }
    }

    fn sync_scroll(&mut self) {
        self.workspace
            .ensure_cursor_visible(self.layout.viewport_line_capacity());
    }
}

impl Focusable for GleditAppView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EntityInputHandler for GleditAppView {
    fn accepts_text_input(&self, _window: &mut Window, _cx: &mut Context<Self>) -> bool {
        self.workspace.accepts_text_input()
    }

    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let (text, actual) = self.workspace.ime_text_for_range(range_utf16)?;
        actual_range.replace(actual);
        Some(text)
    }

    fn selected_text_range(
        &mut self,
        ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        if !ignore_disabled_input && !self.workspace.accepts_text_input() {
            return None;
        }
        let (range, reversed) = self.workspace.ime_selected_range();
        Some(UTF16Selection { range, reversed })
    }

    fn text_length_utf16(
        &mut self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.workspace.ime_text_len_utf16())
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.workspace.ime_marked_range()
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.workspace.cancel_composition();
        self.dispatch_effects(window, cx);
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    fn paste(&mut self, item: ClipboardItem, window: &mut Window, cx: &mut Context<Self>) {
        if self.workspace.accepts_text_input()
            && let Some(text) = item.text()
        {
            self.workspace.commit_text_input(&text);
            self.after_text_input(window, cx);
        }
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.workspace.accepts_text_input() {
            return;
        }
        self.workspace.ime_replace_text(range, text);
        self.after_text_input(window, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.workspace.accepts_text_input() {
            return;
        }
        self.workspace
            .ime_replace_and_mark_text(range, new_text, new_selected_range_utf16);
        self.after_text_input(window, cx);
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        _element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        self.layout
            .bounds_for_utf16_range(&self.workspace, range_utf16)
    }

    fn character_index_for_point(
        &mut self,
        _point: gpui::Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        // Mouse hit-testing into document positions is intentionally disabled (ADR-0006).
        None
    }
}

struct EditorCanvasElement {
    view: Entity<GleditAppView>,
}

struct CanvasPrepaint {
    lines: Vec<RenderedLine>,
    line_numbers: Vec<(usize, gpui::Point<Pixels>, ShapedLine)>,
    selection_quads: Vec<PaintQuad>,
    cursor_quad: Option<PaintQuad>,
}

impl Element for EditorCanvasElement {
    type RequestLayoutState = ();
    type PrepaintState = CanvasPrepaint;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = gpui::relative(1.0).into();
        style.size.height = gpui::relative(1.0).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let view = self.view.read(cx);
        let workspace = &view.workspace;
        let buf = workspace.document().buffer();
        let line_count = buf.line_count();
        let scroll_top = workspace
            .view()
            .scroll_top_line()
            .min(line_count.saturating_sub(1));
        let visible_cap = EditorLayout::visible_line_capacity(bounds.size.height) + 1;
        let end_line = (scroll_top + visible_cap).min(line_count);

        let font = mono_font();
        let font_size = px(FONT_SIZE_PX);
        let line_height = EditorLayout::line_height();
        let text_x = EditorLayout::text_origin_x(bounds.left());

        let selection = workspace.view().selection();
        let granularity = workspace.view().granularity();
        let mode = workspace.vim().mode();
        let cursor_byte = selection.head;
        let cursor_line = buf.byte_to_point(cursor_byte).line;
        let composition = workspace.view().composition();

        let mut lines = Vec::with_capacity(end_line - scroll_top);
        let mut line_numbers = Vec::with_capacity(end_line - scroll_top);
        let mut selection_quads = Vec::new();
        let mut cursor_quad = None;

        for (row, line_idx) in (scroll_top..end_line).enumerate() {
            let y = bounds.top() + line_height * (row as f32);
            let doc_line_start = buf.line_start_byte(line_idx).unwrap_or(ByteOffset::ZERO);
            let doc_line_end = buf.line_end_byte(line_idx).unwrap_or(doc_line_start);
            let raw_text = buf.line_text(line_idx).unwrap_or_default();

            // Splice active IME composition inline into the display text without mutating Document.
            let (source_text, composition_splice) =
                splice_composition(&raw_text, doc_line_start, composition);
            let display = DisplayLine::expand(&source_text, workspace.tab_width());
            let display_len = display.text().len();
            let preedit = composition_splice
                .map(|(start, len)| display.to_display(start)..display.to_display(start + len));
            let runs = text_runs(display_len, preedit, &font);

            let shaped = window.text_system().shape_line(
                SharedString::from(display.text().to_string()),
                font_size,
                &runs,
                None,
            );

            // Gutter line number
            let num_str = format!("{:>4}", line_idx + 1);
            let num_color = if line_idx == cursor_line {
                Hsla::from(rgb(ACTIVE_LINE_NUMBER_COLOR))
            } else {
                Hsla::from(rgb(GUTTER_FG_COLOR))
            };
            let num_run = TextRun {
                len: num_str.len(),
                font: font.clone(),
                color: num_color,
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let shaped_num = window.text_system().shape_line(
                SharedString::from(num_str),
                font_size,
                &[num_run],
                None,
            );
            line_numbers.push((line_idx, point(bounds.left() + px(8.0), y), shaped_num));

            // Visual mode selection highlight
            if matches!(mode, VimMode::Visual { .. }) {
                let sel_start_line = buf.byte_to_point(selection.start()).line;
                let sel_end_line = buf.byte_to_point(selection.end()).line;
                if line_idx >= sel_start_line && line_idx <= sel_end_line {
                    let (hl_start, hl_end) = match granularity {
                        SelectionGranularity::Line => (0, display_len),
                        SelectionGranularity::Char => {
                            let s = if line_idx == sel_start_line {
                                display.to_display(
                                    selection.start().0.saturating_sub(doc_line_start.0),
                                )
                            } else {
                                0
                            };
                            let e = if line_idx == sel_end_line {
                                let inclusive = selection.end();
                                let next = if inclusive < doc_line_end {
                                    buf.next_grapheme_boundary(inclusive)
                                } else {
                                    inclusive
                                };
                                display.to_display(next.0.saturating_sub(doc_line_start.0))
                            } else {
                                display_len
                            };
                            (s, e)
                        }
                    };
                    let x1 = text_x + shaped.x_for_index(hl_start);
                    let x2 = (text_x + shaped.x_for_index(hl_end)).max(x1 + px(8.0));
                    selection_quads.push(fill(
                        Bounds::from_corners(point(x1, y), point(x2, y + line_height)),
                        rgba(SELECTION_BG_RGBA),
                    ));
                }
            }

            // Cursor quad on the active line
            if line_idx == cursor_line && matches!(workspace.active_focus(), Focus::Pane(_)) {
                let cursor_in_source = if let Some((splice_start, comp_len)) = composition_splice {
                    let comp_cursor = composition
                        .map(|c| c.selected_range.end)
                        .unwrap_or(comp_len);
                    splice_start + comp_cursor
                } else {
                    cursor_byte.0.saturating_sub(doc_line_start.0)
                };
                let cursor_in_display = display.to_display(cursor_in_source);

                let cx_left = text_x + shaped.x_for_index(cursor_in_display);
                if mode == VimMode::Insert {
                    cursor_quad = Some(fill(
                        Bounds::new(point(cx_left, y), size(px(2.0), line_height)),
                        rgb(CURSOR_INSERT_COLOR),
                    ));
                } else {
                    let next_byte = if cursor_byte < doc_line_end {
                        display.to_display(
                            buf.next_grapheme_boundary(cursor_byte)
                                .0
                                .saturating_sub(doc_line_start.0),
                        )
                    } else {
                        cursor_in_display
                    };
                    let cx_right = (text_x + shaped.x_for_index(next_byte)).max(cx_left + px(8.5));
                    cursor_quad = Some(fill(
                        Bounds::from_corners(point(cx_left, y), point(cx_right, y + line_height)),
                        rgba((CURSOR_NORMAL_COLOR << 8) | 0x99),
                    ));
                }
            }

            lines.push(RenderedLine {
                line_index: line_idx,
                text_origin: point(text_x, y),
                shaped,
                display,
            });
        }

        CanvasPrepaint {
            lines,
            line_numbers,
            selection_quads,
            cursor_quad,
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus_handle = self.view.read(cx).focus_handle.clone();
        window.handle_input(
            &focus_handle,
            ElementInputHandler::new(bounds, self.view.clone()),
            cx,
        );

        // Editor & gutter backgrounds
        window.paint_quad(fill(bounds, rgb(BG_COLOR)));
        window.paint_quad(fill(
            Bounds::new(bounds.origin, size(px(GUTTER_WIDTH_PX), bounds.size.height)),
            rgb(GUTTER_BG_COLOR),
        ));

        for quad in prepaint.selection_quads.drain(..) {
            window.paint_quad(quad);
        }

        let line_height = EditorLayout::line_height();
        for (_, origin, shaped_num) in &prepaint.line_numbers {
            let _ = shaped_num.paint(
                *origin,
                line_height,
                gpui::TextAlign::Left,
                None,
                window,
                cx,
            );
        }

        for line in &prepaint.lines {
            if let Err(err) = line.shaped.paint(
                line.text_origin,
                line_height,
                gpui::TextAlign::Left,
                None,
                window,
                cx,
            ) {
                eprintln!("gle: line paint error: {err:#}");
            }
        }

        if focus_handle.is_focused(window)
            && let Some(cursor) = prepaint.cursor_quad.take()
        {
            window.paint_quad(cursor);
        }

        let rendered_lines = std::mem::take(&mut prepaint.lines);
        self.view.update(cx, |view, _| {
            view.layout.last_viewport_bounds = Some(bounds);
            view.layout.visible_lines = rendered_lines;
            // Commandモードではステータスバーが、ピッカーを開いている間はピッカーが、
            // この要素の後に描画して設定し直す。
            view.layout.command_line = None;
            view.layout.picker_query = None;
        });
    }
}

impl Render for GleditAppView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mode = self.workspace.vim().mode();
        let (mode_label, mode_bg) = match mode {
            VimMode::Normal => ("NORMAL", 0x89b4fa),
            VimMode::Insert => ("INSERT", 0xa6e3a1),
            VimMode::Visual {
                granularity: SelectionGranularity::Char,
            } => ("VISUAL", 0xcba6f7),
            VimMode::Visual {
                granularity: SelectionGranularity::Line,
            } => ("V-LINE", 0xcba6f7),
            VimMode::Command => ("COMMAND", 0xf9e2af),
        };

        let file_label = match (self.workspace.file(), self.workspace.working_directory()) {
            (Some(file), _) => file.path.display().to_string(),
            (None, Some(directory)) => format!("[No Name] in {}", directory.display()),
            (None, None) => "[No Name]".to_string(),
        };
        let dirty_flag = if self.workspace.document().is_dirty() {
            " [+]"
        } else {
            ""
        };
        let disk_flag = disk_flag(
            self.workspace.has_external_conflict(),
            self.workspace.is_deleted_on_disk(),
        );
        let eol_label = self
            .workspace
            .file()
            .map(|f| match f.format.line_ending {
                gledit_core::LineEnding::Lf => "LF",
                gledit_core::LineEnding::Crlf => "CRLF",
            })
            .unwrap_or("LF");

        let buf = self.workspace.document().buffer();
        let cursor = self.workspace.view().selection().head;
        let pt = buf.byte_to_point(cursor);
        let disp_col = buf.byte_to_display_column(cursor, self.workspace.tab_width());

        let center = if mode == VimMode::Command {
            input_line_element(cx.entity(), InputField::CommandLine)
                .flex_1()
                .into_any_element()
        } else if let Some(msg) = self.workspace.status_message() {
            msg.to_string().into_any_element()
        } else {
            format!("{file_label}{dirty_flag}{disk_flag}").into_any_element()
        };

        let picker = self.picker_overlay(cx.entity());

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(rgb(BG_COLOR))
            .key_context("Gledit")
            .track_focus(&self.focus_handle(cx))
            .on_action(cx.listener(Self::on_quit))
            .on_action(cx.listener(Self::on_save))
            .on_action(cx.listener(Self::on_paste))
            .on_action(cx.listener(Self::on_open_file_picker))
            .on_key_down(cx.listener(Self::on_key_down))
            .on_scroll(cx.listener(Self::on_scroll))
            .children(self.tab_bar())
            .child(
                div()
                    .relative()
                    .flex_1()
                    .size_full()
                    .overflow_hidden()
                    .child(EditorCanvasElement {
                        view: cx.entity().clone(),
                    })
                    .children(picker),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .h(px(26.0))
                    .px_3()
                    .bg(rgb(STATUS_BG_COLOR))
                    .text_xs()
                    .text_color(rgb(TEXT_COLOR))
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .items_center()
                            .gap_3()
                            .child(
                                div()
                                    .px_2()
                                    .py(px(2.0))
                                    .rounded_sm()
                                    .bg(rgb(mode_bg))
                                    .text_color(rgb(0x11111b))
                                    .child(mode_label),
                            )
                            .child(center),
                    )
                    .child(format!(
                        "Ln {}, Col {}  |  {}",
                        pt.line + 1,
                        disp_col.0 + 1,
                        eol_label
                    )),
            )
    }
}

/// Returns the line with the preedit spliced in, plus `(start, length)` of the preedit when it
/// belongs to this line.
fn splice_composition(
    raw_text: &str,
    doc_line_start: ByteOffset,
    composition: Option<&gledit_core::Composition>,
) -> (String, Option<(usize, usize)>) {
    let line_end = ByteOffset(doc_line_start.0 + raw_text.len());
    let Some(comp) = composition
        .filter(|c| c.replace_range.start >= doc_line_start && c.replace_range.start <= line_end)
    else {
        return (raw_text.to_string(), None);
    };

    let rel_start = (comp.replace_range.start.0 - doc_line_start.0).min(raw_text.len());
    let rel_end = comp
        .replace_range
        .end
        .0
        .saturating_sub(doc_line_start.0)
        .clamp(rel_start, raw_text.len());

    let mut combined = String::with_capacity(raw_text.len() + comp.text.len());
    combined.push_str(&raw_text[..rel_start]);
    // `shape_line` rejects newlines; a space keeps the byte offsets of the preedit intact.
    combined.push_str(&comp.text.replace(['\n', '\r'], " "));
    combined.push_str(&raw_text[rel_end..]);
    (combined, Some((rel_start, comp.text.len())))
}

/// Text runs for a line of `len` bytes with the `preedit` bytes underlined.
fn text_runs(len: usize, preedit: Option<Range<usize>>, font: &Font) -> Vec<TextRun> {
    let base_color = Hsla::from(rgb(TEXT_COLOR));
    let preedit = preedit.unwrap_or(len..len);
    let marked_color = Hsla::from(rgb(COMPOSITION_FG_COLOR));
    let marked = TextRun {
        underline: Some(UnderlineStyle {
            color: Some(marked_color),
            thickness: px(1.0),
            wavy: false,
        }),
        ..plain_run(preedit.len(), font, marked_color)
    };
    [
        plain_run(preedit.start, font, base_color),
        marked,
        plain_run(len - preedit.end, font, base_color),
    ]
    .into_iter()
    .filter(|run| run.len > 0)
    .collect()
}

/// 1行の入力欄。変換中の文字列に下線を引き、IMEの候補ウィンドウを隣に出すために自前で描画する。
#[derive(Debug, Clone, Copy)]
enum InputField {
    CommandLine,
    PickerQuery,
}

impl InputField {
    fn prompt(self) -> &'static str {
        match self {
            Self::CommandLine => ":",
            Self::PickerQuery => "> ",
        }
    }
}

fn input_line_element(
    view: Entity<GleditAppView>,
    field: InputField,
) -> Canvas<(ShapedLine, usize)> {
    let prepaint_view = view.clone();
    canvas(
        move |_bounds, window, cx| {
            let workspace = &prepaint_view.read(cx).workspace;
            let prompt = field.prompt();
            let (content, preedit, cursor) = match field {
                InputField::CommandLine => {
                    let content = workspace.command_line_text();
                    let composition = workspace.composition();
                    let preedit = composition.map(|c| {
                        let start = c.replace_range.start.0;
                        start..start + c.text.len()
                    });
                    let cursor = composition.map_or(content.len(), |c| {
                        c.replace_range.start.0 + c.selected_range.end
                    });
                    (content, preedit, cursor)
                }
                InputField::PickerQuery => workspace.picker().map_or_else(
                    || (String::new(), None, 0),
                    |picker| (picker.query, picker.preedit, picker.cursor),
                ),
            };
            let text = format!("{prompt}{content}");
            let preedit = preedit.map(|r| prompt.len() + r.start..prompt.len() + r.end);
            let runs = text_runs(text.len(), preedit, &mono_font());
            let shaped = window.text_system().shape_line(
                SharedString::from(text),
                px(COMMAND_FONT_SIZE_PX),
                &runs,
                None,
            );
            (shaped, prompt.len() + cursor)
        },
        move |bounds, (shaped, cursor), window, cx| {
            let line_height = px(COMMAND_LINE_HEIGHT_PX);
            if let Err(err) = shaped.paint(
                bounds.origin,
                line_height,
                gpui::TextAlign::Left,
                None,
                window,
                cx,
            ) {
                eprintln!("gle: input line paint error: {err:#}");
            }
            let x = bounds.left() + shaped.x_for_index(cursor);
            window.paint_quad(fill(
                Bounds::new(point(x, bounds.top()), size(px(2.0), line_height)),
                rgb(CURSOR_INSERT_COLOR),
            ));
            view.update(cx, |view, _| {
                let line = InputLine {
                    text_origin: bounds.origin,
                    line_height,
                    shaped,
                    prompt_len: field.prompt().len(),
                };
                match field {
                    InputField::CommandLine => view.layout.command_line = Some(line),
                    InputField::PickerQuery => view.layout.picker_query = Some(line),
                }
            });
        },
    )
    .h(px(COMMAND_LINE_HEIGHT_PX))
}

/// タブ名とステータスバーに付ける、ディスクとの食い違いの表示。
fn disk_flag(external_conflict: bool, deleted: bool) -> &'static str {
    if deleted {
        " [DELETED]"
    } else if external_conflict {
        " [CONFLICT]"
    } else {
        ""
    }
}

fn plain_run(len: usize, font: &Font, color: Hsla) -> TextRun {
    TextRun {
        len,
        font: font.clone(),
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    }
}

fn mono_font() -> Font {
    Font {
        family: SharedString::from("Menlo"),
        ..Default::default()
    }
}

fn gpui_key_to_core(event: &KeyDownEvent) -> Option<KeyEvent> {
    let ks = &event.keystroke;
    let modifiers = KeyModifiers {
        ctrl: ks.modifiers.control,
        alt: ks.modifiers.alt,
        shift: ks.modifiers.shift,
        meta: ks.modifiers.platform,
    };

    let code = match ks.key.as_str() {
        "escape" => KeyCode::Escape,
        "enter" => KeyCode::Enter,
        "backspace" => KeyCode::Backspace,
        "tab" => KeyCode::Tab,
        "left" => KeyCode::Left,
        "right" => KeyCode::Right,
        "up" => KeyCode::Up,
        "down" => KeyCode::Down,
        _ => {
            // Prefer shifted/layout-resolved single char when no ctrl modifier is held.
            if !modifiers.ctrl
                && let Some(kc) = &ks.key_char
                && kc.chars().count() == 1
                && let Some(ch) = kc.chars().next()
            {
                KeyCode::Char(ch)
            } else if ks.key.chars().count() == 1 {
                let mut ch = ks.key.chars().next()?;
                if modifiers.shift && ch.is_ascii_lowercase() {
                    ch = ch.to_ascii_uppercase();
                }
                KeyCode::Char(ch)
            } else {
                return None;
            }
        }
    };

    Some(KeyEvent::new(code, modifiers))
}

fn initial_workspace_from_cli() -> Workspace {
    match parse_launch_args(std::env::args().skip(1)) {
        LaunchTarget::Empty => Workspace::new(),
        // Opening a directory lands on an empty scratch buffer until a file tree exists.
        LaunchTarget::Directory(dir) => {
            Workspace::new_in_directory(&std::fs::canonicalize(&dir).unwrap_or(dir))
        }
        LaunchTarget::File { path, line, column } => {
            let mut workspace = Workspace::new();
            workspace.open_launch_file(&path, line, column);
            workspace
        }
    }
}

fn main() {
    let mut workspace = initial_workspace_from_cli();
    // 起動後の描画やキー処理でファイルシステムを参照しないように、ここで取得する。
    if let Ok(directory) = std::env::current_dir() {
        workspace.set_initial_directory(directory);
    }

    // Each process has one window (ADR-0007), so closing it ends the process. macOS keeps an app
    // running without windows unless it is told otherwise.
    let app = application().with_quit_mode(QuitMode::LastWindowClosed);
    app.run(move |cx: &mut App| {
        cx.bind_keys([
            KeyBinding::new("cmd-q", Quit, None),
            KeyBinding::new("cmd-s", Save, Some("Gledit")),
            KeyBinding::new("cmd-v", Paste, Some("Gledit")),
            KeyBinding::new("cmd-p", OpenFilePicker, Some("Gledit")),
        ]);

        let bounds = Bounds::centered(None, size(px(960.0), px(680.0)), cx);
        let open_task = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            move |window, cx| cx.new(|cx| GleditAppView::new(workspace, window, cx)),
        );
        cx.spawn(async move |_| {
            if let Err(err) = open_task.await {
                eprintln!("gle: open_window failed: {err:#}");
            }
        })
        .detach();
        cx.activate(true);
    });
}
