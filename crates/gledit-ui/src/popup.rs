//! 本文に重ねる読み取り専用ポップアップの配置と描画（ADR-0032、ADR-0041）と、閉じた後の
//! フェードアウト（ADR-0040）。

use std::time::{Duration, Instant};

use gledit_core::{
    ByteOffset, DisplayLine, PopupLine, PopupLineKind, ReadOnlyPopup, ThemeColor, fit_end,
};
use gpui::{
    App, BorderStyle, Bounds, BoxShadow, ContentMask, Corners, Font, FontWeight, Hsla,
    Interactivity, PaintQuad, Pixels, Point, Rgba, ShapedLine, SharedString, Size, TextRun, Window,
    ease_out_quint, fill, point, px, quad, size,
};

use crate::GleditAppView;
use crate::canvas::{LinePainter, paint_text};
use crate::pane_layout::below_tab_bar;
use crate::theme::{Theme, tokens};

const PADDING_X_PX: f32 = tokens::SPACE_MD_PX;
const PADDING_Y_PX: f32 = tokens::SPACE_SM_PX;
const BORDER_PX: f32 = tokens::HAIRLINE_PX;
const INSET_X_PX: f32 = BORDER_PX + PADDING_X_PX;
const INSET_Y_PX: f32 = BORDER_PX + PADDING_Y_PX;
/// ウィンドウの左右の端との余白。
const WINDOW_MARGIN_PX: f32 = 8.0;
/// 見出しと注意書きのバッジの間隔と、バッジの左右の余白。
const BADGE_GAP_PX: f32 = tokens::SPACE_MD_PX;
const BADGE_PADDING_X_PX: f32 = tokens::SPACE_MD_PX;
/// バッジの上下で、行の高さより縮める量。
const BADGE_INSET_Y_PX: f32 = 2.0;
/// 注意書きを見出しと同じ行に置くために、文字のほかに見込む表示列数。
const BADGE_EXTRA_COLUMNS: usize = 3;
const FADE_OUT: Duration = Duration::from_millis(150);
/// 本文の大きさの文字が読める明暗差（WCAG 2.x のレベルAA）。
const MIN_CONTRAST: f32 = 4.5;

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

/// 表示する行。`columns` 表示列を超える行は種別を保って折り返し直し、`rows` 行（1以上）に
/// 収まらない場合は、収まらない行の数を最終行で案内する。`truncated_lines` が0でなければ、
/// `lines` の省略の案内が示す行数で、その数も合わせる。
fn fit_rows(
    lines: &[PopupLine],
    truncated_lines: usize,
    columns: usize,
    rows: usize,
) -> Vec<PopupLine> {
    let mut fitted = Vec::new();
    for line in lines
        .iter()
        .filter(|line| line.kind != PopupLineKind::Omission)
    {
        wrap_line(line, columns, &mut fitted);
    }
    if truncated_lines == 0 && fitted.len() <= rows {
        return fitted;
    }
    let shown = fitted.len().min(rows - 1);
    let hidden = truncated_lines + fitted.len() - shown;
    fitted.truncate(shown);
    fitted.push(PopupLine {
        kind: PopupLineKind::Omission,
        text: omission_note(hidden, columns),
        warning: None,
    });
    fitted
}

/// `line` を `columns` 表示列以下に折り返して `fitted` に追加する。注意書きは、末尾の行に並べて
/// 収まらなければ、次の行に分ける。
fn wrap_line(line: &PopupLine, columns: usize, fitted: &mut Vec<PopupLine>) {
    let row = |text: &str, warning| PopupLine {
        kind: line.kind,
        text: text.to_string(),
        warning,
    };
    // タブはコアで空白に展開している。
    let display = DisplayLine::expand(&line.text, 1);
    let mut parts = display.wrap(columns);
    let last = parts.pop().unwrap_or_default();
    fitted.extend(parts.into_iter().map(|part| row(part, None)));
    let Some(warning) = line.warning else {
        return fitted.push(row(last, None));
    };
    let width = |text: &str| DisplayLine::expand(text, 1).width();
    if width(last) + width(warning) + BADGE_EXTRA_COLUMNS <= columns {
        fitted.push(row(last, Some(warning)));
    } else {
        fitted.push(row(last, None));
        fitted.push(row("", Some(warning)));
    }
}

