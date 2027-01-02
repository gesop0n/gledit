//! ファイルツリー、ファイル検索、プロジェクトGrep、横断置換で共有する除外規則（ADR-0059、
//! ADR-0060）。
//!
//! `[files].exclude`、ignore規則、`[file_tree]` と `[search]` の3層で除外する。ディスクの走査、
//! 走査しない未保存の文書、1階層ずつ読むファイルツリーは、いずれもここでignore規則を照合する。
//! 走査の `ignore` クレートに規則を適用させないのは、`.git` ファイルの相対パスの `gitdir:` を
//! プロセスのカレントディレクトリから解決するため。

use std::borrow::Cow;
use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs::{self, FileType};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use ignore::Match;
use ignore::gitignore::{Gitignore, GitignoreBuilder};

use crate::config::Config;
use crate::file_io::normalize_path;

/// 項目をプロジェクトの検索の対象から外している規則。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExclusionSource {
    /// `.ignore`。
    IgnoreFile,
    /// `.gitignore`。
    Gitignore,
    /// `.git/info/exclude`。
    GitExclude,
    /// グローバルgitignore（`core.excludesFile`）。
    GlobalGitignore,
    /// `config.toml` の `[search].exclude`。
    SearchSetting,
}

impl ExclusionSource {
    /// ignore規則による除外。ファイルツリーは薄く表示し、`.` で隠せる（ADR-0060）。
    pub fn is_ignore_rule(self) -> bool {
        self != Self::SearchSetting
    }

    /// ステータスバーの相対パスに添える、除外の理由。
    pub fn note(self) -> &'static str {
        match self {
            Self::IgnoreFile => "[ignored: .ignore]",
            Self::Gitignore => "[ignored: .gitignore]",
            Self::GitExclude => "[ignored: .git/info/exclude]",
            Self::GlobalGitignore => "[ignored: global]",
            Self::SearchSetting => "[excluded: search]",
        }
    }

    /// [`Self::note`] が収まらない幅で使う短い表記。長いものから順に並べる。
    pub fn short_notes(self) -> [&'static str; 2] {
        match self {
            Self::IgnoreFile => ["[.ignore]", "[ignored]"],
            Self::Gitignore => ["[.gitignore]", "[ignored]"],
            Self::GitExclude => ["[git exclude]", "[ignored]"],
            Self::GlobalGitignore => ["[global]", "[ignored]"],
            Self::SearchSetting => ["[search excl]", "[excluded]"],
        }
    }
}

/// 除外のglobとして解析できない場合の理由。
pub(crate) fn glob_error(pattern: &str) -> Option<String> {
    let mut builder = glob_builder(Path::new(""));
    builder
        .add_line(None, &literal_comment(pattern))
        .and_then(|builder| builder.build())
        .err()
        .map(|error| error.to_string())
}

/// `.gitignore` と同じ書式のglobを、`root` を基準に照合する。
fn glob_builder(root: &Path) -> GitignoreBuilder {
    let mut builder = GitignoreBuilder::new(root);
    // 閉じていない `[` を文字として扱うと、書き間違いが分からない。
    builder.allow_unclosed_class(false);
    builder
}

/// 設定の指定は `.gitignore` の行ではないため、先頭の `#` をコメントにしない。
fn literal_comment(pattern: &str) -> Cow<'_, str> {
    if pattern.starts_with('#') {
        Cow::Owned(format!("\\{pattern}"))
    } else {
        Cow::Borrowed(pattern)
    }
}

/// `.gitignore` の書式で、どの階層でも一致する指定か。`**/` で始まらない指定は、先頭か途中に
/// `/` があると、基準のディレクトリからの指定になる。
fn matches_at_any_depth(pattern: &str) -> bool {
    let body = pattern.strip_prefix('!').unwrap_or(pattern);
    body.starts_with("**/") || !body.trim_end().trim_end_matches('/').contains('/')
}

/// 除外するglobの一覧。
#[derive(Debug)]
struct Globs(Gitignore);

impl Globs {
    fn new(root: &Path, patterns: &[String]) -> Self {
        let mut builder = glob_builder(root);
        for pattern in patterns {
            // 設定の読み込みで解析できた指定だけを受け取る。
            let _ = builder.add_line(None, &literal_comment(pattern));
        }
        Self(builder.build().unwrap_or_else(|_| Gitignore::empty()))
    }

