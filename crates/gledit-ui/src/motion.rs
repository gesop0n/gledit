//! UIのモーション（ADR-0040）。

use std::time::{Duration, Instant};

use gpui::ease_out_quint;

/// サイドバーの開閉にかける時間。
const REVEAL_DURATION: Duration = Duration::from_millis(220);

/// モーションを使わない環境か。E2Eでは、撮影する画像が時刻で変わらないように使わない。
pub fn reduces_motion() -> bool {
    cfg!(feature = "e2e") || system_reduces_motion()
}

/// システム設定の「視差効果を減らす」が有効か。
#[cfg(target_os = "macos")]
fn system_reduces_motion() -> bool {
    use std::ffi::{c_char, c_void};

    type Id = *mut c_void;

    #[link(name = "objc")]
    unsafe extern "C" {
        fn objc_getClass(name: *const c_char) -> Id;
        fn sel_registerName(name: *const c_char) -> Id;
        fn objc_msgSend();
    }
    #[link(name = "AppKit", kind = "framework")]
    unsafe extern "C" {}

    let send: unsafe extern "C" fn() = objc_msgSend;
    // SAFETY: `objc_msgSend` は、呼び出すメソッドの型の関数ポインタとして呼ぶ必要がある。
    // `+[NSWorkspace sharedWorkspace]` はオブジェクトを、
    // `-[NSWorkspace accessibilityDisplayShouldReduceMotion]` は `BOOL` を返し、どちらも引数はない。
    // `BOOL` の定義は `<objc/objc.h>` がアーキテクチャで分けていて、arm64ではCの `bool`（clangが
    // 出力する戻り値は `zeroext i1`）、x86_64では `signed char`（同じく `signext i8`）である。
    // 戻り値の型をそれぞれに合わせた関数ポインタで呼ぶ。クラスが見つからない場合の `nil` への
    // メッセージは0を返し、どちらの型でも偽になる。
    unsafe {
        let send_object: unsafe extern "C" fn(Id, Id) -> Id = std::mem::transmute(send);
        let workspace = send_object(
            objc_getClass(c"NSWorkspace".as_ptr()),
            sel_registerName(c"sharedWorkspace".as_ptr()),
        );
        let reduces = sel_registerName(c"accessibilityDisplayShouldReduceMotion".as_ptr());
        #[cfg(target_arch = "aarch64")]
        {
            let send_bool: unsafe extern "C" fn(Id, Id) -> bool = std::mem::transmute(send);
            send_bool(workspace, reduces)
        }
        #[cfg(not(target_arch = "aarch64"))]
        {
            let send_bool: unsafe extern "C" fn(Id, Id) -> i8 = std::mem::transmute(send);
            send_bool(workspace, reduces) != 0
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn system_reduces_motion() -> bool {
    false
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
        let elapsed = now.saturating_duration_since(start).as_secs_f32();
        let progress = (elapsed / REVEAL_DURATION.as_secs_f32()).min(1.0);
        from + (target - from) * ease_out_quint()(progress)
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