/// `columns` 表示列に収まる、省略した行数の案内。
fn omission_note(hidden: usize, columns: usize) -> String {
    [ReadOnlyPopup::omission_note(hidden), format!("… +{hidden}")]
        .into_iter()
        .find(|note| DisplayLine::expand(note, 1).width() <= columns)
        .unwrap_or_else(|| "…".to_string())
}

/// `width` に収まる注意書き。収まらなければ、末尾の節、その先頭の語、語を省略した形の順に
/// 短くする。どれも収まらなければ「…」にする。`measure` はバッジの文字の幅を返す。
fn fit_badge(warning: &str, width: Pixels, measure: impl Fn(&str) -> Pixels) -> String {
    let clause = warning.rsplit("; ").next().unwrap_or(warning);
    let word = clause.split(' ').next().unwrap_or(clause);
    let truncated = (1..word.chars().count())
        .rev()
        .map(|columns| fit_end(word, columns));
    [warning, clause, word]
        .into_iter()
        .map(str::to_string)
        .chain(truncated)
        .find(|label| measure(label) <= width)
        .unwrap_or_else(|| "…".to_string())
}

/// 配置を終えた1行。
#[derive(Debug, Clone)]
struct SceneRow {
    line: PopupLine,
    /// 行の幅に収まる長さにした注意書き。
    badge: Option<String>,
}

/// 配置を終えたポップアップ。閉じた後のフェードアウトでは、最後に表示した内容を描く。
#[derive(Debug, Clone)]
struct PopupScene {
    bounds: Bounds<Pixels>,
    rows: Vec<SceneRow>,
    /// 配置した時点の、全ペインを置く領域。大きさが変わると、指す位置との関係が崩れる。
    editor: Bounds<Pixels>,
}

/// 閉じたポップアップのフェードアウト（ADR-0040）。表示は即時で、閉じた後だけ描き続ける。
#[derive(Debug, Default)]
pub(crate) struct PopupMotion {
    /// 最後に表示した内容。表示している間と、フェードアウトの間に持つ。
    last: Option<PopupScene>,
    closed_at: Option<Instant>,
}

impl PopupMotion {
    /// 表示中の内容を記録する。フェードアウトしていれば打ち切る。
    fn show(&mut self, scene: PopupScene) {
        self.last = Some(scene);
        self.closed_at = None;
    }

    /// 閉じた後のフレームで描く内容と不透明度。フェードアウトを終えた場合、`animates` が `false`
    /// の場合、全ペインを置く領域の大きさが変わった場合は、内容を捨てて `None` を返す。
    fn fade(
        &mut self,
        now: Instant,
        editor: Bounds<Pixels>,
        animates: impl FnOnce() -> bool,
    ) -> Option<(&PopupScene, f32)> {
        let resized = self.last.as_ref()?.editor.size != editor.size;
        let closed_at = *self.closed_at.get_or_insert(now);
        let progress =
            now.saturating_duration_since(closed_at).as_secs_f32() / FADE_OUT.as_secs_f32();
        if resized || progress >= 1.0 || !animates() {
            self.last = None;
        }
        let opacity = 1.0 - ease_out_quint()(progress);
        self.last.as_ref().map(|scene| (scene, opacity))
    }
}

/// フェードアウトするかどうか。E2Eは、撮影する画像が時刻で変わらないように、常に即時にする。
fn animates() -> bool {
    !cfg!(feature = "e2e") && !reduces_motion()
}

/// macOSの「視差効果を減らす」の指定。
#[cfg(target_os = "macos")]
fn reduces_motion() -> bool {
    objc2_app_kit::NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion()
}

#[cfg(not(target_os = "macos"))]
fn reduces_motion() -> bool {
    false
}

