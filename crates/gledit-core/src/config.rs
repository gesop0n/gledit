//! ユーザー設定の型と、TOMLの解析と検証（ADR-0018）。
//!
//! このクレートはファイルを読まないため、呼び出し側がファイルの内容を渡す。色は `0xRRGGBBAA`
//! の値で持ち、描画に使う型への変換は呼び出し側が行う。

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::exclude::glob_error;
use crate::formatter::{FormatterSpec, builtin_formatter};
use crate::indent::IndentStyle;
use crate::language::{is_language_key, language_key_for_path};

/// 設定がない場合のフォント。
pub const DEFAULT_FONT_FAMILY: &str = "Menlo";
const DEFAULT_FONT_SIZE: f32 = 14.0;
const DEFAULT_LINE_HEIGHT: f32 = 22.0;
const FONT_SIZE_RANGE: RangeInclusive<f32> = 6.0..=72.0;
const LINE_HEIGHT_RANGE: RangeInclusive<f32> = 8.0..=144.0;
const INDENT_WIDTH_RANGE: RangeInclusive<usize> = 1..=16;
/// `[files].exclude` の既定値（ADR-0059）。
pub const DEFAULT_FILES_EXCLUDE: &[&str] = &[
    "**/.git",
    "**/.DS_Store",
    "**/.svn",
    "**/.hg",
    "**/.jj",
    "**/Thumbs.db",
];
/// 除外の指定の中で、既定の一覧に置き換える項目。
const DEFAULT_PLACEHOLDER: &str = "...";

/// 組み込みの既定値へ、設定ファイルの指定を重ねた設定。
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Config {
    pub editor: EditorConfig,
    pub theme: ThemeConfig,
    pub history: HistoryConfig,
    pub env: EnvConfig,
    /// 言語キーごとの上書き。
    pub languages: BTreeMap<String, LanguageConfig>,
    pub files: FilesConfig,
    pub file_tree: FileTreeConfig,
    pub search: SearchConfig,
}

/// `[files]`（ADR-0059）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilesConfig {
    /// ファイルツリー、ファイル検索、Grep、横断置換のすべてで除外するglob。
    pub exclude: Vec<String>,
    /// 解析できずに無視した指定の説明。あれば、横断置換は実行しない。
    pub invalid: Vec<String>,
}

impl Default for FilesConfig {
    fn default() -> Self {
        Self {
            exclude: DEFAULT_FILES_EXCLUDE
                .iter()
                .map(ToString::to_string)
                .collect(),
            invalid: Vec::new(),
        }
    }
}

/// `[file_tree]`（ADR-0059、ADR-0060）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileTreeConfig {
    /// `.` で始まる項目を表示する。
    pub show_dotfiles: bool,
    /// ignore規則の対象を表示する。ツリーの `.` キーで切り替える。
    pub show_ignored: bool,
    /// ファイルツリーだけで除外するglob。
    pub exclude: Vec<String>,
}

impl Default for FileTreeConfig {
    fn default() -> Self {
        Self {
            show_dotfiles: true,
            show_ignored: true,
            exclude: Vec::new(),
        }
    }
}

/// `[search]`（ADR-0059）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SearchConfig {
    /// ファイル検索、Grep、横断置換で除外するglob。
    pub exclude: Vec<String>,
    /// 解析できずに無視した指定の説明。あれば、横断置換は実行しない。
    pub invalid: Vec<String>,
}

/// `[history]`（ADR-0050）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HistoryConfig {
    /// `false` なら、履歴ファイルを読み書きしない。
    pub enabled: bool,
}

impl Default for HistoryConfig {
    fn default() -> Self {
        Self { enabled: true }
    }
}

/// `[env]`（ADR-0063）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EnvConfig {
    /// `true` なら、`.envrc` のあるプロジェクトの言語サーバーとフォーマッタを `direnv` の環境で
    /// 起動する。`.envrc` は、利用者が `direnv allow` したものだけを使う。
    pub direnv: bool,
}

/// `[editor]`。
#[derive(Debug, Clone, PartialEq)]
pub struct EditorConfig {
    pub font_family: String,
    /// フォントの大きさ（ピクセル）。
    pub font_size: f32,
    /// 行の高さ（ピクセル）。
    pub line_height: f32,
    /// 言語の慣習がないファイルと、無名バッファのインデント。
    pub indent: IndentOverride,
    /// 保存する前に整形するか（ADR-0049）。言語の指定があれば、そちらを優先する。
    pub format_on_save: bool,
}

