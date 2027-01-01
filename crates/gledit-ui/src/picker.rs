//! ファイル名検索、タブ一覧、プロジェクトGrep、位置の候補、診断の一覧、ドキュメント内シンボルの
//! 一覧、ワークスペースシンボルの検索、コードアクションの一覧のオーバーレイの描画（ADR-0010、
//! ADR-0011、ADR-0019、ADR-0024、ADR-0030、ADR-0034、ADR-0040、ADR-0041、ADR-0045、ADR-0053、
//! ADR-0056）。

use std::collections::BTreeMap;
use std::ops::Range;
use std::time::{Duration, Instant};

use gledit_core::{
    DiagnosticSeverity, DisplayLine, LocationPickerKind, Overlay, PickerDiagnostic, PickerRow,
    PickerState, ThemeColor, fit_end, fit_path,
};
use gpui::{
    AnyElement, App, Bounds, ContentMask, Div, Empty, Entity, FontWeight, HighlightStyle, Hsla,
    IntoElement, ParentElement, Pixels, RenderOnce, Rgba, ShapedLine, SharedString, Styled,
    StyledText, Window, canvas, div, fill, point, prelude::*, px, rgba, size,
};

use crate::canvas::paint_text;
use crate::contrast::{MIN_CONTRAST, contrast};
use crate::layout::INPUT_CURSOR_WIDTH;
use crate::motion;
use crate::tab_bar::disk_flag;
use crate::theme::Theme;
use crate::theme::tokens::{
    ACCENT_WIDTH_PX, CHROME_FONT_FAMILY, HAIRLINE_PX, RADIUS_LG_PX, RADIUS_SM_PX, SPACE_LG_PX,
    SPACE_MD_PX, SPACE_SM_PX,
};
use crate::{
    COMMAND_FONT_SIZE_PX, COMMAND_LINE_HEIGHT_PX, GleditAppView, InputField, input_line_element,
};

const PANEL_WIDTH_PX: f32 = 640.0;
/// パネルと、重ねる領域の左右の端との余白。
const OVERLAY_PADDING_PX: f32 = 16.0;
/// 候補の行の左右の余白。
const ROW_PADDING_PX: f32 = SPACE_LG_PX;
const PANEL_TOP_PX: f32 = 32.0;
const ROW_HEIGHT_PX: f32 = 22.0;
const MAX_ROWS: usize = 12;
const HEADER_HEIGHT_PX: f32 = 28.0;
const FOOTER_HEIGHT_PX: f32 = 26.0;
/// 候補の行とメッセージを除いた、パネルの高さ。
const PANEL_CHROME_PX: f32 = HEADER_HEIGHT_PX
    + FOOTER_HEIGHT_PX
    // 検索欄と、その上下の余白。
    + COMMAND_LINE_HEIGHT_PX
    + 4.0 * SPACE_SM_PX
    // 最後の行の下の余白。
    + SPACE_SM_PX
    // パネルと検索欄の枠線。
    + 4.0 * HAIRLINE_PX;
/// 診断の行の先頭に描く、重要度の文字と空白の表示列数。
const SEVERITY_COLUMNS: usize = 3;
const FADE_OUT: Duration = Duration::from_millis(150);
const KEY_HINTS: &str = "↑↓ Ctrl+n/p select · Enter open · Esc close";
const GREP_KEY_HINTS: &str = "↑↓ select · Enter open · Ctrl+h replace · Esc close";

impl GleditAppView {
    /// 本文の上に重ねるピッカーの層。閉じた直後のフェードアウトも描くため、ピッカーが開いて
    /// いなくても返す。
    pub(crate) fn picker_overlay(
        &mut self,
        window: &Window,
        view: Entity<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let content = self.picker_content(window);
        // 閉じた直後は直前のフレームで描いた行が残っているため、本文の描画が消す前に取り出す。
        let painted_query = self
            .layout
            .picker_query
            .as_ref()
            .filter(|_| content.is_none())
            .map(|line| PaintedQuery {
                shaped: line.shaped.clone(),
                scroll: line.bounds.left() - line.text_origin.x,
                prompt_len: line.prompt_len,
            });
        Some(PickerLayer {
            content,
            painted_query,
            view,
            theme: PickerTheme::new(self.theme.clone(), &self.workspace.config().theme.colors),
            font_family: self.layout.font.family.clone(),
        })
    }

