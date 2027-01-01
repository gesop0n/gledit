//! プロジェクト横断置換の適用前の確認を、本文の上に重ねて描画する（ADR-0041、ADR-0058）。
//!
//! 対象のファイルと置き換える前後の行を1つの一覧にして、収まらない分はスクロールする。

use std::ops::Range;

use gledit_core::{
    ReplaceExcerpt, ReplacePreview, ReplacePreviewFile, ThemeColor, ThemeConfig, fit_end, fit_path,
};
use gpui::{
    AnyElement, AvailableSpace, Bounds, Canvas, Context, Div, Entity, FontWeight, HighlightStyle,
    Hsla, IntoElement, ParentElement, Pixels, Rgba, ScrollEvent, SharedString, Styled, StyledText,
    Window, canvas, div, prelude::*, px, rgba, size,
};

use crate::contrast::{MIN_CONTRAST, contrast, status_text};
use crate::pane_layout::header_height;
use crate::theme::Theme;
use crate::theme::tokens::{
    CHROME_FONT_FAMILY, HAIRLINE_PX, RADIUS_LG_PX, SPACE_LG_PX, SPACE_MD_PX, SPACE_SM_PX,
};
use crate::{COMMAND_FONT_SIZE_PX, GleditAppView};

const PANEL_WIDTH_PX: f32 = 720.0;
/// パネルと、重ねる領域の左右の端との余白。
const OVERLAY_PADDING_PX: f32 = 16.0;
/// 上部の帯と、パネルの上端との間隔。
const PANEL_GAP_PX: f32 = SPACE_SM_PX;
const ROW_HEIGHT_PX: f32 = 22.0;
const MAX_ROWS: usize = 18;
const HEADER_HEIGHT_PX: f32 = 28.0;
const FOOTER_HEIGHT_PX: f32 = 26.0;
/// 一覧を除いたパネルの高さ。注意は、狭い幅で折り返す2行分を見込む。
const PANEL_CHROME_PX: f32 = HEADER_HEIGHT_PX
    + FOOTER_HEIGHT_PX
    // 検索語の行と注意。
    + 3.0 * ROW_HEIGHT_PX
    // パネルの下の余白。
    + SPACE_SM_PX
    + 4.0 * HAIRLINE_PX;
/// 行番号の列の表示列数。
const LINE_NUMBER_COLUMNS: f32 = 6.0;
/// 検索語と置換後の文字列を、それぞれ表示する表示列数の上限。
const PATTERN_COLUMNS: usize = 36;
/// 置き換える部分の背景の不透明度。文字が読めるもののうち、大きい値を使う。
/// 明るいプリセットの削除行は明暗差の余裕が小さいため、薄い値まで候補にする。
const HIGHLIGHT_ALPHAS: [f32; 7] = [0.35, 0.28, 0.22, 0.16, 0.12, 0.08, 0.05];
const KEY_HINTS: &str = "y/Enter apply · n/Esc cancel · j/k scroll";

impl GleditAppView {
    /// 表示中の置換のプレビュー。表示していない場合は `None`。上部の帯の高さはウィンドウの大きさで
    /// 変わるため、本文を配置した後の prepaint でパネルを組み立てる。本文より後の要素に置く。
    pub(crate) fn replace_preview_overlay(
        &self,
        view: Entity<Self>,
    ) -> Option<impl IntoElement + use<>> {
        self.workspace.replace_preview()?;
        let element: Canvas<Option<AnyElement>> = canvas(
            move |bounds, window, cx| {
                let mut panel = view.update(cx, |view, cx| {
                    view.replace_preview_panel(bounds, window, cx)
                })?;
                let space = size(
                    AvailableSpace::Definite(bounds.size.width),
                    AvailableSpace::Definite(bounds.size.height),
                );
                panel.prepaint_as_root(bounds.origin, space, window, cx);
                Some(panel)
            },
            |_, panel, window, cx| {
                if let Some(mut panel) = panel {
                    panel.paint(window, cx);
                }
            },
        );
        Some(element.absolute().inset_0())
    }

