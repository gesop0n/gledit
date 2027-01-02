//! 配色と寸法、コアの描画データの種類から色への対応（ADR-0012、ADR-0018、ADR-0040）。

use std::collections::BTreeMap;

use gledit_core::{
    BackgroundKind, CursorStyle, DiagnosticUnderline, DiffLineKind, DiffRowKind, GitStatusEntry,
    PaneFocus, TextStyleKind, ThemeColor, ThemeConfig, ThemePreset, TokenKind, VimMode,
};
use gpui::{Rgba, rgba};

use crate::contrast::{MIN_CONTRAST, contrast};

/// クロームとポップアップの寸法と書体（ADR-0040）。寸法は論理ピクセル。
///
/// 本文とコードの書体は、設定の `editor.font_family`（モノスペース）を使う。
pub mod tokens {
    pub const SPACE_SM_PX: f32 = 4.0;
    pub const SPACE_MD_PX: f32 = 8.0;
    pub const SPACE_LG_PX: f32 = 12.0;

    pub const RADIUS_SM_PX: f32 = 4.0;
    #[expect(
        dead_code,
        reason = "ADR-0040の角丸4/6/8pxのうち、6pxを使う要素はまだない"
    )]
    pub const RADIUS_MD_PX: f32 = 6.0;
    pub const RADIUS_LG_PX: f32 = 8.0;

    pub const HAIRLINE_PX: f32 = 1.0;
    pub const ACCENT_WIDTH_PX: f32 = 2.0;
    pub const SCROLL_THUMB_WIDTH_PX: f32 = 3.0;

    /// 統合タイトルバー帯の高さ（ADR-0055）。リンクするmacOS 14.4 SDKの標準タイトルバーと
    /// 同じ高さにして、本文が標準のタイトルバーを表示する場合より狭くならないようにする。
    pub const TITLEBAR_HEIGHT_PX: f32 = 28.0;
    /// 信号ボタンの左端の位置。
    pub const TRAFFIC_LIGHT_X_PX: f32 = 7.0;
    /// 信号ボタンの上下の余白。GPUIは標準のタイトルバーの高さを「ボタンの高さ＋この値の2倍」に
    /// するため、SDK 14.4の高さ16pxのボタンでは帯の高さと一致する。
    pub const TRAFFIC_LIGHT_Y_PX: f32 = (TITLEBAR_HEIGHT_PX - 16.0) / 2.0;
    /// 信号ボタンを避けるために、帯の左端に空ける幅。macOS 26の外観ではボタンの間隔が広がり、
    /// 右端が67pxになるため、その先にも余白が残る幅にする。信号ボタンはmacOSにしかないため、
    /// ほかのOSでは空けない。
    pub const TRAFFIC_LIGHT_RESERVE_PX: f32 = if cfg!(target_os = "macos") { 78.0 } else { 0.0 };

    /// タブや見出しなどのクロームの書体。gpuiがOSのシステムサンセリフへ解決する名前。
    pub const CHROME_FONT_FAMILY: &str = ".SystemUIFont";
}

/// Catppuccinのパレット。値は `0xRRGGBB`。
struct Palette {
    base: u32,
    mantle: u32,
    crust: u32,
    surface0: u32,
    surface1: u32,
    overlay0: u32,
    overlay2: u32,
    subtext1: u32,
    text: u32,
    rosewater: u32,
    mauve: u32,
    red: u32,
    peach: u32,
    yellow: u32,
    green: u32,
    teal: u32,
    sky: u32,
    blue: u32,
    // Latteのsky・teal・peach・redは、明るい背景の上の文字がWCAG AAの4.5:1に届かない場合が
    // あるため、新しいUIの文字に使う色はパレットの色と分けて持つ。
    info: u32,
    hint: u32,
    conflict: u32,
    deleted: u32,
    // ignore対象の名前。通常の名前より薄くし、4.5:1に届かない背景では描画の前に調整する。
    ignored: u32,
}