    fn picker_content(&mut self, window: &Window) -> Option<PickerContent> {
        let overlay = self.workspace.overlay()?;
        let state = self.workspace.picker()?;
        let capacity = self.picker_row_capacity(notice(overlay, &state).is_some());
        self.layout
            .scroll_picker_to(state.selected.unwrap_or(0), capacity, state.matched);
        let top = self.layout.picker_scroll_top;
        let mut rows = self.workspace.picker_rows(top..top + capacity);
        let cell_width =
            self.layout.cell_width * COMMAND_FONT_SIZE_PX / f32::from(self.layout.font_size);
        let columns = row_columns(f32::from(window.viewport_size().width), cell_width);
        // 位置の候補と診断は、ファイル名と行番号がパネルに収まるようにする。
        match overlay {
            Overlay::LocationPicker(_) => {
                rows = rows.into_iter().map(|row| fit_row(row, columns)).collect();
            }
            Overlay::DiagnosticsPicker => {
                let columns = columns.saturating_sub(SEVERITY_COLUMNS);
                rows = rows
                    .into_iter()
                    .map(|row| fit_diagnostic_row(row, columns))
                    .collect();
            }
            // 名前が読めて、末尾の位置も残るように省略する。
            Overlay::WorkspaceSymbolPicker => {
                rows = rows
                    .into_iter()
                    .map(|row| fit_symbol_row(row, columns))
                    .collect();
            }
            // 名前は行の前にあるため、長い親のシンボル名は右端で切る。
            Overlay::FilePicker
            | Overlay::BufferPicker
            | Overlay::GrepPicker
            | Overlay::DocumentSymbolPicker
            | Overlay::CodeActionPicker => {}
            // 置換プレビューと確認画面はピッカーではないため、`picker` が `None` を返して上で打ち切る。
            Overlay::ReplacePreview | Overlay::EditPreview => {}
        }
        Some(PickerContent {
            overlay,
            state,
            rows,
            painted_query: None,
        })
    }

    /// 本文の領域に収まる候補の行数。`has_notice` は、候補の下にメッセージの行も描く場合。
    pub(crate) fn picker_row_capacity(&self, has_notice: bool) -> usize {
        self.overlay_row_capacity(PANEL_TOP_PX, has_notice)
    }

    /// 上端を `top` に置くパネルの候補の行数。
    pub(crate) fn overlay_row_capacity(&self, top: f32, has_notice: bool) -> usize {
        let Some(bounds) = self.layout.last_viewport_bounds else {
            return MAX_ROWS;
        };
        let height: f32 = bounds.size.height.into();
        let notice = if has_notice { ROW_HEIGHT_PX } else { 0.0 };
        let rows = (height - top - PANEL_CHROME_PX - notice) / ROW_HEIGHT_PX;
        (rows.max(1.0) as usize).min(MAX_ROWS)
    }
}

/// 閉じた後のフェードアウトで描き直すため、1回の描画に使う内容をまとめて持つ。
#[derive(Clone)]
struct PickerContent {
    overlay: Overlay,
    state: PickerState,
    rows: Vec<PickerRow>,
    /// 閉じたピッカーだけが持つ。
    painted_query: Option<PaintedQuery>,
}

/// 直前に描いた検索欄の行。
#[derive(Clone)]
struct PaintedQuery {
    shaped: ShapedLine,
    /// 横スクロールで左へ送った量。
    scroll: Pixels,
    prompt_len: usize,
}

/// `lib.rs` と `EditorLayout` に状態を増やさないため、`RenderOnce` の中でウィンドウの状態を使う。
#[derive(IntoElement)]
struct PickerLayer {
    content: Option<PickerContent>,
    painted_query: Option<PaintedQuery>,
    view: Entity<GleditAppView>,
    theme: PickerTheme,
    font_family: SharedString,
}

