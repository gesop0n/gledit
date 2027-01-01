//! 画面分割の各ペインの矩形と、ポインタ位置の判定（ADR-0023）。

use gledit_core::{PaneId, PaneTree};
use gpui::{Bounds, Pixels, Point, point, px, size};

use crate::theme::tokens::{TITLEBAR_HEIGHT_PX, TRAFFIC_LIGHT_RESERVE_PX};

pub const DIVIDER_WIDTH_PX: f32 = 1.0;
pub const TAB_BAR_HEIGHT_PX: f32 = 24.0;

/// 1つのペインの位置。
pub struct PaneFrame {
    pub pane: PaneId,
    /// 区切り線を除いた、タブバーを含むペインの領域。
    pub bounds: Bounds<Pixels>,
    /// 左や上のペインとの区切り線。
    pub dividers: Vec<Bounds<Pixels>>,
}

/// `area` を `tree` の配置で分ける。順序は [`PaneTree::layout`] と同じ。
pub fn pane_frames(area: Bounds<Pixels>, tree: &PaneTree) -> Vec<PaneFrame> {
    let (width, height) = (f32::from(area.size.width), f32::from(area.size.height));
    // 隣り合うペインの境界が一致し、区切り線がにじまないように、整数のピクセルにそろえる。
    let x = |ratio: f32| area.left() + px((ratio * width).round());
    let y = |ratio: f32| area.top() + px((ratio * height).round());
    let divider = px(DIVIDER_WIDTH_PX);
    tree.layout()
        .into_iter()
        .map(|(pane, rect)| {
            let (left, top) = (x(rect.x), y(rect.y));
            let outer = Bounds::from_corners(
                point(left, top),
                point(x(rect.x + rect.width), y(rect.y + rect.height)),
            );
            let mut inner = outer.origin;
            let mut dividers = Vec::new();
            if rect.x > 0.0 {
                dividers.push(Bounds::new(outer.origin, size(divider, outer.size.height)));
                inner.x = (inner.x + divider).min(outer.right());
            }
            if rect.y > 0.0 {
                dividers.push(Bounds::new(outer.origin, size(outer.size.width, divider)));
                inner.y = (inner.y + divider).min(outer.bottom());
            }
            PaneFrame {
                pane,
                bounds: Bounds::from_corners(inner, outer.bottom_right()),
                dividers,
            }
        })
        .collect()
}

/// 上端が `top` の領域の、上部に置く帯の高さ。ウィンドウの上端に接する帯は、macOSの統合
/// タイトルバーを兼ねる（ADR-0055）。
pub fn header_height(top: Pixels) -> Pixels {
    px(if top <= px(0.0) {
        TITLEBAR_HEIGHT_PX
    } else {
        TAB_BAR_HEIGHT_PX
    })
}

/// 左端が `left` の帯で、信号ボタンを避けるために左に空ける幅。信号ボタンは、ウィンドウの
/// 上端に接する帯にだけ重なる。全画面の表示では、信号ボタンがないため空けない。
pub fn titlebar_inset(top: Pixels, left: Pixels, fullscreen: bool) -> Pixels {
    if fullscreen || top > px(0.0) {
        return px(0.0);
    }
    (px(TRAFFIC_LIGHT_RESERVE_PX) - left).max(px(0.0))
}

/// ペインやタブ一覧の、上部の帯の配置。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HeaderLayout {
    /// 帯を信号ボタンの下に置く場合に、帯の上に空ける高さ。
    pub spacer: Pixels,
    /// タブ一覧や見出しの高さ。
    pub height: Pixels,
    /// タブ一覧や見出しの左に空ける幅。
    pub inset: Pixels,
}

/// `area` の上部の帯の配置。`badge_end` は、タブを縮め切った状態の、帯の左端から最も右の
/// バッジの右端までの幅。信号ボタンを避けた残りにバッジが収まらない場合は、帯を信号ボタンの
/// 下に置く（ADR-0040、ADR-0055）。
pub fn header_layout(area: Bounds<Pixels>, fullscreen: bool, badge_end: Pixels) -> HeaderLayout {
    let inset = titlebar_inset(area.top(), area.left(), fullscreen);
    if inset > px(0.0) && badge_end > area.size.width - inset {
        return HeaderLayout {
            spacer: px(TITLEBAR_HEIGHT_PX),
            height: px(TAB_BAR_HEIGHT_PX),
            inset: px(0.0),
        };
    }
    HeaderLayout {
        spacer: px(0.0),
        height: header_height(area.top()),
        inset,
    }
}

/// ペインのうち、ガターと本文を置く領域。上部の帯の下になる。
pub fn below_header(pane: Bounds<Pixels>, header: HeaderLayout) -> Bounds<Pixels> {
    let top = (pane.top() + header.spacer + header.height).min(pane.bottom());
    Bounds::from_corners(point(pane.left(), top), pane.bottom_right())
}

