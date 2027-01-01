//! 本文のペインとGitビューの上部に置くタブ一覧の描画（ADR-0023）。

use gledit_core::{PaneId, TabSummary, ThemeColor};
use gpui::{Div, div, prelude::*, px};

use crate::GleditAppView;
use crate::pane_layout::TAB_BAR_HEIGHT_PX;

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
        div()
            .flex()
            .h(px(TAB_BAR_HEIGHT_PX))
            .overflow_hidden()
            .bg(self.theme.color(ThemeColor::StatusBackground))
            .text_xs()
            .children(tabs.into_iter().map(|tab| {
                let dirty_flag = if tab.dirty { " [+]" } else { "" };
                let disk_flag = disk_flag(tab.external_conflict, tab.deleted);
                let fg = if tab.active {
                    ThemeColor::Text
                } else {
                    ThemeColor::GutterForeground
                };
                div()
                    .flex()
                    .items_center()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .px_3()
                    // 非アクティブなタブはタブ一覧の背景のままにする。重ねて塗ると、透過する色が
                    // 濃くなる。
                    .when(tab.active, |this| {
                        this.bg(self.theme.color(ThemeColor::Background))
                    })
                    .text_color(self.theme.color(fg))
                    .child(format!("{}{dirty_flag}{disk_flag}", tab.title))
            }))
    }
}

/// タブ一覧、ステータスバー、ピッカーの名前に付ける、ディスクとの食い違いの表示。
pub(crate) fn disk_flag(external_conflict: bool, deleted: bool) -> &'static str {
    if deleted {
        " [DELETED]"
    } else if external_conflict {
        " [CONFLICT]"
    } else {
        ""
    }
}
