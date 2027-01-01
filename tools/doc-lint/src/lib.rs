//! `docs/adr/` のADRについて、構造・整合性と文章・スタイルを検査する（ADR-0039）。

mod markdown;
mod structure;
mod style;

use std::collections::HashSet;
use std::ffi::OsStr;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use markdown::Document;

const ADR_DIR: &str = "docs/adr";
const README: &str = "README.md";
const TEMPLATE: &str = "0000-template.md";
const README_PATH: &str = "docs/adr/README.md";

/// 検査の入力。
#[derive(Debug)]
pub struct Options {
    /// 検査対象リポジトリのルート。この下の `docs/adr/` を読む。
    pub root: PathBuf,
    pub style_target: StyleTarget,
}

/// 文章・スタイルチェックの対象。構造・整合性チェックは、指定に関係なく全ADRが対象になる。
#[derive(Debug, Default)]
pub enum StyleTarget {
    /// ステータスが `提案中` のADRと、`git status` が変更・追加・未追跡と報告するADR。
    /// 提案中でなく、`HEAD` との差分が `- ステータス:` の行だけのADRは除く。
    #[default]
    ChangedOrProposed,
    All,
    /// 指定したADRだけを対象にする。相対パスはカレントディレクトリ、次に `root` を基準に解決する。
    /// `README.md` とテンプレートの指定は無視する。
    Files(Vec<PathBuf>),
}

/// 1件の指摘。`Display` は `path:line: [rule-id] メッセージ` を出力する。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Diagnostic {
    /// `root` からの相対パス。
    pub path: String,
    /// 1始まりの行番号。
    pub line: usize,
    pub rule: &'static str,
    pub message: String,
}

impl Diagnostic {
    fn new(path: &str, line: usize, rule: &'static str, message: impl Into<String>) -> Self {
        Self {
            path: path.to_string(),
            line,
            rule,
            message: message.into(),
        }
    }
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}:{}: [{}] {}",
            self.path, self.line, self.rule, self.message
        )
    }
}

/// 検査の結果。
#[derive(Debug)]
pub struct Report {
    /// パス、行番号の順に並ぶ。
    pub diagnostics: Vec<Diagnostic>,
    /// 検査は続けられたが、利用者に知らせる必要がある事項。
    pub warnings: Vec<String>,
}

/// 検査を実行できなかった理由。
#[derive(Debug)]
pub enum Error {
    Io {
        path: PathBuf,
        source: io::Error,
    },
    /// `StyleTarget::Files` の指定が、`docs/adr/` のADRではない。
    NotAnAdr(PathBuf),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, source } => {
                write!(f, "{} を読み込めない: {source}", path.display())
            }
            Self::NotAnAdr(path) => {
                write!(f, "{} は {ADR_DIR} のADRではない", path.display())
            }
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            Self::NotAnAdr(_) => None,
        }
    }
}

struct Adr {
    file_name: String,
    /// 指摘に表示する、`root` からの相対パス。
    path: String,
    doc: Document,
}

impl Adr {
    /// ファイル名の先頭4桁。
    fn number(&self) -> Option<&str> {
        self.file_name
            .get(..4)
            .filter(|n| n.bytes().all(|b| b.is_ascii_digit()))
    }
}

/// `options.root` の `docs/adr/` を検査する。
pub fn lint(options: &Options) -> Result<Report, Error> {
    let dir = options.root.join(ADR_DIR);
    let adrs = load_adrs(&dir)?;
    let mut diagnostics = Vec::new();
    let mut warnings = Vec::new();

    structure::check_filenames(&adrs, &mut diagnostics);
    let numbers: HashSet<&str> = adrs.iter().filter_map(Adr::number).collect();
    let mut headers = Vec::with_capacity(adrs.len());
    for adr in &adrs {
        headers.push(structure::check_header(adr, &numbers, &mut diagnostics));
        structure::check_sections(adr, &mut diagnostics);
        structure::check_links(&adr.path, &dir, &adr.doc, &mut diagnostics);
        structure::check_placeholders(&adr.path, &adr.doc, &mut diagnostics);
    }

    let readme_path = dir.join(README);
    match fs::read_to_string(&readme_path) {
        Ok(source) => {
            let readme = Document::parse(source);
            structure::check_links(README_PATH, &dir, &readme, &mut diagnostics);
            structure::check_placeholders(README_PATH, &readme, &mut diagnostics);
            structure::check_readme(&readme, &adrs, &headers, &mut diagnostics);
        }
        Err(source) if source.kind() == io::ErrorKind::NotFound => {
            diagnostics.push(Diagnostic::new(
                README_PATH,
                1,
                "struct-readme-sync",
                "一覧テーブルを持つ README.md がない",
            ));
        }
        Err(source) => {
            return Err(Error::Io {
                path: readme_path,
                source,
            });
        }
    }

    let targets: Vec<&Adr> = match &options.style_target {
        StyleTarget::All => adrs.iter().collect(),
        StyleTarget::Files(files) => specified_adrs(&options.root, &dir, &adrs, files)?,
        StyleTarget::ChangedOrProposed => {
            let changed = changed_file_names(&options.root).unwrap_or_else(|reason| {
                warnings.push(format!(
                    "git status を実行できないため、提案中のADRだけを文章チェックする: {reason}"
                ));
                HashSet::new()
            });
            adrs.iter()
                .zip(&headers)
                .filter(|(adr, header)| {
                    header.status.as_deref() == Some("提案中")
                        || (changed.contains(&adr.file_name)
                            && !differs_only_in_status(&options.root, adr))
                })
                .map(|(adr, _)| adr)
                .collect()
        }
    };
    for adr in targets {
        style::check(&adr.path, &adr.doc, &mut diagnostics);
    }

    diagnostics.sort();
    Ok(Report {
        diagnostics,
        warnings,
    })
}

