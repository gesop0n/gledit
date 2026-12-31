//! 文書ごとのインデント方式（ADR-0014）。

use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IndentStyle {
    Tabs { width: usize },
    Spaces { width: usize },
}

impl Default for IndentStyle {
    fn default() -> Self {
        Self::Spaces { width: 4 }
    }
}

impl IndentStyle {
    pub(crate) fn for_path(path: &Path) -> Self {
        let name = path.file_name().and_then(|name| name.to_str());
        if matches!(name, Some("Makefile" | "makefile" | "GNUmakefile")) {
            return Self::Tabs { width: 4 };
        }
        match path.extension().and_then(|extension| extension.to_str()) {
            Some("go") => Self::Tabs { width: 4 },
            Some("rs" | "toml") => Self::Spaces { width: 4 },
            Some("nix" | "json" | "yaml" | "yml" | "md" | "ts" | "tsx" | "js" | "jsx") => {
                Self::Spaces { width: 2 }
            }
            _ => Self::default(),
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
        let columns = indent.chars().fold(0, |column, ch| match ch {
            '\t' => column + width - column % width,
            _ => column + 1,
        });
        self.whitespace(columns.saturating_add_signed(levels.saturating_mul(width as isize)))
    }

    fn whitespace(self, columns: usize) -> String {
        match self {
            Self::Tabs { width } => "\t".repeat(columns / width) + &" ".repeat(columns % width),
            Self::Spaces { .. } => " ".repeat(columns),
        }
    }
}

/// 行頭の空白とタブ。
pub(crate) fn leading_whitespace(text: &str) -> &str {
    &text[..text.len() - text.trim_start_matches([' ', '\t']).len()]
}