    /// `bounds`（本文の領域）に重ねるパネル。
    fn replace_preview_panel(
        &mut self,
        bounds: Bounds<Pixels>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let preview = self.workspace.replace_preview()?;
        let total = rows(preview).count();
        // Gitビューの見出しは、本文の要素を描かないため上端の位置から求める。
        let headers = if self.workspace.git_view().is_some() {
            header_height(bounds.top())
        } else {
            self.layout.headers_height
        };
        let panel_top = f32::from(headers) + PANEL_GAP_PX;
        let visible = capacity(f32::from(bounds.size.height), panel_top);
        let top = self.workspace.fit_replace_preview(total, visible);
        let preview = self.workspace.replace_preview()?;

        let theme = PreviewTheme::new(&self.theme, &self.workspace.config().theme);
        let cell_width =
            self.layout.cell_width * COMMAND_FONT_SIZE_PX / f32::from(self.layout.font_size);
        let panel_width = (f32::from(window.viewport_size().width) - 2.0 * OVERLAY_PADDING_PX)
            .clamp(0.0, PANEL_WIDTH_PX);
        let columns = ((panel_width - 2.0 * (HAIRLINE_PX + SPACE_LG_PX)) / cell_width) as usize;
        let list = rows(preview)
            .skip(top)
            .take(visible)
            .map(|row| match row {
                Row::File(file) => file_row(file, columns, &theme),
                Row::Line {
                    number,
                    added,
                    excerpt,
                } => line_row(number, added, excerpt, cell_width, &theme),
            })
            .collect::<Vec<_>>();
        let position = (total > visible)
            .then(|| format!("{}–{}/{total}", top + 1, (top + visible).min(total)));

        let panel = div()
            .flex()
            .flex_col()
            .w(px(PANEL_WIDTH_PX))
            .max_w_full()
            .bg(theme.panel)
            .border_1()
            .border_color(theme.border)
            .rounded(px(RADIUS_LG_PX))
            .shadow_lg()
            .text_size(px(COMMAND_FONT_SIZE_PX))
            .text_color(theme.text)
            .font_family(self.layout.font.family.clone())
            .occlude()
            .on_scroll(cx.listener(|this, event: &ScrollEvent, _window, cx| {
                let delta = event.delta.pixel_delta(px(ROW_HEIGHT_PX));
                let lines = this
                    .layout
                    .consume_preview_scroll_px(-f32::from(delta.y), ROW_HEIGHT_PX);
                if lines != 0 {
                    this.workspace.scroll_replace_preview(lines);
                    cx.notify();
                }
                cx.stop_propagation();
            }))
            .child(header(preview, &theme))
            .child(summary(preview, &theme))
            .children(preview.warning.as_ref().map(|warning| {
                div()
                    .px(px(SPACE_LG_PX))
                    .pb(px(SPACE_SM_PX))
                    .text_color(theme.warning)
                    .child(SharedString::from(format!("! {warning}")))
            }))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .border_t_1()
                    .border_color(theme.border)
                    .py(px(SPACE_SM_PX / 2.0))
                    .children(list),
            )
            .child(footer(position, &theme));

        Some(
            div()
                .w(bounds.size.width)
                .h(bounds.size.height)
                .flex()
                .justify_center()
                .items_start()
                .pt(px(panel_top))
                .px(px(OVERLAY_PADDING_PX))
                .child(panel)
                .into_any_element(),
        )
    }
}

/// `height` の領域の `panel_top` に置くパネルで、収まる一覧の行数。
fn capacity(height: f32, panel_top: f32) -> usize {
    let rows = (height - panel_top - PANEL_CHROME_PX) / ROW_HEIGHT_PX;
    (rows.max(1.0) as usize).min(MAX_ROWS)
}

/// 一覧の1行。
enum Row<'a> {
    File(&'a ReplacePreviewFile),
    Line {
        number: usize,
        /// 置き換えた後の行。
        added: bool,
        excerpt: &'a ReplaceExcerpt,
    },
}