impl RenderOnce for PickerLayer {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let fade = window.use_keyed_state("picker-fade", cx, |_, _| Fade::default());
        let open = self.content.is_some();
        let animate = motion::animates(cx);
        let now = cx.background_executor().now();
        let frame = fade.update(cx, |fade, _| {
            fade.frame(self.content, now, animate)
                .map(|(content, opacity)| {
                    // 閉じた最初の描画だけで渡る。
                    if let Some(query) = self.painted_query {
                        content.painted_query = Some(query);
                    }
                    (content.clone(), opacity)
                })
        });
        let Some((content, opacity)) = frame else {
            return Empty.into_any_element();
        };
        let query_line = if open {
            input_line_element(self.view, InputField::PickerQuery)
                .w_full()
                .into_any_element()
        } else {
            window.request_animation_frame();
            closed_query_line(
                content.painted_query.clone(),
                content.state.cursor,
                self.theme.color(ThemeColor::CursorBar),
            )
            .into_any_element()
        };
        let panel = panel(content, query_line, &self.theme, self.font_family)
            // 消えていくパネルは、下の本文へのポインタ操作を妨げない。
            .when(open, |panel| panel.occlude());
        div()
            .absolute()
            .inset_0()
            .flex()
            .justify_center()
            .items_start()
            .pt(px(PANEL_TOP_PX))
            .px(px(OVERLAY_PADDING_PX))
            .opacity(opacity)
            .child(panel)
            .into_any_element()
    }
}

#[derive(Default)]
struct Fade {
    shown: Option<PickerContent>,
    closing: Option<(PickerContent, Instant)>,
}

impl Fade {
    fn frame(
        &mut self,
        current: Option<PickerContent>,
        now: Instant,
        animate: bool,
    ) -> Option<(&mut PickerContent, f32)> {
        if let Some(current) = current {
            self.closing = None;
            return Some((self.shown.insert(current), 1.0));
        }
        if let Some(last) = self.shown.take() {
            self.closing = Some((last, now));
        }
        let (_, closed_at) = self.closing.as_ref()?;
        let elapsed = now.duration_since(*closed_at);
        if !animate || elapsed >= FADE_OUT {
            self.closing = None;
        }
        self.closing
            .as_mut()
            .map(|(content, _)| (content, 1.0 - motion::ease_out(elapsed, FADE_OUT)))
    }
}

/// ピッカーの配色。上書きのない色のうち、ピッカーの背景では読みにくいものを補正する。
/// プリセットの定義を変えずに、ピッカーだけで明暗差を保つ。
pub(crate) struct PickerTheme {
    theme: Theme,
    adjusted: BTreeMap<ThemeColor, Rgba>,
}

impl PickerTheme {
    pub(crate) fn new(theme: Theme, overrides: &BTreeMap<ThemeColor, u32>) -> Self {
        let black = rgba(0x000000ff);
        let panel = black
            .blend(theme.color(ThemeColor::Background))
            .blend(theme.color(ThemeColor::PopupBackground));
        let header = panel.blend(theme.color(ThemeColor::PopupHeaderBackground));
        let selected = panel.blend(theme.color(ThemeColor::SelectedRow));
        let text = theme.color(ThemeColor::Text);
        let muted = theme.color(ThemeColor::GutterForeground);
        let muted = (
            ThemeColor::GutterForeground,
            with_contrast(muted, text, [panel, header]).unwrap_or(text),
        );
        // 重要度の文字と一致した文字は、通常の行と選択行の両方で読める色にする。
        let on_rows = [
            DiagnosticSeverity::Error,
            DiagnosticSeverity::Warning,
            DiagnosticSeverity::Information,
            DiagnosticSeverity::Hint,
        ]
        .map(|severity| severity_mark(severity).1)
        .into_iter()
        .chain([ThemeColor::PickerMatch])
        .map(|key| {
            let color = theme.color(key);
            // 色相を保つため、黒へ近づけて暗くする。
            let readable = with_contrast(color, black, [panel, selected]).unwrap_or(color);
            (key, readable)
        });
        let adjusted = std::iter::once(muted)
            .chain(on_rows)
            .filter(|(key, _)| !overrides.contains_key(key))
            .collect();
        Self { theme, adjusted }
    }

    pub(crate) fn color(&self, color: ThemeColor) -> Rgba {
        self.adjusted
            .get(&color)
            .copied()
            .unwrap_or_else(|| self.theme.color(color))
    }
}

