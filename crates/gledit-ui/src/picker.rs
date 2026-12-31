//! ファイル名検索、タブ一覧、プロジェクトGrepのオーバーレイの描画（ADR-0010、ADR-0011、ADR-0019）。

use std::ops::Range;

use gledit_core::{Overlay, PickerRow, PickerState, ThemeColor};
use gpui::{
    Entity, FontWeight, HighlightStyle, Hsla, IntoElement, ParentElement, Styled, StyledText, div,
    prelude::*, px,
};

use crate::theme::Theme;
use crate::{COMMAND_FONT_SIZE_PX, GleditAppView, InputField, disk_flag, input_line_element};

const PANEL_WIDTH_PX: f32 = 640.0;
const PANEL_TOP_PX: f32 = 32.0;
const ROW_HEIGHT_PX: f32 = 22.0;
const MAX_ROWS: usize = 12;
/// 見出し、検索欄、下部の表示と余白の高さ。
const PANEL_CHROME_PX: f32 = 96.0;

impl GleditAppView {
    /// ピッカーが開いていれば、本文の上に重ねるパネルを返す。
    pub(crate) fn picker_overlay(
        &mut self,
        view: Entity<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let overlay = self.workspace.overlay()?;
        let state = self.workspace.picker()?;
        let capacity = self.picker_row_capacity();
        self.layout
            .scroll_picker_to(state.selected.unwrap_or(0), capacity, state.matched);
        let top = self.layout.picker_scroll_top;
        let rows = self.workspace.picker_rows(top..top + capacity);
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
                .px_4()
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
    };
    let loading = if state.loading { "Loading…  " } else { "" };
    let truncated = if state.truncated { "Truncated  " } else { "" };
    let count = match overlay {
        // Grepには絞り込み前の件数がない。
        Overlay::GrepPicker if state.filtering => "Searching…".to_string(),
        Overlay::GrepPicker => state.matched.to_string(),
        Overlay::FilePicker | Overlay::BufferPicker => {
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
    let highlights = highlight_ranges(&row.label, &row.highlights);
    let style = HighlightStyle {
        color: Some(Hsla::from(theme.color(ThemeColor::PickerMatch))),
        font_weight: Some(FontWeight::BOLD),
        ..Default::default()
    };
    div()
        .flex()
        .items_center()
        .h(px(ROW_HEIGHT_PX))
        .px_3()
        .overflow_hidden()
        .whitespace_nowrap()
        .when(row.selected, |this| {
            this.bg(theme.color(ThemeColor::SelectedRow))
        })
        .child(
            StyledText::new(row.label)
                .with_highlights(highlights.into_iter().map(|range| (range, style))),
        )
        .child(flags)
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
