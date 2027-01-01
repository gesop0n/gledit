//! 文書ごとのインデント方式（ADR-0014）。言語や設定による選び方は
//! [`Config::indent_for_path`](crate::Config::indent_for_path) にある。

/// インデント1段に使う文字と、その表示列数。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndentStyle {
    Tabs { width: usize },
    Spaces { width: usize },
}

impl Default for IndentStyle {
    fn default() -> Self {
        Self::Spaces { width: 4 }
    }
}

impl IndentStyle {
    /// 言語キー `key` の組み込みの既定。言語の慣習がない場合は `None`。
    pub(crate) fn builtin_for_language(key: &str) -> Option<Self> {
        match key {
            "go" | "makefile" => Some(Self::Tabs { width: 4 }),
            "rust" | "toml" => Some(Self::Spaces { width: 4 }),
            "nix" | "json" | "yaml" | "markdown" | "typescript" | "javascript" => {
                Some(Self::Spaces { width: 2 })
            }
            _ => None,
        }
    }

    /// インデント1段の表示列数。タブの表示幅にも使う。
    pub(crate) fn width(self) -> usize {
        match self {
            Self::Tabs { width } | Self::Spaces { width } => width,
        }
    }

    /// インデント1段分の文字列。
    pub(crate) fn unit(self) -> String {
        self.whitespace(self.width())
    }

    /// 表示列 `column` でTabキーを押したときに入力する文字列。
    pub(crate) fn tab_at(self, column: usize) -> String {
        match self {
            Self::Tabs { .. } => "\t".to_string(),
            Self::Spaces { width } => " ".repeat(width - column % width),
        }
    }

    /// `indent`（空白とタブの並び）を `levels` 段深くした文字列。負の値は浅くする。
    pub(crate) fn shift(self, indent: &str, levels: isize) -> String {
        let width = self.width();
        let columns = indent
            .chars()
            .fold(0, |column, ch| column_after(column, ch, width));
        self.whitespace(columns.saturating_add_signed(levels.saturating_mul(width as isize)))
    }

    fn whitespace(self, columns: usize) -> String {
        match self {
            Self::Tabs { width } => "\t".repeat(columns / width) + &" ".repeat(columns % width),
            Self::Spaces { .. } => " ".repeat(columns),
        }
    }
}

/// 表示列 `column` に置いたインデントの文字 `ch`（空白かタブ）の、次の表示列。
pub(crate) fn column_after(column: usize, ch: char, tab_width: usize) -> usize {
    match ch {
        '\t' => column + tab_width - column % tab_width,
        _ => column + 1,
    }
}

/// 行頭の空白とタブ。
pub(crate) fn leading_whitespace(text: &str) -> &str {
    &text[..text.len() - text.trim_start_matches([' ', '\t']).len()]
}