/// `color` を `toward` へ少しずつ近づけて、`backgrounds` のすべてで [`MIN_CONTRAST`] 以上になる
/// 最初の色。
fn with_contrast(color: Rgba, toward: Rgba, backgrounds: [Rgba; 2]) -> Option<Rgba> {
    (0..=100u8)
        .map(|percent| {
            color.blend(Rgba {
                a: f32::from(percent) / 100.0,
                ..toward
            })
        })
        .find(|&candidate| {
            backgrounds.iter().all(|&background| {
                contrast(background.blend(candidate), background) >= MIN_CONTRAST
            })
        })
}

fn panel(
    content: PickerContent,
    query_line: AnyElement,
    theme: &PickerTheme,
    font_family: SharedString,
) -> Div {
    let border = theme.color(ThemeColor::PopupBorder);
    let muted = theme.color(ThemeColor::GutterForeground);
    let notice = notice(content.overlay, &content.state).map(|message| {
        div()
            .flex()
            .items_center()
            .min_h(px(ROW_HEIGHT_PX))
            .px(px(ROW_PADDING_PX))
            .text_color(muted)
            .child(message)
    });
    div()
        .flex()
        .flex_col()
        .w(px(PANEL_WIDTH_PX))
        .max_w_full()
        .bg(theme.color(ThemeColor::PopupBackground))
        .border_1()
        .border_color(border)
        .rounded(px(RADIUS_LG_PX))
        .shadow_lg()
        .text_size(px(COMMAND_FONT_SIZE_PX))
        .text_color(theme.color(ThemeColor::Text))
        .font_family(font_family)
        .child(header(content.overlay, &content.state, theme))
        .child(
            div()
                .m(px(SPACE_SM_PX))
                // 枠線の分を引いて、検索語の左端を見出しと候補の行にそろえる。
                .px(px(SPACE_MD_PX - HAIRLINE_PX))
                .py(px(SPACE_SM_PX))
                .bg(theme.color(ThemeColor::StatusBackground))
                .border_1()
                .border_color(border)
                .rounded(px(RADIUS_SM_PX))
                .child(query_line),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .pb(px(SPACE_SM_PX))
                .children(content.rows.into_iter().map(|row| row_element(row, theme)))
                .children(notice),
        )
        .child(footer(content.overlay, theme))
}

/// 閉じたピッカーの検索欄。最後に描いた行を同じ横スクロール位置で描き、IMEの位置は登録しない。
fn closed_query_line(
    query: Option<PaintedQuery>,
    cursor: usize,
    cursor_color: Rgba,
) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, (), window, cx| {
            let Some(query) = query else {
                return;
            };
            let line_height = px(COMMAND_LINE_HEIGHT_PX);
            let origin = point(bounds.left() - query.scroll, bounds.top());
            let cursor_x = query.shaped.x_for_index(query.prompt_len + cursor);
            window.with_content_mask(Some(ContentMask { bounds }), |window| {
                paint_text(&query.shaped, origin, line_height, window, cx);
                window.paint_quad(fill(
                    Bounds::new(
                        point(origin.x + cursor_x, bounds.top()),
                        size(INPUT_CURSOR_WIDTH, line_height),
                    ),
                    cursor_color,
                ));
            });
        },
    )
    .w_full()
    .h(px(COMMAND_LINE_HEIGHT_PX))
}

