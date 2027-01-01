//! ファイル名から言語を引く [`language_key_for_path`] と、言語の定義を持つ
//! [`LanguageRegistry`]（ADR-0015、ADR-0018）。
//!
//! 言語ごとの文法とハイライトクエリは [`LanguageDefinition`] にまとめる。外部の文法や
//! `highlights.scm` を追加する場合は、定義を作って登録する。

use std::path::Path;
use std::sync::{Arc, LazyLock, OnceLock};

use tree_sitter::{Language, Query, QueryError};

use crate::render::TokenKind;

/// 言語キーと、そのファイル名、拡張子。インデント、フォーマッタ、LSP、構文ハイライト、
/// 括弧の対応、行コメントの記号は、このキーで言語を引く。
const LANGUAGE_FILES: &[(&str, &[&str], &[&str])] = &[
    ("go", &[], &["go"]),
    (
        "cpp",
        &[],
        &["cpp", "cc", "cxx", "hpp", "hh", "hxx", "h", "c"],
    ),
    ("rust", &[], &["rs"]),
    ("nix", &[], &["nix"]),
    ("json", &[], &["json"]),
    ("toml", &["Cargo.lock", "poetry.lock", "uv.lock"], &["toml"]),
    ("makefile", &["Makefile", "makefile", "GNUmakefile"], &[]),
    ("yaml", &[], &["yaml", "yml"]),
    ("markdown", &[], &["md"]),
    ("javascript", &[], &["js", "jsx"]),
    ("typescript", &[], &["ts", "tsx"]),
    ("java", &[], &["java"]),
    ("swift", &[], &["swift"]),
    (
        "sh",
        &[
            ".bashrc",
            ".bash_profile",
            ".profile",
            ".zshrc",
            ".zprofile",
            ".zshenv",
            ".envrc",
        ],
        &["sh", "bash", "zsh"],
    ),
    ("python", &[], &["py", "pyi"]),
    ("ruby", &["Gemfile", "Rakefile"], &["rb"]),
    (
        "dockerfile",
        &["Dockerfile", "Containerfile"],
        &["dockerfile"],
    ),
    ("lua", &[], &["lua"]),
    ("sql", &[], &["sql"]),
];

/// `path` の言語キー。ファイル名が一致する言語を優先し、次に拡張子で選ぶ。対応する言語が
/// なければ `None`。
pub fn language_key_for_path(path: &Path) -> Option<&'static str> {
    let name = path.file_name().and_then(|name| name.to_str());
    let extension = path.extension().and_then(|extension| extension.to_str());
    let listed =
        |list: &[&str], value: Option<&str>| value.is_some_and(|value| list.contains(&value));
    LANGUAGE_FILES
        .iter()
        .find(|(_, names, _)| listed(names, name))
        .or_else(|| {
            LANGUAGE_FILES
                .iter()
                .find(|(_, _, extensions)| listed(extensions, extension))
        })
        .map(|&(key, _, _)| key)
}

/// 言語キーとして使える名前か。
pub(crate) fn is_language_key(key: &str) -> bool {
    LANGUAGE_FILES.iter().any(|&(known, _, _)| known == key)
}

/// 言語の識別子。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LanguageId(Arc<str>);