fn load_adrs(dir: &Path) -> Result<Vec<Adr>, Error> {
    let io_error = |path: &Path| {
        let path = path.to_path_buf();
        move |source| Error::Io { path, source }
    };
    let mut file_names = Vec::new();
    for entry in fs::read_dir(dir).map_err(io_error(dir))? {
        let path = entry.map_err(io_error(dir))?.path();
        let Some(name) = path.file_name().and_then(OsStr::to_str) else {
            continue;
        };
        if name.ends_with(".md") && name != README && name != TEMPLATE && path.is_file() {
            file_names.push(name.to_string());
        }
    }
    file_names.sort();

    file_names
        .into_iter()
        .map(|file_name| {
            let path = dir.join(&file_name);
            let source = fs::read_to_string(&path).map_err(io_error(&path))?;
            Ok(Adr {
                path: format!("{ADR_DIR}/{file_name}"),
                doc: Document::parse(source),
                file_name,
            })
        })
        .collect()
}

fn specified_adrs<'a>(
    root: &Path,
    dir: &Path,
    adrs: &'a [Adr],
    files: &[PathBuf],
) -> Result<Vec<&'a Adr>, Error> {
    let canonical_dir = fs::canonicalize(dir).map_err(|source| Error::Io {
        path: dir.to_path_buf(),
        source,
    })?;
    let mut indices = Vec::new();
    for file in files {
        let name = [file.clone(), root.join(file)]
            .iter()
            .filter_map(|candidate| fs::canonicalize(candidate).ok())
            .find(|path| path.parent() == Some(canonical_dir.as_path()))
            .and_then(|path| Some(path.file_name()?.to_str()?.to_string()));
        match name.as_deref() {
            Some(README | TEMPLATE) => {}
            Some(name) => indices.push(
                adrs.iter()
                    .position(|adr| adr.file_name == name)
                    .ok_or_else(|| Error::NotAnAdr(file.clone()))?,
            ),
            None => return Err(Error::NotAnAdr(file.clone())),
        }
    }
    indices.sort_unstable();
    indices.dedup();
    Ok(indices.into_iter().map(|i| &adrs[i]).collect())
}

fn git(root: &Path) -> Command {
    let mut command = Command::new("git");
    command.arg("-C").arg(root);
    command
}

/// 置き換えによるステータス更新で、書き換えない本文の指摘を出さないための判定。
/// `HEAD` から内容を取得できないADRは、新規として `false` を返す。
fn differs_only_in_status(root: &Path, adr: &Adr) -> bool {
    // `HEAD:./` は、リポジトリ最上位ではなく `-C` のディレクトリを基準に解決される。
    let Ok(output) = git(root)
        .args(["show", &format!("HEAD:./{}", adr.path)])
        .output()
    else {
        return false;
    };
    output.status.success()
        && without_status(&String::from_utf8_lossy(&output.stdout))
            .eq(without_status(&adr.doc.source))
}

/// メタデータの `- ステータス:` 行の値を除いた行の並び。
fn without_status(source: &str) -> impl Iterator<Item = &str> {
    const PREFIX: &str = "- ステータス:";
    let status = source.lines().position(|line| line.starts_with(PREFIX));
    source
        .lines()
        .enumerate()
        .map(move |(i, line)| if Some(i) == status { PREFIX } else { line })
}

/// `docs/adr/` 直下で、コミットされていない変更があるファイル名を返す。
fn changed_file_names(root: &Path) -> Result<HashSet<String>, String> {
    let output = git(root)
        // `git status` がインデックスを書き換えて、並行するgit操作とロックを取り合うのを防ぐ。
        .args(["--no-optional-locks", "status", "--porcelain", "-z"])
        .args(["--untracked-files=all", "--", ADR_DIR])
        .output()
        .map_err(|error| error.to_string())?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(stderr.lines().next().unwrap_or_default().to_string());
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut entries = stdout.split('\0');
    let mut names = HashSet::new();
    while let Some(entry) = entries.next() {
        let (Some(status), Some(path)) = (entry.get(..2), entry.get(3..)) else {
            continue;
        };
        // `-z` では、名前変更とコピーの直後に変更元のパスが独立した項目として続く。
        if status.contains(['R', 'C']) {
            entries.next();
        }
        // 出力はリポジトリ最上位からの相対パスになるため、末尾の一致で判定する。
        let path = Path::new(path);
        if path.parent().is_some_and(|dir| dir.ends_with(ADR_DIR))
            && let Some(name) = path.file_name().and_then(OsStr::to_str)
        {
            names.insert(name.to_string());
        }
    }
    Ok(names)
}