fn header(overlay: Overlay, state: &PickerState, theme: &PickerTheme) -> Div {
    let title = match overlay {
        Overlay::FilePicker => "Files",
        Overlay::BufferPicker => "Tabs",
        Overlay::GrepPicker => "Grep",
        Overlay::LocationPicker(kind) => match kind {
            LocationPickerKind::Definitions => "Definitions",
            LocationPickerKind::References => "References",
            LocationPickerKind::TypeDefinitions => "Type Definitions",
            LocationPickerKind::Implementations => "Implementations",
        },
        Overlay::DiagnosticsPicker => "Diagnostics (Open Buffers)",
        Overlay::DocumentSymbolPicker => "Document Symbols",
        Overlay::WorkspaceSymbolPicker => "Workspace Symbols",
        Overlay::CodeActionPicker => "Code Actions",
        // 置換のプレビューは `replace_preview`、確認画面は `multi_edit_preview` が描く。
        Overlay::ReplacePreview => "Replace",
        Overlay::EditPreview => "Preview",
    };
    let loading = if state.loading { "Loading…  " } else { "" };
    let truncated = if state.truncated { "Truncated  " } else { "" };
    let count = match overlay {
        // Grepとワークスペースシンボルの検索には、絞り込み前の件数がない。
        Overlay::GrepPicker | Overlay::WorkspaceSymbolPicker if state.filtering => {
            "Searching…".to_string()
        }
        Overlay::GrepPicker => state.matched.to_string(),
        Overlay::WorkspaceSymbolPicker if state.truncated => format!("{}+", state.total),
        Overlay::WorkspaceSymbolPicker => state.total.to_string(),
        Overlay::LocationPicker(_) | Overlay::DiagnosticsPicker | Overlay::DocumentSymbolPicker
            if state.truncated && state.matched == state.total =>
        {
            format!("{}+", state.total)
        }
        Overlay::LocationPicker(_) | Overlay::DiagnosticsPicker | Overlay::DocumentSymbolPicker
            if state.truncated =>
        {
            format!("{}/{}+", state.matched, state.total)
        }
        Overlay::FilePicker
        | Overlay::BufferPicker
        | Overlay::LocationPicker(_)
        | Overlay::DiagnosticsPicker
        | Overlay::DocumentSymbolPicker
        | Overlay::ReplacePreview
        | Overlay::CodeActionPicker
        | Overlay::EditPreview => {
            format!("{}/{}", state.matched, state.total)
        }
    };
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(SPACE_MD_PX))
        .h(px(HEADER_HEIGHT_PX))
        .px(px(SPACE_LG_PX))
        .bg(theme.color(ThemeColor::PopupHeaderBackground))
        .border_b_1()
        .border_color(theme.color(ThemeColor::PopupBorder))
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
                        .child(title),
                )
                .when(state.regex, |this| {
                    this.child(div().flex_none().child("[re]"))
                }),
        )
        .child(
            div()
                .flex_none()
                .text_color(theme.color(ThemeColor::GutterForeground))
                .child(format!("{loading}{truncated}{count}")),
        )
}

fn footer(overlay: Overlay, theme: &PickerTheme) -> Div {
    let scope = match overlay {
        Overlay::FilePicker => "Project files",
        Overlay::BufferPicker => "Open tabs",
        Overlay::GrepPicker => "Project text",
        Overlay::LocationPicker(_) => "Language server",
        Overlay::DiagnosticsPicker => "Open buffers",
        Overlay::DocumentSymbolPicker => "Document symbols",
        Overlay::WorkspaceSymbolPicker => "Workspace symbols",
        Overlay::ReplacePreview => "Project replace",
        Overlay::CodeActionPicker => "Language server",
        Overlay::EditPreview => "Preview",
    };
    // Grepピッカーだけが、置換へ移るキーを持つ。
    let hints = if overlay == Overlay::GrepPicker {
        GREP_KEY_HINTS
    } else {
        KEY_HINTS
    };
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(SPACE_MD_PX))
        .h(px(FOOTER_HEIGHT_PX))
        .px(px(SPACE_LG_PX))
        .border_t_1()
        .border_color(theme.color(ThemeColor::PopupBorder))
        .font_family(CHROME_FONT_FAMILY)
        .text_color(theme.color(ThemeColor::GutterForeground))
        .whitespace_nowrap()
        .child(div().flex_none().child(hints))
        .child(div().min_w_0().truncate().child(scope))
}

/// 候補の行の下に示すメッセージ。エラーか、候補がない理由。
fn notice(overlay: Overlay, state: &PickerState) -> Option<String> {
    if let Some(error) = &state.error {
        return Some(error.clone());
    }
    if state.matched > 0 || state.loading || state.filtering {
        return None;
    }
    // 変換中の文字列は、まだ検索語ではない。
    let preedit_len = state.preedit.as_ref().map_or(0, |range| range.len());
    let message = if overlay == Overlay::GrepPicker && state.query.len() == preedit_len {
        "Type to search the project"
    } else {
        "No matches"
    };
    Some(message.to_string())
}

