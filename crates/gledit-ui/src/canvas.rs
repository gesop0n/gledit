//! ペインごとの本文、ガター、上部の帯（タブ一覧か見出し）の描画（ADR-0012、ADR-0023、
//! ADR-0055）と、その上に重ねる読み取り専用ポップアップの描画（ADR-0032）。

use std::ops::Range;

use gledit_core::{
    BackgroundKind, CursorStyle, DiffLineKind, DisplayCell, DisplayLine, TextStyleKind, ThemeColor,
    VisibleLine,
};
use gpui::{
    AnyElement, App, AvailableSpace, BorderStyle, Bounds, ContentMask, Context, Element, ElementId,
    ElementInputHandler, Entity, GlobalElementId, Hsla, IntoElement, LayoutId, PaintQuad, Pixels,
    Point, Rgba, ShapedLine, SharedString, Style, Styled, TextRun, UnderlineStyle, Window, fill,
    outline, point, px, size, underline_y_offset,
};

use crate::GleditAppView;
use crate::layout::{
    DELETED_MARKER_WIDTH_PX, DIFF_STRIP_WIDTH_PX, EditorLayout, GUTTER_PADDING_RIGHT_PX, PaneArea,
    RenderedLine, TEXT_PADDING_LEFT_PX, gutter_width, headers_bottom,
};
use crate::pane_layout::{PaneFrame, below_header, pane_frames};
use crate::popup::PopupPrepaint;
use crate::scroll_thumb::{ShownLines, Thumb};
use crate::theme::Theme;
use crate::theme::tokens::ACCENT_WIDTH_PX;

pub struct EditorCanvasElement {
    pub view: Entity<GleditAppView>,
}

/// 1フレーム分の描画内容。
#[derive(Default)]
pub struct CanvasPrepaint {
    panes: Vec<PanePrepaint>,
    popup: Option<PopupPrepaint>,
    /// 補完の候補一覧。
    completion: Option<PopupPrepaint>,
}

/// 1つのペインの、塗る順に分けた描画内容。
struct PanePrepaint {
    area: PaneArea,
    dividers: Vec<Bounds<Pixels>>,
    diff_markers: Vec<PaintQuad>,
    line_numbers: Vec<(Point<Pixels>, ShapedLine)>,
    backgrounds: Vec<PaintQuad>,
    glyphs: Vec<(Point<Pixels>, ShapedLine)>,
    underlines: Vec<(Point<Pixels>, Pixels, UnderlineStyle)>,
    cursor: Option<PaintQuad>,
    /// スクロール位置のサム。本文の上に重ねる。
    thumb: Option<Thumb>,
    /// 上部の帯のタブ一覧か見出し。
    header: Option<AnyElement>,
    /// アクティブペインを示す線。分割していない場合は引かない。
    accent: Option<Bounds<Pixels>>,
}