const MOCHA: Palette = Palette {
    base: 0x1e1e2e,
    mantle: 0x181825,
    crust: 0x11111b,
    surface0: 0x313244,
    surface1: 0x45475a,
    overlay0: 0x6c7086,
    overlay2: 0x9399b2,
    subtext1: 0xbac2de,
    text: 0xcdd6f4,
    rosewater: 0xf5e0dc,
    mauve: 0xcba6f7,
    red: 0xf38ba8,
    peach: 0xfab387,
    yellow: 0xf9e2af,
    green: 0xa6e3a1,
    teal: 0x94e2d5,
    sky: 0x89dceb,
    blue: 0x89b4fa,
    info: 0x89dceb,
    hint: 0x94e2d5,
    conflict: 0xfab387,
    deleted: 0xf38ba8,
    ignored: 0x7f849c,
};

const LATTE: Palette = Palette {
    base: 0xeff1f5,
    mantle: 0xe6e9ef,
    crust: 0xdce0e8,
    surface0: 0xccd0da,
    surface1: 0xbcc0cc,
    overlay0: 0x9ca0b0,
    overlay2: 0x7c7f93,
    subtext1: 0x5c5f77,
    text: 0x4c4f69,
    rosewater: 0xdc8a78,
    mauve: 0x8839ef,
    red: 0xd20f39,
    peach: 0xfe640b,
    yellow: 0xdf8e1d,
    green: 0x40a02b,
    teal: 0x179299,
    sky: 0x04a5e5,
    blue: 0x1e66f5,
    info: 0x035f85,
    hint: 0x0d645b,
    conflict: 0xa84100,
    deleted: 0xc00d34,
    ignored: 0x6c6f85,
};

