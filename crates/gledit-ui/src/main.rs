mod layout;

use std::ops::Range;

use gledit_core::{
    ByteOffset, DisplayLine, EditorSession, KeyCode, KeyEvent, KeyModifiers, LaunchTarget,
    SelectionGranularity, VimMode, VimOutcome, parse_launch_args,
};
use gpui::{
    App, Bounds, ClipboardItem, Context, Element, ElementId, ElementInputHandler, Entity,
    EntityInputHandler, FocusHandle, Focusable, Font, GlobalElementId, Hsla, KeyBinding,
    KeyDownEvent, LayoutId, PaintQuad, Pixels, QuitMode, ScrollDelta, ScrollEvent, ShapedLine,
    SharedString, Style, Subscription, TextRun, UTF16Selection, UnderlineStyle, Window,
    WindowBounds, WindowOptions, actions, canvas, div, fill, point, prelude::*, px, rgb, rgba,
    size,
};
use gpui_platform::application;

use crate::layout::{
    CommandLine, EditorLayout, FONT_SIZE_PX, GUTTER_WIDTH_PX, LINE_HEIGHT_PX, RenderedLine,
};

// OS-level application shortcuts only (ADR-0006). All Vim grammar lives in `gledit-core`.
actions!(gledit, [Quit, Save, Paste]);

const BG_COLOR: u32 = 0x1e1e2e;
const GUTTER_BG_COLOR: u32 = 0x181825;
const GUTTER_FG_COLOR: u32 = 0x6c7086;
const ACTIVE_LINE_NUMBER_COLOR: u32 = 0xcdd6f4;
const TEXT_COLOR: u32 = 0xcdd6f4;
const STATUS_BG_COLOR: u32 = 0x11111b;
const CURSOR_NORMAL_COLOR: u32 = 0xf5e0dc;
const CURSOR_INSERT_COLOR: u32 = 0x89b4fa;
const SELECTION_BG_RGBA: u32 = 0x45475acc;
const COMPOSITION_FG_COLOR: u32 = 0xf9e2af;
const COMMAND_FONT_SIZE_PX: f32 = 12.0;
const COMMAND_LINE_HEIGHT_PX: f32 = 18.0;

struct GleditAppView {
    focus_handle: FocusHandle,
    session: EditorSession,
    layout: EditorLayout,
    _activation_sub: Subscription,
}

