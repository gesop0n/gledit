//! 複数ファイルの編集を適用する前の確認画面の描画（ADR-0040、ADR-0041、ADR-0056）。

use gledit_core::{DiagnosticSeverity, EditReview, PreviewFile, ThemeColor, fit_path};
use gpui::{
    AnyElement, Div, FontWeight, IntoElement, ParentElement, SharedString, Styled, Window, div,
    prelude::*, px,
};

use crate::picker::{PickerTheme, row_columns, severity_mark};
use crate::theme::tokens::{
    ACCENT_WIDTH_PX, CHROME_FONT_FAMILY, HAIRLINE_PX, RADIUS_LG_PX, SPACE_LG_PX, SPACE_MD_PX,
    SPACE_SM_PX, TITLEBAR_HEIGHT_PX,
};
use crate::{COMMAND_FONT_SIZE_PX, GleditAppView};

const PANEL_WIDTH_PX: f32 = 640.0;
const OVERLAY_PADDING_PX: f32 = 16.0;
/// 上端のペインの帯と、パネルの間に空ける高さ。
const PANEL_GAP_PX: f32 = 4.0;
const ROW_HEIGHT_PX: f32 = 22.0;
const HEADER_HEIGHT_PX: f32 = 28.0;
const FOOTER_HEIGHT_PX: f32 = 26.0;
/// パスと件数の間に空ける表示列数。
const DETAIL_GAP_COLUMNS: usize = 2;
const KEY_HINTS: &str = "y/Enter apply · n/Esc cancel · j/k select";
const SCOPE: &str = "Multi-file edit";

impl GleditAppView {
    /// 本文の上に重ねる確認画面。確認を待っていなければ `None`。
    pub(crate) fn edit_preview_overlay(&self, window: &Window) -> Option<AnyElement> {
        let review = self.workspace.edit_review()?;
        let theme = PickerTheme::new(self.theme.clone(), &self.workspace.config().theme.colors);
        let cell_width =
            self.layout.cell_width * COMMAND_FONT_SIZE_PX / f32::from(self.layout.font_size);
        let columns = row_columns(f32::from(window.viewport_size().width), cell_width);
        // 帯は、信号ボタンを避けて統合タイトルバーの下に下がることがある。
        let headers = f32::from(self.layout.headers_height());
        let panel_top = headers.max(TITLEBAR_HEIGHT_PX) + PANEL_GAP_PX;
        // 警告の行も候補の下に描くため、メッセージの行がある場合と同じ行数にする。
        let capacity = self.overlay_row_capacity(panel_top, true);
        let top = (review.selected + 1).saturating_sub(capacity);
        let panel = panel(
            &review,
            top..top + capacity,
            columns,
            &theme,
            self.layout.font.family.clone(),
        );
        Some(
            div()
                .absolute()
                .inset_0()
                .flex()
                .justify_center()
                .items_start()
                .pt(px(panel_top))
                .px(px(OVERLAY_PADDING_PX))
                .child(panel.occlude())
                .into_any_element(),
        )
    }
}

fn panel(
    review: &EditReview<'_>,
    shown: std::ops::Range<usize>,
    columns: usize,
    theme: &PickerTheme,
    font_family: SharedString,
) -> Div {
    let border = theme.color(ThemeColor::PopupBorder);
    let files = &review.preview.files;
    let rows = files
        .iter()
        .enumerate()
        .skip(shown.start)
        .take(shown.len())
        .map(|(index, file)| row(review, file, index == review.selected, columns, theme));
    let warning = review.preview.warning().map(|warning| {
        div()
            .px(px(SPACE_LG_PX))
            .py(px(SPACE_SM_PX))
            .text_color(theme.color(severity_mark(DiagnosticSeverity::Warning).1))
            .child(format!("Warning: {warning}"))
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
        .child(header(review, theme))
        .child(
            div()
                .flex()
                .flex_col()
                .py(px(SPACE_SM_PX))
                .children(rows)
                .children(warning),
        )
        .child(footer(theme))
}

fn header(review: &EditReview<'_>, theme: &PickerTheme) -> Div {
    let summary = format!(
        "{} · {}",
        counted(review.preview.files.len(), "file"),
        counted(review.preview.change_count(), "change"),
    );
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
                .min_w_0()
                .truncate()
                .font_weight(FontWeight::SEMIBOLD)
                .child(review.title.to_string()),
        )
        .child(
            div()
                .flex_none()
                .text_color(theme.color(ThemeColor::GutterForeground))
                .child(summary),
        )
}

fn row(
    review: &EditReview<'_>,
    file: &PreviewFile,
    selected: bool,
    columns: usize,
    theme: &PickerTheme,
) -> Div {
    // 開いていないファイルは保存まで行うため、行ごとに区別する。
    let destination = if file.open {
        "unsaved buffer"
    } else {
        "saved to disk"
    };
    let detail = format!("{}  {destination}", counted(file.changes, "change"));
    let path = file.path.strip_prefix(review.root).unwrap_or(&file.path);
    let path = fit_path(
        &path.display().to_string(),
        columns.saturating_sub(detail.len() + DETAIL_GAP_COLUMNS),
    );
    // 選択行の背景では、控えめな色が読みにくいため、本文の色にする。
    let detail_color = if selected {
        ThemeColor::Text
    } else {
        ThemeColor::GutterForeground
    };
    div()
        .relative()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(SPACE_MD_PX))
        .h(px(ROW_HEIGHT_PX))
        .px(px(SPACE_LG_PX))
        .whitespace_nowrap()
        .when(selected, |row| {
            row.bg(theme.color(ThemeColor::SelectedRow)).child(
                div()
                    .absolute()
                    .left_0()
                    .top_0()
                    .bottom_0()
                    .w(px(ACCENT_WIDTH_PX))
                    .bg(theme.color(ThemeColor::PaneAccent)),
            )
        })
        .child(div().min_w_0().overflow_hidden().child(path))
        .child(
            div()
                .flex_none()
                .text_color(theme.color(detail_color))
                .child(detail),
        )
}

fn footer(theme: &PickerTheme) -> Div {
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
        .child(div().flex_none().child(KEY_HINTS))
        .child(div().min_w_0().truncate().child(SCOPE))
}

fn counted(count: usize, noun: &str) -> String {
    let plural = if count == 1 { "" } else { "s" };
    format!("{count} {noun}{plural}")
}

#[cfg(test)]
mod tests {
    use gledit_core::{ThemeConfig, ThemePreset};

    use super::*;
    use crate::contrast::{MIN_CONTRAST, contrast, drawn};
    use crate::theme::Theme;

    #[test]
    fn preview_text_stays_readable_in_both_presets() {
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
            let header = panel.blend(base.color(ThemeColor::PopupHeaderBackground));
            let selected = panel.blend(base.color(ThemeColor::SelectedRow));
            let warning = severity_mark(DiagnosticSeverity::Warning).1;

            for (key, background) in [
                (ThemeColor::Text, panel),
                (ThemeColor::Text, header),
                (ThemeColor::Text, selected),
                (ThemeColor::GutterForeground, panel),
                (ThemeColor::GutterForeground, header),
                (warning, panel),
            ] {
                let color = background.blend(theme.color(key));
                let ratio = contrast(drawn(color), drawn(background));
                assert!(ratio >= MIN_CONTRAST, "{preset:?} {key:?}: {ratio}");
            }
        }
    }
}
