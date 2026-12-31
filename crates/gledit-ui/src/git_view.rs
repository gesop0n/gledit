//! Gitの変更一覧と差分の、2ペインの描画（ADR-0016）。

use std::ops::Range;

use gledit_core::{
    DiffLineKind, DiffRow, DiffRowKind, DisplayLine, FileDiff, GitStatusEntry, GitViewState,
    PaneFocus, ThemeColor,
};
use gpui::{
    App, Bounds, ContentMask, Element, ElementId, ElementInputHandler, Entity, GlobalElementId,
    Hsla, LayoutId, PaintQuad, Pixels, Point, ShapedLine, Style, Window, fill, point, px, size,
};

use crate::GleditAppView;
use crate::canvas::{LinePainter, paint_text};
use crate::layout::{DIFF_STRIP_WIDTH_PX, EditorLayout};
use crate::theme::Theme;

const LIST_WIDTH_RATIO: f32 = 0.3;
const LIST_MIN_WIDTH_PX: f32 = 220.0;
const LIST_MAX_WIDTH_PX: f32 = 360.0;
const MIN_HEADER_HEIGHT_PX: f32 = 26.0;
const PADDING_PX: f32 = 8.0;
const DIVIDER_WIDTH_PX: f32 = 1.0;
/// 状態の2文字と、その後の空白。
const BADGE_COLUMNS: usize = 3;
const MIN_NUMBER_DIGITS: u32 = 3;

/// 見出しの高さ。行の高さが大きい場合は、見出しの文字が収まるように広げる。
pub(crate) fn header_height(layout: &EditorLayout) -> f32 {
    (layout.line_height_px + 4.0).max(MIN_HEADER_HEIGHT_PX)
}

/// 前のフレームから引き継ぐ、Gitビューの表示位置。
#[derive(Default)]
pub struct GitViewLayout {
    /// 一覧の先頭に表示している行。
    list_scroll_top: usize,
    /// 一覧を追従させた、選択行と表示行数。どちらかが変わったときだけ追従する。
    followed: Option<(usize, usize)>,
    /// 一覧と差分の境界のx座標。
    pub(crate) divider_x: Pixels,
}

impl GitViewLayout {
    /// 一覧の先頭の行を決める。ホイールで動かした位置は、選択が変わるまで保つ。
    fn scroll_list(&mut self, selected: usize, rows: usize, total: usize) -> usize {
        if self.followed != Some((selected, rows)) {
            let lowest = (selected + 1).saturating_sub(rows);
            self.list_scroll_top = self.list_scroll_top.clamp(lowest, selected);
            self.followed = Some((selected, rows));
        }
        self.list_scroll_top = self.list_scroll_top.min(total.saturating_sub(rows));
        self.list_scroll_top
    }
}

impl GleditAppView {
    /// `x` の位置にあるペインを、カーソルや選択を動かさずにスクロールする（ADR-0006）。
    pub(crate) fn scroll_git_view(&mut self, x: Pixels, lines: isize, columns: isize) {
        if x < self.git_layout.divider_x {
            let top = &mut self.git_layout.list_scroll_top;
            *top = top.saturating_add_signed(lines);
        } else {
            self.workspace.scroll_git_diff_by(lines, columns);
        }
    }

    /// Gitビューを表示している間の、ステータスバーの中央と右端の文言。
    pub(crate) fn git_status_labels(&self) -> Option<(String, String)> {
        let state = self.workspace.git_view()?;
        let selected = state
            .selected
            .and_then(|index| state.entries.get(index).map(|entry| (index, entry)));
        let center = selected.map_or_else(
            || {
                state
                    .repository
                    .map_or_else(String::new, |root| root.display().to_string())
            },
            |(_, entry)| entry.path.display().to_string(),
        );
        let right = if state.focus == PaneFocus::DiffView {
            let rows = diff_rows(&state).len();
            format!("Row {}/{rows}", (state.cursor + 1).min(rows))
        } else {
            let position = selected.map_or(0, |(index, _)| index + 1);
            format!("{position}/{} changes", state.entries.len())
        };
        Some((center, right))
    }
}

pub struct GitViewElement {
    pub view: Entity<GleditAppView>,
}