impl Default for EditorConfig {
    fn default() -> Self {
        Self {
            font_family: DEFAULT_FONT_FAMILY.to_string(),
            font_size: DEFAULT_FONT_SIZE,
            line_height: DEFAULT_LINE_HEIGHT,
            indent: IndentOverride::default(),
            format_on_save: false,
        }
    }
}

/// インデントに使う文字。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IndentKind {
    Tabs,
    Spaces,
}

/// インデントの指定。`None` の項目は、重ねる先の値を使う。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct IndentOverride {
    pub style: Option<IndentKind>,
    pub width: Option<usize>,
}

impl IndentOverride {
    fn apply(self, base: IndentStyle) -> IndentStyle {
        let (kind, width) = match base {
            IndentStyle::Tabs { width } => (IndentKind::Tabs, width),
            IndentStyle::Spaces { width } => (IndentKind::Spaces, width),
        };
        // 幅0はインデントの計算で除算に失敗するため、直接組み立てた値も範囲内にする。
        let width = self
            .width
            .unwrap_or(width)
            .clamp(*INDENT_WIDTH_RANGE.start(), *INDENT_WIDTH_RANGE.end());
        match self.style.unwrap_or(kind) {
            IndentKind::Tabs => IndentStyle::Tabs { width },
            IndentKind::Spaces => IndentStyle::Spaces { width },
        }
    }
}

/// 外部コマンドの指定。`None` の項目は、組み込みの定義を使う。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CommandOverride {
    pub program: Option<String>,
    pub args: Option<Vec<String>>,
    /// `Some(false)` は、組み込みの定義があっても使わない。
    pub enabled: Option<bool>,
}

impl CommandOverride {
    fn resolve(&self, builtin: Option<(&str, &[&str])>) -> Option<(String, Vec<String>)> {
        if self.enabled == Some(false) {
            return None;
        }
        let program = self
            .program
            .clone()
            .or_else(|| builtin.map(|(program, _)| program.to_string()))?;
        let args = self.args.clone().unwrap_or_else(|| {
            builtin.map_or_else(Vec::new, |(_, args)| {
                args.iter().map(ToString::to_string).collect()
            })
        });
        Some((program, args))
    }
}

/// `[languages.<id>]`。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LanguageConfig {
    pub indent: IndentOverride,
    pub formatter: CommandOverride,
    /// 保存する前に整形するか。`None` は `[editor]` の指定を使う（ADR-0049）。
    pub format_on_save: Option<bool>,
    pub lsp: CommandOverride,
    /// 行コメントの記号。`None` は組み込みの定義を使い、空文字列は組み込みの定義があっても
    /// 使わない。
    pub comment_prefix: Option<String>,
}

/// 言語キーと、組み込みの言語サーバーのプログラム名。
const LANGUAGE_SERVERS: &[(&str, &str)] = &[
    ("go", "gopls"),
    ("cpp", "clangd"),
    ("rust", "rust-analyzer"),
    ("nix", "nil"),
];

/// 言語キー `key` の組み込みの言語サーバー。
fn builtin_lsp(key: &str) -> Option<(&'static str, &'static [&'static str])> {
    LANGUAGE_SERVERS
        .iter()
        .find(|(language, _)| *language == key)
        .map(|&(_, program)| (program, &[][..]))
}

/// 言語キーと、組み込みの行コメントの記号。
const COMMENT_PREFIXES: &[(&str, &str)] = &[
    ("go", "//"),
    ("cpp", "//"),
    ("rust", "//"),
    ("javascript", "//"),
    ("typescript", "//"),
    ("java", "//"),
    ("swift", "//"),
    ("nix", "#"),
    ("toml", "#"),
    ("makefile", "#"),
    ("yaml", "#"),
    ("sh", "#"),
    ("python", "#"),
    ("ruby", "#"),
    ("dockerfile", "#"),
    ("lua", "--"),
    ("sql", "--"),
];

/// 言語キー `key` の組み込みの行コメントの記号。
fn builtin_comment_prefix(key: &str) -> Option<&'static str> {
    COMMENT_PREFIXES
        .iter()
        .find(|(language, _)| *language == key)
        .map(|&(_, prefix)| prefix)
}