/// プリセットの色。値は `0xRRGGBBAA`。
fn preset_color(palette: &Palette, color: ThemeColor) -> u32 {
    let with_alpha = |rgb: u32, alpha: u32| (rgb << 8) | alpha;
    let opaque = |rgb| with_alpha(rgb, 0xff);
    match color {
        ThemeColor::Background | ThemeColor::TabActiveBackground => opaque(palette.base),
        ThemeColor::GutterBackground
        | ThemeColor::PanelBackground
        | ThemeColor::PopupBackground => opaque(palette.mantle),
        ThemeColor::GutterForeground => opaque(palette.overlay0),
        ThemeColor::Text | ThemeColor::ActiveLineNumber | ThemeColor::Variable => {
            opaque(palette.text)
        }
        ThemeColor::StatusBackground
        | ThemeColor::ModeForeground
        | ThemeColor::PopupHeaderBackground
        | ThemeColor::TabInactiveBackground => opaque(palette.crust),
        ThemeColor::PanelBorder
        | ThemeColor::PopupBorder
        | ThemeColor::IndentGuide
        | ThemeColor::PaneAccentInactive => opaque(palette.surface1),
        ThemeColor::SelectedRow => opaque(palette.surface0),
        ThemeColor::InactiveSelectedRow | ThemeColor::CurrentLine => {
            with_alpha(palette.surface0, 0x80)
        }
        ThemeColor::PickerMatch | ThemeColor::Composition | ThemeColor::ModeCommand => {
            opaque(palette.yellow)
        }
        ThemeColor::MatchingBracket => with_alpha(palette.overlay2, 0x4d),
        ThemeColor::SearchMatch => with_alpha(palette.yellow, 0x40),
        ThemeColor::ActiveSearchMatch => with_alpha(palette.peach, 0x80),
        ThemeColor::Selection => with_alpha(palette.surface1, 0xcc),
        // 下のカーソル行の色が分かるように透過させる。
        ThemeColor::CursorBlock => with_alpha(palette.rosewater, 0x99),
        ThemeColor::CursorBar | ThemeColor::DiffModified | ThemeColor::DiffHunkHeader => {
            opaque(palette.blue)
        }
        ThemeColor::DiffAddedLine => with_alpha(palette.green, 0x1f),
        ThemeColor::DiffModifiedLine => with_alpha(palette.blue, 0x1f),
        ThemeColor::DiffAdded | ThemeColor::GitAdded | ThemeColor::ModeInsert => {
            opaque(palette.green)
        }
        ThemeColor::DiffDeleted | ThemeColor::GitDeleted | ThemeColor::DiagnosticError => {
            opaque(palette.red)
        }
        ThemeColor::DiffAddedRow => with_alpha(palette.green, 0x26),
        ThemeColor::DiffRemovedRow => with_alpha(palette.red, 0x26),
        ThemeColor::DiffHunkRow => with_alpha(palette.blue, 0x1a),
        ThemeColor::DiffCursor => with_alpha(palette.text, 0x2e),
        ThemeColor::InactiveDiffCursor => with_alpha(palette.text, 0x12),
        ThemeColor::GitUnmerged
        | ThemeColor::DiagnosticWarning
        | ThemeColor::PaneGitChanges
        | ThemeColor::Number
        | ThemeColor::Constant => opaque(palette.peach),
        ThemeColor::GitRenamed | ThemeColor::ModeVisual | ThemeColor::Keyword => {
            opaque(palette.mauve)
        }
        ThemeColor::GitModified
        | ThemeColor::ModeNormal
        | ThemeColor::Function
        | ThemeColor::PaneAccent => opaque(palette.blue),
        ThemeColor::PaneDiffView => opaque(palette.teal),
        ThemeColor::Type => opaque(palette.yellow),
        ThemeColor::String => opaque(palette.green),
        ThemeColor::Comment | ThemeColor::Punctuation => opaque(palette.overlay2),
        ThemeColor::Operator => opaque(palette.sky),
        // 本文の右端に重ねて描くため、下の文字が分かるように透過させる。
        ThemeColor::ScrollbarThumb => with_alpha(palette.overlay2, 0x99),
        ThemeColor::PendingKey => opaque(palette.subtext1),
        ThemeColor::DiagnosticInfo => opaque(palette.info),
        ThemeColor::DiagnosticHint => opaque(palette.hint),
        ThemeColor::StatusConflict => opaque(palette.conflict),
        ThemeColor::StatusDeleted => opaque(palette.deleted),
        ThemeColor::IgnoredFile => opaque(palette.ignored),
    }
}

/// `color` の指定がない場合に、代わりに指定を使う色（ADR-0040）。一部の色だけを上書きした
/// 設定でも、関係する色がそろう。
fn related_color(color: ThemeColor) -> Option<ThemeColor> {
    Some(match color {
        // 本文の色だけを上書きした場合に、ハイライトした変数の色がずれないようにする。
        ThemeColor::Variable | ThemeColor::ActiveLineNumber => ThemeColor::Text,
        ThemeColor::PopupBackground => ThemeColor::PanelBackground,
        ThemeColor::PopupBorder | ThemeColor::IndentGuide | ThemeColor::PaneAccentInactive => {
            ThemeColor::PanelBorder
        }
        ThemeColor::PopupHeaderBackground | ThemeColor::TabInactiveBackground => {
            ThemeColor::StatusBackground
        }
        ThemeColor::TabActiveBackground => ThemeColor::Background,
        ThemeColor::ScrollbarThumb | ThemeColor::PendingKey => ThemeColor::GutterForeground,
        ThemeColor::PaneAccent => ThemeColor::ModeNormal,
        ThemeColor::StatusConflict => ThemeColor::DiagnosticWarning,
        ThemeColor::StatusDeleted => ThemeColor::DiagnosticError,
        _ => return None,
    })
}

/// 設定のプリセットと上書きから決まる配色。
#[derive(Clone)]
pub struct Theme {
    palette: &'static Palette,
    overrides: BTreeMap<ThemeColor, u32>,
}

impl Theme {
    pub fn new(config: &ThemeConfig) -> Self {
        Self {
            palette: match config.preset {
                ThemePreset::CatppuccinMocha => &MOCHA,
                ThemePreset::CatppuccinLatte => &LATTE,
            },
            overrides: config.colors.clone(),
        }
    }