/// 1フレーム分の描画内容。
#[derive(Default)]
pub struct GitPrepaint {
    quads: Vec<PaintQuad>,
    glyphs: Vec<(Point<Pixels>, ShapedLine)>,
    /// 差分の本文の領域。横スクロールした本文が行番号に重ならないように切り抜く。
    text_area: Bounds<Pixels>,
    text_glyphs: Vec<(Point<Pixels>, ShapedLine)>,
    divider_x: Pixels,
    diff_rows: usize,
    diff_columns: usize,
}

impl Element for GitViewElement {
    type RequestLayoutState = ();
    type PrepaintState = GitPrepaint;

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
        let layout = &self.view.read(cx).layout;
        let body_height = (f32::from(bounds.size.height) - header_height(layout)).max(0.0);
        let list_rows = layout.visible_line_capacity(px(body_height));
        let list_top = self.view.update(cx, |view, _| {
            let state = view.workspace.git_view()?;
            let (selected, total) = (state.selected.unwrap_or(0), state.entries.len());
            Some(view.git_layout.scroll_list(selected, list_rows, total))
        });

        let view = self.view.read(cx);
        let (Some(state), Some(list_top)) = (view.workspace.git_view(), list_top) else {
            return GitPrepaint::default();
        };
        let width: f32 = bounds.size.width.into();
        let list_width = (width * LIST_WIDTH_RATIO)
            .clamp(LIST_MIN_WIDTH_PX, LIST_MAX_WIDTH_PX)
            .min(width);
        let divider_x = bounds.left() + px(list_width);
        let list = Bounds::new(bounds.origin, size(px(list_width), bounds.size.height));
        let diff = Bounds::from_corners(
            point(
                (divider_x + px(DIVIDER_WIDTH_PX)).min(bounds.right()),
                bounds.top(),
            ),
            bounds.bottom_right(),
        );

        let mut painter = Painter {
            layout: &view.layout,
            theme: &view.theme,
            window,
            prepaint: GitPrepaint {
                divider_x,
                diff_rows: list_rows,
                ..GitPrepaint::default()
            },
        };
        painter.fill(list, painter.theme.color(ThemeColor::PanelBackground));
        painter.fill(
            Bounds::new(
                point(divider_x, bounds.top()),
                size(px(DIVIDER_WIDTH_PX), bounds.size.height),
            ),
            painter.theme.color(ThemeColor::PanelBorder),
        );
        painter.list(list, &state, list_top, list_rows);
        painter.diff(diff, &state, list_rows);
        painter.prepaint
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
        // ピッカーを重ねて開くため、本文を描画しない間もIMEの入力先を登録する。
        let focus_handle = self.view.read(cx).focus_handle.clone();
        window.handle_input(
            &focus_handle,
            ElementInputHandler::new(bounds, self.view.clone()),
            cx,
        );

        let line_height = self.view.read(cx).layout.line_height();
        // 差分ペインの背景はルートの要素が塗る。重ねて塗ると、透過する色が濃くなる。
        for quad in prepaint.quads.drain(..) {
            window.paint_quad(quad);
        }
        for (origin, glyphs) in &prepaint.glyphs {
            paint_text(glyphs, *origin, line_height, window, cx);
        }
        let mask = ContentMask {
            bounds: prepaint.text_area,
        };
        window.with_content_mask(Some(mask), |window| {
            for (origin, glyphs) in &prepaint.text_glyphs {
                paint_text(glyphs, *origin, line_height, window, cx);
            }
        });

        let (divider_x, rows, columns) = (
            prepaint.divider_x,
            prepaint.diff_rows,
            prepaint.diff_columns,
        );
        self.view.update(cx, |view, _| {
            view.layout.last_viewport_bounds = Some(bounds);
            view.layout.visible_lines.clear();
            view.layout.command_line = None;
            view.layout.picker_query = None;
            view.git_layout.divider_x = divider_x;
            view.workspace.set_git_viewport(rows, columns);
        });
    }
}

struct Painter<'a> {
    layout: &'a EditorLayout,
    theme: &'a Theme,
    window: &'a mut Window,
    prepaint: GitPrepaint,
}

