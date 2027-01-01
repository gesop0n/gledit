//! 本文のペインとGitビューの上部に置くタブ一覧の描画（ADR-0023、ADR-0040）。

use gledit_core::{PaneId, TabSummary, ThemeColor};
use gpui::{Div, FontWeight, div, prelude::*, px};

use crate::GleditAppView;
use crate::pane_layout::TAB_BAR_HEIGHT_PX;
use crate::theme::tokens::{CHROME_FONT_FAMILY, SPACE_MD_PX, SPACE_SM_PX};

/// 未保存を示すドットの直径。
const DIRTY_DOT_PX: f32 = 6.0;

impl GleditAppView {
    /// 画面を分割しているか、`pane` のタブが2つ以上あるときに、ペインの上部にタブ一覧を
    /// 表示する。
    pub(crate) fn shows_tab_bar(&self, pane: PaneId) -> bool {
        self.workspace.pane_tree().panes().len() > 1
            || self
                .workspace
                .pane_tabs(pane)
                .is_some_and(|tabs| tabs.len() > 1)
    }

    pub(crate) fn tab_bar(&self, tabs: Vec<TabSummary>) -> Div {
        // 透過する色が重なって濃くならないように、全体は塗らず、選択していないタブと残りの部分を
        // それぞれ塗る。
        div()
            .flex()
            .h(px(TAB_BAR_HEIGHT_PX))
            .overflow_hidden()
            .font_family(CHROME_FONT_FAMILY)
            .text_xs()
            .children(tabs.into_iter().map(|tab| self.tab(tab)))
            // タブのない部分にも、本文との境界線を引く。
            .child(
                div()
                    .flex_1()
                    .h_full()
                    .bg(self.theme.color(ThemeColor::TabInactiveBackground))
                    .border_b_1()
                    .border_color(self.theme.color(ThemeColor::PanelBorder)),
            )
    }

    fn tab(&self, tab: TabSummary) -> Div {
        let text_color = if tab.active {
            self.theme.color(ThemeColor::Text)
        } else {
            self.theme.inactive_tab_text()
        };
        let dirty_dot = tab.dirty.then(|| {
            div()
                .flex_none()
                .size(px(DIRTY_DOT_PX))
                .rounded_full()
                .bg(self.theme.color(ThemeColor::DiffModified))
        });
        let badge = disk_badge(tab.external_conflict, tab.deleted).map(|(label, color)| {
            div()
                .flex_none()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(self.theme.color(color))
                .child(label)
        });
        let marked = dirty_dot.is_some() || badge.is_some();
        let indicators = marked.then(|| {
            // 左右の余白は、タイトルがなくなってもドットとバッジが境界線に接しない幅にする。
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(SPACE_SM_PX))
                .pl(px(SPACE_SM_PX))
                .pr(px(SPACE_MD_PX))
                .children(dirty_dot)
                .children(badge)
        });
        // グリッドの `minmax(0, 1fr)` の列は、タブの最小の幅に中身の幅を含めない。幅が足りない
        // 場合はタイトルと余白が縮み、ドットとバッジは残る。
        let title = div().grid().grid_cols(1).min_w_0().child(
            div()
                .pl(px(SPACE_MD_PX))
                .when(!marked, |this| this.pr(px(SPACE_MD_PX)))
                .child(div().truncate().text_center().child(tab.title)),
        );
        div()
            .flex()
            .items_center()
            .h_full()
            .whitespace_nowrap()
            .border_r_1()
            .border_color(self.theme.color(ThemeColor::PanelBorder))
            // 選択中のタブと印のあるタブはタイトルを読めるように、ほかのタブから先に縮める。
            .when(!tab.active && !marked, |this| this.flex_shrink(2.0))
            .map(|this| {
                if !tab.active {
                    this.bg(self.theme.color(ThemeColor::TabInactiveBackground))
                        .border_b_1()
                } else if self.theme.color(ThemeColor::TabActiveBackground)
                    != self.theme.color(ThemeColor::Background)
                {
                    this.bg(self.theme.color(ThemeColor::TabActiveBackground))
                } else {
                    // 本文と同じ色は塗らない。本文の背景はルートの要素が塗っているため、重ねると
                    // 透過する色が濃くなる。
                    this
                }
            })
            .text_color(text_color)
            .child(title)
            .children(indicators)
    }
}

/// タブに付ける、ディスクとの食い違いのバッジの文言と色。
fn disk_badge(external_conflict: bool, deleted: bool) -> Option<(&'static str, ThemeColor)> {
    // 削除されたファイルも食い違いに含まれるため、削除を先に判定する。
    if deleted {
        Some(("[DEL]", ThemeColor::StatusDeleted))
    } else if external_conflict {
        Some(("[CONFLICT]", ThemeColor::StatusConflict))
    } else {
        None
    }
}

/// ステータスバーとピッカーの名前に付ける、ディスクとの食い違いの表示。
pub(crate) fn disk_flag(external_conflict: bool, deleted: bool) -> &'static str {
    if deleted {
        " [DELETED]"
    } else if external_conflict {
        " [CONFLICT]"
    } else {
        ""
    }
}