    /// `color` の指定、関係する色の指定、プリセットの順に選んだ色。
    pub fn color(&self, color: ThemeColor) -> Rgba {
        let value = self
            .overrides
            .get(&color)
            .or_else(|| related_color(color).and_then(|related| self.overrides.get(&related)))
            .copied()
            .unwrap_or_else(|| preset_color(self.palette, color));
        rgba(value)
    }

    /// 選択していないタブの文字の色（ADR-0040）。`gutter_foreground` の指定があれば合わせる。
    /// プリセットの `gutter_foreground` はタブの背景の上で読みにくいため、代わりに `subtext1` を
    /// 使う。
    pub fn inactive_tab_text(&self) -> Rgba {
        rgba(
            self.overrides
                .get(&ThemeColor::GutterForeground)
                .copied()
                .unwrap_or((self.palette.subtext1 << 8) | 0xff),
        )
    }

    pub fn background(&self, kind: BackgroundKind) -> Rgba {
        self.color(match kind {
            BackgroundKind::DiffLine(DiffLineKind::Added) => ThemeColor::DiffAddedLine,
            BackgroundKind::DiffLine(DiffLineKind::Modified) => ThemeColor::DiffModifiedLine,
            // 削除されたのはこの行ではないため、行の背景は塗らずガターの印だけで示す。
            BackgroundKind::DiffLine(DiffLineKind::DeletedBelow) => return rgba(0x00000000),
            BackgroundKind::CurrentLine => ThemeColor::CurrentLine,
            BackgroundKind::MatchingBracket => ThemeColor::MatchingBracket,
            BackgroundKind::SearchMatch => ThemeColor::SearchMatch,
            BackgroundKind::ActiveSearchMatch => ThemeColor::ActiveSearchMatch,
            BackgroundKind::Selection => ThemeColor::Selection,
        })
    }

    pub fn diff_marker(&self, kind: DiffLineKind) -> Rgba {
        self.color(match kind {
            DiffLineKind::Added => ThemeColor::DiffAdded,
            DiffLineKind::Modified => ThemeColor::DiffModified,
            DiffLineKind::DeletedBelow => ThemeColor::DiffDeleted,
        })
    }

    /// 差分ビューの追加行と削除行の背景色。
    pub fn diff_row_background(&self, kind: DiffRowKind) -> Option<Rgba> {
        match kind {
            DiffRowKind::Added => Some(self.color(ThemeColor::DiffAddedRow)),
            DiffRowKind::Removed => Some(self.color(ThemeColor::DiffRemovedRow)),
            DiffRowKind::HunkHeader => Some(self.color(ThemeColor::DiffHunkRow)),
            DiffRowKind::Context | DiffRowKind::NoNewline => None,
        }
    }

    /// 差分ビューのカーソル行に重ねる色。差分ビューにフォーカスがあるときは濃くする。
    pub fn diff_cursor_color(&self, focused: bool) -> Rgba {
        self.color(if focused {
            ThemeColor::DiffCursor
        } else {
            ThemeColor::InactiveDiffCursor
        })
    }

    /// 変更一覧の状態を表す2文字の色。
    pub fn git_status_color(&self, entry: &GitStatusEntry) -> Rgba {
        self.color(if entry.is_unmerged() {
            ThemeColor::GitUnmerged
        } else if entry.is_deleted() {
            ThemeColor::GitDeleted
        } else if entry.is_added() {
            ThemeColor::GitAdded
        } else if entry.is_moved() {
            ThemeColor::GitRenamed
        } else {
            ThemeColor::GitModified
        })
    }

