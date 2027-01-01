//! 色の明暗差（WCAG 2.x）と、Gitの状態を表す文字の色を背景に対して読める明暗差にする調整
//! （ADR-0040）。

use gledit_core::{ThemeColor, ThemeConfig};
use gpui::{Rgba, rgba};

use crate::theme::Theme;

/// 本文の大きさの文字が読める明暗差（WCAG 2.x のレベルAA）。
pub const MIN_CONTRAST: f32 = 4.5;

/// 背景の重なり。下から順に並べる。
type Surface = &'static [ThemeColor];

/// ファイルツリーとGitの変更一覧の、行の背景。
pub const ROW_SURFACES: &[Surface] = &[
    &[ThemeColor::PanelBackground],
    &[ThemeColor::PanelBackground, ThemeColor::SelectedRow],
    &[ThemeColor::PanelBackground, ThemeColor::InactiveSelectedRow],
];
/// Gitビューの見出し帯の背景。
pub const HEADER_SURFACES: &[Surface] = &[&[ThemeColor::PopupHeaderBackground]];
/// ステータスバーの背景。
pub const STATUS_SURFACES: &[Surface] = &[&[ThemeColor::StatusBackground]];

/// `key` の状態を表す文字の色。利用者が `[theme.colors]` で `key` を指定した場合は `color` のまま
/// にする。指定がなければ、`surfaces` のどれに置いても4.5:1以上になるまで、黒か白に寄せる。
pub fn status_text(
    theme: &Theme,
    config: &ThemeConfig,
    key: ThemeColor,
    color: Rgba,
    surfaces: &[Surface],
) -> Rgba {
    if config.colors.contains_key(&key) {
        return color;
    }
    // 透過する背景は、下の色と重ねた結果で比べる。
    let backgrounds: Vec<Rgba> = surfaces
        .iter()
        .map(|surface| {
            let base = rgba(0x000000ff).blend(theme.color(ThemeColor::Background));
            surface
                .iter()
                .fold(base, |below, &layer| below.blend(theme.color(layer)))
        })
        .collect();
    let lowest = |color: Rgba| {
        backgrounds
            .iter()
            .map(|&background| contrast(color, background))
            .fold(f32::INFINITY, f32::min)
    };
    if lowest(color) >= MIN_CONTRAST {
        return color;
    }
    let (black, white) = (rgba(0x000000ff), rgba(0xffffffff));
    let end = if lowest(black) >= lowest(white) {
        black
    } else {
        white
    };
    // 色相が分かるように、必要な分だけ寄せる。
    (1..=20u8)
        .map(|step| {
            color.blend(Rgba {
                a: f32::from(step) / 20.0,
                ..end
            })
        })
        .find(|&mixed| lowest(mixed) >= MIN_CONTRAST)
        .unwrap_or(end)
}

/// 不透明な2色の明暗差の比（WCAG 2.x）。
pub fn contrast(a: Rgba, b: Rgba) -> f32 {
    let luminance = |color: Rgba| {
        let linear = |channel: f32| {
            if channel <= 0.04045 {
                channel / 12.92
            } else {
                ((channel + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * linear(color.r) + 0.7152 * linear(color.g) + 0.0722 * linear(color.b)
    };
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

#[cfg(test)]
mod tests {
    use gledit_core::ThemePreset;

    use super::*;

    #[test]
    fn preset_status_colors_become_readable_and_mocha_ones_stay() {
        for preset in [ThemePreset::CatppuccinMocha, ThemePreset::CatppuccinLatte] {
            let config = ThemeConfig {
                preset,
                colors: Default::default(),
            };
            let theme = Theme::new(&config);
            for (key, surfaces) in [
                (ThemeColor::DiffAdded, ROW_SURFACES),
                (ThemeColor::DiffModified, ROW_SURFACES),
                (ThemeColor::DiffDeleted, ROW_SURFACES),
                (ThemeColor::DiagnosticError, ROW_SURFACES),
                (ThemeColor::DiffAdded, HEADER_SURFACES),
                (ThemeColor::DiffDeleted, HEADER_SURFACES),
                (ThemeColor::DiagnosticError, STATUS_SURFACES),
            ] {
                let shown = status_text(&theme, &config, key, theme.color(key), surfaces);

                for surface in surfaces {
                    let background = surface
                        .iter()
                        .fold(theme.color(ThemeColor::Background), |below, &layer| {
                            below.blend(theme.color(layer))
                        });
                    let ratio = contrast(shown, background);
                    assert!(ratio >= 4.5, "{preset:?} {key:?} on {surface:?}: {ratio}");
                }
                if preset == ThemePreset::CatppuccinMocha {
                    assert_eq!(shown, theme.color(key), "{key:?}");
                }
            }
        }
    }
}