impl GleditAppView {
    /// `frame` のペインの描画内容を作る。
    fn prepaint_pane(
        &self,
        frame: PaneFrame,
        focused: bool,
        window: &Window,
    ) -> Option<PanePrepaint> {
        let workspace = &self.workspace;
        let layout = &self.layout;
        let theme = &self.theme;
        let view_id = workspace.pane_active_view(frame.pane)?;
        let editor_view = workspace.view_by_id(view_id)?;
        let document = workspace.document_by_id(editor_view.document_id())?;
        let line_count = document.buffer().line_count();
        let scroll_top = editor_view
            .scroll_top_line()
            .min(line_count.saturating_sub(1));
        let scroll_left = editor_view.scroll_left_column().0;

        let tabs = workspace.pane_tab_summaries(frame.pane);
        let header_layout =
            self.header_layout_for(frame.bounds, tabs.as_deref().unwrap_or_default());
        let viewport = below_header(frame.bounds, header_layout);
        let row_count = layout.visible_line_capacity(viewport.size.height) + 1;
        let body = layout.body_bounds(viewport, line_count);
        let text_x = layout.text_origin_x(body.left(), scroll_left);
        // 左の余白に出る列と、右端で欠ける列も描画する。ウィンドウを広げた直後も右端まで
        // 描画するため、前のフレームではなく今の幅から求める。
        let padding_columns = (TEXT_PADDING_LEFT_PX / layout.cell_width).ceil() as usize;
        let body_columns = (f32::from(body.size.width) / layout.cell_width).ceil() as usize;
        let columns =
            scroll_left.saturating_sub(padding_columns + 1)..scroll_left + body_columns + 1;
        let painter = LinePainter {
            layout,
            theme,
            body,
            columns,
        };
        let number_right = viewport.left() + px(gutter_width(line_count, layout.cell_width))
            - px(GUTTER_PADDING_RIGHT_PX);

        let window_active = window.is_window_active();
        let header = tabs.map(|tabs| {
            let header = if self.shows_tab_bar(frame.pane) {
                self.tab_bar(tabs, header_layout, window_active)
            } else {
                self.title_band(tabs.into_iter().next(), header_layout, window_active)
            };
            header.w(frame.bounds.size.width).into_any_element()
        });
        let accent = (frame.pane == workspace.active_pane()
            && workspace.pane_tree().panes().len() > 1)
            .then(|| {
                Bounds::new(
                    frame.bounds.origin,
                    size(frame.bounds.size.width, px(ACCENT_WIDTH_PX)),
                )
            });

        let mut prepaint = PanePrepaint {
            area: PaneArea {
                pane: frame.pane,
                bounds: frame.bounds,
                viewport,
                body,
                lines: Vec::new(),
            },
            dividers: frame.dividers,
            diff_markers: Vec::new(),
            line_numbers: Vec::new(),
            backgrounds: Vec::new(),
            glyphs: Vec::new(),
            underlines: Vec::new(),
            cursor: None,
            thumb: None,
            header,
            accent,
        };
        for (row, mut line) in workspace
            .visible_lines_for_view(view_id, scroll_top..scroll_top.saturating_add(row_count))
            .into_iter()
            .enumerate()
        {
            // フォーカスがない間はカーソルを描かないため、下の文字の色も変えない。
            if !focused {
                line.cursor = None;
            }
            let origin = point(text_x, viewport.top() + layout.line_height() * row);

            if let Some(kind) = line.line_diff {
                prepaint
                    .diff_markers
                    .push(painter.diff_marker(kind, point(viewport.left(), origin.y)));
            }

            let number_color = theme.color(if line.is_current_line {
                ThemeColor::ActiveLineNumber
            } else {
                ThemeColor::GutterForeground
            });
            let number = painter.shape(
                (line.line_index + 1).to_string(),
                Hsla::from(number_color),
                window,
            );
            let number_origin = point(number_right - number.width, origin.y);

            painter.push_line(&line, origin, &number, &mut prepaint, window);
            prepaint.line_numbers.push((number_origin, number));
            prepaint.area.lines.push(RenderedLine {
                line_index: line.line_index,
                text_origin: origin,
                display: line.display,
            });
        }
        Some(prepaint)
    }

