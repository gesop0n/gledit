//! 色の明暗差（WCAG 2.x）と、Gitの状態を表す文字の色を背景に対して読める明暗差にする調整
//! （ADR-0040）。

use gledit_core::{ThemeColor, ThemeConfig};
use gpui::{Rgba, rgba};

use crate::theme::Theme;

/// 本文の大きさの文字が読める明暗差（WCAG 2.x のレベルAA）。
pub const MIN_CONTRAST: f32 = 4.5;

/// 背景の重なり。下から順に並べる。
pub type Surface = &'static [ThemeColor];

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

/// 検索欄とコマンドラインの、IMEの変換中の文字列の色。どちらの背景もステータスバーと同じ色
/// のため、その背景で読める色にする。利用者が色を指定した場合はそのままにする。
pub fn preedit_text(theme: &Theme, config: &ThemeConfig) -> Rgba {
    status_text(
        theme,
        config,
        ThemeColor::Composition,
        theme.color(ThemeColor::Composition),
        STATUS_SURFACES,
    )
}

/// 不透明な2色の明暗差の比（WCAG 2.x）。画面には8ビットで描くため、丸めた色で比べる。丸める
/// 前は4.5:1以上でも、描いた色では下回る場合がある。
pub fn contrast(a: Rgba, b: Rgba) -> f32 {
    let luminance = |color: Rgba| {
        let linear = |channel: f32| {
            let channel = (channel * 255.0).round() / 255.0;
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

/// 画面に描く8ビットの色。実装の丸めに頼らずに、描いた色の明暗差を確かめる。
#[cfg(test)]
pub(crate) fn drawn(color: Rgba) -> Rgba {
    let round = |channel: f32| (channel * 255.0).round() / 255.0;
    Rgba {
        r: round(color.r),
        g: round(color.g),
        b: round(color.b),
        a: color.a,
    }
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
                (ThemeColor::StatusConflict, HEADER_SURFACES),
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

    #[test]
    fn ignored_file_names_are_readable_and_dimmer_than_other_names_on_every_row() {
        for preset in [ThemePreset::CatppuccinMocha, ThemePreset::CatppuccinLatte] {
            let mut config = ThemeConfig {
                preset,
                colors: Default::default(),
            };
            let theme = Theme::new(&config);
            let key = ThemeColor::IgnoredFile;
            for surface in ROW_SURFACES {
                let surfaces = std::slice::from_ref(surface);
                let shown = status_text(&theme, &config, key, theme.color(key), surfaces);
                let background = surface
                    .iter()
                    .fold(theme.color(ThemeColor::Background), |below, &layer| {
                        below.blend(theme.color(layer))
                    });

                let ratio = contrast(drawn(shown), drawn(background));
                let normal = contrast(drawn(theme.color(ThemeColor::Text)), drawn(background));

                assert!(ratio >= 4.5, "{preset:?} on {surface:?}: {ratio}");
                assert!(
                    ratio < normal,
                    "{preset:?} on {surface:?}: {ratio} {normal}"
                );
            }

            config.colors.insert(key, 0x808080ff);
            let chosen = Theme::new(&config);
            assert_eq!(
                status_text(&chosen, &config, key, chosen.color(key), ROW_SURFACES),
                rgba(0x808080ff),
                "{preset:?}"
            );
        }
    }

    #[test]
    fn preedit_text_is_readable_in_both_presets_and_keeps_a_chosen_color() {
        for preset in [ThemePreset::CatppuccinMocha, ThemePreset::CatppuccinLatte] {
            let mut config = ThemeConfig {
                preset,
                colors: Default::default(),
            };
            let theme = Theme::new(&config);
            let field = theme
                .color(ThemeColor::Background)
                .blend(theme.color(ThemeColor::StatusBackground));

            let ratio = contrast(drawn(preedit_text(&theme, &config)), drawn(field));

            assert!(ratio >= 4.5, "{preset:?}: {ratio}");

            config.colors.insert(ThemeColor::Composition, 0xdf8e1dff);
            let chosen = preedit_text(&Theme::new(&config), &config);
            assert_eq!(chosen, rgba(0xdf8e1dff), "{preset:?}");
        }
    }
}