/// 言語サーバーを起動するコマンド。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LspSpec {
    pub program: String,
    pub args: Vec<String>,
}

/// 組み込みの配色。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ThemePreset {
    #[default]
    CatppuccinMocha,
    CatppuccinLatte,
}

/// `[theme.colors]` で上書きできる色。設定ファイルのキーは、名前をsnake_caseにしたもの。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeColor {
    Background,
    GutterBackground,
    GutterForeground,
    ActiveLineNumber,
    Text,
    StatusBackground,
    ModeForeground,
    PanelBackground,
    PanelBorder,
    SelectedRow,
    InactiveSelectedRow,
    PickerMatch,
    CurrentLine,
    MatchingBracket,
    SearchMatch,
    ActiveSearchMatch,
    Selection,
    Composition,
    CursorBlock,
    CursorBar,
    DiffAddedLine,
    DiffModifiedLine,
    DiffAdded,
    DiffModified,
    DiffDeleted,
    DiffAddedRow,
    DiffRemovedRow,
    DiffHunkRow,
    DiffHunkHeader,
    DiffCursor,
    InactiveDiffCursor,
    GitUnmerged,
    GitDeleted,
    GitAdded,
    GitRenamed,
    GitModified,
    DiagnosticWarning,
    DiagnosticError,
    ModeNormal,
    ModeInsert,
    ModeVisual,
    ModeCommand,
    PaneGitChanges,
    PaneDiffView,
    Keyword,
    Type,
    Function,
    String,
    Number,
    Comment,
    Operator,
    Variable,
    Constant,
    Punctuation,
    /// ポップアップの背景。
    PopupBackground,
    /// ポップアップの枠線。
    PopupBorder,
    /// ポップアップの見出し帯の背景。
    PopupHeaderBackground,
    /// 重要度がInformationの診断。
    DiagnosticInfo,
    /// 重要度がHintの診断。
    DiagnosticHint,
    /// ファイルツリーの階層を示す縦線。
    IndentGuide,
    /// 読み取り専用のスクロール位置インジケータ。
    ScrollbarThumb,
    /// ステータスバーの入力途中キー。
    PendingKey,
    /// 選択しているタブの背景。
    TabActiveBackground,
    /// 選択していないタブと、タブ一覧の背景。
    TabInactiveBackground,
    /// アクティブなペインの上端のアクセント。
    PaneAccent,
    /// 非アクティブなペインとウィンドウの上端のアクセント。
    PaneAccentInactive,
    /// 外部競合のバッジ。
    StatusConflict,
    /// ディスク上で削除されたファイルのバッジ。
    StatusDeleted,
    /// ファイルツリーの、ignore規則の対象の名前（ADR-0060）。
    IgnoredFile,
}

/// `[theme]`。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ThemeConfig {
    pub preset: ThemePreset,
    /// プリセットから上書きする色。値は `0xRRGGBBAA`。
    pub colors: BTreeMap<ThemeColor, u32>,
}

impl Config {
    /// `path` のファイルのインデント。`[languages.<id>]`、言語の慣習、`[editor]` の順に優先する。
    pub fn indent_for_path(&self, path: &Path) -> IndentStyle {
        let Some(key) = language_key_for_path(path) else {
            return self.default_indent();
        };
        let base = IndentStyle::builtin_for_language(key).unwrap_or_else(|| self.default_indent());
        self.languages
            .get(key)
            .map_or(base, |language| language.indent.apply(base))
    }

    /// 言語の慣習がないファイルと、無名バッファのインデント。
    pub fn default_indent(&self) -> IndentStyle {
        self.editor.indent.apply(IndentStyle::default())
    }

    /// `path` のファイルを整形するコマンド。定義がないか、無効にした場合は `None`。
    pub fn formatter_for_path(&self, path: &Path) -> Option<FormatterSpec> {
        let key = language_key_for_path(path)?;
        let command = self.languages.get(key).map(|language| &language.formatter);
        let (program, args) = command
            .unwrap_or(&CommandOverride::default())
            .resolve(builtin_formatter(key))?;
        Some(FormatterSpec { program, args })
    }