    /// `area` のペインの右端に描くサム。
    fn pane_thumb(&mut self, area: &PaneArea, cx: &mut Context<Self>) -> Option<Thumb> {
        let view_id = self.workspace.pane_active_view(area.pane)?;
        let view = self.workspace.view_by_id(view_id)?;
        let document = self.workspace.document_by_id(view.document_id())?;
        let total = document.buffer().line_count();
        let lines = ShownLines {
            top: view.scroll_top_line().min(total.saturating_sub(1)),
            visible: self.layout.visible_line_capacity(area.viewport.size.height),
            total,
        };
        let color = self.theme.color(ThemeColor::ScrollbarThumb);
        self.layout.pane_thumbs.entry(area.pane).or_default().frame(
            view_id,
            lines,
            area.viewport,
            color,
            cx,
        )
    }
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
        // 分割やウィンドウの大きさの変更の直後も、このフレームからカーソルを表示範囲に入れる。
        self.view.update(cx, |view, _| {
            // 大きさが変わると指す位置との関係が変わるため、ポップアップを閉じる（ADR-0032）。
            // サイドバーの開閉のモーション（ADR-0040）で本文の幅が変わるだけの場合は閉じない。
            if !view.sidebar.moves_editor()
                && view
                    .layout
                    .editor_area
                    .is_some_and(|area| area.size != bounds.size)
            {
                view.workspace.dismiss_popup();
            }
            view.layout.editor_area = Some(bounds);
            view.sync_scroll();
        });
        let view = self.view.read(cx);
        let focused = view.focus_handle.is_focused(window);
        let mut panes: Vec<PanePrepaint> = pane_frames(bounds, view.workspace.pane_tree())
            .into_iter()
            .filter_map(|frame| view.prepaint_pane(frame, focused, window))
            .collect();
        // 要素の配置はビューを借りたままではできないため、描画内容を作った後で行う。
        for pane in &mut panes {
            if let Some(header) = &mut pane.header {
                let available = size(
                    AvailableSpace::Definite(pane.area.bounds.size.width),
                    AvailableSpace::Definite(pane.area.viewport.top() - pane.area.bounds.top()),
                );
                header.prepaint_as_root(pane.area.bounds.origin, available, window, cx);
            }
        }
        // ポップアップがタブ一覧やバッジに重ならないように、上端に接するペインの帯のうち、
        // 最も低い下端より下に置く（ADR-0032、ADR-0055）。
        let popup_top = headers_bottom(panes.iter().map(|pane| &pane.area), bounds.top());
        self.view.update(cx, |view, cx| {
            // 確認画面は直前の描画の帯の高さで位置を決めるため、高さが変わったら描き直す。
            if view.workspace.edit_review().is_some()
                && view.layout.headers_height() != popup_top - bounds.top()
            {
                window.request_animation_frame();
            }
            // この要素の後に配置する表示も、同じ下端より下に置く。
            view.layout.headers_height = popup_top - bounds.top();
            for pane in &mut panes {
                pane.thumb = view.pane_thumb(&pane.area, cx);
            }
        });
        let view = self.view.read(cx);
        let popup_area =
            Bounds::from_corners(point(bounds.left(), popup_top), bounds.bottom_right());
        let active = panes
            .iter()
            .find(|pane| pane.area.pane == view.workspace.active_pane());
        let popup = active.and_then(|pane| view.prepaint_popup(pane.area.body, popup_area, window));
        let completion =
            active.and_then(|pane| view.prepaint_completion(pane.area.body, popup_area, window));
        CanvasPrepaint {
            panes,
            popup,
            completion,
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
        let accent = if window.is_window_active() {
            ThemeColor::PaneAccent
        } else {
            ThemeColor::PaneAccentInactive
        };
        let (line_height, gutter_background, divider_color, accent_color) = {
            let view = self.view.read(cx);
            (
                view.layout.line_height(),
                view.theme.color(ThemeColor::GutterBackground),
                view.theme.color(ThemeColor::PanelBorder),
                view.theme.color(accent),
            )
        };

        let mut areas = Vec::new();
        for mut pane in prepaint.panes.drain(..) {
            for divider in &pane.dividers {
                window.paint_quad(fill(*divider, divider_color));
            }
            let mask = ContentMask {
                bounds: pane.area.bounds,
            };
            window.with_content_mask(Some(mask), |window| {
                let (viewport, body) = (pane.area.viewport, pane.area.body);
                // 本文の背景はルートの要素が塗る。重ねて塗ると、透過する色が濃くなる。
                window.paint_quad(fill(
                    Bounds::new(
                        viewport.origin,
                        size(body.left() - viewport.left(), viewport.size.height),
                    ),
                    gutter_background,
                ));
                for quad in pane.diff_markers.drain(..) {
                    window.paint_quad(quad);
                }
                for (origin, number) in &pane.line_numbers {
                    paint_text(number, *origin, line_height, window, cx);
                }

                // 横スクロールした本文がガターに重ならないように、本文の領域で切り抜く。
                window.with_content_mask(Some(ContentMask { bounds: body }), |window| {
                    for quad in pane.backgrounds.drain(..) {
                        window.paint_quad(quad);
                    }
                    for (origin, glyphs) in &pane.glyphs {
                        paint_text(glyphs, *origin, line_height, window, cx);
                    }
                    for (origin, width, style) in &pane.underlines {
                        window.paint_underline(*origin, *width, style);
                    }
                    if let Some(cursor) = pane.cursor.take() {
                        window.paint_quad(cursor);
                    }
                });
                if let Some(thumb) = pane.thumb.take() {
                    thumb.paint(window);
                }

                if let Some(header) = &mut pane.header {
                    header.paint(window, cx);
                }
                if let Some(accent) = pane.accent {
                    window.paint_quad(fill(accent, accent_color));
                }
            });
            areas.push(pane.area);
        }
        // すべてのペインより前に出すため、最後に描画する。
        let popup_bounds = prepaint
            .popup
            .take()
            .map(|popup| popup.paint(line_height, window, cx));
        let completion_bounds = prepaint
            .completion
            .take()
            .map(|completion| completion.paint(line_height, window, cx));

        self.view.update(cx, |view, _| {
            view.layout.last_viewport_bounds = Some(bounds);
            view.layout.popup_bounds = popup_bounds;
            view.layout.completion_bounds = completion_bounds;
            view.layout.set_panes(areas);
            // Commandモードではステータスバーが、ピッカーを開いている間はピッカーが、
            // この要素の後に描画して設定し直す。
            view.layout.command_line = None;
            view.layout.picker_query = None;
        });
    }
}

