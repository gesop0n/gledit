//! 本文のペインとGitビューの上部に置くタブ一覧と、タブ一覧のないペインの見出しの描画
//! （ADR-0023、ADR-0040、ADR-0055）。

use gledit_core::{PaneId, TabSummary, ThemeColor};
use gpui::{Bounds, Div, Font, FontWeight, Hsla, Pixels, Rgba, Window, div, prelude::*, px, rems};

use crate::pane_layout::{HeaderLayout, header_layout};
use crate::theme::tokens::{CHROME_FONT_FAMILY, HAIRLINE_PX, SPACE_MD_PX, SPACE_SM_PX};
use crate::{GleditAppView, layout, plain_run};

/// 未保存を示すドットの直径。
const DIRTY_DOT_PX: f32 = 6.0;
/// タブと見出しの文字の大きさ。
const TAB_FONT_REMS: f32 = 0.75;
const CONFLICT_BADGE: &str = "[CONFLICT]";
const DELETED_BADGE: &str = "[DEL]";

/// ディスクとの食い違いのバッジの幅。帯にバッジが収まるかを描画の前に調べるために測る。
#[derive(Debug, Clone, Copy)]
pub(crate) struct BadgeWidths {
    conflict: Pixels,
    deleted: Pixels,
}

impl BadgeWidths {
    pub(crate) fn measure(window: &Window) -> Self {
        let font = Font {
            weight: FontWeight::SEMIBOLD,
            ..layout::font(CHROME_FONT_FAMILY)
        };
        let font_size = rems(TAB_FONT_REMS).to_pixels(window.rem_size());
        let width = |badge: &'static str| {
            let run = plain_run(badge.len(), &font, Hsla::default());
            window
                .text_system()
                .shape_line(badge.into(), font_size, &[run], None)
                .width
        };
        Self {
            conflict: width(CONFLICT_BADGE),
            deleted: width(DELETED_BADGE),
        }
    }
}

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

    /// `area` の上部に置く、`tabs` のタブ一覧や見出しの配置。
    pub(crate) fn header_layout_for(
        &self,
        area: Bounds<Pixels>,
        tabs: &[TabSummary],
    ) -> HeaderLayout {
        header_layout(area, self.fullscreen, self.badge_end(tabs))
    }

    /// タブを縮め切った状態の、一覧の左端から最も右のバッジの右端までの幅。バッジがなければ0。
    /// 寸法は `tab` と `title_and_indicators` の組み立てに合わせる。
    fn badge_end(&self, tabs: &[TabSummary]) -> Pixels {
        let mut left = px(0.0);
        let mut end = px(0.0);
        for tab in tabs {
            let badge = disk_badge(tab.external_conflict, tab.deleted).map(|(label, _)| {
                if label == DELETED_BADGE {
                    self.badge_widths.deleted
                } else {
                    self.badge_widths.conflict
                }
            });
            if tab.dirty || badge.is_some() {
                left += px(SPACE_SM_PX);
                if tab.dirty {
                    left += px(DIRTY_DOT_PX);
                }
                if let Some(width) = badge {
                    if tab.dirty {
                        left += px(SPACE_SM_PX);
                    }
                    left += width;
                    end = left;
                }
                left += px(SPACE_MD_PX);
            }
            // タブの右の境界線。
            left += px(HAIRLINE_PX);
        }
        end
    }

    /// タブ一覧。`header.inset` の幅は、信号ボタンを避けてタブを置かない。非アクティブな
    /// ウィンドウでは、選択中のタブの文字も控えめにする。
    pub(crate) fn tab_bar(
        &self,
        tabs: Vec<TabSummary>,
        header: HeaderLayout,
        window_active: bool,
    ) -> Div {
        // 透過する色が重なって濃くならないように、全体は塗らず、選択していないタブと残りの部分を
        // それぞれ塗る。
        let blank = || {
            div()
                .h_full()
                .bg(self.theme.color(ThemeColor::TabInactiveBackground))
                .border_b_1()
                .border_color(self.theme.color(ThemeColor::PanelBorder))
        };
        let row = div()
            .flex()
            .h(header.height)
            .overflow_hidden()
            .font_family(CHROME_FONT_FAMILY)
            .text_size(rems(TAB_FONT_REMS))
            .when(header.inset > px(0.0), |this| {
                this.child(blank().flex_none().w(header.inset))
            })
            .children(tabs.into_iter().map(|tab| self.tab(tab, window_active)))
            // タブのない部分にも、本文との境界線を引く。
            .child(blank().flex_1());
        self.below_traffic_lights(row, header.spacer)
    }

    /// タブ一覧を表示しないペインの、上部の帯に置くファイルの見出し（ADR-0055）。
    /// 非アクティブなウィンドウでは、文字を控えめにする。
    pub(crate) fn title_band(
        &self,
        tab: Option<TabSummary>,
        header: HeaderLayout,
        window_active: bool,
    ) -> Div {
        let text_color = self.title_color(window_active);
        let band = div()
            .flex()
            .items_center()
            .h(header.height)
            .overflow_hidden()
            .whitespace_nowrap()
            .pl(header.inset)
            .bg(self.theme.color(ThemeColor::TabInactiveBackground))
            .border_b_1()
            .border_color(self.theme.color(ThemeColor::PanelBorder))
            .font_family(CHROME_FONT_FAMILY)
            .text_size(rems(TAB_FONT_REMS))
            .children(tab.map(|tab| self.title_and_indicators(tab, text_color)));
        self.below_traffic_lights(band, header.spacer)
    }

    /// 帯を信号ボタンの下に置く場合は、上に `spacer` の高さの空の帯を重ねる。
    fn below_traffic_lights(&self, header: Div, spacer: Pixels) -> Div {
        if spacer <= px(0.0) {
            return header;
        }
        let empty = div()
            .flex_none()
            .h(spacer)
            .bg(self.theme.color(ThemeColor::TabInactiveBackground));
        div().flex().flex_col().child(empty).child(header)
    }

    /// ファイル名の文字の色。`emphasized` でなければ控えめにする。
    fn title_color(&self, emphasized: bool) -> Rgba {
        if emphasized {
            self.theme.color(ThemeColor::Text)
        } else {
            self.theme.inactive_tab_text()
        }
    }

    fn tab(&self, tab: TabSummary, window_active: bool) -> Div {
        let active = tab.active;
        let marked = tab.dirty || tab.external_conflict || tab.deleted;
        self.title_and_indicators(tab, self.title_color(active && window_active))
            .h_full()
            .border_r_1()
            .border_color(self.theme.color(ThemeColor::PanelBorder))
            // 選択中のタブと印のあるタブはタイトルを読めるように、ほかのタブから先に縮める。
            .when(!active && !marked, |this| this.flex_shrink(2.0))
            .map(|this| {
                if !active {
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
    }

    /// タイトルと、未保存のドットやディスクとの食い違いのバッジ。
    fn title_and_indicators(&self, tab: TabSummary, text_color: Rgba) -> Div {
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
            .whitespace_nowrap()
            .text_color(text_color)
            .child(title)
            .children(indicators)
    }
}

/// タブに付ける、ディスクとの食い違いのバッジの文言と色。
fn disk_badge(external_conflict: bool, deleted: bool) -> Option<(&'static str, ThemeColor)> {
    // 削除されたファイルも食い違いに含まれるため、削除を先に判定する。
    if deleted {
        Some((DELETED_BADGE, ThemeColor::StatusDeleted))
    } else if external_conflict {
        Some((CONFLICT_BADGE, ThemeColor::StatusConflict))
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