impl GleditAppView {
    fn new(session: EditorSession, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle, cx);
        let activation_sub = cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.session.check_external_change();
                window.notify_text_input_changed(&this.focus_handle);
            } else {
                this.session.on_focus_lost();
            }
            cx.notify();
        });

        // Closing the window drops the session, so it needs the same guard as `Cmd+Q`.
        let view = cx.entity().downgrade();
        window.on_window_should_close(cx, move |_window, cx| {
            view.update(cx, |this, cx| this.confirm_close(cx))
                .unwrap_or(true)
        });

        let mut view = Self {
            focus_handle,
            session,
            layout: EditorLayout::default(),
            _activation_sub: activation_sub,
        };
        view.sync_scroll();
        view
    }

    fn confirm_close(&mut self, cx: &mut Context<Self>) -> bool {
        let may_close = self.session.request_quit();
        if !may_close {
            cx.notify();
        }
        may_close
    }

    fn on_quit(&mut self, _: &Quit, _window: &mut Window, cx: &mut Context<Self>) {
        if self.confirm_close(cx) {
            cx.quit();
        }
    }

    fn on_save(&mut self, _: &Save, _window: &mut Window, cx: &mut Context<Self>) {
        let _ = self.session.save(false);
        cx.notify();
    }

    fn on_paste(&mut self, _: &Paste, _window: &mut Window, cx: &mut Context<Self>) {
        if self.session.vim().accepts_text_input()
            && let Some(item) = cx.read_from_clipboard()
            && let Some(text) = item.text()
        {
            self.session.commit_text_input(&text);
            self.sync_scroll();
            cx.notify();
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

        let outcome = self.session.handle_key(core_key);
        if self.session.should_quit() {
            cx.quit();
            return;
        }

        match outcome {
            VimOutcome::PassToIme | VimOutcome::ExpectTextInput => {
                // Do not intercept; allow GPUI / macOS IME to deliver text via EntityInputHandler.
            }
            VimOutcome::Command(_) | VimOutcome::Pending | VimOutcome::Ignored => {
                cx.stop_propagation();
                self.sync_scroll();
                window.notify_text_input_changed(&self.focus_handle);
                cx.notify();
            }
        }
    }

    fn on_scroll(&mut self, event: &ScrollEvent, _window: &mut Window, cx: &mut Context<Self>) {
        // Mouse wheel scrolls the viewport for reading without moving the Vim cursor (ADR-0006).
        let delta_px: f32 = match event.delta {
            ScrollDelta::Lines(delta) => delta.y * LINE_HEIGHT_PX,
            ScrollDelta::Pixels(delta) => delta.y.into(),
        };
        let lines = self.layout.consume_scroll_px(-delta_px);
        if lines != 0 {
            self.session.scroll_by_lines(lines);
            cx.notify();
        }
    }

    fn sync_scroll(&mut self) {
        self.session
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
        self.session.vim().accepts_text_input()
    }

    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let (text, actual) = self.session.ime_text_for_range(range_utf16)?;
        actual_range.replace(actual);
        Some(text)
    }

    fn selected_text_range(
        &mut self,
        ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        if !ignore_disabled_input && !self.session.vim().accepts_text_input() {
            return None;
        }
        let (range, reversed) = self.session.ime_selected_range();
        Some(UTF16Selection { range, reversed })
    }

    fn text_length_utf16(
        &mut self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.session.ime_text_len_utf16())
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.session.ime_marked_range()
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.session.cancel_composition();
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    fn paste(&mut self, item: ClipboardItem, window: &mut Window, cx: &mut Context<Self>) {
        if self.session.vim().accepts_text_input()
            && let Some(text) = item.text()
        {
            self.session.commit_text_input(&text);
            self.sync_scroll();
            window.notify_text_input_changed(&self.focus_handle);
            cx.notify();
        }
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.session.vim().accepts_text_input() {
            return;
        }
        self.session.ime_replace_text(range, text);
        self.sync_scroll();
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.session.vim().accepts_text_input() {
            return;
        }
        self.session
            .ime_replace_and_mark_text(range, new_text, new_selected_range_utf16);
        self.sync_scroll();
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        _element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        self.layout
            .bounds_for_utf16_range(&self.session, range_utf16)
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
        let session = &view.session;
        let buf = session.document().buffer();
        let line_count = buf.line_count();
        let scroll_top = session
            .view()
            .scroll_top_line()
            .min(line_count.saturating_sub(1));
        let visible_cap = EditorLayout::visible_line_capacity(bounds.size.height) + 1;
        let end_line = (scroll_top + visible_cap).min(line_count);

        let font = mono_font();
        let font_size = px(FONT_SIZE_PX);
        let line_height = EditorLayout::line_height();
        let text_x = EditorLayout::text_origin_x(bounds.left());

        let selection = session.view().selection();
        let granularity = session.view().granularity();
        let mode = session.vim().mode();
        let cursor_byte = selection.head;
        let cursor_line = buf.byte_to_point(cursor_byte).line;
        let composition = session.view().composition();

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
            let display = DisplayLine::expand(&source_text, session.tab_width());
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
            if line_idx == cursor_line && mode != VimMode::Command {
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
            // Painted again by the status bar, after this element, while in Command mode.
            view.layout.command_line = None;
        });
    }
}

