//! UIのモーション（ADR-0040）。

use std::time::{Duration, Instant};

use gpui::{App, ease_out_quint};

/// サイドバーの開閉にかける時間。
const REVEAL_DURATION: Duration = Duration::from_millis(220);
/// スクロールが止まってから、位置のサムを薄くし始めるまでの時間。
pub const SCROLL_HOLD: Duration = Duration::from_millis(1000);
/// 位置のサムが消えるまで薄くする時間。
const SCROLL_FADE: Duration = Duration::from_millis(300);

/// モーションを使わない環境か。E2Eでは、撮影する画像が時刻で変わらないように使わない。
pub fn reduces_motion() -> bool {
    cfg!(feature = "e2e") || system_reduces_motion()
}

/// 描画の時点で、装飾のモーションを使うか。`App::reduce_motion` かシステム設定の
/// 「視差効果を減らす」が有効な場合は使わない。
pub fn animates(cx: &App) -> bool {
    // E2Eは実行する環境の設定で結果が変わらないように、`App::reduce_motion` だけで切り替える。
    !cx.reduce_motion() && (cfg!(feature = "e2e") || !system_reduces_motion())
}

/// システム設定の「視差効果を減らす」が有効か。gpuiは `App::reduce_motion` へ反映しないため、
/// AppKitに尋ねる。
#[cfg(target_os = "macos")]
fn system_reduces_motion() -> bool {
    objc2_app_kit::NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion()
}

#[cfg(not(target_os = "macos"))]
fn system_reduces_motion() -> bool {
    false
}

/// `duration` かけて終わる動きの、`elapsed` の時点の進み具合（EaseOutQuint）。0から1。
/// `duration` は0より長くする。
pub fn ease_out(elapsed: Duration, duration: Duration) -> f32 {
    ease_out_quint()((elapsed.as_secs_f32() / duration.as_secs_f32()).min(1.0))
}

/// 開閉する要素の、開いている度合いの補間。0が閉じた状態、1が開き切った状態。
#[derive(Default)]
pub struct Reveal {
    open: bool,
    /// 動き始めた時刻と、その時点の度合い。動いていなければ `None`。
    moving: Option<(Instant, f32)>,
}

impl Reveal {
    /// `open` の状態へ向かう、`now` の時点の度合い。向きが変わった場合は、その時点の度合いから
    /// 動き直す。`instant` なら直ちに終える。
    pub fn advance(&mut self, open: bool, now: Instant, instant: bool) -> f32 {
        if open != self.open {
            let from = self.amount(now);
            self.open = open;
            self.moving = Some((now, from));
        }
        let finished =
            |(start, _): (Instant, f32)| now.saturating_duration_since(start) >= REVEAL_DURATION;
        if instant || self.moving.is_some_and(finished) {
            self.moving = None;
        }
        self.amount(now)
    }

    pub fn is_moving(&self) -> bool {
        self.moving.is_some()
    }

    fn amount(&self, now: Instant) -> f32 {
        let target = if self.open { 1.0 } else { 0.0 };
        let Some((start, from)) = self.moving else {
            return target;
        };
        let elapsed = now.saturating_duration_since(start);
        from + (target - from) * ease_out(elapsed, REVEAL_DURATION)
    }
}

/// [`ScrollFlash`] の、ある時点の表示。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Flash {
    /// 不透明度を変えずに表示する。次に描き直す時刻は、スクロールから [`SCROLL_HOLD`] の後。
    Held,
    /// 薄くしている途中の不透明度。毎フレーム描き直す。
    Fading(f32),
}

/// スクロールした直後だけ表示する要素の状態。`K` は、スクロールする内容を区別する値。
pub struct ScrollFlash<K> {
    /// 直近に記録した内容と先頭の行。
    seen: Option<(K, usize)>,
    /// 直近にスクロールした時刻。
    scrolled_at: Option<Instant>,
}

impl<K> Default for ScrollFlash<K> {
    fn default() -> Self {
        Self {
            seen: None,
            scrolled_at: None,
        }
    }
}

impl<K: PartialEq> ScrollFlash<K> {
    /// `content` の先頭の行が `top` であることを記録する。同じ内容の先頭の行が前回と違う場合は、
    /// `now` から表示し直して `true` を返す。内容が変わった場合は、表示を消す。
    pub fn observe(&mut self, content: K, top: usize, now: Instant) -> bool {
        let scrolled = match &self.seen {
            Some((seen, last)) if *seen == content => *last != top,
            _ => {
                self.scrolled_at = None;
                false
            }
        };
        if scrolled {
            self.scrolled_at = Some(now);
        }
        self.seen = Some((content, top));
        scrolled
    }

    /// 表示を消す。直近の内容と先頭行の記録は残す。
    pub fn hide(&mut self) {
        self.scrolled_at = None;
    }

    /// `now` の時点の表示。表示しない場合は `None`。`instant` なら、薄くせずに消す。
    pub fn at(&self, now: Instant, instant: bool) -> Option<Flash> {
        let elapsed = now.saturating_duration_since(self.scrolled_at?);
        let Some(fading) = elapsed.checked_sub(SCROLL_HOLD) else {
            return Some(Flash::Held);
        };
        (!instant && fading < SCROLL_FADE)
            .then(|| Flash::Fading(1.0 - ease_out(fading, SCROLL_FADE)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reversing_midway_starts_from_the_current_amount_and_ends_without_overshoot() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut reveal = Reveal::default();

        assert_eq!(reveal.advance(true, at(0), false), 0.0);
        let opening = reveal.advance(true, at(50), false);
        // EaseOutQuintは、始めに大きく動く。
        assert!(opening > 0.5 && opening < 1.0, "{opening}");
        assert_eq!(reveal.advance(false, at(50), false), opening);
        let closing = reveal.advance(false, at(100), false);
        assert!(closing > 0.0 && closing < opening, "{closing}");
        assert!(reveal.is_moving());
        assert_eq!(reveal.advance(false, at(270), false), 0.0);
        assert!(!reveal.is_moving());
    }
}