impl LanguageId {
    pub fn new(name: &str) -> Self {
        Self(name.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// コンパイル済みのハイライトクエリと、キャプチャ番号から色の種類と順位への対応。
#[derive(Debug)]
pub struct HighlightQuery {
    pub(crate) query: Query,
    /// 添字はキャプチャ番号。値は色の種類と順位で、同じ範囲を複数のキャプチャが指す場合は順位の
    /// 大きいものを優先する。`None` のキャプチャは色を付けない。
    pub(crate) captures: Vec<Option<(TokenKind, u8)>>,
}

/// 1つの言語の文法とハイライトクエリ。
#[derive(Debug)]
pub struct LanguageDefinition {
    id: LanguageId,
    grammar: Language,
    query_source: String,
    /// クエリのコンパイルは、使う言語だけ最初の1回に実行する。
    query: OnceLock<Result<HighlightQuery, QueryError>>,
}

impl LanguageDefinition {
    /// `id` は言語キー。`queries` は順に連結して1つのクエリにする。
    fn new(id: &str, grammar: Language, queries: &[&str]) -> Self {
        Self {
            id: LanguageId::new(id),
            grammar,
            query_source: queries.join("\n"),
            query: OnceLock::new(),
        }
    }

    pub fn id(&self) -> &LanguageId {
        &self.id
    }

    pub(crate) fn grammar(&self) -> &Language {
        &self.grammar
    }

    /// コンパイル済みのハイライトクエリ。クエリが文法に合わない場合はエラーになる。
    pub fn query(&self) -> Result<&HighlightQuery, &QueryError> {
        self.query
            .get_or_init(|| {
                let query = Query::new(&self.grammar, &self.query_source)?;
                let captures = query
                    .capture_names()
                    .iter()
                    .map(|name| capture_style(name))
                    .collect();
                Ok(HighlightQuery { query, captures })
            })
            .as_ref()
    }
}

/// ドット区切りのキャプチャ名を、後ろの要素を削りながら [`TokenKind`] と順位に対応付ける。
fn capture_style(capture: &str) -> Option<(TokenKind, u8)> {
    let mut name = capture;
    loop {
        let kind = match name {
            "keyword" => Some(TokenKind::Keyword),
            "type" | "constructor" => Some(TokenKind::Type),
            "function" => Some(TokenKind::Function),
            "string" => Some(TokenKind::String),
            "number" => Some(TokenKind::Number),
            "comment" => Some(TokenKind::Comment),
            "operator" => Some(TokenKind::Operator),
            "variable" => Some(TokenKind::Variable),
            "constant" | "boolean" => Some(TokenKind::Constant),
            "punctuation" | "delimiter" => Some(TokenKind::Punctuation),
            _ => None,
        };
        if let Some(kind) = kind {
            let precedence = match name {
                // 全ての識別子に付く汎用の規則。
                "variable" => 0,
                // 大文字で始まる名前からの推測で、大文字だけの定数の名前にも一致する。
                "constructor" => 1,
                // 大文字だけの名前からの推測を含むため、文法上の位置で決まる型や関数に譲る。
                "constant" | "boolean" => 2,
                _ => 3,
            };
            return Some((kind, precedence));
        }
        name = name.rsplit_once('.')?.0;
    }
}

/// ファイル名から言語を引く。
#[derive(Debug)]
pub struct LanguageRegistry {
    languages: Vec<Arc<LanguageDefinition>>,
}

impl LanguageRegistry {
    /// 静的に組み込んだ言語（Go、C++/C、Rust、Nix、JSON、TOML）を持つレジストリ。
    pub fn builtin() -> Arc<Self> {
        static BUILTIN: LazyLock<Arc<LanguageRegistry>> = LazyLock::new(|| {
            Arc::new(LanguageRegistry {
                languages: builtin_languages().into_iter().map(Arc::new).collect(),
            })
        });
        BUILTIN.clone()
    }

    /// [`language_key_for_path`] の言語の定義。文法を持たない言語では `None`。
    pub fn language_for_path(&self, path: &Path) -> Option<Arc<LanguageDefinition>> {
        let key = language_key_for_path(path)?;
        self.languages
            .iter()
            .find(|language| language.id.as_str() == key)
            .cloned()
    }
}

/// Rustの数値リテラルは上流のクエリで定数に分類されるため、数値として上書きする。
const RUST_NUMBER_QUERY: &str = "[(integer_literal) (float_literal)] @number";

/// 上流の定数の規則は、正規表現の末尾に余分な `'` があり一致しないため、定数を分類し直す。
const RUST_CONSTANT_QUERY: &str = r#"
(const_item name: (identifier) @constant)
(static_item name: (identifier) @constant)
((identifier) @constant (#match? @constant "^[A-Z][A-Z\\d_]+$"))
"#;

fn builtin_languages() -> Vec<LanguageDefinition> {
    vec![
        LanguageDefinition::new(
            "go",
            tree_sitter_go::LANGUAGE.into(),
            &[tree_sitter_go::HIGHLIGHTS_QUERY],
        ),
        // C++の文法はCを含むため、CのクエリにC++固有のクエリを追加してCも色付けする。
        LanguageDefinition::new(
            "cpp",
            tree_sitter_cpp::LANGUAGE.into(),
            &[
                tree_sitter_c::HIGHLIGHT_QUERY,
                tree_sitter_cpp::HIGHLIGHT_QUERY,
            ],
        ),
        LanguageDefinition::new(
            "rust",
            tree_sitter_rust::LANGUAGE.into(),
            &[
                tree_sitter_rust::HIGHLIGHTS_QUERY,
                RUST_NUMBER_QUERY,
                RUST_CONSTANT_QUERY,
            ],
        ),
        LanguageDefinition::new(
            "nix",
            tree_sitter_nix::LANGUAGE.into(),
            &[tree_sitter_nix::HIGHLIGHTS_QUERY],
        ),
        LanguageDefinition::new(
            "json",
            tree_sitter_json::LANGUAGE.into(),
            &[tree_sitter_json::HIGHLIGHTS_QUERY],
        ),
        LanguageDefinition::new(
            "toml",
            tree_sitter_toml_ng::LANGUAGE.into(),
            &[tree_sitter_toml_ng::HIGHLIGHTS_QUERY],
        ),
    ]
}