    /// `path` のファイルを保存する前に整形するか。`[languages.<id>]`、`[editor]` の順に優先する。
    /// 整形するコマンドがない場合（[`Self::formatter_for_path`] が `None`）は、整形せずに保存する。
    pub fn format_on_save_for_path(&self, path: &Path) -> bool {
        language_key_for_path(path)
            .and_then(|key| self.languages.get(key))
            .and_then(|language| language.format_on_save)
            .unwrap_or(self.editor.format_on_save)
    }

    /// `path` のファイルの行コメントの記号。組み込みも指定もないか、無効にした場合は `None`。
    pub fn comment_prefix_for_path(&self, path: &Path) -> Option<&str> {
        let key = language_key_for_path(path)?;
        self.languages
            .get(key)
            .and_then(|language| language.comment_prefix.as_deref())
            .or_else(|| builtin_comment_prefix(key))
            .filter(|prefix| !prefix.is_empty())
    }

    /// `path` のファイルの言語サーバー。組み込みも指定もないか、無効にした場合は `None`。
    pub fn lsp_for_path(&self, path: &Path) -> Option<LspSpec> {
        self.lsp_for_language(language_key_for_path(path)?)
    }

    /// 言語キー `key` の言語サーバー。
    pub(crate) fn lsp_for_language(&self, key: &str) -> Option<LspSpec> {
        let command = self.languages.get(key).map(|language| &language.lsp);
        let (program, args) = command
            .unwrap_or(&CommandOverride::default())
            .resolve(builtin_lsp(key))?;
        Some(LspSpec { program, args })
    }
}

/// 設定ファイルのパス。`var` は環境変数の値を返す。`GLEDIT_CONFIG`、
/// `$XDG_CONFIG_HOME/gledit/config.toml`、`$HOME/.config/gledit/config.toml` の順に選ぶ。
pub fn config_path(var: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let set = |name| {
        var(name)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    };
    set("GLEDIT_CONFIG").or_else(|| {
        set("XDG_CONFIG_HOME")
            // XDG Base Directoryの仕様では、相対パスの指定は無視する。
            .filter(|path| path.is_absolute())
            .or_else(|| set("HOME").map(|home| home.join(".config")))
            .map(|base| base.join("gledit").join("config.toml"))
    })
}

/// [`parse_config`] の結果。
#[derive(Debug, Clone, PartialEq)]
pub enum ConfigLoadOutcome {
    /// 適用できる設定。無効な項目は既定値にして、`warnings` に理由を入れる。
    Loaded {
        config: Box<Config>,
        warnings: Vec<String>,
    },
    /// TOMLとして解析できない。呼び出し側は直前の設定を使い続ける。
    Invalid { message: String },
}

/// 設定ファイルの内容を解析する。指定していない項目は、組み込みの既定値になる。
pub fn parse_config(input: &str) -> ConfigLoadOutcome {
    match toml::from_str::<toml::Table>(input) {
        Ok(root) => {
            let mut validator = Validator::default();
            let config = validator.config(root);
            ConfigLoadOutcome::Loaded {
                config: Box::new(config),
                warnings: validator.warnings,
            }
        }
        Err(err) => ConfigLoadOutcome::Invalid {
            message: syntax_error(input, &err),
        },
    }
}

/// ステータスバーに収まるように、行番号と説明を1行にする。
fn syntax_error(input: &str, err: &toml::de::Error) -> String {
    let message = err
        .message()
        .lines()
        .map(str::trim)
        .collect::<Vec<_>>()
        .join(", ");
    match err.span() {
        Some(span) => {
            let before = &input.as_bytes()[..span.start.min(input.len())];
            let line = before.iter().filter(|&&byte| byte == b'\n').count() + 1;
            format!("line {line}: {message}")
        }
        None => message,
    }
}

/// 解析したTOMLを項目ごとに確かめる。読み取った項目はテーブルから取り除き、残った項目を
/// 未知のキーとして知らせる。
#[derive(Default)]
struct Validator {
    warnings: Vec<String>,
}

impl Validator {
    fn warn(&mut self, message: String) {
        // 引用符付きのキーは改行を含められる。
        self.warnings.push(message.replace(char::is_control, " "));
    }

    fn unknown_keys(&mut self, path: &str, table: &toml::Table) {
        for key in table.keys() {
            self.warn(format!("unknown key {}", join(path, key)));
        }
    }