impl Painter<'_> {
    fn fill(&mut self, bounds: Bounds<Pixels>, color: gpui::Rgba) {
        self.prepaint.quads.push(fill(bounds, color));
    }

    fn line_painter(&self, body: Bounds<Pixels>, columns: Range<usize>) -> LinePainter<'_> {
        LinePainter {
            layout: self.layout,
            theme: self.theme,
            body,
            columns,
        }
    }

    /// `width` に収まる表示列数。
    fn columns_in(&self, width: Pixels) -> usize {
        (f32::from(width).max(0.0) / self.layout.cell_width).floor() as usize
    }

    /// `origin` から右端 `right` までに収まる分の文字を置く。
    fn text(&mut self, text: &str, origin: Point<Pixels>, right: Pixels, color: Hsla) {
        let columns = self.columns_in(right - origin.x);
        let display = DisplayLine::expand(&printable(text), 4);
        let mut glyphs = Vec::new();
        self.line_painter(Bounds::default(), 0..columns)
            .push_glyphs(&display, origin, |_| color, &mut glyphs, self.window);
        self.prepaint.glyphs.append(&mut glyphs);
    }

    /// ペインの見出し。`trailing` は右端にそろえる。
    fn header(
        &mut self,
        pane: Bounds<Pixels>,
        focused: bool,
        title: impl FnOnce(usize) -> String,
        trailing: &[(String, Hsla)],
    ) {
        let height = px(header_height(self.layout));
        let background = self.theme.color(if focused {
            ThemeColor::SelectedRow
        } else {
            ThemeColor::StatusBackground
        });
        self.fill(
            Bounds::new(pane.origin, size(pane.size.width, height)),
            background,
        );
        let y = pane.top() + (height - self.layout.line_height()) / 2.0;
        let mut right = pane.right() - px(PADDING_PX);
        for (text, color) in trailing.iter().rev() {
            let x = right - self.layout.column_x(text.chars().count());
            self.text(text, point(x, y), pane.right(), *color);
            right = x - self.layout.column_x(1);
        }
        let left = pane.left() + px(PADDING_PX);
        let color = Hsla::from(self.theme.color(if focused {
            ThemeColor::Text
        } else {
            ThemeColor::GutterForeground
        }));
        let title = title(self.columns_in(right - left));
        self.text(&title, point(left, y), right, color);
    }

    fn list(&mut self, pane: Bounds<Pixels>, state: &GitViewState, top: usize, rows: usize) {
        let focused = state.focus == PaneFocus::GitChanges;
        let muted = Hsla::from(self.theme.color(ThemeColor::GutterForeground));
        let loading = if state.loading { "Loading…" } else { "" };
        let title = format!("Changes ({})", state.entries.len());
        self.header(pane, focused, |_| title, &[(loading.to_string(), muted)]);

        let left = pane.left() + px(PADDING_PX);
        let right = pane.right() - px(PADDING_PX);
        let body_top = pane.top() + px(header_height(self.layout));
        if state.entries.is_empty() && !state.loading && state.error.is_none() {
            self.text("No changes", point(left, body_top), right, muted);
        }
        // 下端で一部だけ見える行も描画する。
        let visible = state.entries.iter().enumerate().skip(top).take(rows + 1);
        for (row, (index, entry)) in visible.enumerate() {
            let y = body_top + self.layout.line_height() * row;
            if state.selected == Some(index) {
                let color = self.theme.color(if focused {
                    ThemeColor::SelectedRow
                } else {
                    ThemeColor::InactiveSelectedRow
                });
                self.fill(
                    Bounds::new(
                        point(pane.left(), y),
                        size(pane.size.width, self.layout.line_height()),
                    ),
                    color,
                );
            }
            self.entry(entry, point(left, y), right);
        }
    }

    fn entry(&mut self, entry: &GitStatusEntry, origin: Point<Pixels>, right: Pixels) {
        let badge = format!("{}{}", entry.index, entry.worktree);
        let color = Hsla::from(self.theme.git_status_color(entry));
        self.text(&badge, origin, right, color);
        let x = origin.x + self.layout.column_x(BADGE_COLUMNS);
        let path = fit_path(&entry.path.to_string_lossy(), self.columns_in(right - x));
        let color = Hsla::from(self.theme.color(ThemeColor::Text));
        self.text(&path, point(x, origin.y), right, color);
    }

    fn diff(&mut self, pane: Bounds<Pixels>, state: &GitViewState, rows: usize) {
        let focused = state.focus == PaneFocus::DiffView;
        let entry = state.selected.and_then(|index| state.entries.get(index));
        let diff = diff_rows(state);
        let trailing = if diff.is_empty() {
            Vec::new()
        } else {
            let count = |kind| diff.iter().filter(|row| row.kind == kind).count();
            vec![
                (
                    format!("+{}", count(DiffRowKind::Added)),
                    Hsla::from(self.theme.diff_marker(DiffLineKind::Added)),
                ),
                (
                    format!("-{}", count(DiffRowKind::Removed)),
                    Hsla::from(self.theme.diff_marker(DiffLineKind::DeletedBelow)),
                ),
            ]
        };
        let title = |columns: usize| {
            entry.map_or_else(String::new, |entry| {
                let path = entry.path.to_string_lossy();
                let title = match &entry.orig_path {
                    Some(orig) => format!("{} → {path}", orig.to_string_lossy()),
                    None => path.into_owned(),
                };
                fit_path(&title, columns)
            })
        };
        self.header(pane, focused, title, &trailing);

        let body_top = pane.top() + px(header_height(self.layout));
        if let Some(message) = placeholder(state) {
            let origin = point(pane.left() + px(PADDING_PX * 2.0), body_top + px(4.0));
            let color = Hsla::from(self.theme.color(ThemeColor::GutterForeground));
            self.text(&message, origin, pane.right(), color);
        }

        let largest = diff
            .iter()
            .filter_map(|row| row.old_line.max(row.new_line))
            .max()
            .unwrap_or(1);
        let digits = (largest.max(1).ilog10() + 1).max(MIN_NUMBER_DIGITS) as usize;
        let cell = |columns: usize| self.layout.column_x(columns);
        let columns = Gutter {
            old_right: pane.left() + px(DIFF_STRIP_WIDTH_PX + PADDING_PX) + cell(digits),
            new_right: pane.left() + px(DIFF_STRIP_WIDTH_PX + PADDING_PX) + cell(digits * 2 + 1),
            sign: pane.left() + px(DIFF_STRIP_WIDTH_PX + PADDING_PX) + cell(digits * 2 + 2),
            text: pane.left() + px(DIFF_STRIP_WIDTH_PX + PADDING_PX) + cell(digits * 2 + 4),
        };
        let text_area = Bounds::from_corners(
            point(columns.text.min(pane.right()), body_top),
            pane.bottom_right(),
        );
        self.prepaint.text_area = text_area;
        self.prepaint.diff_columns = self.columns_in(text_area.size.width);

        let visible = diff
            .iter()
            .enumerate()
            .skip(state.scroll_top)
            .take(rows + 1);
        for (row, (index, line)) in visible.enumerate() {
            let y = body_top + self.layout.line_height() * row;
            let cursor = (index == state.cursor).then_some(focused);
            self.diff_row(pane, state, line, y, &columns, cursor);
        }
    }

    /// 差分の1行。`cursor` はカーソル行の場合に、差分ビューのフォーカスの有無を持つ。
    fn diff_row(
        &mut self,
        pane: Bounds<Pixels>,
        state: &GitViewState,
        line: &DiffRow,
        y: Pixels,
        gutter: &Gutter,
        cursor: Option<bool>,
    ) {
        let line_height = self.layout.line_height();
        let row = Bounds::new(point(pane.left(), y), size(pane.size.width, line_height));
        if let Some(color) = self.theme.diff_row_background(line.kind) {
            self.fill(row, color);
        }
        let (sign, marker) = match line.kind {
            DiffRowKind::Added => ("+", Some(DiffLineKind::Added)),
            DiffRowKind::Removed => ("-", Some(DiffLineKind::DeletedBelow)),
            DiffRowKind::Context | DiffRowKind::HunkHeader | DiffRowKind::NoNewline => ("", None),
        };
        if let Some(marker) = marker {
            let color = self.theme.diff_marker(marker);
            self.fill(
                Bounds::new(row.origin, size(px(DIFF_STRIP_WIDTH_PX), line_height)),
                color,
            );
            self.text(sign, point(gutter.sign, y), pane.right(), Hsla::from(color));
        }
        if let Some(focused) = cursor {
            self.fill(row, self.theme.diff_cursor_color(focused));
        }

        let number_color = Hsla::from(self.theme.color(if cursor.is_some() {
            ThemeColor::ActiveLineNumber
        } else {
            ThemeColor::GutterForeground
        }));
        for (number, right) in [
            (line.old_line, gutter.old_right),
            (line.new_line, gutter.new_right),
        ] {
            if let Some(number) = number {
                let number = number.to_string();
                let x = right - self.layout.column_x(number.len());
                self.text(&number, point(x, y), pane.right(), number_color);
            }
        }

        // 見出しと改行の注記は、横にスクロールしても読めるように固定する。
        let (scroll_left, color) = match line.kind {
            DiffRowKind::HunkHeader => (0, ThemeColor::DiffHunkHeader),
            DiffRowKind::NoNewline => (0, ThemeColor::GutterForeground),
            DiffRowKind::Context | DiffRowKind::Added | DiffRowKind::Removed => {
                (state.scroll_left, ThemeColor::Text)
            }
        };
        let area = self.prepaint.text_area;
        let origin = point(gutter.text - self.layout.column_x(scroll_left), y);
        let display = DisplayLine::expand(&line.text, state.tab_width);
        let columns = scroll_left..scroll_left + self.prepaint.diff_columns + 1;
        let color = Hsla::from(self.theme.color(color));
        let mut glyphs = Vec::new();
        self.line_painter(area, columns).push_glyphs(
            &display,
            origin,
            |_| color,
            &mut glyphs,
            self.window,
        );
        self.prepaint.text_glyphs.append(&mut glyphs);
    }
}