fn row_element(row: PickerRow, theme: &PickerTheme) -> impl IntoElement + use<> {
    let dirty_flag = if row.dirty { " [+]" } else { "" };
    let flags = format!(
        "{dirty_flag}{}",
        disk_flag(row.external_conflict, row.deleted)
    );
    let bold = |color| HighlightStyle {
        color: Some(Hsla::from(theme.color(color))),
        font_weight: Some(FontWeight::BOLD),
        ..Default::default()
    };
    let severity = row
        .diagnostic
        .map(|diagnostic| severity_mark(diagnostic.severity));
    let prefix = severity.map_or_else(String::new, |(letter, _)| {
        format!("{letter:<SEVERITY_COLUMNS$}")
    });
    let offset = prefix.len();
    let matched = highlight_ranges(&row.label, &row.highlights)
        .into_iter()
        .map(|range| {
            (
                range.start + offset..range.end + offset,
                bold(ThemeColor::PickerMatch),
            )
        });
    let highlights: Vec<_> = severity
        .map(|(letter, color)| (0..letter.len(), bold(color)))
        .into_iter()
        .chain(matched)
        .collect();
    div()
        .relative()
        .flex()
        .items_center()
        .h(px(ROW_HEIGHT_PX))
        .px(px(ROW_PADDING_PX))
        .overflow_hidden()
        .whitespace_nowrap()
        .when(row.selected, |this| {
            this.bg(theme.color(ThemeColor::SelectedRow)).child(
                div()
                    .absolute()
                    .left_0()
                    .top_0()
                    .bottom_0()
                    .w(px(ACCENT_WIDTH_PX))
                    .bg(theme.color(ThemeColor::PaneAccent)),
            )
        })
        .child(StyledText::new(prefix + &row.label).with_highlights(highlights))
        .child(flags)
}

/// 診断の行の先頭に描く文字と、その色。
pub(crate) fn severity_mark(severity: DiagnosticSeverity) -> (&'static str, ThemeColor) {
    match severity {
        DiagnosticSeverity::Error => ("E", ThemeColor::DiagnosticError),
        DiagnosticSeverity::Warning => ("W", ThemeColor::DiagnosticWarning),
        DiagnosticSeverity::Information => ("I", ThemeColor::DiagnosticInfo),
        DiagnosticSeverity::Hint => ("H", ThemeColor::DiagnosticHint),
    }
}

/// 幅 `window_width` のウィンドウで、候補の行に収まる表示列数。
pub(crate) fn row_columns(window_width: f32, cell_width: f32) -> usize {
    let panel = (window_width - 2.0 * OVERLAY_PADDING_PX).min(PANEL_WIDTH_PX);
    let text = panel - 2.0 * (HAIRLINE_PX + ROW_PADDING_PX);
    (text.max(0.0) / cell_width) as usize
}

/// `パス:行番号` の行を `columns` 表示列に収める。収まらない場合は前を省略して行番号を残し、
/// 強調する文字の位置もずらす。
fn fit_row(mut row: PickerRow, columns: usize) -> PickerRow {
    let label = fit_path(&row.label, columns);
    if label.starts_with('…') {
        // `…` より後ろは元の末尾と同じ。省略した文字の強調は除き、残りを前へずらす。
        let first_kept = row.label.chars().count() + 1 - label.chars().count();
        row.highlights = row
            .highlights
            .into_iter()
            .filter(|&position| position >= first_kept)
            .map(|position| position - first_kept + 1)
            .collect();
    }
    row.label = label;
    row
}