    /// `table` の `key` を取り出して `read` で変換する。変換できなければ `expected` を知らせる。
    fn field<T>(
        &mut self,
        table: &mut toml::Table,
        path: &str,
        key: &str,
        expected: &str,
        read: impl FnOnce(toml::Value) -> Option<T>,
    ) -> Option<T> {
        let value = read(table.remove(key)?);
        if value.is_none() {
            self.warn(format!("{} must be {expected}", join(path, key)));
        }
        value
    }

    /// `table` の `key` のテーブル。ないか、テーブルではない場合は空。
    fn table(&mut self, table: &mut toml::Table, path: &str, key: &str) -> toml::Table {
        self.field(table, path, key, "a table", into_table)
            .unwrap_or_default()
    }

    fn config(&mut self, mut root: toml::Table) -> Config {
        let editor = self.table(&mut root, "", "editor");
        let editor = self.editor(editor);
        let theme = self.table(&mut root, "", "theme");
        let theme = self.theme(theme);
        let history = self.table(&mut root, "", "history");
        let history = self.history(history);
        let env = self.table(&mut root, "", "env");
        let env = self.env(env);
        let languages = self.table(&mut root, "", "languages");
        let languages = self.languages(languages);
        let (files, unreadable) = self.excluding_section(&mut root, "files");
        let mut files = self.files(files);
        files.invalid.extend(unreadable);
        let file_tree = self.table(&mut root, "", "file_tree");
        let file_tree = self.file_tree(file_tree);
        let (search, unreadable) = self.excluding_section(&mut root, "search");
        let mut search = self.search(search);
        search.invalid.extend(unreadable);
        self.unknown_keys("", &root);
        Config {
            editor,
            theme,
            history,
            env,
            languages,
            files,
            file_tree,
            search,
        }
    }

    /// 横断置換の対象を決める `key` のテーブル。テーブルではないために無視した場合は、その警告も
    /// 返す。
    fn excluding_section(
        &mut self,
        root: &mut toml::Table,
        key: &str,
    ) -> (toml::Table, Option<String>) {
        let warned = self.warnings.len();
        let table = self.table(root, "", key);
        (table, self.warnings.get(warned).cloned())
    }

    fn files(&mut self, mut table: toml::Table) -> FilesConfig {
        const PATH: &str = "files";
        let (exclude, invalid) = self.exclude(&mut table, PATH, DEFAULT_FILES_EXCLUDE);
        self.unknown_keys(PATH, &table);
        FilesConfig { exclude, invalid }
    }

    fn file_tree(&mut self, mut table: toml::Table) -> FileTreeConfig {
        const PATH: &str = "file_tree";
        let default = FileTreeConfig::default();
        let show_dotfiles = self.boolean(&mut table, PATH, "show_dotfiles");
        let show_ignored = self.boolean(&mut table, PATH, "show_ignored");
        // 横断置換の対象には影響しないため、無視した指定は記録しない。
        let (exclude, _) = self.exclude(&mut table, PATH, &[]);
        self.unknown_keys(PATH, &table);
        FileTreeConfig {
            show_dotfiles: show_dotfiles.unwrap_or(default.show_dotfiles),
            show_ignored: show_ignored.unwrap_or(default.show_ignored),
            exclude,
        }
    }

    fn search(&mut self, mut table: toml::Table) -> SearchConfig {
        const PATH: &str = "search";
        let (exclude, invalid) = self.exclude(&mut table, PATH, &[]);
        self.unknown_keys(PATH, &table);
        SearchConfig { exclude, invalid }
    }

    /// `table` の `exclude` のglobと、無視した指定の説明。指定がなければ `defaults` にして、
    /// 指定の中の `...` は `defaults` に置き換える。
    fn exclude(
        &mut self,
        table: &mut toml::Table,
        path: &str,
        defaults: &[&str],
    ) -> (Vec<String>, Vec<String>) {
        let defaults = || defaults.iter().map(ToString::to_string);
        let Some(value) = table.remove("exclude") else {
            return (defaults().collect(), Vec::new());
        };
        let Some(patterns) = strings(value) else {
            self.warn(format!("{path}.exclude must be an array of strings"));
            let invalid = self.warnings.last().cloned();
            return (defaults().collect(), invalid.into_iter().collect());
        };
        let mut exclude = Vec::new();
        let mut invalid = Vec::new();
        for pattern in patterns {
            if pattern == DEFAULT_PLACEHOLDER {
                exclude.extend(defaults());
            } else if let Some(error) = glob_error(&pattern) {
                self.warn(format!("{path}.exclude: {error}"));
                invalid.extend(self.warnings.last().cloned());
            } else {
                exclude.push(pattern);
            }
        }
        (exclude, invalid)
    }

