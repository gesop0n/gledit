//! ファイル名検索、タブ一覧、プロジェクトGrep、位置の候補、診断の一覧のオーバーレイの描画
//! （ADR-0010、ADR-0011、ADR-0019、ADR-0024、ADR-0030、ADR-0034）。

use std::ops::Range;

use gledit_core::{
    DiagnosticSeverity, DisplayLine, LocationPickerKind, Overlay, PickerDiagnostic, PickerRow,
    PickerState, ThemeColor, fit_path,
};
use gpui::{
    Entity, FontWeight, HighlightStyle, Hsla, IntoElement, ParentElement, Styled, StyledText,
    Window, div, prelude::*, px,
};

use crate::tab_bar::disk_flag;
use crate::theme::Theme;
use crate::{COMMAND_FONT_SIZE_PX, GleditAppView, InputField, input_line_element};

const PANEL_WIDTH_PX: f32 = 640.0;
const PANEL_BORDER_PX: f32 = 1.0;
/// パネルと、重ねる領域の左右の端との余白。
const OVERLAY_PADDING_PX: f32 = 16.0;
/// 候補の行の左右の余白。
const ROW_PADDING_PX: f32 = 12.0;
const PANEL_TOP_PX: f32 = 32.0;
const ROW_HEIGHT_PX: f32 = 22.0;
const MAX_ROWS: usize = 12;
/// 見出し、検索欄、下部の表示と余白の高さ。
const PANEL_CHROME_PX: f32 = 96.0;
/// 診断の行の先頭に描く、重要度の文字と空白の表示列数。
const SEVERITY_COLUMNS: usize = 3;

impl GleditAppView {
    /// ピッカーが開いていれば、本文の上に重ねるパネルを返す。
    pub(crate) fn picker_overlay(
        &mut self,
        window: &Window,
        view: Entity<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let overlay = self.workspace.overlay()?;
        let state = self.workspace.picker()?;
        let capacity = self.picker_row_capacity();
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
            Overlay::FilePicker | Overlay::BufferPicker | Overlay::GrepPicker => {}
        }
        let theme = &self.theme;
        let muted = theme.color(ThemeColor::GutterForeground);

        let panel = div()
            .flex()
            .flex_col()
            .w(px(PANEL_WIDTH_PX))
            .max_w_full()
            .py_2()
            .gap_1()
            .bg(theme.color(ThemeColor::PanelBackground))
            .border_1()
            .border_color(theme.color(ThemeColor::PanelBorder))
            .rounded_md()
            .shadow_lg()
            .text_size(px(COMMAND_FONT_SIZE_PX))
            .text_color(theme.color(ThemeColor::Text))
            .font_family(self.layout.font.family.clone())
            .occlude()
            .child(header(overlay, &state, theme))
            .child(
                div()
                    .px_3()
                    .py_1()
                    .bg(theme.color(ThemeColor::StatusBackground))
                    .child(input_line_element(view, InputField::PickerQuery).w_full()),
            )
            .children(rows.into_iter().map(|row| row_element(row, theme)))
            .children(
                footer(overlay, &state)
                    .map(|message| div().px_3().text_color(muted).child(message)),
            );

        Some(
            div()
                .absolute()
                .inset_0()
                .flex()
                .justify_center()
                .items_start()
                .pt(px(PANEL_TOP_PX))
                .px(px(OVERLAY_PADDING_PX))
                .child(panel),
        )
    }

    /// 本文の領域に収まる候補の行数。
    fn picker_row_capacity(&self) -> usize {
        let Some(bounds) = self.layout.last_viewport_bounds else {
            return MAX_ROWS;
        };
        let height: f32 = bounds.size.height.into();
        let rows = (height - PANEL_TOP_PX - PANEL_CHROME_PX) / ROW_HEIGHT_PX;
        (rows.max(1.0) as usize).min(MAX_ROWS)
    }
}

fn header(overlay: Overlay, state: &PickerState, theme: &Theme) -> impl IntoElement + use<> {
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
    };
    let loading = if state.loading { "Loading…  " } else { "" };
    let truncated = if state.truncated { "Truncated  " } else { "" };
    let count = match overlay {
        // Grepには絞り込み前の件数がない。
        Overlay::GrepPicker if state.filtering => "Searching…".to_string(),
        Overlay::GrepPicker => state.matched.to_string(),
        Overlay::LocationPicker(_) | Overlay::DiagnosticsPicker
            if state.truncated && state.matched == state.total =>
        {
            format!("{}+", state.total)
        }
        Overlay::LocationPicker(_) | Overlay::DiagnosticsPicker if state.truncated => {
            format!("{}/{}+", state.matched, state.total)
        }
        Overlay::FilePicker
        | Overlay::BufferPicker
        | Overlay::LocationPicker(_)
        | Overlay::DiagnosticsPicker => {
            format!("{}/{}", state.matched, state.total)
        }
    };
    div()
        .flex()
        .justify_between()
        .px_3()
        .text_color(theme.color(ThemeColor::GutterForeground))
        .child(title)
        .child(format!("{loading}{truncated}{count}"))
}

fn footer(overlay: Overlay, state: &PickerState) -> Option<String> {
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

fn row_element(row: PickerRow, theme: &Theme) -> impl IntoElement + use<> {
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
        .flex()
        .items_center()
        .h(px(ROW_HEIGHT_PX))
        .px(px(ROW_PADDING_PX))
        .overflow_hidden()
        .whitespace_nowrap()
        .when(row.selected, |this| {
            this.bg(theme.color(ThemeColor::SelectedRow))
        })
        .child(StyledText::new(prefix + &row.label).with_highlights(highlights))
        .child(flags)
}

/// 診断の行の先頭に描く文字と、その色。`Information` と `Hint` には診断の色がないため、
/// 控えめな色にする。
fn severity_mark(severity: DiagnosticSeverity) -> (&'static str, ThemeColor) {
    match severity {
        DiagnosticSeverity::Error => ("E", ThemeColor::DiagnosticError),
        DiagnosticSeverity::Warning => ("W", ThemeColor::DiagnosticWarning),
        DiagnosticSeverity::Information => ("I", ThemeColor::GutterForeground),
        DiagnosticSeverity::Hint => ("H", ThemeColor::GutterForeground),
    }
}

/// 幅 `window_width` のウィンドウで、候補の行に収まる表示列数。
fn row_columns(window_width: f32, cell_width: f32) -> usize {
    let panel = (window_width - 2.0 * OVERLAY_PADDING_PX).min(PANEL_WIDTH_PX);
    let text = panel - 2.0 * (PANEL_BORDER_PX + ROW_PADDING_PX);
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
    use super::*;

    fn row(label: &str, highlights: &[usize]) -> PickerRow {
        PickerRow {
            label: label.to_string(),
            highlights: highlights.to_vec(),
            selected: false,
            dirty: false,
            external_conflict: false,
            deleted: false,
            diagnostic: None,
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
