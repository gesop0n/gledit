//! 読み取り専用のスクロール位置のサム（ADR-0040）。描くだけで、クリックもホイールも受け取らない
//! （ADR-0006）。

use gpui::{Bounds, Context, PaintQuad, Pixels, Rgba, Task, Window, fill, point, px, size};

use crate::GleditAppView;
use crate::motion::{Flash, SCROLL_HOLD, ScrollFlash};
use crate::theme::tokens::SCROLL_THUMB_WIDTH_PX;

/// 長い内容でも位置が見えるサムの高さ。表示する領域がこれより低ければ、領域の高さにする。
const MIN_THUMB_HEIGHT_PX: f32 = 24.0;

/// スクロールする領域が表示している行。
#[derive(Debug, Clone, Copy)]
pub struct ShownLines {
    /// 先頭の行。
    pub top: usize,
    /// 欠けずに収まる行数。
    pub visible: usize,
    /// 全体の行数。
    pub total: usize,
}

/// このフレームで描くサム。
pub struct Thumb {
    quad: PaintQuad,
    fading: bool,
}

impl Thumb {
    /// 内容の上に重ねて描く。薄くしている間は、次のフレームも描き直す。
    pub fn paint(self, window: &mut Window) {
        window.paint_quad(self.quad);
        if self.fading {
            window.request_animation_frame();
        }
    }
}

/// 1つの領域のサムの、フレームをまたいで持つ状態。
pub struct ScrollThumb<K> {
    flash: ScrollFlash<K>,
    /// 静止の時間が過ぎたら描き直させるタスク。置き換えると、前の待ちは取り消される。
    wake: Option<Task<()>>,
}

impl<K> Default for ScrollThumb<K> {
    fn default() -> Self {
        Self {
            flash: ScrollFlash::default(),
            wake: None,
        }
    }
}

impl<K: PartialEq> ScrollThumb<K> {
    /// `content` の `lines` を表示している `area` に、このフレームで描くサム。先頭の行が変わって
    /// から消えるまでの間で、全体が `area` に収まらない場合に返す。
    pub fn frame(
        &mut self,
        content: K,
        lines: ShownLines,
        area: Bounds<Pixels>,
        color: Rgba,
        cx: &mut Context<GleditAppView>,
    ) -> Option<Thumb> {
        let now = cx.background_executor().now();
        let scrolled = self.flash.observe(content, lines.top, now);
        let Some(bounds) = thumb_bounds(lines, area) else {
            self.flash.hide();
            self.wake = None;
            return None;
        };
        let Some(flash) = self.flash.at(now, cx.reduce_motion()) else {
            self.wake = None;
            return None;
        };
        if scrolled {
            let rest = cx.background_executor().timer(SCROLL_HOLD);
            self.wake = Some(cx.spawn(async move |view, cx| {
                rest.await;
                // ウィンドウを閉じた後は描き直す対象がないため、エラーは無視する。
                let _ = view.update(cx, |_, cx| cx.notify());
            }));
        }
        let (opacity, fading) = match flash {
            Flash::Held => (1.0, false),
            Flash::Fading(opacity) => (opacity, true),
        };
        let color = Rgba {
            a: color.a * opacity,
            ..color
        };
        let quad = fill(bounds, color).corner_radii(px(SCROLL_THUMB_WIDTH_PX / 2.0));
        Some(Thumb { quad, fading })
    }
}

/// `area` の右端に置くサムの範囲。全体が収まる場合は `None`。末尾より下までスクロールした場合は、
/// その分も全体の長さに含めて、サムを下端に置いたまま縮める。
pub(crate) fn thumb_bounds(lines: ShownLines, area: Bounds<Pixels>) -> Option<Bounds<Pixels>> {
    let width = f32::from(area.size.width);
    let height = f32::from(area.size.height);
    if lines.total <= lines.visible || height <= 0.0 || width < SCROLL_THUMB_WIDTH_PX {
        return None;
    }
    let length = lines.total.max(lines.top + lines.visible);
    let thumb = (height * lines.visible as f32 / length as f32)
        .max(MIN_THUMB_HEIGHT_PX)
        .min(height);
    let progress = lines.top as f32 / (length - lines.visible) as f32;
    let width = px(SCROLL_THUMB_WIDTH_PX);
    Some(Bounds::new(
        point(
            area.right() - width,
            area.top() + px((height - thumb) * progress),
        ),
        size(width, px(thumb)),
    ))
}