    fn env(&mut self, mut table: toml::Table) -> EnvConfig {
        const PATH: &str = "env";
        let direnv = self.boolean(&mut table, PATH, "direnv");
        self.unknown_keys(PATH, &table);
        EnvConfig {
            direnv: direnv.unwrap_or_default(),
        }
    }

    fn history(&mut self, mut table: toml::Table) -> HistoryConfig {
        const PATH: &str = "history";
        let enabled = self.field(&mut table, PATH, "enabled", "true or false", |value| {
            value.as_bool()
        });
        self.unknown_keys(PATH, &table);
        HistoryConfig {
            enabled: enabled.unwrap_or(HistoryConfig::default().enabled),
        }
    }

    fn editor(&mut self, mut table: toml::Table) -> EditorConfig {
        const PATH: &str = "editor";
        let default = EditorConfig::default();
        let font_family = self.field(&mut table, PATH, "font_family", "a font name", text);
        let font_size = self.field(
            &mut table,
            PATH,
            "font_size",
            &expected_number(&FONT_SIZE_RANGE),
            |value| number_in(&value, &FONT_SIZE_RANGE),
        );
        let line_height = self.field(
            &mut table,
            PATH,
            "line_height",
            &expected_number(&LINE_HEIGHT_RANGE),
            |value| number_in(&value, &LINE_HEIGHT_RANGE),
        );
        let indent = self.indent(&mut table, PATH);
        let format_on_save = self.boolean(&mut table, PATH, "format_on_save");
        self.unknown_keys(PATH, &table);

        let font_size = font_size.unwrap_or(default.font_size);
        // 行の高さが文字より小さいと、上下の行が重なって描画される。
        let line_height = match line_height {
            Some(height) if height < font_size => {
                self.warn(format!(
                    "{PATH}.line_height must be at least the font size ({font_size})"
                ));
                None
            }
            other => other,
        };
        // 行の高さを指定せずに文字を大きくした場合は、行が重ならないように比率を保って広げる。
        let line_height = line_height.unwrap_or_else(|| {
            (font_size * default.line_height / default.font_size)
                .round()
                .max(default.line_height)
        });
        EditorConfig {
            font_family: font_family.unwrap_or(default.font_family),
            font_size,
            line_height,
            indent,
            format_on_save: format_on_save.unwrap_or(default.format_on_save),
        }
    }

    fn boolean(&mut self, table: &mut toml::Table, path: &str, key: &str) -> Option<bool> {
        self.field(table, path, key, "true or false", |value| value.as_bool())
    }

    /// `parent` の `indent`。
    fn indent(&mut self, parent: &mut toml::Table, parent_path: &str) -> IndentOverride {
        let path = join(parent_path, "indent");
        let mut table = self.table(parent, parent_path, "indent");
        let style = self.field(
            &mut table,
            &path,
            "style",
            r#""tabs" or "spaces""#,
            |value| value.try_into().ok(),
        );
        let width = self.field(
            &mut table,
            &path,
            "width",
            "an integer from 1 to 16",
            |value| {
                usize::try_from(value.as_integer()?)
                    .ok()
                    .filter(|width| INDENT_WIDTH_RANGE.contains(width))
            },
        );
        self.unknown_keys(&path, &table);
        IndentOverride { style, width }
    }

