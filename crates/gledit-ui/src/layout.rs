use gledit_core::{DisplayLine, EditorConfig, Focus, Workspace};
use gpui::{Bounds, Font, Pixels, Point, ShapedLine, SharedString, point, px};

pub const TEXT_PADDING_LEFT_PX: f32 = 12.0;
/// ガターの左端にある、差分マーカーを描く帯の幅。
pub const DIFF_STRIP_WIDTH_PX: f32 = 3.0;
/// 削除があった位置を示すマーカーの幅。
pub const DELETED_MARKER_WIDTH_PX: f32 = 8.0;
pub const GUTTER_PADDING_RIGHT_PX: f32 = 14.0;
const GUTTER_PADDING_LEFT_PX: f32 = 8.0;
const MIN_LINE_NUMBER_DIGITS: u32 = 4;
/// フォントを実測する前に使う、Menlo 14pxの1セル幅。
const DEFAULT_CELL_WIDTH_PX: f32 = 8.43;

/// Viewport size assumed until the first frame has been painted.
const DEFAULT_LINE_CAPACITY: usize = 24;
const DEFAULT_COLUMN_CAPACITY: usize = 80;

/// 行番号とその左右の余白を含むガターの幅。5桁以上の行番号が欠けないように広げる。
pub fn gutter_width(line_count: usize, cell_width: f32) -> f32 {
    let digits = (line_count.max(1).ilog10() + 1).max(MIN_LINE_NUMBER_DIGITS);
    (GUTTER_PADDING_LEFT_PX + digits as f32 * cell_width + GUTTER_PADDING_RIGHT_PX).ceil()
}

/// Single-source coordinate bridge between logical document lines/bytes and GPUI pixels (ADR-0004).
///
/// Initial implementation assumes no soft wrapping (1 logical line = 1 visual line) and fixed
/// line height, isolating pixel math here so wrapping can be added later without changing core.
/// The logical scroll position lives in `gledit-core`.
pub struct EditorLayout {
    pub last_viewport_bounds: Option<Bounds<Pixels>>,
    pub visible_lines: Vec<RenderedLine>,
    /// Painted command line, present while in Command mode.
    pub command_line: Option<InputLine>,
    /// 描画したピッカーの検索欄。ピッカーを開いている間だけ値を持つ。
    pub picker_query: Option<InputLine>,
    /// ピッカーで表示している先頭の行。
    pub picker_scroll_top: usize,
    /// 本文、ガター、入力欄のフォント。
    pub font: Font,
    /// 本文の文字の大きさ。
    pub font_size: Pixels,
    /// 本文の1行の高さ（ピクセル）。
    pub line_height_px: f32,
    /// 本文の表示列1つ分の幅。
    pub cell_width: f32,
    /// Scrolled distance that has not added up to a whole line yet.
    pending_scroll_px: f32,
    /// 1列に満たない横スクロール量。
    pending_scroll_x_px: f32,
}

impl Default for EditorLayout {
    fn default() -> Self {
        let editor = EditorConfig::default();
        Self {
            last_viewport_bounds: None,
            visible_lines: Vec::new(),
            command_line: None,
            picker_query: None,
            picker_scroll_top: 0,
            font: font(editor.font_family),
            font_size: px(editor.font_size),
            line_height_px: editor.line_height,
            cell_width: DEFAULT_CELL_WIDTH_PX,
            pending_scroll_px: 0.0,
            pending_scroll_x_px: 0.0,
        }
    }
}

pub struct RenderedLine {
    pub line_index: usize,
    /// 表示列0の左上。横スクロールした分だけ、本文の左端より左になる。
    pub text_origin: Point<Pixels>,
    pub display: DisplayLine,
}

pub struct InputLine {
    pub text_origin: Point<Pixels>,
    pub line_height: Pixels,
    pub shaped: ShapedLine,
    /// 入力した文字列の前に表示するプロンプトのバイト数。
    pub prompt_len: usize,
}

/// 設定のフォント名から作るフォント。
pub fn font(family: impl Into<SharedString>) -> Font {
    Font {
        family: family.into(),
        ..Default::default()
    }
}

impl EditorLayout {
    pub fn line_height(&self) -> Pixels {
        px(self.line_height_px)
    }

    /// フォントと寸法を置き換える。変わった場合は、ためていた1行、1列に満たないスクロール量を
    /// 捨てて `true` を返す。
    pub fn set_metrics(
        &mut self,
        font: Font,
        font_size: f32,
        line_height: f32,
        cell_width: f32,
    ) -> bool {
        let font_size = px(font_size);
        if self.font == font
            && self.font_size == font_size
            && self.line_height_px == line_height
            && self.cell_width == cell_width
        {
            return false;
        }
        self.font = font;
        self.font_size = font_size;
        self.line_height_px = line_height;
        self.cell_width = cell_width;
        self.pending_scroll_px = 0.0;
        self.pending_scroll_x_px = 0.0;
        true
    }

