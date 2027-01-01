//! 本文に重ねる補完の候補一覧の配置と描画（ADR-0057）。
//!
//! 本文のフォーカスは移さない。IMEの変換を始める時点で閉じるため、閉じるときはフェードアウトせず、
//! すぐに消す。

use gledit_core::{CompletionRow, DisplayLine, ThemeColor, fit_end};
use gpui::{Bounds, Hsla, Pixels, Rgba, Window, fill, point, px, size};

use crate::GleditAppView;
use crate::canvas::LinePainter;
use crate::popup::{
    INSET_X_PX, INSET_Y_PX, PopupPrepaint, muted_text_color_on, place_popup, popup_area,
    popup_inner, popup_surface,
};
use crate::scroll_thumb::{ShownLines, thumb_bounds};
use crate::theme::{Theme, tokens};

const MAX_ROWS: usize = 10;
/// 列の間の表示列数。
const GAP_COLUMNS: usize = 2;
/// 詳細の列の幅の上限。
const DETAIL_COLUMNS: usize = 40;

/// 種別名、表示名、詳細の列の表示列数。表示しない列は0になる。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Columns {
    kind: usize,
    label: usize,
    detail: usize,
}

impl Columns {
    /// 3つの列を `room` 表示列に収める。詳細を狭くし、次に種別名の列をなくし、最後に表示名を
    /// 狭くする。
    fn fit(kind: usize, label: usize, detail: usize, room: usize) -> Self {
        if kind > 0 && kind + GAP_COLUMNS + label > room {
            return Self::fit(0, label, 0, room);
        }
        let columns = Self {
            kind,
            label: 0,
            detail: 0,
        };
        let room = room.saturating_sub(columns.label_column()).max(1);
        let label = label.min(room).max(1);
        let detail = detail
            .min(DETAIL_COLUMNS)
            .min(room.saturating_sub(label + GAP_COLUMNS));
        Self {
            label,
            detail,
            ..columns
        }
    }

    fn label_column(self) -> usize {
        if self.kind == 0 {
            0
        } else {
            self.kind + GAP_COLUMNS
        }
    }

    fn detail_column(self) -> usize {
        self.label_column() + self.label + GAP_COLUMNS
    }

    fn total(self) -> usize {
        if self.detail == 0 {
            self.label_column() + self.label
        } else {
            self.detail_column() + self.detail
        }
    }
}

/// 表示する先頭の候補。前の先頭 `previous` から、選択している候補が入る分だけ動かす。
fn scroll_top(previous: usize, selected: usize, rows: usize, count: usize) -> usize {
    previous
        .clamp((selected + 1).saturating_sub(rows), selected)
        .min(count.saturating_sub(rows))
}

/// 行の背景の色。
fn row_surface(theme: &Theme, selected: bool) -> Rgba {
    let surface = popup_surface(theme);
    if selected {
        surface.blend(theme.color(ThemeColor::SelectedRow))
    } else {
        surface
    }
}

