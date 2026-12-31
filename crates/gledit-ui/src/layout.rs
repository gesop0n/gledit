use gledit_core::{DisplayLine, Focus, Workspace};
use gpui::{Bounds, Pixels, Point, ShapedLine, point, px};

pub const LINE_HEIGHT_PX: f32 = 22.0;
pub const GUTTER_WIDTH_PX: f32 = 56.0;
pub const TEXT_PADDING_LEFT_PX: f32 = 12.0;
pub const FONT_SIZE_PX: f32 = 14.0;

/// Viewport size assumed until the first frame has been painted.
const DEFAULT_LINE_CAPACITY: usize = 24;

/// Single-source coordinate bridge between logical document lines/bytes and GPUI pixels (ADR-0004).
///
/// Initial implementation assumes no soft wrapping (1 logical line = 1 visual line) and fixed
/// line height, isolating pixel math here so wrapping can be added later without changing core.
/// The logical scroll position lives in `gledit-core`.
#[derive(Default)]
pub struct EditorLayout {
    pub last_viewport_bounds: Option<Bounds<Pixels>>,
    pub visible_lines: Vec<RenderedLine>,
    /// Painted command line, present while in Command mode.
    pub command_line: Option<InputLine>,
    /// 描画したピッカーの検索欄。ピッカーを開いている間だけ値を持つ。
    pub picker_query: Option<InputLine>,
    /// ピッカーで表示している先頭の行。
    pub picker_scroll_top: usize,
    /// Scrolled distance that has not added up to a whole line yet.
    pending_scroll_px: f32,
}

pub struct RenderedLine {
    pub line_index: usize,
    pub text_origin: Point<Pixels>,
    pub shaped: ShapedLine,
    /// Maps byte offsets in the line (with any composition spliced in) to shaped text.
    pub display: DisplayLine,
}

pub struct InputLine {
    pub text_origin: Point<Pixels>,
    pub line_height: Pixels,
    pub shaped: ShapedLine,
    /// 入力した文字列の前に表示するプロンプトのバイト数。
    pub prompt_len: usize,
}

impl EditorLayout {
    pub fn line_height() -> Pixels {
        px(LINE_HEIGHT_PX)
    }

    pub fn text_origin_x(viewport_left: Pixels) -> Pixels {
        viewport_left + px(GUTTER_WIDTH_PX + TEXT_PADDING_LEFT_PX)
    }

    pub fn visible_line_capacity(viewport_height: Pixels) -> usize {
        let h: f32 = viewport_height.into();
        ((h / LINE_HEIGHT_PX).floor() as usize).max(1)
    }

    /// Number of whole lines that fit in the editor area.
    pub fn viewport_line_capacity(&self) -> usize {
        self.last_viewport_bounds
            .map_or(DEFAULT_LINE_CAPACITY, |bounds| {
                Self::visible_line_capacity(bounds.size.height)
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
        self.pending_scroll_px += delta_px;
        let lines = (self.pending_scroll_px / LINE_HEIGHT_PX).trunc();
        self.pending_scroll_px -= lines * LINE_HEIGHT_PX;
        lines as isize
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
        let x = |index: usize| rendered.text_origin.x + rendered.shaped.x_for_index(index);
        Some(candidate_bounds(
            x(start),
            x(end),
            rendered.text_origin.y,
            Self::line_height(),
        ))
    }
}

fn candidate_bounds(x1: Pixels, x2: Pixels, top: Pixels, height: Pixels) -> Bounds<Pixels> {
    Bounds::from_corners(point(x1, top), point(x2.max(x1 + px(2.0)), top + height))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_scroll_deltas_accumulate_into_lines() {
        let mut layout = EditorLayout::default();
        assert_eq!(layout.consume_scroll_px(10.0), 0);
        assert_eq!(layout.consume_scroll_px(10.0), 0);
        assert_eq!(layout.consume_scroll_px(10.0), 1);
        // 8px remain; reversing direction has to cancel them first.
        assert_eq!(layout.consume_scroll_px(-20.0), 0);
        assert_eq!(layout.consume_scroll_px(-10.0), -1);
        assert_eq!(layout.consume_scroll_px(LINE_HEIGHT_PX * 3.0), 3);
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