impl Render for GleditAppView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mode = self.session.vim().mode();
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

        let file_label = match (self.session.file(), self.session.working_directory()) {
            (Some(file), _) => file.path.display().to_string(),
            (None, Some(directory)) => format!("[No Name] in {}", directory.display()),
            (None, None) => "[No Name]".to_string(),
        };
        let dirty_flag = if self.session.document().is_dirty() {
            " [+]"
        } else {
            ""
        };
        let conflict_flag = if self.session.has_external_conflict() {
            " [CONFLICT]"
        } else {
            ""
        };
        let eol_label = self
            .session
            .file()
            .map(|f| match f.format.line_ending {
                gledit_core::LineEnding::Lf => "LF",
                gledit_core::LineEnding::Crlf => "CRLF",
            })
            .unwrap_or("LF");

        let buf = self.session.document().buffer();
        let cursor = self.session.view().selection().head;
        let pt = buf.byte_to_point(cursor);
        let disp_col = buf.byte_to_display_column(cursor, self.session.tab_width());

        let center = if mode == VimMode::Command {
            command_line_element(cx.entity()).into_any_element()
        } else if let Some(msg) = self.session.status_message() {
            msg.to_string().into_any_element()
        } else {
            format!("{file_label}{dirty_flag}{conflict_flag}").into_any_element()
        };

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
            .on_key_down(cx.listener(Self::on_key_down))
            .on_scroll(cx.listener(Self::on_scroll))
            .child(
                div()
                    .flex_1()
                    .size_full()
                    .overflow_hidden()
                    .child(EditorCanvasElement {
                        view: cx.entity().clone(),
                    }),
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

/// The `:` command line in the status bar, drawn by hand so that the preedit can be underlined
/// and the IME candidate window placed next to it.
fn command_line_element(view: Entity<GleditAppView>) -> impl IntoElement {
    let prepaint_view = view.clone();
    canvas(
        move |_bounds, window, cx| {
            let session = &prepaint_view.read(cx).session;
            let prompt = ":";
            let text = format!("{prompt}{}", session.command_line_text());
            let composition = session.composition();
            let preedit = composition.map(|c| {
                let start = prompt.len() + c.replace_range.start.0;
                start..start + c.text.len()
            });
            let cursor = match composition {
                Some(c) => prompt.len() + c.replace_range.start.0 + c.selected_range.end,
                None => text.len(),
            };
            let runs = text_runs(text.len(), preedit, &mono_font());
            let shaped = window.text_system().shape_line(
                SharedString::from(text),
                px(COMMAND_FONT_SIZE_PX),
                &runs,
                None,
            );
            (shaped, cursor)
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
                eprintln!("gle: command line paint error: {err:#}");
            }
            let x = bounds.left() + shaped.x_for_index(cursor);
            window.paint_quad(fill(
                Bounds::new(point(x, bounds.top()), size(px(2.0), line_height)),
                rgb(CURSOR_INSERT_COLOR),
            ));
            view.update(cx, |view, _| {
                view.layout.command_line = Some(CommandLine {
                    text_origin: bounds.origin,
                    line_height,
                    shaped,
                    prompt_len: 1,
                });
            });
        },
    )
    .flex_1()
    .h(px(COMMAND_LINE_HEIGHT_PX))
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

fn initial_session_from_cli() -> EditorSession {
    match parse_launch_args(std::env::args().skip(1)) {
        LaunchTarget::Empty => EditorSession::new_empty(),
        // Opening a directory lands on an empty scratch buffer until a file tree exists.
        LaunchTarget::Directory(dir) => {
            EditorSession::new_in_directory(&std::fs::canonicalize(&dir).unwrap_or(dir))
        }
        LaunchTarget::File { path, line, column } => {
            if path.exists() {
                match EditorSession::open_file(&path, line, column) {
                    Ok(session) => session,
                    Err(err) => {
                        eprintln!("gle: failed to open {}: {err}", path.display());
                        EditorSession::new_empty()
                    }
                }
            } else {
                EditorSession::new_for_path(&path)
            }
        }
    }
}

fn main() {
    let session = initial_session_from_cli();

    // Each process has one window (ADR-0007), so closing it ends the process. macOS keeps an app
    // running without windows unless it is told otherwise.
    let app = application().with_quit_mode(QuitMode::LastWindowClosed);
    app.run(move |cx: &mut App| {
        cx.bind_keys([
            KeyBinding::new("cmd-q", Quit, None),
            KeyBinding::new("cmd-s", Save, Some("Gledit")),
            KeyBinding::new("cmd-v", Paste, Some("Gledit")),
        ]);

        let bounds = Bounds::centered(None, size(px(960.0), px(680.0)), cx);
        let open_task = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            move |window, cx| cx.new(|cx| GleditAppView::new(session, window, cx)),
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