    fn matches(&self, relative: &Path, is_dir: bool) -> bool {
        self.0.matched(relative, is_dir).is_ignore()
    }
}

/// 検索の対象から外すglobの指定。ファイルの列挙、Grep、横断置換の要求に持たせる。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchExcludes {
    files: Vec<String>,
    search: Vec<String>,
}

impl SearchExcludes {
    pub(crate) fn new(config: &Config) -> Self {
        Self {
            files: config.files.exclude.clone(),
            search: config.search.exclude.clone(),
        }
    }

    /// 検索ルート `root` の走査と、未保存の文書に適用する規則。
    pub(crate) fn rules(&self, root: &Path) -> SearchRules {
        let canonical_root = resolve(root);
        SearchRules {
            common: CommonExcludes::new(root, &canonical_root, &self.files),
            search: Globs::new(root, &self.search),
            inside_dot_git: is_inside_dot_git(&canonical_root),
            ignore: Mutex::new(IgnoreRules::new(&canonical_root)),
            root: canonical_root,
        }
    }
}

/// [`SearchExcludes`] とignore規則を、1つの検索ルートに対して組み立てたもの。
#[derive(Debug)]
pub(crate) struct SearchRules {
    common: CommonExcludes,
    search: Globs,
    /// 検索ルートが `.git` の中にあるため、すべてを対象外にする。
    inside_dot_git: bool,
    /// 検索ルートの、シンボリックリンクを解決した表記。
    root: PathBuf,
    /// 走査の絞り込みと、走査する側の確認で共有する。
    ignore: Mutex<IgnoreRules>,
}

impl SearchRules {
    /// 検索ルートからの相対パス `relative` が対象外か。上位のディレクトリは調べない。
    pub(crate) fn excludes(&self, relative: &Path, is_dir: bool) -> bool {
        self.inside_dot_git
            || self.common.matches(relative, is_dir)
            || self.search.matches(relative, is_dir)
            || self
                .ignore()
                .matched(&self.root.join(relative), is_dir)
                .is_some()
    }

    /// シンボリックリンク `path` の解決先が、全機能で除外する対象か。
    pub(crate) fn excludes_link_target(&self, path: &Path) -> bool {
        self.common.contains(&normalize_path(path))
    }

    /// 検索ルートからの相対パス `relative` にファイルを保存しても、走査の対象にならないか。
    /// まだないパスは走査できないため、途中のディレクトリから順に照合する。
    pub(crate) fn excludes_new_file(&self, relative: &Path) -> bool {
        let mut prefix = PathBuf::new();
        let mut components = relative.components().peekable();
        while let Some(component) = components.next() {
            prefix.push(component);
            if self.excludes(&prefix, components.peek().is_some()) {
                return true;
            }
        }
        false
    }

    /// これまでの照合で読み込んだignore規則にある、解析できない指定。
    pub(crate) fn ignore_error(&self) -> Option<String> {
        self.ignore().error.clone()
    }

    fn ignore(&self) -> MutexGuard<'_, IgnoreRules> {
        self.ignore.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// すべての機能で除外する項目（ADR-0059）。`[files].exclude` と、その指定に関係なく除外する `.git`。
#[derive(Debug)]
struct CommonExcludes {
    files: Globs,
    /// `files` のうち、どの階層でも一致する指定。ワークスペースの外に解決するリンクに使う。
    files_at_any_depth: Globs,
    /// 検索ルートの、シンボリックリンクを解決した表記。
    root: PathBuf,
}

impl CommonExcludes {
    fn new(root: &Path, canonical_root: &Path, patterns: &[String]) -> Self {
        let at_any_depth: Vec<String> = patterns
            .iter()
            .filter(|pattern| matches_at_any_depth(pattern))
            .cloned()
            .collect();
        Self {
            files: Globs::new(root, patterns),
            files_at_any_depth: Globs::new(root, &at_any_depth),
            root: canonical_root.to_path_buf(),
        }
    }

    /// 検索ルートからの相対パス `relative` の項目が対象か。上位のディレクトリは調べない。
    fn matches(&self, relative: &Path, is_dir: bool) -> bool {
        relative.file_name().is_some_and(is_git_metadata) || self.files.matches(relative, is_dir)
    }