impl GleditAppView {
    /// 補完の候補一覧を、カーソルの位置に合わせて配置する。`body` はアクティブペインの本文、
    /// `below_headers` はペインの上部の帯より下の領域。
    pub(crate) fn prepaint_completion(
        &self,
        body: Bounds<Pixels>,
        below_headers: Bounds<Pixels>,
        window: &Window,
    ) -> Option<PopupPrepaint> {
        let Some(menu) = self.workspace.completion_menu() else {
            self.layout.completion_top.set(0);
            return None;
        };
        let (layout, theme) = (&self.layout, &self.theme);
        let line_height = layout.line_height();
        let area = popup_area(below_headers, window);
        let anchor = self.cell_in_body(menu.anchor(), body);

        // カーソルの行を隠さないように、上下の広い側に収まる行数にする。
        let room = (area.bottom() - anchor.bottom()).max(anchor.top() - area.top());
        let fitting = (f32::from(room) - INSET_Y_PX * 2.0) / f32::from(line_height);
        let count = menu.row_count();
        let rows = count.min(MAX_ROWS).min((fitting as usize).max(1));
        let room_columns = (f32::from(area.size.width) - INSET_X_PX * 2.0) / layout.cell_width;
        let columns = Columns::fit(
            menu.kind_columns(),
            menu.label_columns(),
            menu.detail_columns(),
            room_columns as usize,
        );
        let wanted = size(
            layout.column_x(columns.total()) + px(INSET_X_PX * 2.0),
            line_height * rows + px(INSET_Y_PX * 2.0),
        );
        let bounds = place_popup(anchor, wanted, area);
        let inner = popup_inner(bounds);

        let top = scroll_top(layout.completion_top.get(), menu.selected(), rows, count);
        layout.completion_top.set(top);
        let painter = LinePainter {
            layout,
            theme,
            body: bounds,
            columns: 0..usize::MAX,
        };
        let mut fills = Vec::new();
        let mut glyphs = Vec::new();
        for (line, index) in (top..top + rows).enumerate() {
            let y = bounds.top() + px(INSET_Y_PX) + line_height * line;
            let selected = index == menu.selected();
            if selected {
                let row = Bounds::new(point(inner.left(), y), size(inner.size.width, line_height));
                fills.push(fill(row, theme.color(ThemeColor::SelectedRow)));
                let accent = size(px(tokens::ACCENT_WIDTH_PX), line_height);
                fills.push(fill(
                    Bounds::new(row.origin, accent),
                    theme.color(ThemeColor::PaneAccent),
                ));
            }
            let muted = muted_text_color_on(theme, row_surface(theme, selected));
            let CompletionRow {
                kind,
                label,
                detail,
            } = menu.row(index);
            let mut text = |text: &str, column: usize, width: usize, color: Rgba| {
                let origin = point(bounds.left() + px(INSET_X_PX) + layout.column_x(column), y);
                let display = DisplayLine::expand(&fit_end(text, width), 1);
                painter.push_glyphs(&display, origin, |_| Hsla::from(color), &mut glyphs, window);
            };
            if columns.kind > 0 {
                text(kind, 0, columns.kind, muted);
            }
            text(
                label,
                columns.label_column(),
                columns.label,
                theme.color(ThemeColor::Text),
            );
            if let Some(detail) = detail
                && columns.detail > 0
            {
                text(detail, columns.detail_column(), columns.detail, muted);
            }
        }
        let shown = ShownLines {
            top,
            visible: rows,
            total: count,
        };
        // 角丸からはみ出さないように、行のある高さだけに置く。
        let track = Bounds::from_corners(
            point(inner.left(), bounds.top() + px(INSET_Y_PX)),
            point(inner.right(), bounds.bottom() - px(INSET_Y_PX)),
        );
        if let Some(thumb) = thumb_bounds(shown, track) {
            fills.push(
                fill(thumb, theme.color(ThemeColor::ScrollbarThumb))
                    .corner_radii(px(tokens::SCROLL_THUMB_WIDTH_PX / 2.0)),
            );
        }
        Some(PopupPrepaint::framed(theme, bounds, fills, glyphs))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use gledit_core::{ThemeConfig, ThemePreset};

    use super::*;
    use crate::contrast::{MIN_CONTRAST, contrast};

    #[test]
    fn the_label_is_shortened_only_after_the_detail_and_kind_columns_are_gone() {
        let fit = |room| {
            let columns = Columns::fit(7, 10, 60, room);
            (columns.kind, columns.label, columns.detail)
        };

        assert_eq!(fit(100), (7, 10, 40));
        assert_eq!(fit(31), (7, 10, 10));
        assert_eq!(fit(19), (7, 10, 0));
        assert_eq!(fit(18), (0, 10, 0));
        assert_eq!(fit(8), (0, 8, 0));
        assert_eq!(fit(0), (0, 1, 0));
        // 種別がない場合は、列の間隔を空けない。
        assert_eq!(Columns::fit(0, 10, 0, 30).total(), 10);
    }

    #[test]
    fn the_list_scrolls_only_as_far_as_the_selection_needs() {
        // 10件を3行で表示する。
        assert_eq!(scroll_top(0, 2, 3, 10), 0);
        assert_eq!(scroll_top(0, 3, 3, 10), 1);
        assert_eq!(scroll_top(4, 5, 3, 10), 4);
        assert_eq!(scroll_top(4, 1, 3, 10), 1);
        // 末尾から先頭へ移ると戻り、絞り込みで減った分は詰める。
        assert_eq!(scroll_top(7, 0, 3, 10), 0);
        assert_eq!(scroll_top(7, 3, 3, 4), 1);
    }

    #[test]
    fn candidates_are_readable_on_plain_and_selected_rows_in_both_presets() {
        for preset in [ThemePreset::CatppuccinMocha, ThemePreset::CatppuccinLatte] {
            let theme = Theme::new(&ThemeConfig {
                preset,
                colors: BTreeMap::new(),
            });
            for selected in [false, true] {
                let surface = row_surface(&theme, selected);
                let texts = [
                    ("label", theme.color(ThemeColor::Text)),
                    ("kind and detail", muted_text_color_on(&theme, surface)),
                ];
                for (name, text) in texts {
                    let ratio = contrast(text, surface);
                    assert!(
                        ratio >= MIN_CONTRAST,
                        "{preset:?} selected={selected} {name}: {ratio}"
                    );
                }
            }
        }
    }
}