/// 行の文字の色。
pub(crate) fn row_text_color(theme: &Theme, kind: PopupLineKind) -> Rgba {
    match kind {
        PopupLineKind::Header | PopupLineKind::Body => theme.color(ThemeColor::Text),
        PopupLineKind::Removed => removed_text_color(theme),
        PopupLineKind::Note | PopupLineKind::Omission => muted_text_color(theme),
    }
}

/// 削除した行の文字の色。赤の帯の上でも読めるように、削除の色と本文の色を半分ずつ混ぜる。
fn removed_text_color(theme: &Theme) -> Rgba {
    let mut deleted = theme.color(ThemeColor::DiffDeleted);
    deleted.a = 0.5;
    theme.color(ThemeColor::Text).blend(deleted)
}

/// 注記と省略の案内の控えめな文字の色。行番号の色を使い、ポップアップの背景との明暗差が
/// [`MIN_CONTRAST`] に満たなければ、満たすまで本文の色に近づける。
fn muted_text_color(theme: &Theme) -> Rgba {
    const STEPS: u8 = 20;
    let mut surface = theme
        .color(ThemeColor::Background)
        .blend(theme.color(ThemeColor::PopupBackground));
    surface.a = 1.0;
    let text = surface.blend(theme.color(ThemeColor::Text));
    let muted = surface.blend(theme.color(ThemeColor::GutterForeground));
    (0..STEPS)
        .map(|step| {
            let mut toward = text;
            toward.a = f32::from(step) / f32::from(STEPS);
            muted.blend(toward)
        })
        .find(|color| contrast(*color, surface) >= MIN_CONTRAST)
        .unwrap_or(text)
}