    /// シンボリックリンクを解決した `path` が、`.git` の中か、対象かその中にあるか。
    fn contains(&self, path: &Path) -> bool {
        if is_inside_dot_git(path) {
            return true;
        }
        // ワークスペースの外では、ワークスペースを基準にした指定を当てない。
        let globs = if path.starts_with(&self.root) {
            &self.files
        } else {
            &self.files_at_any_depth
        };
        // ワークスペースと共通の上位ディレクトリは、中の項目と同じく照合しない。`ancestors` は
        // 深い順に並ぶため、最初に取り除けるものが最も深い共通の上位になる。
        let relative = self
            .root
            .ancestors()
            .find_map(|ancestor| path.strip_prefix(ancestor).ok())
            .unwrap_or(path);
        let mut prefix = PathBuf::new();
        let mut components = relative.components().peekable();
        while let Some(component) = components.next() {
            prefix.push(component);
            let is_dir = components.peek().is_some() || path.is_dir();
            if globs.matches(&prefix, is_dir) {
                return true;
            }
        }
        false
    }
}

/// `.git` は書き換えるとリポジトリが壊れるため、`[files].exclude` の指定に関係なく除外する。
fn is_git_metadata(name: &OsStr) -> bool {
    name == ".git"
}

/// `path` が `.git` かその中か。
fn is_inside_dot_git(path: &Path) -> bool {
    path.components()
        .any(|component| is_git_metadata(component.as_os_str()))
}

/// シンボリックリンクを解決した表記。解決できなければ、そのままの表記。
fn resolve(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

/// `ignore` が上位の `.gitignore` を探すときと同じく、シンボリックリンクを解決してから調べる。
fn is_in_git_repository(root: &Path) -> bool {
    root.canonicalize()
        .is_ok_and(|root| root.ancestors().any(|dir| dir.join(".git").exists()))
}

/// ファイルツリーの1階層の読み込みの条件（ADR-0060）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectoryFilter {
    show_dotfiles: bool,
    show_ignored: bool,
    files: Vec<String>,
    tree: Vec<String>,
    search: Vec<String>,
}

impl DirectoryFilter {
    /// `show_ignored` は、`.` キーで切り替えた後の値。
    pub(crate) fn new(config: &Config, show_ignored: bool) -> Self {
        Self {
            show_dotfiles: config.file_tree.show_dotfiles,
            show_ignored,
            files: config.files.exclude.clone(),
            tree: config.file_tree.exclude.clone(),
            search: config.search.exclude.clone(),
        }
    }

    pub(crate) fn shows_ignored(&self) -> bool {
        self.show_ignored
    }