    fn theme(&mut self, mut table: toml::Table) -> ThemeConfig {
        const PATH: &str = "theme";
        let preset = self.field(
            &mut table,
            PATH,
            "preset",
            r#""catppuccin-mocha" or "catppuccin-latte""#,
            |value| value.try_into().ok(),
        );
        let overrides = self.table(&mut table, PATH, "colors");
        self.unknown_keys(PATH, &table);

        let mut colors = BTreeMap::new();
        for (key, value) in overrides {
            let path = join("theme.colors", &key);
            let Ok(name) = toml::Value::String(key).try_into::<ThemeColor>() else {
                self.warn(format!("unknown key {path}"));
                continue;
            };
            match value.as_str().and_then(parse_color) {
                Some(color) => {
                    colors.insert(name, color);
                }
                None => self.warn(format!(r##"{path} must be "#RRGGBB" or "#RRGGBBAA""##)),
            }
        }
        ThemeConfig {
            preset: preset.unwrap_or_default(),
            colors,
        }
    }

    fn languages(&mut self, table: toml::Table) -> BTreeMap<String, LanguageConfig> {
        let mut languages = BTreeMap::new();
        for (key, value) in table {
            let path = join("languages", &key);
            if !is_language_key(&key) {
                self.warn(format!("unknown language {path}"));
                continue;
            }
            let Some(mut table) = into_table(value) else {
                self.warn(format!("{path} must be a table"));
                continue;
            };
            let indent = self.indent(&mut table, &path);
            let formatter = self.command(
                &mut table,
                &path,
                "formatter",
                builtin_formatter(&key).is_some(),
            );
            let format_on_save = self.boolean(&mut table, &path, "format_on_save");
            let lsp = self.command(&mut table, &path, "lsp", builtin_lsp(&key).is_some());
            let comment_prefix = self.field(
                &mut table,
                &path,
                "comment_prefix",
                "a string without line breaks",
                line_comment_prefix,
            );
            self.unknown_keys(&path, &table);
            languages.insert(
                key,
                LanguageConfig {
                    indent,
                    formatter,
                    format_on_save,
                    lsp,
                    comment_prefix,
                },
            );
        }
        languages
    }

    /// `parent` の `key` にある外部コマンドの指定。`builtin` は組み込みの定義があるか。
    fn command(
        &mut self,
        parent: &mut toml::Table,
        parent_path: &str,
        key: &str,
        builtin: bool,
    ) -> CommandOverride {
        let path = join(parent_path, key);
        let mut table = self.table(parent, parent_path, key);
        let specified = !table.is_empty();
        let program = self.field(&mut table, &path, "program", "a command name", text);
        let args = self.field(&mut table, &path, "args", "an array of strings", strings);
        let enabled = self.boolean(&mut table, &path, "enabled");
        self.unknown_keys(&path, &table);
        if specified && !builtin && program.is_none() && enabled != Some(false) {
            self.warn(format!("{path}.program is required"));
        }
        CommandOverride {
            program,
            args,
            enabled,
        }
    }
}

fn join(path: &str, key: &str) -> String {
    if path.is_empty() {
        key.to_string()
    } else {
        format!("{path}.{key}")
    }
}

fn into_table(value: toml::Value) -> Option<toml::Table> {
    match value {
        toml::Value::Table(table) => Some(table),
        _ => None,
    }
}

/// 空ではない文字列。
fn text(value: toml::Value) -> Option<String> {
    match value {
        toml::Value::String(text) if !text.trim().is_empty() => Some(text),
        _ => None,
    }
}

/// 改行を含まない文字列。前後の空白は、コメントの判定と追加で使わないため取り除く。
fn line_comment_prefix(value: toml::Value) -> Option<String> {
    match value {
        toml::Value::String(text) if !text.contains(['\n', '\r']) => Some(text.trim().to_string()),
        _ => None,
    }
}

fn strings(value: toml::Value) -> Option<Vec<String>> {
    match value {
        toml::Value::Array(values) => values
            .into_iter()
            .map(|value| match value {
                toml::Value::String(text) => Some(text),
                _ => None,
            })
            .collect(),
        _ => None,
    }
}

fn number_in(value: &toml::Value, range: &RangeInclusive<f32>) -> Option<f32> {
    let number = match value {
        toml::Value::Integer(number) => *number as f32,
        toml::Value::Float(number) => *number as f32,
        _ => return None,
    };
    range.contains(&number).then_some(number)
}

fn expected_number(range: &RangeInclusive<f32>) -> String {
    format!("a number from {} to {}", range.start(), range.end())
}

/// `#RRGGBB` か `#RRGGBBAA` を `0xRRGGBBAA` にする。
fn parse_color(text: &str) -> Option<u32> {
    let digits = text.strip_prefix('#')?;
    // `from_str_radix` は先頭の `+` も受け付ける。
    if !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let value = u32::from_str_radix(digits, 16).ok()?;
    match digits.len() {
        6 => Some((value << 8) | 0xff),
        8 => Some(value),
        _ => None,
    }
}
