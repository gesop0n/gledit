//! 配色と、コアの描画データの種類から色への対応。

use gledit_core::{
    BackgroundKind, CursorStyle, DiagnosticUnderline, DiffLineKind, DiffRowKind, GitStatusEntry,
    PaneFocus, TextStyleKind, TokenKind, VimMode,
};
use gpui::{Font, Rgba, SharedString, rgb, rgba};

pub const BG_COLOR: u32 = 0x1e1e2e;
pub const GUTTER_BG_COLOR: u32 = 0x181825;
pub const GUTTER_FG_COLOR: u32 = 0x6c7086;
pub const ACTIVE_LINE_NUMBER_COLOR: u32 = 0xcdd6f4;
pub const TEXT_COLOR: u32 = 0xcdd6f4;
pub const STATUS_BG_COLOR: u32 = 0x11111b;
pub const MODE_LABEL_FG_COLOR: u32 = 0x11111b;
pub const PANEL_BG_COLOR: u32 = 0x181825;
pub const PANEL_BORDER_COLOR: u32 = 0x45475a;
pub const SELECTED_ROW_BG_COLOR: u32 = 0x313244;
pub const MATCH_COLOR: u32 = 0xf9e2af;

pub fn mono_font() -> Font {
    Font {
        family: SharedString::from("Menlo"),
        ..Default::default()
    }
}

pub fn background(kind: BackgroundKind) -> Rgba {
    match kind {
        BackgroundKind::DiffLine(DiffLineKind::Added) => rgba(0xa6e3a11f),
        BackgroundKind::DiffLine(DiffLineKind::Modified) => rgba(0x89b4fa1f),
        // 削除されたのはこの行ではないため、行の背景は塗らずガターの印だけで示す。
        BackgroundKind::DiffLine(DiffLineKind::DeletedBelow) => rgba(0x00000000),
        BackgroundKind::CurrentLine => rgba(0x31324480),
        BackgroundKind::MatchingBracket => rgba(0x9399b24d),
        BackgroundKind::SearchMatch => rgba(0xf9e2af40),
        BackgroundKind::ActiveSearchMatch => rgba(0xfab38780),
        BackgroundKind::Selection => rgba(0x45475acc),
    }
}

pub fn diff_marker(kind: DiffLineKind) -> Rgba {
    rgb(match kind {
        DiffLineKind::Added => 0xa6e3a1,
        DiffLineKind::Modified => 0x89b4fa,
        DiffLineKind::DeletedBelow => 0xf38ba8,
    })
}

/// 差分ビューの追加行と削除行の背景色。
pub fn diff_row_background(kind: DiffRowKind) -> Option<Rgba> {
    match kind {
        DiffRowKind::Added => Some(rgba(0xa6e3a126)),
        DiffRowKind::Removed => Some(rgba(0xf38ba826)),
        DiffRowKind::HunkHeader => Some(rgba(0x89b4fa1a)),
        DiffRowKind::Context | DiffRowKind::NoNewline => None,
    }
}

/// 差分ビューのカーソル行に重ねる色。差分ビューにフォーカスがあるときは濃くする。
pub fn diff_cursor_color(focused: bool) -> Rgba {
    rgba(if focused { 0xcdd6f42e } else { 0xcdd6f412 })
}

/// 変更一覧の状態を表す2文字の色。
pub fn git_status_color(entry: &GitStatusEntry) -> Rgba {
    rgb(if entry.is_unmerged() {
        0xfab387
    } else if entry.is_deleted() {
        0xf38ba8
    } else if entry.is_untracked() || entry.index == 'A' {
        0xa6e3a1
    } else if matches!(entry.index, 'R' | 'C') {
        0xcba6f7
    } else {
        0x89b4fa
    })
}

/// ステータスバーの、Gitビューのペインの文言と背景色。
pub fn pane_badge(focus: PaneFocus) -> Option<(&'static str, Rgba)> {
    match focus {
        PaneFocus::Editor => None,
        PaneFocus::GitChanges => Some(("GIT", rgb(0xfab387))),
        PaneFocus::DiffView => Some(("DIFF", rgb(0x94e2d5))),
    }
}

pub fn text_color(style: TextStyleKind) -> Rgba {
    rgb(match style {
        TextStyleKind::Default => TEXT_COLOR,
        TextStyleKind::Syntax(token) => token_color(token),
        TextStyleKind::Composition => 0xf9e2af,
    })
}

fn token_color(token: TokenKind) -> u32 {
    match token {
        TokenKind::Keyword => 0xcba6f7,
        TokenKind::Type => 0xf9e2af,
        TokenKind::Function => 0x89b4fa,
        TokenKind::String => 0xa6e3a1,
        TokenKind::Number | TokenKind::Constant => 0xfab387,
        TokenKind::Comment => 0x9399b2,
        TokenKind::Operator => 0x89dceb,
        TokenKind::Variable => TEXT_COLOR,
        TokenKind::Punctuation => 0x9399b2,
    }
}

pub fn underline_color(underline: DiagnosticUnderline) -> Rgba {
    rgb(match underline {
        DiagnosticUnderline::Warning => 0xfab387,
        DiagnosticUnderline::Error => 0xf38ba8,
    })
}

pub fn cursor_color(style: CursorStyle) -> Rgba {
    match style {
        // 下の文字が読めるように透過させる。
        CursorStyle::Block => rgba(0xf5e0dc99),
        CursorStyle::Bar => rgb(0x89b4fa),
    }
}

/// ステータスバーのモード表示の文言と背景色。
pub fn mode_badge(mode: VimMode) -> (&'static str, Rgba) {
    use gledit_core::SelectionGranularity::{Char, Line};
    let (label, color) = match mode {
        VimMode::Normal => ("NORMAL", 0x89b4fa),
        VimMode::Insert => ("INSERT", 0xa6e3a1),
        VimMode::Visual { granularity: Char } => ("VISUAL", 0xcba6f7),
        VimMode::Visual { granularity: Line } => ("V-LINE", 0xcba6f7),
        VimMode::Command => ("COMMAND", 0xf9e2af),
    };
    (label, rgb(color))
}