    /// ステータスバーの、Gitビューのペインの文言と背景色。
    pub fn pane_badge(&self, focus: PaneFocus) -> Option<(&'static str, Rgba)> {
        match focus {
            // Gitビュー以外は、Vimのモードを表示する。
            PaneFocus::Editor | PaneFocus::FileTree => None,
            PaneFocus::GitChanges => Some(("GIT", self.color(ThemeColor::PaneGitChanges))),
            PaneFocus::DiffView => Some(("DIFF", self.color(ThemeColor::PaneDiffView))),
        }
    }

    pub fn text_color(&self, style: TextStyleKind) -> Rgba {
        self.color(match style {
            TextStyleKind::Default => ThemeColor::Text,
            TextStyleKind::Syntax(token) => token_color(token),
            TextStyleKind::Composition => ThemeColor::Composition,
        })
    }

    pub fn underline_color(&self, underline: DiagnosticUnderline) -> Rgba {
        self.color(match underline {
            DiagnosticUnderline::Warning => ThemeColor::DiagnosticWarning,
            DiagnosticUnderline::Error => ThemeColor::DiagnosticError,
        })
    }

    pub fn cursor_color(&self, style: CursorStyle) -> Rgba {
        self.color(match style {
            CursorStyle::Block => ThemeColor::CursorBlock,
            CursorStyle::Bar => ThemeColor::CursorBar,
        })
    }

    /// ブロックカーソルの下の文字の色。カーソル行に重ねたカーソルの色に対して読める明暗差が
    /// ある色を、背景、本文、黒か白の順に選ぶ。
    pub fn block_cursor_text_color(&self) -> Rgba {
        let (black, white) = (rgba(0x000000ff), rgba(0xffffffff));
        // 透過する色は、下の色と重ねた結果で比べる。
        let background = black.blend(self.color(ThemeColor::Background));
        let cursor = background
            .blend(self.color(ThemeColor::CurrentLine))
            .blend(self.color(ThemeColor::CursorBlock));
        [background, background.blend(self.color(ThemeColor::Text))]
            .into_iter()
            .find(|&color| contrast(color, cursor) >= MIN_CONTRAST)
            .unwrap_or_else(|| {
                if contrast(black, cursor) >= contrast(white, cursor) {
                    black
                } else {
                    white
                }
            })
    }

    /// ステータスバーのモード表示の文言と背景色。
    pub fn mode_badge(&self, mode: VimMode) -> (&'static str, Rgba) {
        use gledit_core::SelectionGranularity::{Char, Line};
        let (label, color) = match mode {
            VimMode::Normal => ("NORMAL", ThemeColor::ModeNormal),
            VimMode::Insert => ("INSERT", ThemeColor::ModeInsert),
            VimMode::Visual { granularity: Char } => ("VISUAL", ThemeColor::ModeVisual),
            VimMode::Visual { granularity: Line } => ("V-LINE", ThemeColor::ModeVisual),
            VimMode::Command => ("COMMAND", ThemeColor::ModeCommand),
        };
        (label, self.color(color))
    }
}