    /// ガターを除いた本文の表示領域。
    pub fn body_bounds(&self, viewport: Bounds<Pixels>, line_count: usize) -> Bounds<Pixels> {
        let left = viewport.left() + px(gutter_width(line_count, self.cell_width));
        Bounds::from_corners(
            point(left.min(viewport.right()), viewport.top()),
            viewport.bottom_right(),
        )
    }

    /// 表示列 `column` の左端の、表示列0からの距離。
    pub fn column_x(&self, column: usize) -> Pixels {
        px(column as f32 * self.cell_width)
    }

    /// 左端に表示列 `scroll_left` が来るときの、表示列0のx座標。
    pub fn text_origin_x(&self, body_left: Pixels, scroll_left: usize) -> Pixels {
        body_left + px(TEXT_PADDING_LEFT_PX) - self.column_x(scroll_left)
    }

    pub fn visible_line_capacity(&self, viewport_height: Pixels) -> usize {
        let h: f32 = viewport_height.into();
        ((h / self.line_height_px).floor() as usize).max(1)
    }

    /// Number of whole lines that fit in the editor area.
    pub fn viewport_line_capacity(&self) -> usize {
        self.last_viewport_bounds
            .map_or(DEFAULT_LINE_CAPACITY, |bounds| {
                self.visible_line_capacity(bounds.size.height)
            })
    }

    /// 本文に欠けずに収まる表示列数。
    pub fn viewport_column_capacity(&self, line_count: usize) -> usize {
        self.last_viewport_bounds
            .map_or(DEFAULT_COLUMN_CAPACITY, |viewport| {
                let width: f32 = self.body_bounds(viewport, line_count).size.width.into();
                let columns = (width - TEXT_PADDING_LEFT_PX) / self.cell_width;
                (columns.floor() as usize).max(1)
            })
    }

    /// `selected` 行目が、`capacity` 行の表示範囲に入る最小の移動をする。`matched` 件の末尾より
    /// 下に空きができる位置へは移動しない。
    pub fn scroll_picker_to(&mut self, selected: usize, capacity: usize, matched: usize) {
        let lowest_top = (selected + 1).saturating_sub(capacity);
        let highest_top = selected.min(matched.saturating_sub(capacity));
        self.picker_scroll_top = self.picker_scroll_top.clamp(lowest_top, highest_top);
    }

    /// Adds `delta_px` (positive scrolls toward the end) and returns the whole lines to scroll,
    /// keeping the remainder so that small trackpad deltas are not lost.
    pub fn consume_scroll_px(&mut self, delta_px: f32) -> isize {
        consume_steps(&mut self.pending_scroll_px, delta_px, self.line_height_px)
    }

    /// [`Self::consume_scroll_px`] の横方向版。正の値は右へ進み、表示列数を返す。
    pub fn consume_scroll_x_px(&mut self, delta_px: f32) -> isize {
        consume_steps(&mut self.pending_scroll_x_px, delta_px, self.cell_width)
    }

    /// Computes screen pixel bounds for a UTF-16 range (used to position the OS IME candidate popup).
    pub fn bounds_for_utf16_range(
        &self,
        workspace: &Workspace,
        range_utf16: std::ops::Range<usize>,
    ) -> Option<Bounds<Pixels>> {
        let (line, start_column) = workspace.ime_line_column(range_utf16.start);
        let (end_line, end_column) = workspace.ime_line_column(range_utf16.end);

        let input_line = match workspace.active_focus() {
            Focus::Overlay(_) => Some(&self.picker_query),
            Focus::CommandLine => Some(&self.command_line),
            Focus::Pane(_) => None,
        };
        if let Some(input_line) = input_line {
            let input = input_line.as_ref()?;
            let x = |column: usize| {
                input.text_origin.x + input.shaped.x_for_index(input.prompt_len + column)
            };
            return Some(candidate_bounds(
                x(start_column),
                x(end_column),
                input.text_origin.y,
                input.line_height,
            ));
        }

        let rendered = self.visible_lines.iter().find(|l| l.line_index == line)?;
        let start = rendered.display.to_display(start_column);
        let end = if end_line == line {
            rendered.display.to_display(end_column).max(start)
        } else {
            rendered.display.text().len()
        };
        let x = |index: usize| {
            rendered.text_origin.x + self.column_x(rendered.display.column_of(index))
        };
        let body = self.body_bounds(
            self.last_viewport_bounds?,
            workspace.document().buffer().line_count(),
        );
        // 横スクロールで本文の外にある位置でも、候補ウィンドウは本文の横幅内に出す。
        let left = x(start).clamp(body.left(), (body.right() - px(2.0)).max(body.left()));
        let right = x(end).min(body.right());
        Some(candidate_bounds(
            left,
            right,
            rendered.text_origin.y,
            self.line_height(),
        ))
    }
}