fn rows(preview: &ReplacePreview) -> impl Iterator<Item = Row<'_>> {
    preview.files.iter().flat_map(|file| {
        let lines = file.samples.iter().flat_map(|sample| {
            [(false, &sample.before), (true, &sample.after)].map(|(added, excerpt)| Row::Line {
                number: sample.line,
                added,
                excerpt,
            })
        });
        std::iter::once(Row::File(file)).chain(lines)
    })
}

/// プレビューの配色。プリセットの色のうち、重ねる背景では読みにくいものを補正する。
pub(crate) struct PreviewTheme {
    pub(crate) panel: Rgba,
    pub(crate) header: Rgba,
    border: Rgba,
    pub(crate) text: Rgba,
    pub(crate) muted: Rgba,
    pub(crate) warning: Rgba,
    pub(crate) removed: LineColors,
    pub(crate) added: LineColors,
}

/// 置き換える前の行か、後の行の配色。
#[derive(Clone, Copy)]
pub(crate) struct LineColors {
    pub(crate) row: Rgba,
    /// 行頭の `-` か `+`。
    pub(crate) marker: Rgba,
    /// 置き換える部分の背景。
    pub(crate) highlight: Rgba,
}

impl PreviewTheme {
    pub(crate) fn new(theme: &Theme, config: &ThemeConfig) -> Self {
        let panel = rgba(0x000000ff)
            .blend(theme.color(ThemeColor::Background))
            .blend(theme.color(ThemeColor::PopupBackground));
        let text = theme.color(ThemeColor::Text);
        let readable = |key, surfaces| status_text(theme, config, key, theme.color(key), surfaces);
        let line = |row_key, mark_key, surfaces| {
            let row = panel.blend(theme.color(row_key));
            let tint = theme.color(mark_key);
            let highlight = HIGHLIGHT_ALPHAS
                .into_iter()
                .map(|alpha| row.blend(Rgba { a: alpha, ..tint }))
                .find(|&background| contrast(text, background) >= MIN_CONTRAST)
                .unwrap_or(row);
            LineColors {
                row,
                marker: readable(mark_key, surfaces),
                highlight,
            }
        };
        Self {
            panel,
            header: panel.blend(theme.color(ThemeColor::PopupHeaderBackground)),
            border: theme.color(ThemeColor::PopupBorder),
            text,
            muted: readable(
                ThemeColor::GutterForeground,
                &[
                    &[ThemeColor::PopupBackground],
                    &[
                        ThemeColor::PopupBackground,
                        ThemeColor::PopupHeaderBackground,
                    ],
                    &[ThemeColor::PopupBackground, ThemeColor::DiffRemovedRow],
                    &[ThemeColor::PopupBackground, ThemeColor::DiffAddedRow],
                ],
            ),
            warning: readable(
                ThemeColor::DiagnosticWarning,
                &[&[ThemeColor::PopupBackground]],
            ),
            removed: line(
                ThemeColor::DiffRemovedRow,
                ThemeColor::DiffDeleted,
                &[&[ThemeColor::PopupBackground, ThemeColor::DiffRemovedRow]],
            ),
            added: line(
                ThemeColor::DiffAddedRow,
                ThemeColor::DiffAdded,
                &[&[ThemeColor::PopupBackground, ThemeColor::DiffAddedRow]],
            ),
        }
    }
}

fn header(preview: &ReplacePreview, theme: &PreviewTheme) -> Div {
    let files = preview.files.len();
    let changes = preview.change_count();
    let count = format!(
        "{files} {} · {changes} {}",
        if files == 1 { "file" } else { "files" },
        if changes == 1 {
            "replacement"
        } else {
            "replacements"
        },
    );
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(SPACE_MD_PX))
        .h(px(HEADER_HEIGHT_PX))
        .px(px(SPACE_LG_PX))
        .bg(theme.header)
        .border_b_1()
        .border_color(theme.border)
        // 帯の背景が、パネルの角丸の外へはみ出さないようにする。
        .rounded_t(px(RADIUS_LG_PX - HAIRLINE_PX))
        .font_family(CHROME_FONT_FAMILY)
        .whitespace_nowrap()
        .child(
            div()
                .flex()
                .min_w_0()
                .gap(px(SPACE_MD_PX))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("Replace"),
                )
                .when(preview.regex, |this| {
                    this.child(div().flex_none().child("[re]"))
                }),
        )
        .child(div().flex_none().text_color(theme.muted).child(count))
}