/// ワークスペースシンボルの行を `columns` 表示列に収める。名前が読めるように、末尾の
/// `パス:行番号` の前を省略する。位置には半分までを使い、残り全体が短い場合は、その分も位置に使う。
/// それでも収まらなければ、名前の側の後ろを省略する。
fn fit_symbol_row(mut row: PickerRow, columns: usize) -> PickerRow {
    /// 名前の側と位置の間の空白。
    const GAP: usize = 2;
    let Some(location_chars) = row.location_suffix_chars else {
        return row;
    };
    let width = |text: &str| DisplayLine::expand(text, 1).width();
    if width(&row.label) <= columns {
        return row;
    }
    let location_start = row.label.chars().count() - location_chars;
    let split = row
        .label
        .char_indices()
        .nth(location_start)
        .map_or(row.label.len(), |(byte, _)| byte);
    let location = row.label.split_off(split);
    let name = row.label.trim_end();
    let location_columns = (columns / 2).max(columns.saturating_sub(width(name) + GAP));
    let highlights = row
        .highlights
        .iter()
        .filter_map(|&position| position.checked_sub(location_start))
        .collect();
    let location = fit_row(
        PickerRow {
            label: location,
            highlights,
            ..row.clone()
        },
        location_columns,
    );
    let fitted = fit_end(name, columns.saturating_sub(width(&location.label) + GAP));
    // 省略した場合は、末尾の `…` と、その後ろの文字の強調を除く。
    let kept = fitted.chars().count() - usize::from(fitted != name && !fitted.is_empty());
    let offset = fitted.chars().count() + GAP;
    row.highlights.retain(|&position| position < kept);
    row.highlights
        .extend(location.highlights.iter().map(|position| position + offset));
    row.location_suffix_chars = Some(location.label.chars().count());
    row.label = format!("{fitted}{:GAP$}{}", "", location.label);
    row
}

/// 診断の行を `columns` 表示列に収めるように、`パス:行番号` の前を省略する。メッセージの冒頭が
/// 読めるように、パスには半分までを使う。残り全体が短い場合は、その分もパスに使う。
fn fit_diagnostic_row(mut row: PickerRow, columns: usize) -> PickerRow {
    let Some(diagnostic) = row.diagnostic else {
        return row;
    };
    let location_chars = diagnostic.location_chars;
    let split = row
        .label
        .char_indices()
        .nth(location_chars)
        .map_or(row.label.len(), |(byte, _)| byte);
    let message = row.label.split_off(split);
    let first_in_message = row
        .highlights
        .partition_point(|&position| position < location_chars);
    let message_highlights = row.highlights.split_off(first_in_message);
    let message_columns = DisplayLine::expand(&message, 1).width();
    let location_columns = (columns / 2).max(columns.saturating_sub(message_columns));

    let mut row = fit_row(row, location_columns);
    let fitted_chars = row.label.chars().count();
    row.highlights.extend(
        message_highlights
            .into_iter()
            .map(|position| position - location_chars + fitted_chars),
    );
    row.label.push_str(&message);
    row.diagnostic = Some(PickerDiagnostic {
        location_chars: fitted_chars,
        ..diagnostic
    });
    row
}

/// 文字（`char`）の位置を、ハイライトに使うバイト範囲へ変換する。
fn highlight_ranges(label: &str, positions: &[usize]) -> Vec<Range<usize>> {
    let mut wanted = positions.iter().copied().peekable();
    label
        .char_indices()
        .enumerate()
        .filter_map(|(index, (start, ch))| {
            wanted.next_if_eq(&index)?;
            Some(start..start + ch.len_utf8())
        })
        .collect()
}

#[cfg(test)]
#[path = "picker_diagnostics_tests.rs"]
mod diagnostics_tests;

#[cfg(test)]
mod tests {
    use gledit_core::{ThemeConfig, ThemePreset};

    use super::*;
    use crate::contrast::drawn;

    fn row(label: &str, highlights: &[usize]) -> PickerRow {
        PickerRow {
            label: label.to_string(),
            highlights: highlights.to_vec(),
            selected: false,
            dirty: false,
            external_conflict: false,
            deleted: false,
            diagnostic: None,
            location_suffix_chars: None,
        }
    }

    /// `name  location` の行。`highlights` の文字を、一致した文字にする。
    fn symbol_row(name: &str, location: &str, highlights: &[usize]) -> PickerRow {
        PickerRow {
            location_suffix_chars: Some(location.chars().count()),
            ..row(&format!("{name}  {location}"), highlights)
        }
    }

    fn highlighted(row: &PickerRow) -> String {
        row.highlights
            .iter()
            .filter_map(|&index| row.label.chars().nth(index))
            .collect()
    }