/// `pending` に `delta_px` を加え、`step_px` 単位で進む数を返して残りを保つ。
fn consume_steps(pending: &mut f32, delta_px: f32, step_px: f32) -> isize {
    *pending += delta_px;
    let steps = (*pending / step_px).trunc();
    *pending -= steps * step_px;
    steps as isize
}

fn candidate_bounds(x1: Pixels, x2: Pixels, top: Pixels, height: Pixels) -> Bounds<Pixels> {
    Bounds::from_corners(point(x1, top), point(x2.max(x1 + px(2.0)), top + height))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gledit_core::KeyEvent;
    use gpui::size;

    #[test]
    fn small_scroll_deltas_accumulate_into_lines() {
        let mut layout = EditorLayout::default();
        assert_eq!(layout.consume_scroll_px(10.0), 0);
        assert_eq!(layout.consume_scroll_px(10.0), 0);
        assert_eq!(layout.consume_scroll_px(10.0), 1);
        // 8px remain; reversing direction has to cancel them first.
        assert_eq!(layout.consume_scroll_px(-20.0), 0);
        assert_eq!(layout.consume_scroll_px(-10.0), -1);
        assert_eq!(layout.consume_scroll_px(layout.line_height_px * 3.0), 3);
    }

    #[test]
    fn small_horizontal_deltas_accumulate_into_columns_apart_from_lines() {
        let mut layout = EditorLayout {
            cell_width: 10.0,
            ..EditorLayout::default()
        };
        assert_eq!(layout.consume_scroll_x_px(6.0), 0);
        assert_eq!(layout.consume_scroll_px(6.0), 0);
        assert_eq!(layout.consume_scroll_x_px(6.0), 1);
        assert_eq!(layout.consume_scroll_x_px(-12.0), -1);
        assert_eq!(layout.consume_scroll_x_px(35.0), 3);
    }

    #[test]
    fn the_gutter_keeps_four_digits_and_widens_for_longer_line_numbers() {
        assert_eq!(gutter_width(1, 10.0), gutter_width(9999, 10.0));
        assert_eq!(gutter_width(10_000, 10.0), gutter_width(9999, 10.0) + 10.0);
        assert_eq!(
            gutter_width(1_000_000, 10.0),
            gutter_width(9999, 10.0) + 30.0
        );
    }

    #[test]
    fn a_wider_gutter_leaves_fewer_columns_for_the_body() {
        let layout = EditorLayout {
            cell_width: 10.0,
            last_viewport_bounds: Some(Bounds::new(
                point(px(0.), px(0.)),
                size(px(500.), px(100.)),
            )),
            ..EditorLayout::default()
        };
        let narrow = layout.viewport_column_capacity(10_000);
        assert_eq!(narrow + 1, layout.viewport_column_capacity(10));
    }

    #[test]
    fn the_ime_candidate_window_stays_inside_the_body_when_scrolled() {
        let viewport = Bounds::new(point(px(100.), px(0.)), size(px(300.), px(100.)));
        let mut workspace = Workspace::from_text(&"a".repeat(100));
        workspace.handle_key(KeyEvent::char('A'));
        let mut layout = EditorLayout {
            cell_width: 10.0,
            last_viewport_bounds: Some(viewport),
            ..EditorLayout::default()
        };
        let body = layout.body_bounds(viewport, 1);
        let candidate_x = |layout: &mut EditorLayout, scroll_left: usize, offset: usize| {
            layout.visible_lines = vec![RenderedLine {
                line_index: 0,
                text_origin: point(layout.text_origin_x(body.left(), scroll_left), px(0.)),
                display: DisplayLine::expand(&"a".repeat(100), 4),
            }];
            let bounds = layout
                .bounds_for_utf16_range(&workspace, offset..offset)
                .unwrap();
            (bounds.left(), bounds.right())
        };

        let (left, _) = candidate_x(&mut layout, 40, 50);
        assert_eq!(left, body.left() + px(TEXT_PADDING_LEFT_PX + 100.0));

        let (left, right) = candidate_x(&mut layout, 40, 0);
        assert_eq!((left, right), (body.left(), body.left() + px(2.0)));

        let (left, right) = candidate_x(&mut layout, 0, 100);
        assert_eq!((left, right), (body.right() - px(2.0), body.right()));
    }

    #[test]
    fn picker_scroll_keeps_the_selection_visible_without_leaving_rows_empty() {
        let mut layout = EditorLayout::default();
        layout.scroll_picker_to(19, 12, 20);
        assert_eq!(layout.picker_scroll_top, 8);
        // 表示範囲内で選択を移しても、スクロールしない。
        layout.scroll_picker_to(10, 12, 20);
        assert_eq!(layout.picker_scroll_top, 8);
        layout.scroll_picker_to(3, 12, 20);
        assert_eq!(layout.picker_scroll_top, 3);

        // 前のピッカーの位置が残っていても、収まる候補は先頭から表示する。
        layout.scroll_picker_to(19, 12, 20);
        layout.scroll_picker_to(1, 12, 2);
        assert_eq!(layout.picker_scroll_top, 0);
    }
}