pub(crate) fn paint_text(
    line: &ShapedLine,
    origin: Point<Pixels>,
    line_height: Pixels,
    window: &mut Window,
    cx: &mut App,
) {
    if let Err(err) = line.paint(origin, line_height, gpui::TextAlign::Left, None, window, cx) {
        eprintln!("gle: line paint error: {err:#}");
    }
}

/// 本文の1行を、表示列の位置へ配置する。
pub(crate) struct LinePainter<'a> {
    pub(crate) layout: &'a EditorLayout,
    pub(crate) theme: &'a Theme,
    pub(crate) body: Bounds<Pixels>,
    /// 描画する表示列。長い行は、この範囲だけを整形する。
    pub(crate) columns: Range<usize>,
}

impl LinePainter<'_> {
    fn diff_marker(&self, kind: DiffLineKind, row_origin: Point<Pixels>) -> PaintQuad {
        let line_height = self.layout.line_height();
        // 行の下で削除された場合は行の下端だけに印を付けるため、横に広げて見つけやすくする。
        let (top, width, height) = match kind {
            DiffLineKind::DeletedBelow => (line_height - px(3.0), DELETED_MARKER_WIDTH_PX, px(3.0)),
            DiffLineKind::Added | DiffLineKind::Modified => {
                (px(0.), DIFF_STRIP_WIDTH_PX, line_height)
            }
        };
        fill(
            Bounds::new(
                point(row_origin.x, row_origin.y + top),
                size(px(width), height),
            ),
            self.theme.diff_marker(kind),
        )
    }

    pub(crate) fn shape(&self, text: String, color: Hsla, window: &Window) -> ShapedLine {
        let run = TextRun {
            len: text.len(),
            font: self.layout.font.clone(),
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        window.text_system().shape_line(
            SharedString::from(text),
            self.layout.font_size,
            &[run],
            None,
        )
    }

    fn push_line(
        &self,
        line: &VisibleLine,
        origin: Point<Pixels>,
        metrics: &ShapedLine,
        prepaint: &mut PanePrepaint,
        window: &Window,
    ) {
        let line_height = self.layout.line_height();
        let x = |byte: usize| origin.x + self.layout.column_x(line.display.column_of(byte));
        let cell = px(self.layout.cell_width);

        for highlight in &line.bg_highlights {
            let (left, right) = match highlight.kind {
                BackgroundKind::DiffLine(_) | BackgroundKind::CurrentLine => {
                    (self.body.left(), self.body.right())
                }
                // 空の範囲（空の行や改行）も、1セル分を塗って見えるようにする。
                _ => {
                    let left = x(highlight.range.start);
                    (left, x(highlight.range.end).max(left + cell))
                }
            };
            prepaint.backgrounds.push(fill(
                Bounds::from_corners(point(left, origin.y), point(right, origin.y + line_height)),
                self.theme.background(highlight.kind),
            ));
        }

        let style_of = |cell: &DisplayCell| {
            let index = line
                .style_spans
                .partition_point(|span| span.range.end <= cell.range.start);
            line.style_spans
                .get(index)
                .map_or(TextStyleKind::Default, |span| span.style)
        };
        // ウィンドウが非アクティブな間は、ブロックカーソルを枠線にして、キー入力を受け取らないことを
        // 示す（ADR-0040）。下の文字は塗りつぶさないため、色を変えない。
        let outlined = !window.is_window_active();
        let under_block = line
            .cursor
            .as_ref()
            .filter(|cursor| cursor.style == CursorStyle::Block && !outlined)
            .map(|cursor| {
                let color = self.theme.block_cursor_text_color();
                (cursor.range.clone(), Hsla::from(color))
            });
        self.push_glyphs(
            &line.display,
            origin,
            |cell| match &under_block {
                Some((range, color)) if range.contains(&cell.range.start) => *color,
                _ => Hsla::from(self.theme.text_color(style_of(cell))),
            },
            &mut prepaint.glyphs,
            window,
        );

        let underline_y =
            origin.y + underline_y_offset(line_height, metrics.ascent, metrics.descent);
        for span in &line.style_spans {
            let composition = (span.style == TextStyleKind::Composition).then(|| UnderlineStyle {
                color: Some(Hsla::from(self.theme.text_color(span.style))),
                thickness: px(1.0),
                wavy: false,
            });
            let diagnostic = span.underline.map(|underline| UnderlineStyle {
                color: Some(Hsla::from(self.theme.underline_color(underline))),
                thickness: px(1.0),
                wavy: true,
            });
            let left = x(span.range.start);
            let width = x(span.range.end) - left;
            prepaint.underlines.extend(
                composition
                    .into_iter()
                    .chain(diagnostic)
                    .map(|style| (point(left, underline_y), width, style)),
            );
        }

        if let Some(cursor) = &line.cursor {
            let left = x(cursor.range.start);
            let width = match cursor.style {
                CursorStyle::Bar => px(2.0),
                CursorStyle::Block => (x(cursor.range.end) - left).max(cell),
            };
            let bounds = Bounds::new(point(left, origin.y), size(width, line_height));
            let color = self.theme.cursor_color(cursor.style);
            match cursor.style {
                // 細い線でも見えるように、透過させない。
                CursorStyle::Block if outlined => prepaint.backgrounds.push(outline(
                    bounds,
                    Rgba { a: 1.0, ..color },
                    BorderStyle::Solid,
                )),
                // 不透明な色を指定しても下の文字が読めるように、文字より先に塗る。
                CursorStyle::Block => prepaint.backgrounds.push(fill(bounds, color)),
                CursorStyle::Bar => prepaint.cursor = Some(fill(bounds, color)),
            }
        }
    }

    /// 全角文字などの代替フォントの幅は表示列の幅と一致しないため、ASCII以外は書記素ごとに
    /// 表示列の位置へ置く。横スクロールやカーソルの位置は表示列から計算する。
    pub(crate) fn push_glyphs(
        &self,
        display: &DisplayLine,
        origin: Point<Pixels>,
        color_of: impl Fn(&DisplayCell) -> Hsla,
        glyphs: &mut Vec<(Point<Pixels>, ShapedLine)>,
        window: &Window,
    ) {
        let cells = display.cells();
        let first = cells.partition_point(|cell| cell.column + cell.width <= self.columns.start);
        let visible = cells[first..]
            .iter()
            .take_while(|cell| cell.column < self.columns.end);

        let text = display.text();
        let shape = |range: Range<usize>, color, window: &Window| {
            self.shape(text[range].to_string(), color, window)
        };
        // まとめて整形する、同じ色のASCIIの並び。
        let mut run: Option<(usize, Range<usize>, Hsla)> = None;
        let flush = |run: &mut Option<(usize, Range<usize>, Hsla)>,
                     glyphs: &mut Vec<(Point<Pixels>, ShapedLine)>| {
            if let Some((column, range, color)) = run.take() {
                let position = point(origin.x + self.layout.column_x(column), origin.y);
                glyphs.push((position, shape(range, color, window)));
            }
        };

        for cell in visible {
            let color = color_of(cell);
            let bytes = &text.as_bytes()[cell.range.clone()];
            if matches!(bytes, [b' '..=b'~']) {
                match &mut run {
                    Some((_, range, run_color))
                        if *run_color == color && range.end == cell.range.start =>
                    {
                        range.end = cell.range.end;
                    }
                    _ => {
                        flush(&mut run, glyphs);
                        run = Some((cell.column, cell.range.clone(), color));
                    }
                }
                continue;
            }
            flush(&mut run, glyphs);
            let glyph = shape(cell.range.clone(), color, window);
            let spare = (self.layout.column_x(cell.width) - glyph.width).max(px(0.));
            let position = point(
                origin.x + self.layout.column_x(cell.column) + spare / 2.0,
                origin.y,
            );
            glyphs.push((position, glyph));
        }
        flush(&mut run, glyphs);
    }
}