/// `position` を含むペイン。区切り線の上とペインの外では `None`。
pub fn pane_at(
    panes: impl IntoIterator<Item = (PaneId, Bounds<Pixels>)>,
    position: Point<Pixels>,
) -> Option<PaneId> {
    panes
        .into_iter()
        .find(|(_, bounds)| {
            (bounds.left()..bounds.right()).contains(&position.x)
                && (bounds.top()..bounds.bottom()).contains(&position.y)
        })
        .map(|(pane, _)| pane)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gledit_core::SplitAxis;

    fn leaf(id: u64) -> Box<PaneTree> {
        Box::new(PaneTree::Leaf(PaneId(id)))
    }

    /// 左に1、右を上下に分けて2と3を並べる。
    fn tree() -> PaneTree {
        PaneTree::Split {
            axis: SplitAxis::Vertical,
            ratio: 0.5,
            first: leaf(1),
            second: Box::new(PaneTree::Split {
                axis: SplitAxis::Horizontal,
                ratio: 0.5,
                first: leaf(2),
                second: leaf(3),
            }),
        }
    }

    fn rect(left: f32, top: f32, right: f32, bottom: f32) -> Bounds<Pixels> {
        Bounds::from_corners(point(px(left), px(top)), point(px(right), px(bottom)))
    }

    #[test]
    fn panes_share_whole_pixel_edges_and_leave_one_pixel_for_each_divider() {
        let frames = pane_frames(rect(0.0, 10.0, 401.0, 311.0), &tree());

        let bounds: Vec<_> = frames.iter().map(|frame| frame.bounds).collect();
        assert_eq!(
            bounds,
            [
                rect(0.0, 10.0, 201.0, 311.0),
                rect(202.0, 10.0, 401.0, 161.0),
                rect(202.0, 162.0, 401.0, 311.0),
            ]
        );
        let dividers: Vec<_> = frames.into_iter().map(|frame| frame.dividers).collect();
        assert_eq!(
            dividers,
            [
                vec![],
                vec![rect(201.0, 10.0, 202.0, 161.0)],
                vec![
                    rect(201.0, 161.0, 202.0, 311.0),
                    rect(201.0, 161.0, 401.0, 162.0),
                ],
            ]
        );
    }

    #[test]
    fn the_pointer_selects_the_pane_under_it_and_no_pane_on_a_divider_or_outside() {
        let frames = pane_frames(rect(0.0, 0.0, 400.0, 300.0), &tree());
        let at = |x: f32, y: f32| {
            pane_at(
                frames.iter().map(|frame| (frame.pane, frame.bounds)),
                point(px(x), px(y)),
            )
        };

        assert_eq!(at(0.0, 0.0), Some(PaneId(1)));
        assert_eq!(at(199.5, 299.0), Some(PaneId(1)));
        assert_eq!(at(201.0, 0.0), Some(PaneId(2)));
        assert_eq!(at(300.0, 149.5), Some(PaneId(2)));
        assert_eq!(at(300.0, 151.0), Some(PaneId(3)));
        assert_eq!(at(200.5, 20.0), None);
        assert_eq!(at(300.0, 150.5), None);
        assert_eq!(at(300.0, 300.0), None);
    }

    #[test]
    fn the_header_takes_the_top_of_a_pane_without_going_below_it() {
        let lower = rect(10.0, 20.0, 110.0, 120.0);
        let uppermost = rect(10.0, 0.0, 110.0, 120.0);
        let below = |pane| below_header(pane, header_layout(pane, false, px(0.0)));

        assert_eq!(below(lower), rect(10.0, 44.0, 110.0, 120.0));
        assert_eq!(below(uppermost), rect(10.0, 28.0, 110.0, 120.0));
        assert_eq!(
            below(rect(0.0, 0.0, 100.0, 10.0)),
            rect(0.0, 10.0, 100.0, 10.0)
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_header_moves_below_the_traffic_lights_when_its_badges_do_not_fit_beside_them() {
        let pane = rect(0.0, 0.0, 120.0, 300.0);
        let placed = |fullscreen, badge_end| {
            let header = header_layout(pane, fullscreen, px(badge_end));
            (f32::from(header.inset), below_header(pane, header).top())
        };

        assert_eq!(placed(false, 42.0), (78.0, px(28.0)));
        assert_eq!(placed(false, 43.0), (0.0, px(52.0)));
        // 全画面には信号ボタンがない。
        assert_eq!(placed(true, 43.0), (0.0, px(28.0)));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn only_the_part_of_the_top_band_under_the_traffic_lights_is_left_empty() {
        let inset = |top: f32, left: f32, fullscreen| {
            f32::from(titlebar_inset(px(top), px(left), fullscreen))
        };

        assert_eq!(inset(0.0, 0.0, false), 78.0);
        // サイドバーの開閉の途中は、サイドバーが覆っていない分だけを空ける。
        assert_eq!(inset(0.0, 25.0, false), 53.0);
        assert_eq!(inset(0.0, 240.0, false), 0.0);
        assert_eq!(inset(150.0, 0.0, false), 0.0);
        assert_eq!(inset(0.0, 0.0, true), 0.0);
    }
}
