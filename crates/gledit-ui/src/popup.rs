//! 本文に重ねる読み取り専用ポップアップの配置と描画（ADR-0032）。

use gledit_core::{ByteOffset, DisplayLine, ReadOnlyPopup, ThemeColor};
use gpui::{
    App, BorderStyle, Bounds, ContentMask, Hsla, PaintQuad, Pixels, Point, ShapedLine, Size,
    Window, point, px, quad, size,
};

use crate::GleditAppView;
use crate::canvas::{LinePainter, paint_text};
use crate::pane_layout::below_tab_bar;

const PADDING_X_PX: f32 = 8.0;
const PADDING_Y_PX: f32 = 4.0;
const BORDER_PX: f32 = 1.0;
const CORNER_RADIUS_PX: f32 = 6.0;
const INSET_X_PX: f32 = BORDER_PX + PADDING_X_PX;
const INSET_Y_PX: f32 = BORDER_PX + PADDING_Y_PX;
/// ウィンドウの左右の端との余白。
const WINDOW_MARGIN_PX: f32 = 8.0;

/// 大きさ `popup` のポップアップを `area` の中に置く。`anchor` の直下を既定にし、下に収まらなければ
/// 直上に置く。どちらにも収まらなければ広い側へ寄せる。左端は `anchor` にそろえ、`area` の右端を
/// 越える分は左へずらす。`area` より大きい幅と高さは、`area` の大きさにする。
fn place_popup(
    anchor: Bounds<Pixels>,
    popup: Size<Pixels>,
    area: Bounds<Pixels>,
) -> Bounds<Pixels> {
    let width = popup.width.min(area.size.width);
    let height = popup.height.min(area.size.height);
    let below = area.bottom() - anchor.bottom();
    let above = anchor.top() - area.top();
    let places_below = height <= below || (height > above && below >= above);
    let top = if places_below {
        anchor.bottom()
    } else {
        anchor.top() - height
    };
    Bounds::new(
        point(
            anchor.left().min(area.right() - width).max(area.left()),
            top.min(area.bottom() - height).max(area.top()),
        ),
        size(width, height),
    )
}

/// `area` に、枠と余白を除いて収まる `(表示列数, 行数)`。狭くても、どちらも1以上にする。行数は
/// [`ReadOnlyPopup::MAX_LINES`] までにする（ADR-0032）。
fn capacity(area: Size<Pixels>, cell_width: f32, line_height: Pixels) -> (usize, usize) {
    let fits = |length: Pixels, inset: f32, unit: f32| {
        // 除算の誤差で、ちょうど収まる数が1少なくならないようにする。
        (((f32::from(length) - inset * 2.0) / unit + 0.001) as usize).max(1)
    };
    (
        fits(area.width, INSET_X_PX, cell_width),
        fits(area.height, INSET_Y_PX, f32::from(line_height)).min(ReadOnlyPopup::MAX_LINES),
    )
}

/// 表示する行と、最終行が省略した行数の案内かどうか。`columns` 表示列を超える行は折り返し直し、
/// `rows` 行（1以上）に収まらない場合は、収まらない行の数を最終行で案内する。`truncated_lines` が
/// 0でなければ、`lines` の最終行は [`ReadOnlyPopup::omission_note`] の案内で、その数も合わせる。
fn fit_rows(
    lines: &[String],
    truncated_lines: usize,
    columns: usize,
    rows: usize,
) -> (Vec<String>, bool) {
    let content = &lines[..lines.len() - usize::from(truncated_lines > 0)];
    let mut fitted = Vec::new();
    for line in content {
        // タブはコアで空白に展開している。
        let display = DisplayLine::expand(line, 1);
        fitted.extend(display.wrap(columns).into_iter().map(str::to_string));
    }
    if truncated_lines == 0 && fitted.len() <= rows {
        return (fitted, false);
    }
    let shown = fitted.len().min(rows - 1);
    let hidden = truncated_lines + fitted.len() - shown;
    fitted.truncate(shown);
    fitted.push(omission_note(hidden, columns));
    (fitted, true)
}

/// `columns` 表示列に収まる、省略した行数の案内。
fn omission_note(hidden: usize, columns: usize) -> String {
    [ReadOnlyPopup::omission_note(hidden), format!("… +{hidden}")]
        .into_iter()
        .find(|note| DisplayLine::expand(note, 1).width() <= columns)
        .unwrap_or_else(|| "…".to_string())
}

/// 1フレーム分のポップアップの描画内容。
pub(crate) struct PopupPrepaint {
    frame: PaintQuad,
    /// 枠の内側。はみ出す文字を切り抜く。
    inner: Bounds<Pixels>,
    glyphs: Vec<(Point<Pixels>, ShapedLine)>,
}