    #[test]
    fn row_marks_stay_readable_as_eight_bit_colors_in_both_presets() {
        for preset in [ThemePreset::CatppuccinMocha, ThemePreset::CatppuccinLatte] {
            let config = ThemeConfig {
                preset,
                colors: Default::default(),
            };
            let base = Theme::new(&config);
            let theme = PickerTheme::new(base.clone(), &config.colors);
            let panel = base
                .color(ThemeColor::Background)
                .blend(base.color(ThemeColor::PopupBackground));

            for key in [
                ThemeColor::PickerMatch,
                ThemeColor::DiagnosticError,
                ThemeColor::DiagnosticWarning,
                ThemeColor::DiagnosticInfo,
                ThemeColor::DiagnosticHint,
            ] {
                for background in [panel, panel.blend(base.color(ThemeColor::SelectedRow))] {
                    let ratio = contrast(drawn(theme.color(key)), drawn(background));
                    assert!(ratio >= MIN_CONTRAST, "{preset:?} {key:?}: {ratio}");
                }
            }
        }
    }

    #[test]
    fn a_match_color_chosen_by_the_user_is_kept() {
        let config = ThemeConfig {
            preset: ThemePreset::CatppuccinLatte,
            colors: [(ThemeColor::PickerMatch, 0xdf8e1dff)].into(),
        };

        let theme = PickerTheme::new(Theme::new(&config), &config.colors);

        assert_eq!(theme.color(ThemeColor::PickerMatch), rgba(0xdf8e1dff));
    }

    #[test]
    fn a_narrow_window_keeps_the_name_and_the_line_of_a_workspace_symbol() {
        let name = "fn     NewUserAccountRepository  repository";
        let location = "internal/infrastructure/persistence/user_account_repository.go:1234";

        let fitted = fit_symbol_row(symbol_row(name, location, &[]), 70).label;

        assert!(fitted.chars().count() <= 70, "{fitted}");
        assert!(
            fitted.starts_with("fn     NewUserAccountRepository"),
            "{fitted}"
        );
        assert!(fitted.ends_with("_repository.go:1234"), "{fitted}");
    }

    #[test]
    fn highlights_stay_on_the_same_characters_of_a_shortened_workspace_symbol() {
        // 名前の `n` と `W`、位置の `d` と `4`。
        let full = symbol_row(
            "fn     NewThing",
            "some/long/dir/thing.go:4",
            &[7, 9, 27, 40],
        );
        assert_eq!(highlighted(&full), "Nwd4");

        for (columns, expected) in [
            // 全体が収まる。
            (60, "Nwd4"),
            // 位置の前を省略する。
            (36, "Nwd4"),
            // 名前の後ろも省略する。
            (22, "N4"),
        ] {
            let fitted = fit_symbol_row(full.clone(), columns);

            assert_eq!(highlighted(&fitted), expected, "{}", fitted.label);
        }
    }

    #[test]
    fn a_narrow_window_keeps_the_file_name_and_line_of_a_definition() {
        let label =
            "internal/infrastructure/persistence/repository/user_account_repository.go:1234";
        // 幅400pxのウィンドウと、ピッカーの文字の1セルの幅。
        let columns = row_columns(400.0, 7.2);

        let fitted = fit_row(row(label, &[]), columns).label;

        assert!(
            fitted.chars().count() as f32 * 7.2 <= 400.0 - 58.0,
            "{fitted}"
        );
        assert!(fitted.starts_with('…'), "{fitted}");
        assert!(
            fitted.ends_with("/user_account_repository.go:1234"),
            "{fitted}"
        );
    }

    #[test]
    fn highlights_stay_on_the_same_characters_of_a_shortened_definition() {
        for (label, columns, highlights, expected) in [
            ("a_long_directory/name.go:1", 12, &[0, 17, 18][..], "na"),
            // 全角の1文字を省略して、文字数が変わらない場合。
            ("界abc", 4, &[0, 1][..], "a"),
            ("short.go:1", 12, &[0, 6][..], "sg"),
        ] {
            let fitted = fit_row(row(label, highlights), columns);

            let highlighted: String = fitted
                .highlights
                .iter()
                .filter_map(|&index| fitted.label.chars().nth(index))
                .collect();
            assert_eq!(highlighted, expected, "{}", fitted.label);
        }
    }
}