    /// `root` の下の `directory` の、直下の項目を判定する。
    pub(crate) fn entry_rules(&self, root: &Path, directory: &Path) -> EntryRules {
        let relative = directory
            .strip_prefix(root)
            .unwrap_or(Path::new(""))
            .to_path_buf();
        let search = Globs::new(root, &self.search);
        let canonical_root = resolve(root);
        let mut rule_directory = canonical_root.clone();
        let mut ignore = IgnoreRules::new(&canonical_root);
        let mut ignored = None;
        let mut search_excluded = false;
        let mut prefix = PathBuf::new();
        // 走査はリンクをたどらないため、`[search].exclude` はリンクを解決したパスで照合する。
        let mut rule_relative = PathBuf::new();
        for component in relative.components() {
            prefix.push(component);
            rule_relative.push(component);
            rule_directory.push(component);
            let link = root.join(&prefix).is_symlink();
            ignored = ignored.or_else(|| ignore.matched(&rule_directory, !link));
            search_excluded |= search.matches(&rule_relative, !link);
            // リンクの配下は、リンク先とその上位の指定で照合する。
            if link && let Ok(target) = rule_directory.canonicalize() {
                if let Ok(inside) = target.strip_prefix(&canonical_root) {
                    ignore = IgnoreRules::new(&canonical_root);
                    rule_relative = PathBuf::new();
                    for component in inside.components() {
                        rule_relative.push(component);
                        let ancestor = canonical_root.join(&rule_relative);
                        ignored = ignored.or_else(|| ignore.matched(&ancestor, true));
                        search_excluded |= search.matches(&rule_relative, true);
                    }
                } else {
                    ignore = IgnoreRules::new(&target);
                }
                rule_directory = target;
            }
        }
        let common = CommonExcludes::new(root, &canonical_root, &self.files);
        EntryRules {
            show_dotfiles: self.show_dotfiles,
            excluded_directory: common.contains(&rule_directory),
            common,
            tree: Globs::new(root, &self.tree),
            search,
            relative,
            rule_relative,
            ignore,
            rule_directory,
            ignored,
            search_excluded,
        }
    }
}

/// ファイルツリーで読み込む1つのディレクトリの、直下の項目の判定。
#[derive(Debug)]
pub(crate) struct EntryRules {
    show_dotfiles: bool,
    common: CommonExcludes,
    /// 読み込むディレクトリが、リンクを解決すると全機能で除外する対象かその中にある。
    excluded_directory: bool,
    tree: Globs,
    search: Globs,
    /// 読み込むディレクトリの、検索ルートからの相対パス。
    relative: PathBuf,
    /// 読み込むディレクトリの、リンクを解決した相対パス。ワークスペースの外に解決する場合は、
    /// 解決する前の相対パス。
    rule_relative: PathBuf,
    ignore: IgnoreRules,
    /// ignore規則を照合する、読み込むディレクトリの表記。
    rule_directory: PathBuf,
    /// 読み込むディレクトリかその上位を除外するignore規則。配下の項目もすべて除外する。
    ignored: Option<ExclusionSource>,
    /// 読み込むディレクトリかその上位が `[search].exclude` に一致する。
    search_excluded: bool,
}

impl EntryRules {
    /// ignore規則に関係なく、一覧に出さない項目か。
    pub(crate) fn hides(&self, name: &OsStr, kind: FileType) -> bool {
        if self.excluded_directory
            || (!self.show_dotfiles && name.as_encoded_bytes().starts_with(b"."))
        {
            return true;
        }
        let is_dir = kind.is_dir();
        let path = self.relative.join(name);
        let resolved = self.rule_directory.join(name);
        self.common.matches(&path, is_dir)
            || self.common.matches(&self.rule_relative.join(name), is_dir)
            || self.tree.matches(&path, is_dir)
            || if kind.is_symlink() {
                self.common.contains(&normalize_path(&resolved))
            } else {
                // ワークスペースの外は相対パスで表せないため、解決先を照合する。
                !resolved.starts_with(&self.common.root) && self.common.contains(&resolved)
            }
    }

    /// 項目を検索の対象から外している規則。ignore規則を `[search].exclude` より優先する。
    pub(crate) fn exclusion(&mut self, name: &OsStr, is_dir: bool) -> Option<ExclusionSource> {
        let ignored = self
            .ignored
            .or_else(|| self.ignore.matched(&self.rule_directory.join(name), is_dir));
        ignored.or_else(|| {
            (self.search_excluded || self.search.matches(&self.rule_relative.join(name), is_dir))
                .then_some(ExclusionSource::SearchSetting)
        })
    }
}

/// ignore規則を、gitと `ignore` クレートの優先順（`.ignore`、`.gitignore`、`.git/info/exclude`、
/// グローバルgitignore）で照合する。深いディレクトリの指定を優先し、gitの指定はリポジトリの境界で止める。
#[derive(Debug)]
struct IgnoreRules {
    root: PathBuf,
    in_repository: bool,
    directories: HashMap<PathBuf, DirectoryIgnores>,
    global: Gitignore,
    /// 読み込んだ規則にある、解析できない指定の最初の1件。
    error: Option<String>,
}

impl IgnoreRules {
    fn new(root: &Path) -> Self {
        // グローバルgitignoreのパス指定は、プロセスのカレントディレクトリではなく検索ルートを
        // 基準に照合する。
        let (global, error) = GitignoreBuilder::new(root).build_global();
        Self {
            root: root.to_path_buf(),
            in_repository: is_in_git_repository(root),
            directories: HashMap::new(),
            global,
            error: error.map(|error| error.to_string()),
        }
    }