/// 検索語と置換後の文字列。
fn summary(preview: &ReplacePreview, theme: &PreviewTheme) -> Div {
    let replacement = if preview.replacement.is_empty() {
        div().text_color(theme.muted).child("(empty)")
    } else {
        div().child(SharedString::from(fit_end(
            &preview.replacement,
            PATTERN_COLUMNS,
        )))
    };
    div()
        .flex()
        .items_center()
        .gap(px(SPACE_MD_PX))
        .h(px(ROW_HEIGHT_PX + SPACE_SM_PX))
        .px(px(SPACE_LG_PX))
        .overflow_hidden()
        .whitespace_nowrap()
        .child(SharedString::from(fit_end(
            &preview.pattern,
            PATTERN_COLUMNS,
        )))
        .child(div().text_color(theme.muted).child("→"))
        .child(replacement)
}

fn file_row(file: &ReplacePreviewFile, columns: usize, theme: &PreviewTheme) -> Div {
    let changes = if file.changes == 1 {
        "change"
    } else {
        "changes"
    };
    let state = if file.open {
        "open buffer"
    } else {
        "not open, saved"
    };
    let detail = format!("{} {changes} · {state}", file.changes);
    let label_columns = columns.saturating_sub(detail.chars().count() + 2);
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(SPACE_MD_PX))
        .h(px(ROW_HEIGHT_PX))
        .px(px(SPACE_LG_PX))
        .whitespace_nowrap()
        .child(
            div()
                .min_w_0()
                .truncate()
                .font_weight(FontWeight::BOLD)
                .child(SharedString::from(fit_path(&file.label, label_columns))),
        )
        .child(div().flex_none().text_color(theme.muted).child(detail))
}

fn line_row(
    number: usize,
    added: bool,
    excerpt: &ReplaceExcerpt,
    cell_width: f32,
    theme: &PreviewTheme,
) -> Div {
    let (colors, marker) = if added {
        (theme.added, "+")
    } else {
        (theme.removed, "-")
    };
    let highlight = HighlightStyle {
        background_color: Some(Hsla::from(colors.highlight)),
        font_weight: Some(FontWeight::BOLD),
        ..Default::default()
    };
    let highlights: Vec<(Range<usize>, HighlightStyle)> = excerpt
        .highlights
        .iter()
        .map(|range| (range.clone(), highlight))
        .collect();
    div()
        .flex()
        .items_center()
        .gap(px(SPACE_MD_PX))
        .h(px(ROW_HEIGHT_PX))
        .px(px(SPACE_LG_PX))
        .bg(colors.row)
        .whitespace_nowrap()
        .child(
            div()
                .flex()
                .flex_none()
                .justify_end()
                .w(px(LINE_NUMBER_COLUMNS * cell_width))
                .text_color(theme.muted)
                .child(number.to_string()),
        )
        .child(div().flex_none().text_color(colors.marker).child(marker))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .child(StyledText::new(excerpt.text.clone()).with_highlights(highlights)),
        )
}

fn footer(position: Option<String>, theme: &PreviewTheme) -> Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(SPACE_MD_PX))
        .h(px(FOOTER_HEIGHT_PX))
        .px(px(SPACE_LG_PX))
        .border_t_1()
        .border_color(theme.border)
        .font_family(CHROME_FONT_FAMILY)
        .text_color(theme.muted)
        .whitespace_nowrap()
        .child(div().min_w_0().truncate().child(KEY_HINTS))
        .children(position.map(|position| div().flex_none().child(position)))
}