impl PopupPrepaint {
    pub(crate) fn paint(
        self,
        line_height: Pixels,
        window: &mut Window,
        cx: &mut App,
    ) -> Bounds<Pixels> {
        let bounds = self.frame.bounds;
        window.paint_quad(self.frame);
        window.with_content_mask(Some(ContentMask { bounds: self.inner }), |window| {
            for (origin, glyphs) in &self.glyphs {
                paint_text(glyphs, *origin, line_height, window, cx);
            }
        });
        bounds
    }
}

impl GleditAppView {
    /// 表示中のポップアップを、指す位置に合わせて配置する。`body` はアクティブペインの本文、
    /// `editor` は全ペインを置く領域。
    pub(crate) fn prepaint_popup(
        &self,
        body: Bounds<Pixels>,
        editor: Bounds<Pixels>,
        window: &Window,
    ) -> Option<PopupPrepaint> {
        let popup = self.workspace.popup()?;
        let (layout, theme) = (&self.layout, &self.theme);
        let line_height = layout.line_height();
        // 狭いペインで潰れないように、横はウィンドウ全体を使う。
        let top = below_tab_bar(editor, self.shows_tab_bar(self.workspace.active_pane())).top();
        let margin = px(WINDOW_MARGIN_PX);
        let area = Bounds::from_corners(
            point(margin, top),
            point(window.viewport_size().width - margin, editor.bottom()),
        );
        let (columns, rows) = capacity(area.size, layout.cell_width, line_height);
        let (rows, has_note) = fit_rows(&popup.lines, popup.truncated_lines, columns, rows);
        let lines: Vec<DisplayLine> = rows
            .iter()
            .map(|line| DisplayLine::expand(line, 1))
            .collect();
        let width = lines.iter().map(DisplayLine::width).max().unwrap_or(0);
        let inset = point(px(INSET_X_PX), px(INSET_Y_PX));
        let wanted = size(
            layout.column_x(width) + inset.x * 2.0,
            line_height * lines.len() + inset.y * 2.0,
        );
        let bounds = place_popup(self.cell_in_body(popup.anchor, body), wanted, area);

        let painter = LinePainter {
            layout,
            theme,
            body: bounds,
            columns: 0..usize::MAX,
        };
        let mut glyphs = Vec::new();
        for (row, line) in lines.iter().enumerate() {
            let color = if has_note && row + 1 == lines.len() {
                ThemeColor::GutterForeground
            } else {
                ThemeColor::Text
            };
            let color = Hsla::from(theme.color(color));
            let origin = point(
                bounds.left() + inset.x,
                bounds.top() + inset.y + line_height * row,
            );
            painter.push_glyphs(line, origin, |_| color, &mut glyphs, window);
        }

        let border = point(px(BORDER_PX), px(BORDER_PX));
        Some(PopupPrepaint {
            frame: quad(
                bounds,
                px(CORNER_RADIUS_PX),
                theme.color(ThemeColor::PanelBackground),
                px(BORDER_PX),
                theme.color(ThemeColor::PanelBorder),
                BorderStyle::default(),
            ),
            inner: Bounds::from_corners(bounds.origin + border, bounds.bottom_right() - border),
            glyphs,
        })
    }

    /// 表示中の文書の位置 `at` を、アクティブペインの本文 `body` に描くセル。ホイールで表示範囲の
    /// 外へ出た位置は、本文の近い側の端にあるとみなす。
    fn cell_in_body(&self, at: ByteOffset, body: Bounds<Pixels>) -> Bounds<Pixels> {
        let (layout, view) = (&self.layout, self.workspace.view());
        let buffer = self.workspace.document().buffer();
        let column = buffer.byte_to_display_column(at, self.workspace.tab_width());
        let (width, height) = (px(layout.cell_width), layout.line_height());
        let x = layout.text_origin_x(body.left(), view.scroll_left_column().0)
            + layout.column_x(column.0);
        let row = buffer.byte_to_point(at).line as f32 - view.scroll_top_line() as f32;
        let y = body.top() + height * row;
        Bounds::new(
            point(
                x.min(body.right() - width).max(body.left()),
                y.min(body.bottom() - height).max(body.top()),
            ),
            size(width, height),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(left: f32, top: f32, width: f32, height: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(left), px(top)), size(px(width), px(height)))
    }

    /// 左端が8、上端が24、右端が792、下端が574の領域で、`(x, y)` のセルを指して配置する。
    fn place(x: f32, y: f32, width: f32, height: f32) -> Bounds<Pixels> {
        place_popup(
            rect(x, y, 8.0, 20.0),
            size(px(width), px(height)),
            rect(8.0, 24.0, 784.0, 550.0),
        )
    }

    fn lines(lines: &[&str]) -> Vec<String> {
        lines.iter().map(|line| line.to_string()).collect()
    }

    #[test]
    fn capacity_counts_the_cells_inside_the_border_and_padding() {
        let capacity = |width, height| capacity(size(px(width), px(height)), 8.0, px(20.0));
        // 72列16行がちょうど収まる大きさと、1px足りない大きさ。
        assert_eq!(capacity(594.0, 330.0), (72, 16));
        assert_eq!(capacity(593.0, 329.0), (71, 15));
        assert_eq!(capacity(10.0, -5.0), (1, 1));
    }