    /// `path` を除外する規則。上位のディレクトリが除外されるかは調べない。
    fn matched(&mut self, path: &Path, is_dir: bool) -> Option<ExclusionSource> {
        let ancestors: Vec<&Path> = path
            .ancestors()
            .skip(1)
            // リポジトリの外では、検索ルートより上位の指定を読まない。
            .take_while(|directory| self.in_repository || directory.starts_with(&self.root))
            .collect();
        for &directory in &ancestors {
            if !self.directories.contains_key(directory) {
                let ignores = DirectoryIgnores::read(directory, self.in_repository);
                self.directories.insert(directory.to_path_buf(), ignores);
            }
        }
        let levels: Vec<&DirectoryIgnores> = ancestors
            .iter()
            .map(|&directory| &self.directories[directory])
            .collect();
        let repository_end = levels
            .iter()
            .position(|level| level.repository)
            .map_or(levels.len(), |index| index + 1);
        let in_repository = &levels[..repository_end];
        // 照合に使わない、リポジトリより上位のgitの指定は、解析できなくても除外に影響しない。
        if self.error.is_none() {
            self.error = levels
                .iter()
                .find_map(|level| level.ignore_error.as_ref())
                .or_else(|| {
                    in_repository
                        .iter()
                        .find_map(|level| level.git_error.as_ref())
                })
                .cloned();
        }
        let rules = levels
            .iter()
            .map(|level| (ExclusionSource::IgnoreFile, &level.ignore))
            .chain(
                in_repository
                    .iter()
                    .map(|level| (ExclusionSource::Gitignore, &level.gitignore)),
            )
            .chain(
                in_repository
                    .iter()
                    .map(|level| (ExclusionSource::GitExclude, &level.exclude)),
            )
            .chain([(ExclusionSource::GlobalGitignore, &self.global)]);
        for (source, rules) in rules {
            match rules.matched(path, is_dir) {
                Match::Ignore(_) => return Some(source),
                Match::Whitelist(_) => return None,
                Match::None => {}
            }
        }
        None
    }
}

/// 1つのディレクトリにある指定。
#[derive(Debug)]
struct DirectoryIgnores {
    ignore: Gitignore,
    gitignore: Gitignore,
    exclude: Gitignore,
    /// `.ignore` の、解析できない指定。
    ignore_error: Option<String>,
    /// `.gitignore` と `info/exclude` の、解析できない指定。
    git_error: Option<String>,
    /// リポジトリの最上位。
    repository: bool,
}

impl DirectoryIgnores {
    fn read(directory: &Path, in_repository: bool) -> Self {
        let (ignore, ignore_error) = read_rules(directory, &directory.join(".ignore"));
        let (gitignore, gitignore_error) = read_rules(directory, &directory.join(".gitignore"));
        let (exclude, exclude_error) = git_common_dir(directory).map_or_else(
            || (Gitignore::empty(), None),
            |git| read_rules(directory, &git.join("info/exclude")),
        );
        Self {
            ignore,
            gitignore,
            exclude,
            ignore_error,
            git_error: gitignore_error.or(exclude_error),
            // `ignore` クレートと同じく、`.jj` もリポジトリの境界にする。
            repository: in_repository
                && (directory.join(".git").exists() || directory.join(".jj").exists()),
        }
    }
}

/// `path` の指定を、`directory` を基準に読む。解析できない指定があれば、理由も返す。読めない
/// ファイルは、`ignore` クレートの走査と同じく無視する。
fn read_rules(directory: &Path, path: &Path) -> (Gitignore, Option<String>) {
    if !path.exists() {
        return (Gitignore::empty(), None);
    }
    let mut builder = GitignoreBuilder::new(directory);
    let failure = builder.add(path).filter(|error| error.io_error().is_none());
    let (rules, failure) = match builder.build() {
        Ok(rules) => (rules, failure),
        Err(error) => (Gitignore::empty(), Some(error)),
    };
    (rules, failure.map(|failure| failure.to_string()))
}

/// `directory` の `.git` が指す、`info/exclude` を置くディレクトリ。`.git` がファイルの場合は、その
/// `gitdir` か、作業ツリーのように `commondir` があれば共通のディレクトリにある。
fn git_common_dir(directory: &Path) -> Option<PathBuf> {
    let dot_git = directory.join(".git");
    if dot_git.metadata().ok()?.is_dir() {
        return Some(dot_git);
    }
    let pointer = fs::read_to_string(dot_git).ok()?;
    let git_dir = directory.join(pointer.lines().next()?.strip_prefix("gitdir: ")?);
    // サブモジュールなどは `commondir` がなく、`gitdir` が共通のディレクトリを兼ねる。
    let common = fs::read_to_string(git_dir.join("commondir")).ok();
    Some(
        match common.as_deref().and_then(|common| common.lines().next()) {
            Some(common) => git_dir.join(common),
            None => git_dir,
        },
    )
}
