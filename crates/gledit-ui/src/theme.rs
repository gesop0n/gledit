//! 配色と、コアの描画データの種類から色への対応（ADR-0012、ADR-0018）。

use std::collections::BTreeMap;

use gledit_core::{
    BackgroundKind, CursorStyle, DiagnosticUnderline, DiffLineKind, DiffRowKind, GitStatusEntry,
    PaneFocus, TextStyleKind, ThemeColor, ThemeConfig, ThemePreset, TokenKind, VimMode,
};
use gpui::{Rgba, rgba};

/// Catppuccinのパレット。値は `0xRRGGBB`。
struct Palette {
    base: u32,
    mantle: u32,
    crust: u32,
    surface0: u32,
    surface1: u32,
    overlay0: u32,
    overlay2: u32,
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
}

const MOCHA: Palette = Palette {
    base: 0x1e1e2e,
    mantle: 0x181825,
    crust: 0x11111b,
    surface0: 0x313244,
    surface1: 0x45475a,
    overlay0: 0x6c7086,
    overlay2: 0x9399b2,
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
};

const LATTE: Palette = Palette {
    base: 0xeff1f5,
    mantle: 0xe6e9ef,
    crust: 0xdce0e8,
    surface0: 0xccd0da,
    surface1: 0xbcc0cc,
    overlay0: 0x9ca0b0,
    overlay2: 0x7c7f93,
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
};

/// プリセットの色。値は `0xRRGGBBAA`。
fn preset_color(palette: &Palette, color: ThemeColor) -> u32 {
    let with_alpha = |rgb: u32, alpha: u32| (rgb << 8) | alpha;
    let opaque = |rgb| with_alpha(rgb, 0xff);
    match color {
        ThemeColor::Background => opaque(palette.base),
        ThemeColor::GutterBackground | ThemeColor::PanelBackground => opaque(palette.mantle),
        ThemeColor::GutterForeground => opaque(palette.overlay0),
        ThemeColor::Text | ThemeColor::ActiveLineNumber | ThemeColor::Variable => {
            opaque(palette.text)
        }
        ThemeColor::StatusBackground | ThemeColor::ModeForeground => opaque(palette.crust),
        ThemeColor::PanelBorder => opaque(palette.surface1),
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
        ThemeColor::GitModified | ThemeColor::ModeNormal | ThemeColor::Function => {
            opaque(palette.blue)
        }
        ThemeColor::PaneDiffView => opaque(palette.teal),
        ThemeColor::Type => opaque(palette.yellow),
        ThemeColor::String => opaque(palette.green),
        ThemeColor::Comment | ThemeColor::Punctuation => opaque(palette.overlay2),
        ThemeColor::Operator => opaque(palette.sky),
    }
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

    pub fn color(&self, color: ThemeColor) -> Rgba {
        let value = self.overrides.get(&color).copied().unwrap_or_else(|| {
            match color {
                // 本文の色だけを上書きした場合に、ハイライトした変数の色がずれないようにする。
                ThemeColor::Variable | ThemeColor::ActiveLineNumber => self
                    .overrides
                    .get(&ThemeColor::Text)
                    .copied()
                    .unwrap_or_else(|| preset_color(self.palette, color)),
                _ => preset_color(self.palette, color),
            }
        });
        rgba(value)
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
        } else if entry.is_untracked() || entry.index == 'A' {
            ThemeColor::GitAdded
        } else if matches!(entry.index, 'R' | 'C') {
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

/// 本文の大きさの文字が読める明暗差（WCAG 2.x のレベルAA）。
const MIN_CONTRAST: f32 = 4.5;

/// 不透明な2色の明暗差の比（WCAG 2.x）。
fn contrast(a: Rgba, b: Rgba) -> f32 {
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