    #[test]
    fn rows_that_fit_are_shown_as_they_are() {
        let source = lines(&["func helper()", "", "helper does nothing."]);
        assert_eq!(fit_rows(&source, 0, 20, 3), (source.clone(), false));
        // コアが省略した内容も、収まれば案内の行を保つ。
        let truncated = lines(&["a", "b", "… (5 more lines)"]);
        assert_eq!(fit_rows(&truncated, 5, 20, 3), (truncated.clone(), true));
    }

    #[test]
    fn wide_rows_are_wrapped_again_without_splitting_graphemes() {
        let source = lines(&["abcdefg", "ああああ", ""]);
        assert_eq!(
            fit_rows(&source, 0, 5, 16),
            (lines(&["abcde", "fg", "ああ", "ああ", ""]), false)
        );
    }

    #[test]
    fn rows_that_do_not_fit_are_counted_in_the_last_row() {
        let source = lines(&["1", "2", "3", "4", "5"]);
        assert_eq!(
            fit_rows(&source, 0, 20, 3),
            (lines(&["1", "2", "… (3 more lines)"]), true)
        );
        // 折り返して増えた行も数える。
        assert_eq!(
            fit_rows(&lines(&[&"a".repeat(60)]), 0, 20, 2),
            (lines(&[&"a".repeat(20), "… (2 more lines)"]), true)
        );
        // コアが省略した行の数も合わせる。
        let truncated = lines(&["1", "2", "3", "… (5 more lines)"]);
        assert_eq!(
            fit_rows(&truncated, 5, 20, 2),
            (lines(&["1", "… (7 more lines)"]), true)
        );
    }

    #[test]
    fn rows_wrapped_again_stay_within_the_line_limit_in_a_tall_area() {
        // 55列で折り返すと、72列の9行は18行になる。高さには31行が収まる。
        let (columns, rows) = capacity(size(px(464.0), px(640.0)), 8.0, px(20.0));
        let (fitted, has_note) = fit_rows(&vec!["a".repeat(72); 9], 0, columns, rows);
        assert!(has_note);
        assert_eq!(fitted.len(), 16);
        assert_eq!(fitted[15], "… (3 more lines)");
    }

    #[test]
    fn the_note_is_shortened_to_stay_within_a_single_narrow_row() {
        let source = lines(&["1", "2", "3"]);
        assert_eq!(
            fit_rows(&source, 0, 20, 1),
            (lines(&["… (3 more lines)"]), true)
        );
        assert_eq!(fit_rows(&source, 0, 8, 1), (lines(&["… +3"]), true));
        assert_eq!(fit_rows(&source, 0, 3, 1), (lines(&["…"]), true));
    }

    #[test]
    fn a_popup_goes_right_below_the_anchor_aligned_to_its_left_edge() {
        assert_eq!(
            place(100.0, 200.0, 300.0, 120.0),
            rect(100.0, 220.0, 300.0, 120.0)
        );
        // 下にちょうど収まる。
        assert_eq!(
            place(100.0, 434.0, 300.0, 120.0),
            rect(100.0, 454.0, 300.0, 120.0)
        );
    }

    #[test]
    fn a_popup_that_does_not_fit_below_flips_above_the_anchor() {
        assert_eq!(
            place(100.0, 500.0, 300.0, 120.0),
            rect(100.0, 380.0, 300.0, 120.0)
        );
    }

    #[test]
    fn a_popup_that_fits_neither_side_leans_to_the_wider_side_inside_the_area() {
        // 下の方が広い。
        assert_eq!(
            place(100.0, 200.0, 300.0, 400.0),
            rect(100.0, 174.0, 300.0, 400.0)
        );
        // 上の方が広い。
        assert_eq!(
            place(100.0, 380.0, 300.0, 400.0),
            rect(100.0, 24.0, 300.0, 400.0)
        );
        // 領域より高い場合は、領域の高さにする。
        assert_eq!(
            place(100.0, 200.0, 300.0, 900.0),
            rect(100.0, 24.0, 300.0, 550.0)
        );
    }

    #[test]
    fn a_popup_is_shifted_instead_of_narrowed_at_the_sides_of_the_window() {
        // 右端や、右側の狭いペインにある位置でも、幅を保って左へずらす。
        assert_eq!(
            place(760.0, 200.0, 300.0, 120.0),
            rect(492.0, 220.0, 300.0, 120.0)
        );
        assert_eq!(
            place(0.0, 200.0, 300.0, 120.0),
            rect(8.0, 220.0, 300.0, 120.0)
        );
        // 領域より広い場合は、領域の幅にする。
        assert_eq!(
            place(400.0, 200.0, 900.0, 120.0),
            rect(8.0, 220.0, 784.0, 120.0)
        );
    }
}