fn token_color(token: TokenKind) -> ThemeColor {
    match token {
        TokenKind::Keyword => ThemeColor::Keyword,
        TokenKind::Type => ThemeColor::Type,
        TokenKind::Function => ThemeColor::Function,
        TokenKind::String => ThemeColor::String,
        TokenKind::Number => ThemeColor::Number,
        TokenKind::Constant => ThemeColor::Constant,
        TokenKind::Comment => ThemeColor::Comment,
        TokenKind::Operator => ThemeColor::Operator,
        TokenKind::Variable => ThemeColor::Variable,
        TokenKind::Punctuation => ThemeColor::Punctuation,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PRESETS: [ThemePreset; 2] = [ThemePreset::CatppuccinMocha, ThemePreset::CatppuccinLatte];

    /// ADR-0040の継承規則で、色と、指定がないときに代わりに使う色の組。
    const INHERITANCE: [(ThemeColor, ThemeColor); 14] = [
        (ThemeColor::Variable, ThemeColor::Text),
        (ThemeColor::ActiveLineNumber, ThemeColor::Text),
        (ThemeColor::PopupBackground, ThemeColor::PanelBackground),
        (ThemeColor::PopupBorder, ThemeColor::PanelBorder),
        (
            ThemeColor::PopupHeaderBackground,
            ThemeColor::StatusBackground,
        ),
        (ThemeColor::IndentGuide, ThemeColor::PanelBorder),
        (ThemeColor::ScrollbarThumb, ThemeColor::GutterForeground),
        (ThemeColor::PendingKey, ThemeColor::GutterForeground),
        (ThemeColor::TabActiveBackground, ThemeColor::Background),
        (
            ThemeColor::TabInactiveBackground,
            ThemeColor::StatusBackground,
        ),
        (ThemeColor::PaneAccent, ThemeColor::ModeNormal),
        (ThemeColor::PaneAccentInactive, ThemeColor::PanelBorder),
        (ThemeColor::StatusConflict, ThemeColor::DiagnosticWarning),
        (ThemeColor::StatusDeleted, ThemeColor::DiagnosticError),
    ];

    fn theme(preset: ThemePreset, colors: &[(ThemeColor, u32)]) -> Theme {
        Theme::new(&ThemeConfig {
            preset,
            colors: colors.iter().copied().collect(),
        })
    }

    #[test]
    fn a_color_follows_its_own_setting_before_the_related_one() {
        for preset in PRESETS {
            for (color, related) in INHERITANCE {
                let inherited = theme(preset, &[(related, 0x11223344)]);
                let explicit = theme(preset, &[(related, 0x11223344), (color, 0x55667788)]);
                let own_only = theme(preset, &[(color, 0x55667788)]);

                assert_eq!(
                    inherited.color(color),
                    rgba(0x11223344),
                    "{preset:?} {color:?}"
                );
                assert_eq!(
                    explicit.color(color),
                    rgba(0x55667788),
                    "{preset:?} {color:?}"
                );
                assert_eq!(
                    own_only.color(related),
                    theme(preset, &[]).color(related),
                    "{preset:?} {color:?}"
                );
            }
        }
    }

    #[test]
    fn a_color_keeps_the_preset_when_only_unrelated_colors_are_set() {
        for preset in PRESETS {
            for (color, related) in INHERITANCE {
                let unrelated: Vec<_> = INHERITANCE
                    .iter()
                    .map(|&(_, other)| other)
                    .filter(|&other| other != related)
                    .map(|other| (other, 0x11223344))
                    .collect();

                assert_eq!(
                    theme(preset, &unrelated).color(color),
                    theme(preset, &[]).color(color),
                    "{preset:?} {color:?}"
                );
            }
        }
    }

    #[test]
    fn information_and_hint_diagnostics_are_set_only_by_their_own_keys() {
        let related: Vec<_> = INHERITANCE
            .iter()
            .map(|&(_, related)| (related, 0x11223344))
            .collect();
        for preset in PRESETS {
            for color in [ThemeColor::DiagnosticInfo, ThemeColor::DiagnosticHint] {
                assert_eq!(
                    theme(preset, &related).color(color),
                    theme(preset, &[]).color(color),
                    "{preset:?} {color:?}"
                );
                assert_eq!(
                    theme(preset, &[(color, 0x55667788)]).color(color),
                    rgba(0x55667788),
                    "{preset:?} {color:?}"
                );
            }
        }
    }

    #[test]
    fn the_four_diagnostic_severities_have_distinct_preset_colors() {
        for preset in PRESETS {
            let theme = theme(preset, &[]);
            let colors = [
                ThemeColor::DiagnosticError,
                ThemeColor::DiagnosticWarning,
                ThemeColor::DiagnosticInfo,
                ThemeColor::DiagnosticHint,
            ]
            .map(|color| theme.color(color));

            for (index, color) in colors.iter().enumerate() {
                assert!(!colors[index + 1..].contains(color), "{preset:?} {index}");
            }
        }
    }

    #[test]
    fn preset_surfaces_are_opaque_and_the_scroll_thumb_lets_text_show_through() {
        for preset in PRESETS {
            let theme = theme(preset, &[]);
            for color in [
                ThemeColor::PopupBackground,
                ThemeColor::PopupHeaderBackground,
                ThemeColor::TabActiveBackground,
                ThemeColor::TabInactiveBackground,
            ] {
                assert_eq!(theme.color(color).a, 1.0, "{preset:?} {color:?}");
            }
            let thumb = theme.color(ThemeColor::ScrollbarThumb).a;
            assert!(thumb > 0.0 && thumb < 1.0, "{preset:?}: {thumb}");
        }
    }

    #[test]
    fn preset_colors_of_the_new_ui_elements_are_readable_on_their_surfaces() {
        use ThemeColor as C;
        // WCAG 2.x の1.4.11は、文字ではない要素に3:1を求める。
        const MIN_NON_TEXT_CONTRAST: f32 = 3.0;
        let texts = [
            (C::Text, C::PopupBackground),
            (C::Text, C::PopupHeaderBackground),
            (C::Text, C::TabActiveBackground),
            (C::PendingKey, C::StatusBackground),
            (C::DiagnosticInfo, C::PanelBackground),
            (C::DiagnosticInfo, C::SelectedRow),
            (C::DiagnosticHint, C::PanelBackground),
            (C::DiagnosticHint, C::SelectedRow),
            (C::StatusConflict, C::PanelBackground),
            (C::StatusConflict, C::TabActiveBackground),
            (C::StatusConflict, C::TabInactiveBackground),
            (C::StatusDeleted, C::PanelBackground),
            (C::StatusDeleted, C::TabActiveBackground),
            (C::StatusDeleted, C::TabInactiveBackground),
        ];
        let marks = [(C::PaneAccent, C::TabActiveBackground)];
        let cases = texts
            .map(|pair| (pair, MIN_CONTRAST))
            .into_iter()
            .chain(marks.map(|pair| (pair, MIN_NON_TEXT_CONTRAST)));

        for ((foreground, background), minimum) in cases {
            for preset in PRESETS {
                let theme = theme(preset, &[]);

                let ratio = contrast(theme.color(foreground), theme.color(background));

                assert!(
                    ratio >= minimum,
                    "{preset:?} {foreground:?} on {background:?}: {ratio}"
                );
            }
        }
    }

    #[test]
    fn the_title_of_an_inactive_tab_is_readable_and_follows_the_gutter_setting() {
        for preset in PRESETS {
            let preset_theme = theme(preset, &[]);
            let overridden = theme(preset, &[(ThemeColor::GutterForeground, 0x11223344)]);

            let ratio = contrast(
                preset_theme.inactive_tab_text(),
                preset_theme.color(ThemeColor::TabInactiveBackground),
            );

            assert!(ratio >= MIN_CONTRAST, "{preset:?}: {ratio}");
            assert_eq!(
                overridden.inactive_tab_text(),
                rgba(0x11223344),
                "{preset:?}"
            );
        }
    }

    #[test]
    fn the_character_under_the_block_cursor_contrasts_with_the_cursor() {
        let cursors = [
            None,
            Some(0xff0000ff),
            Some(0xffffffff),
            Some(0x000000ff),
            Some(0x808080ff),
            Some(0x89b4fa40),
        ];
        for preset in [ThemePreset::CatppuccinMocha, ThemePreset::CatppuccinLatte] {
            for cursor in cursors {
                let colors = cursor
                    .map(|color| (ThemeColor::CursorBlock, color))
                    .into_iter()
                    .collect();
                let theme = Theme::new(&ThemeConfig { preset, colors });
                let painted = theme
                    .color(ThemeColor::Background)
                    .blend(theme.color(ThemeColor::CurrentLine))
                    .blend(theme.color(ThemeColor::CursorBlock));

                let ratio = contrast(theme.block_cursor_text_color(), painted);

                assert!(ratio >= MIN_CONTRAST, "{preset:?} {cursor:x?}: {ratio}");
            }
        }
    }
}