/// 不透明な2色の明暗差（WCAG 2.x のコントラスト比）。
fn contrast(a: Rgba, b: Rgba) -> f32 {
    let luminance = |color: Rgba| {
        let linear = |channel: f32| {
            if channel <= 0.04045 {
                channel / 12.92
            } else {
                ((channel + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * linear(color.r) + 0.7152 * linear(color.g) + 0.0722 * linear(color.b)
    };
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// 注意書きのバッジの文字の色。背景を透過させる指定でも、バッジの上では不透明にする。
fn badge_text_color(theme: &Theme) -> Rgba {
    let mut color = theme.color(ThemeColor::PopupBackground);
    color.a = 1.0;
    color
}

/// 見出しと注意書きに使う、システムの書体で整形した1行。
fn shape_chrome(
    text: &str,
    weight: FontWeight,
    color: Hsla,
    font_size: Pixels,
    window: &Window,
) -> ShapedLine {
    let run = TextRun {
        len: text.len(),
        font: Font {
            family: tokens::CHROME_FONT_FAMILY.into(),
            weight,
            ..Font::default()
        },
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    window.text_system().shape_line(
        SharedString::from(text.to_string()),
        font_size,
        &[run],
        None,
    )
}

/// 1フレーム分のポップアップの描画内容。
pub(crate) struct PopupPrepaint {
    shadow: BoxShadow,
    frame: PaintQuad,
    /// 枠の内側。はみ出す文字と帯を切り抜く。
    inner: Bounds<Pixels>,
    /// 行の帯と区切り線。文字より先に塗る。
    fills: Vec<PaintQuad>,
    glyphs: Vec<(Point<Pixels>, ShapedLine)>,
    /// フェードアウト中の不透明度。表示している間は `None`。
    fade: Option<f32>,
}

impl PopupPrepaint {
    pub(crate) fn paint(
        self,
        line_height: Pixels,
        window: &mut Window,
        cx: &mut App,
    ) -> Bounds<Pixels> {
        let bounds = self.frame.bounds;
        // 文字色のアルファ値は色付きの絵文字に反映されないため、要素の不透明度で薄くする。
        // gpuiの公開APIでは、`Interactivity::paint` を通して指定する。
        let mut element = Interactivity::new();
        element.base_style.opacity = self.fade;
        element.paint(None, None, bounds, None, window, cx, |_, window, cx| {
            window.paint_drop_shadows(bounds, self.frame.corner_radii, &[self.shadow]);
            window.paint_quad(self.frame);
            window.with_content_mask(Some(ContentMask { bounds: self.inner }), |window| {
                for fill in self.fills {
                    window.paint_quad(fill);
                }
                for (origin, glyphs) in &self.glyphs {
                    paint_text(glyphs, *origin, line_height, window, cx);
                }
            });
        });
        if self.fade.is_some() {
            window.request_animation_frame();
        }
        bounds
    }
}

impl GleditAppView {
    /// 表示中のポップアップを、指す位置に合わせて配置する。閉じた直後は、フェードアウトする内容を
    /// 返す。`body` はアクティブペインの本文、`editor` は全ペインを置く領域。
    pub(crate) fn prepaint_popup(
        &self,
        body: Bounds<Pixels>,
        editor: Bounds<Pixels>,
        window: &Window,
    ) -> Option<PopupPrepaint> {
        let mut motion = self.layout.popup_motion.borrow_mut();
        let Some(popup) = self.workspace.popup() else {
            // Gitビューを表示した後はペインの記録が空で、最後の内容は今の画面と対応しない。
            let (scene, opacity) = motion.fade(Instant::now(), editor, || {
                !self.layout.panes.is_empty() && animates()
            })?;
            return Some(PopupPrepaint {
                fade: Some(opacity),
                ..self.paint_scene(scene, window)
            });
        };
        let scene = self.arrange_popup(popup, body, editor, window);
        let prepaint = self.paint_scene(&scene, window);
        motion.show(scene);
        Some(prepaint)
    }

    fn arrange_popup(
        &self,
        popup: &ReadOnlyPopup,
        body: Bounds<Pixels>,
        editor: Bounds<Pixels>,
        window: &Window,
    ) -> PopupScene {
        let layout = &self.layout;
        let line_height = layout.line_height();
        // 狭いペインで潰れないように、横はウィンドウ全体を使う。
        let top = below_tab_bar(editor, self.shows_tab_bar(self.workspace.active_pane())).top();
        let margin = px(WINDOW_MARGIN_PX);
        let area = Bounds::from_corners(
            point(margin, top),
            point(window.viewport_size().width - margin, editor.bottom()),
        );
        let (columns, rows) = capacity(area.size, layout.cell_width, line_height);
        let max_width = area.size.width - px(INSET_X_PX * 2.0);
        let rows: Vec<_> = fit_rows(&popup.lines, popup.truncated_lines, columns, rows)
            .into_iter()
            .map(|line| self.scene_row(line, max_width, window))
            .collect();
        let width = rows
            .iter()
            .map(|row| self.row_width(row, window))
            .fold(px(0.), Pixels::max);
        let inset = point(px(INSET_X_PX), px(INSET_Y_PX));
        let wanted = size(
            width + inset.x * 2.0,
            line_height * rows.len() + inset.y * 2.0,
        );
        PopupScene {
            bounds: place_popup(self.cell_in_body(popup.anchor, body), wanted, area),
            rows,
            editor,
        }
    }

    /// `line` の注意書きを、行の幅が `max_width` を超えない長さにする。
    fn scene_row(&self, line: PopupLine, max_width: Pixels, window: &Window) -> SceneRow {
        let badge = line.warning.map(|warning| {
            let room =
                max_width - self.badge_offset(&line.text, window) - px(BADGE_PADDING_X_PX * 2.0);
            fit_badge(warning, room, |label| {
                self.chrome_width(label, FontWeight::MEDIUM, window)
            })
        });
        SceneRow { line, badge }
    }

    fn chrome_width(&self, text: &str, weight: FontWeight, window: &Window) -> Pixels {
        shape_chrome(text, weight, Hsla::default(), self.layout.font_size, window).width
    }

    /// 見出しの行で、左端から注意書きのバッジの左端までの幅。
    fn badge_offset(&self, title: &str, window: &Window) -> Pixels {
        if title.is_empty() {
            return px(0.);
        }
        self.chrome_width(title, FontWeight::SEMIBOLD, window) + px(BADGE_GAP_PX)
    }

    fn row_width(&self, row: &SceneRow, window: &Window) -> Pixels {
        let text = &row.line.text;
        if row.line.kind != PopupLineKind::Header {
            return self.layout.column_x(DisplayLine::expand(text, 1).width());
        }
        let Some(badge) = &row.badge else {
            return self.chrome_width(text, FontWeight::SEMIBOLD, window);
        };
        self.badge_offset(text, window)
            + self.chrome_width(badge, FontWeight::MEDIUM, window)
            + px(BADGE_PADDING_X_PX * 2.0)
    }

    fn paint_scene(&self, scene: &PopupScene, window: &Window) -> PopupPrepaint {
        let (layout, theme) = (&self.layout, &self.theme);
        let color = |key| Hsla::from(theme.color(key));
        let line_height = layout.line_height();
        let bounds = scene.bounds;
        let border = point(px(BORDER_PX), px(BORDER_PX));
        let inner = Bounds::from_corners(bounds.origin + border, bounds.bottom_right() - border);
        let radius = px(tokens::RADIUS_LG_PX);
        let hairline = |top: Pixels| {
            fill(
                Bounds::new(
                    point(inner.left(), top),
                    size(inner.size.width, px(tokens::HAIRLINE_PX)),
                ),
                color(ThemeColor::PopupBorder),
            )
        };
        let painter = LinePainter {
            layout,
            theme,
            body: bounds,
            columns: 0..usize::MAX,
        };

        let mut fills = Vec::new();
        let mut glyphs = Vec::new();
        for (index, SceneRow { line: row, badge }) in scene.rows.iter().enumerate() {
            let top = bounds.top() + px(INSET_Y_PX) + line_height * index;
            let bottom = top + line_height;
            let mut origin = point(bounds.left() + px(INSET_X_PX), top);
            let band =
                |top| Bounds::from_corners(point(inner.left(), top), point(inner.right(), bottom));
            let text_color = Hsla::from(row_text_color(theme, row.kind));
            match row.kind {
                PopupLineKind::Header => {
                    let is_header = |row: &SceneRow| row.line.kind == PopupLineKind::Header;
                    let starts = index == 0 || !is_header(&scene.rows[index - 1]);
                    let ends = !scene.rows.get(index + 1).is_some_and(is_header);
                    // 先頭の帯は上の余白も塗り、文字を帯の中央に寄せる。
                    let mut header = fill(
                        band(if index == 0 { inner.top() } else { top }),
                        color(ThemeColor::PopupHeaderBackground),
                    );
                    if index == 0 {
                        let radius = radius - px(BORDER_PX);
                        header = header.corner_radii(Corners {
                            top_left: radius,
                            top_right: radius,
                            ..Corners::default()
                        });
                        origin.y -= px(PADDING_Y_PX / 2.0);
                    }
                    fills.push(header);
                    // 2つ目以降の見出しは、上にも線を引いて前のハンクと分ける。
                    if index > 0 && starts {
                        fills.push(hairline(top));
                    }
                    if ends {
                        fills.push(hairline(bottom - px(tokens::HAIRLINE_PX)));
                    }

                    let mut left = origin.x;
                    if !row.text.is_empty() {
                        let title = shape_chrome(
                            &row.text,
                            FontWeight::SEMIBOLD,
                            text_color,
                            layout.font_size,
                            window,
                        );
                        left += title.width + px(BADGE_GAP_PX);
                        glyphs.push((origin, title));
                    }
                    if let Some(badge) = badge {
                        let label = shape_chrome(
                            badge,
                            FontWeight::MEDIUM,
                            badge_text_color(theme).into(),
                            layout.font_size,
                            window,
                        );
                        let height = line_height - px(BADGE_INSET_Y_PX * 2.0);
                        let pill = Bounds::new(
                            point(left, origin.y + px(BADGE_INSET_Y_PX)),
                            size(label.width + px(BADGE_PADDING_X_PX * 2.0), height),
                        );
                        fills.push(
                            fill(pill, color(ThemeColor::StatusConflict))
                                .corner_radii(height / 2.0),
                        );
                        glyphs.push((point(left + px(BADGE_PADDING_X_PX), origin.y), label));
                    }
                    continue;
                }
                PopupLineKind::Removed => {
                    fills.push(fill(band(top), color(ThemeColor::DiffRemovedRow)));
                }
                PopupLineKind::Body | PopupLineKind::Note | PopupLineKind::Omission => {}
            }
            let line = DisplayLine::expand(&row.text, 1);
            painter.push_glyphs(&line, origin, |_| text_color, &mut glyphs, window);
        }

        PopupPrepaint {
            // テーマの色にせず、黒を薄く重ねる。
            shadow: BoxShadow {
                color: gpui::black().opacity(0.25),
                offset: point(px(0.), px(tokens::SPACE_SM_PX)),
                blur_radius: px(tokens::SPACE_LG_PX),
                spread_radius: px(0.),
                inset: false,
            },
            frame: quad(
                bounds,
                radius,
                color(ThemeColor::PopupBackground),
                px(BORDER_PX),
                color(ThemeColor::PopupBorder),
                BorderStyle::default(),
            ),
            inner,
            fills,
            glyphs,
            fade: None,
        }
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
    use std::collections::BTreeMap;

    use gledit_core::{ThemeConfig, ThemePreset};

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

    fn line(kind: PopupLineKind, text: &str) -> PopupLine {
        PopupLine {
            kind,
            text: text.to_string(),
            warning: None,
        }
    }

    fn lines(lines: &[&str]) -> Vec<PopupLine> {
        lines
            .iter()
            .map(|text| line(PopupLineKind::Body, text))
            .collect()
    }

    /// `notes` の行を、コアが省略を案内する行にする。
    fn truncated(texts: &[&str], note: &str) -> Vec<PopupLine> {
        let mut lines = lines(texts);
        lines.push(line(PopupLineKind::Omission, note));
        lines
    }

    fn texts(rows: &[PopupLine]) -> Vec<&str> {
        rows.iter().map(|row| row.text.as_str()).collect()
    }

    fn shows_note(rows: &[PopupLine]) -> bool {
        rows.last()
            .is_some_and(|row| row.kind == PopupLineKind::Omission)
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
        assert_eq!(fit_rows(&source, 0, 20, 3), source);
        // コアが省略した内容も、収まれば案内の行を保つ。
        let source = truncated(&["a", "b"], "… (5 more lines)");
        assert_eq!(fit_rows(&source, 5, 20, 3), source);
    }

    #[test]
    fn wide_rows_are_wrapped_again_without_splitting_graphemes() {
        let source = lines(&["abcdefg", "ああああ", ""]);
        assert_eq!(
            texts(&fit_rows(&source, 0, 5, 16)),
            ["abcde", "fg", "ああ", "ああ", ""]
        );
    }

    #[test]
    fn rows_wrapped_again_keep_the_kind_of_their_line() {
        use PopupLineKind::{Body, Header, Note, Removed};
        let source = vec![
            line(Header, "Hunk 1/1"),
            line(Note, "(added)"),
            line(Removed, "- abcdefgh"),
            line(Body, "- abcdefgh"),
        ];

        let rows = fit_rows(&source, 0, 8, 16);

        let kinds: Vec<_> = rows.iter().map(|row| row.kind).collect();
        assert_eq!(texts(&rows)[2..], ["- abcdef", "gh", "- abcdef", "gh"]);
        assert_eq!(
            kinds,
            [Header, Note, Removed, Removed, Body, Body],
            "{rows:?}"
        );
    }

    #[test]
    fn a_warning_moves_to_its_own_header_row_when_it_does_not_fit_beside_the_title() {
        let header = PopupLine {
            warning: Some("unsaved"),
            ..line(PopupLineKind::Header, "Hunk 1/1")
        };
        let source = [header.clone()];

        // 見出し8列、注意書き7列、バッジの余白3列。
        assert_eq!(fit_rows(&source, 0, 18, 16), source);
        let rows = fit_rows(&source, 0, 17, 16);

        assert_eq!(
            rows,
            [
                line(PopupLineKind::Header, "Hunk 1/1"),
                PopupLine {
                    text: String::new(),
                    ..header
                },
            ]
        );
    }

    #[test]
    fn a_warning_is_shortened_until_it_fits_the_width() {
        // 1文字を10pxとする。
        let fitted = |width| {
            fit_badge("saved; unsaved edits", px(width), |label| {
                px(label.chars().count() as f32 * 10.0)
            })
        };
        assert_eq!(fitted(200.0), "saved; unsaved edits");
        assert_eq!(fitted(199.0), "unsaved edits");
        assert_eq!(fitted(130.0), "unsaved edits");
        assert_eq!(fitted(129.0), "unsaved");
        assert_eq!(fitted(70.0), "unsaved");
        assert_eq!(fitted(69.0), "unsav…");
        assert_eq!(fitted(10.0), "…");
        assert_eq!(fitted(5.0), "…");
    }

    #[test]
    fn rows_that_do_not_fit_are_counted_in_the_last_row() {
        let source = lines(&["1", "2", "3", "4", "5"]);
        let rows = fit_rows(&source, 0, 20, 3);
        assert!(shows_note(&rows));
        assert_eq!(texts(&rows), ["1", "2", "… (3 more lines)"]);
        // 折り返して増えた行も数える。
        let rows = fit_rows(&lines(&[&"a".repeat(60)]), 0, 20, 2);
        assert_eq!(texts(&rows), [&"a".repeat(20), "… (2 more lines)"]);
        // コアが省略した行の数も合わせる。
        let source = truncated(&["1", "2", "3"], "… (5 more lines)");
        let rows = fit_rows(&source, 5, 20, 2);
        assert!(shows_note(&rows));
        assert_eq!(texts(&rows), ["1", "… (7 more lines)"]);
    }

    #[test]
    fn rows_wrapped_again_stay_within_the_line_limit_in_a_tall_area() {
        // 55列で折り返すと、72列の9行は18行になる。高さには31行が収まる。
        let (columns, rows) = capacity(size(px(464.0), px(640.0)), 8.0, px(20.0));
        let line = "a".repeat(72);
        let fitted = fit_rows(&lines(&[line.as_str(); 9]), 0, columns, rows);
        assert!(shows_note(&fitted));
        assert_eq!(fitted.len(), 16);
        assert_eq!(fitted[15].text, "… (3 more lines)");
    }

    #[test]
    fn the_note_is_shortened_to_stay_within_a_single_narrow_row() {
        let source = lines(&["1", "2", "3"]);
        assert_eq!(texts(&fit_rows(&source, 0, 20, 1)), ["… (3 more lines)"]);
        assert_eq!(texts(&fit_rows(&source, 0, 8, 1)), ["… +3"]);
        assert_eq!(texts(&fit_rows(&source, 0, 3, 1)), ["…"]);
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

    const EDITOR: (f32, f32) = (800.0, 600.0);

    fn editor() -> Bounds<Pixels> {
        rect(0.0, 0.0, EDITOR.0, EDITOR.1)
    }

    fn scene(left: f32) -> PopupScene {
        PopupScene {
            bounds: rect(left, 20.0, 100.0, 40.0),
            rows: Vec::new(),
            editor: editor(),
        }
    }

    /// 閉じてから `elapsed` ミリ秒後のフレームで描く内容の左端と不透明度。
    fn frame(motion: &mut PopupMotion, start: Instant, elapsed: u64) -> Option<(Pixels, f32)> {
        let now = start + Duration::from_millis(elapsed);
        motion
            .fade(now, editor(), || true)
            .map(|(scene, opacity)| (scene.bounds.left(), opacity))
    }

    #[test]
    fn a_closed_popup_fades_out_over_150_milliseconds() {
        let start = Instant::now();
        let mut motion = PopupMotion::default();
        assert_eq!(frame(&mut motion, start, 0), None);
        motion.show(scene(10.0));

        assert_eq!(frame(&mut motion, start, 0), Some((px(10.0), 1.0)));
        let (_, early) = frame(&mut motion, start, 30).expect("fading");
        let (_, late) = frame(&mut motion, start, 120).expect("fading");
        // EaseOutQuintは、先に大きく薄くなる。
        assert!(early < 0.5 && late > 0.0 && late < early, "{early} {late}");
        assert_eq!(frame(&mut motion, start, 150), None);
        assert_eq!(frame(&mut motion, start, 151), None);
    }

    #[test]
    fn showing_a_popup_again_drops_the_previous_fade() {
        let start = Instant::now();
        let mut motion = PopupMotion::default();
        motion.show(scene(10.0));
        assert!(frame(&mut motion, start, 0).is_some());

        motion.show(scene(30.0));

        // 次に閉じてから、改めてフェードアウトする。
        assert_eq!(frame(&mut motion, start, 500), Some((px(30.0), 1.0)));
    }

    #[test]
    fn a_popup_closes_at_once_without_motion_or_after_a_resize() {
        let now = Instant::now();
        let mut motion = PopupMotion::default();

        motion.show(scene(10.0));
        assert!(motion.fade(now, editor(), || false).is_none());
        assert!(motion.fade(now, editor(), || true).is_none());

        motion.show(scene(10.0));
        let resized = rect(0.0, 0.0, EDITOR.0 - 1.0, EDITOR.1);
        assert!(motion.fade(now, resized, || true).is_none());
    }

    fn theme(preset: ThemePreset, colors: &[(ThemeColor, u32)]) -> Theme {
        Theme::new(&ThemeConfig {
            preset,
            colors: BTreeMap::from_iter(colors.iter().copied()),
        })
    }

    #[test]
    fn the_popup_text_is_readable_on_its_surface_in_both_presets() {
        use PopupLineKind::{Body, Header, Note, Omission, Removed};

        for preset in [ThemePreset::CatppuccinMocha, ThemePreset::CatppuccinLatte] {
            let theme = theme(preset, &[]);
            let background = theme.color(ThemeColor::PopupBackground);
            let text_on_surfaces = [Header, Removed, Note, Body, Omission].map(|kind| {
                let surface = match kind {
                    Header => theme.color(ThemeColor::PopupHeaderBackground),
                    Removed => background.blend(theme.color(ThemeColor::DiffRemovedRow)),
                    Note | Body | Omission => background,
                };
                (format!("{kind:?}"), row_text_color(&theme, kind), surface)
            });
            let badge = (
                "warning badge".to_string(),
                badge_text_color(&theme),
                theme.color(ThemeColor::StatusConflict),
            );

            for (name, text, surface) in text_on_surfaces.into_iter().chain([badge]) {
                let ratio = contrast(text, surface);
                assert!(ratio >= MIN_CONTRAST, "{preset:?} {name}: {ratio}");
            }
        }
    }

    #[test]
    fn an_overridden_gutter_color_is_used_for_notes_only_as_far_as_it_is_readable() {
        let note = |gutter: u32| {
            let colors = [(ThemeColor::GutterForeground, gutter)];
            let theme = theme(ThemePreset::CatppuccinMocha, &colors);
            let color = row_text_color(&theme, PopupLineKind::Note);
            (color, theme.color(ThemeColor::PopupBackground))
        };

        // 背景と十分に差がある指定は、そのまま使う。
        let (color, _) = note(0xa6ad_c8ff);
        assert_eq!(color, gpui::rgba(0xa6ad_c8ff));
        // 背景と同じ色の指定は、読める色まで本文の色に近づける。
        let (color, background) = note(0x1818_25ff);
        assert!(contrast(color, background) >= MIN_CONTRAST, "{color:?}");
    }
}