/// 差分の行で、行番号・記号・本文を置くx座標。
struct Gutter {
    old_right: Pixels,
    new_right: Pixels,
    sign: Pixels,
    text: Pixels,
}

fn diff_rows<'a>(state: &GitViewState<'a>) -> &'a [DiffRow] {
    match state.diff {
        Some(Ok(diff)) => diff.rows(),
        Some(Err(_)) | None => &[],
    }
}

/// 差分の行を表示できない場合の説明。
fn placeholder(state: &GitViewState) -> Option<String> {
    if let Some(error) = state.error {
        return Some(error.to_string());
    }
    state.selected?;
    let message = match state.diff {
        None => "Loading…",
        Some(Err(message)) => message,
        Some(Ok(FileDiff::Binary)) => "Binary file; diff is not shown",
        Some(Ok(FileDiff::TooLarge)) => "Diff is too large to show",
        Some(Ok(FileDiff::Empty)) => "No content changes",
        Some(Ok(FileDiff::Text(_))) => return None,
    };
    Some(message.to_string())
}

/// ファイル名に含まれうる改行などの制御文字は、整形できないため置き換える。
fn printable(text: &str) -> String {
    text.replace(|ch: char| ch.is_control() && ch != '\t', "\u{fffd}")
}

/// 表示列に収まらないパスは、ファイル名が残るように前を省略する。
fn fit_path(path: &str, columns: usize) -> String {
    let display = DisplayLine::expand(&printable(path), 1);
    if display.width() <= columns {
        return display.text().to_string();
    }
    let cut = display.width() - columns.saturating_sub(1);
    let start = display
        .cells()
        .iter()
        .find(|cell| cell.column >= cut)
        .map_or(display.text().len(), |cell| cell.range.start);
    format!("…{}", &display.text()[start..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_path_keeps_its_end_within_the_columns() {
        assert_eq!(fit_path("src/main.rs", 20), "src/main.rs");
        assert_eq!(fit_path("crates/core/src/main.rs", 10), "…c/main.rs");
        // 全角の文字は、途中で分けずに省略する。
        assert_eq!(fit_path("日本語/ファイル.txt", 10), "…イル.txt");
        assert_eq!(fit_path("a\nb", 5), "a\u{fffd}b");
    }

    #[test]
    fn the_list_follows_the_selection_only_when_it_moves() {
        let mut layout = GitViewLayout::default();
        assert_eq!(layout.scroll_list(9, 5, 20), 5);
        // ホイールで動かした位置は保つ。
        layout.list_scroll_top = 12;
        assert_eq!(layout.scroll_list(9, 5, 20), 12);
        assert_eq!(layout.scroll_list(8, 5, 20), 8);
        layout.list_scroll_top = 99;
        assert_eq!(layout.scroll_list(8, 5, 20), 15);
        assert_eq!(layout.scroll_list(0, 5, 1), 0);
    }
}
