//! プロジェクトGrepの走査と照合（ADR-0019）。
//!
//! 走査の対象はファイル名検索と、照合は文書内検索（ADR-0013、ADR-0054）と共有する。

use std::fs::File;
use std::io::Read;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use ignore::gitignore::{Gitignore, GitignoreBuilder};
use ignore::{DirEntry, Match};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::buffer::TextSnapshot;
use crate::file_io::{FileIoError, normalize_path};
use crate::file_walk::{is_file, is_in_git_repository, walk};
use crate::regex_engine;
use crate::search::{CANCEL_CHECK_LINES, LineMatcher, line_content};

/// 1回の検索で返す一致の上限。
pub const GREP_HIT_LIMIT: usize = 2_000;

/// これを超える大きさのファイルは検索しない。
const FILE_SIZE_LIMIT: usize = 2 * 1024 * 1024;

/// 先頭のこのバイト数にNULがあれば、バイナリとして検索しない。
const BINARY_PROBE_LEN: usize = 8 * 1024;

/// 一致より前に表示する表示列数の上限。相対パスが長くても、一致が一覧の右端に隠れないように
/// する。
const SNIPPET_CONTEXT_COLUMNS: usize = 24;

/// 一覧に表示する行の表示列数の上限。
const SNIPPET_COLUMNS: usize = 100;

/// 開いている未保存の文書。ディスクのファイルの代わりに、この本文を検索する。
#[derive(Debug, Clone)]
pub struct GrepOverlay {
    /// シンボリックリンクなどを解決した絶対パス。
    pub canonical_path: PathBuf,
    /// 検索ルートからの相対パスの表示。
    pub label: String,
    pub snapshot: TextSnapshot,
}

/// 一致1件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrepHit {
    /// ジャンプで開くパス。
    pub path: PathBuf,
    /// 検索ルートからの相対パスの表示。
    pub label: String,
    /// 0始まりの行。
    pub line: usize,
    /// 行内の一致の開始位置（UTF-8バイト）。
    pub byte_col: usize,
    /// 行内の一致の開始位置が何文字目か（1始まり）。
    pub column: usize,
    /// 一覧に表示する、前後の空白を除いた行。長い行は `…` で省略する。
    pub snippet: String,
    /// `snippet` のうち、一致のバイト範囲。
    pub highlight: Range<usize>,
}

/// プロジェクトGrepの結果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GrepResult {
    /// ファイルの走査順、ファイル内の位置の順に並ぶ一致。
    pub hits: Vec<GrepHit>,
    /// 件数の上限に達して、残りを検索していない。
    pub truncated: bool,
    /// 正規表現で照合できなかった理由。この場合、一致はない。
    pub error: Option<String>,
}

/// `root` 以下のファイルから `query` を検索する。`query` が空なら何も返さない。`regex` なら
/// `query` を正規表現として照合し、不正な場合と、正規表現で照合できない長さの行に当たった
/// 場合は、理由だけを返す。`overlays` にあるファイルは、ディスクではなく未保存の本文を検索する。まだディスクにないファイルは、
/// 保存すると走査の対象になるものだけを検索する。`cancel` が `true` になると途中で打ち切るため、
/// その結果は使わないこと。
pub(crate) fn grep_project(
    root: &Path,
    query: &str,
    regex: bool,
    overlays: &[GrepOverlay],
    limit: usize,
    cancel: &AtomicBool,
) -> Result<GrepResult, FileIoError> {
    if query.is_empty() {
        return Ok(GrepResult::default());
    }
    let matcher = match LineMatcher::new(query, regex) {
        Ok(matcher) => matcher,
        Err(failure) => {
            return Ok(GrepResult {
                error: Some(failure.to_string()),
                ..GrepResult::default()
            });
        }
    };
    let walk = walk(root)?;
    let mut grep = Grep {
        matcher,
        limit,
        cancel,
        result: GrepResult::default(),
    };

    let canonical_root = root.canonicalize()?;
    let mut new_files: Vec<(&Path, &GrepOverlay)> = overlays
        .iter()
        .filter(|overlay| !overlay.canonical_path.exists())
        .filter_map(|overlay| {
            let relative = overlay.canonical_path.strip_prefix(&canonical_root).ok()?;
            (!is_excluded(&canonical_root, relative)).then_some((relative, overlay))
        })
        .collect();
    new_files.sort_by_key(|&(relative, _)| relative);
    let mut new_files = new_files.into_iter().peekable();
    // 同じファイルを指す別のパスがあっても、未保存の本文は1回だけ検索する。
    let mut searched: Vec<&Path> = Vec::new();

    for entry in walk {
        if cancel.load(Ordering::Relaxed) {
            return Ok(grep.result);
        }
        let Ok(entry) = entry else {
            continue;
        };
        if !is_file(&entry) {
            continue;
        }
        let Ok(relative) = entry.path().strip_prefix(root) else {
            continue;
        };
        // 新しいファイルも、走査と同じ順に並べる。
        while let Some((_, overlay)) = new_files.next_if(|&(new, _)| new < relative) {
            if !grep.search_overlay(overlay, &overlay.label) {
                return Ok(grep.result);
            }
        }
        let label = relative.to_string_lossy();
        let proceed = match overlay_for(&entry, overlays) {
            Some(overlay) if searched.contains(&overlay.canonical_path.as_path()) => true,
            Some(overlay) => {
                searched.push(&overlay.canonical_path);
                grep.search_overlay(overlay, &label)
            }
            None => read_searchable(entry.path()).is_none_or(|text| {
                grep.search_lines(entry.path(), &label, text.split_inclusive('\n'))
            }),
        };
        if !proceed {
            return Ok(grep.result);
        }
    }
    for (_, overlay) in new_files {
        if !grep.search_overlay(overlay, &overlay.label) {
            break;
        }
    }
    Ok(grep.result)
}

struct Grep<'a> {
    matcher: LineMatcher<'a>,
    limit: usize,
    cancel: &'a AtomicBool,
    result: GrepResult,
}

impl Grep<'_> {
    /// [`Self::search_lines`] で未保存の本文を検索する。大きさとバイナリの条件はディスクの
    /// ファイルと同じにして、未保存かどうかで検索の対象が変わらないようにする。
    fn search_overlay(&mut self, overlay: &GrepOverlay, label: &str) -> bool {
        let snapshot = &overlay.snapshot;
        let searchable = snapshot.byte_len().0 <= FILE_SIZE_LIMIT
            && snapshot
                .chunks()
                .flat_map(str::bytes)
                .take(BINARY_PROBE_LEN)
                .all(|byte| byte != 0);
        !searchable
            || self.search_lines(
                &overlay.canonical_path,
                label,
                snapshot.buffer().raw_lines(),
            )
    }

    /// `lines`（改行を含む行）の一致を集める。上限に達したか、打ち切りを要求されたか、照合できない
    /// 行があれば `false`。
    fn search_lines(
        &mut self,
        path: &Path,
        label: &str,
        lines: impl Iterator<Item = impl AsRef<str>>,
    ) -> bool {
        let regex = matches!(self.matcher, LineMatcher::Regex(_));
        for (number, raw) in lines.enumerate() {
            if number % CANCEL_CHECK_LINES == 0 && self.cancel.load(Ordering::Relaxed) {
                return false;
            }
            let line = line_content(raw.as_ref());
            if regex && let Err(failure) = regex_engine::check_line_length(number, line) {
                // 一部のファイルだけの一致を、検索の全体の結果と取り違えないようにする。
                self.result = GrepResult {
                    error: Some(format!("{label}: {failure}")),
                    ..GrepResult::default()
                };
                return false;
            }
            let mut shown = None;
            // 長い行の一致ごとに行頭から数え直さないように、直前の一致からの文字数を足す。
            let (mut counted_to, mut chars_before) = (0, 0);
            for matched in self.matcher.matches(line, |_| true) {
                // 一致の多い長い行でも、行の途中で打ち切れるようにする。
                if regex && self.cancel.load(Ordering::Relaxed) {
                    return false;
                }
                chars_before += line[counted_to..matched.start].chars().count();
                counted_to = matched.start;
                let shown = shown.get_or_insert_with(|| without_outer_blanks(line));
                let (snippet, highlight) = snippet(line, shown.clone(), matched.clone());
                self.result.hits.push(GrepHit {
                    path: path.to_path_buf(),
                    label: label.to_string(),
                    line: number,
                    byte_col: matched.start,
                    column: chars_before + 1,
                    snippet,
                    highlight,
                });
                if self.result.hits.len() >= self.limit {
                    self.result.truncated = true;
                    return false;
                }
            }
        }
        true
    }
}

/// `line` の前後の空白とBOMを除いた範囲。
pub(crate) fn without_outer_blanks(line: &str) -> Range<usize> {
    let blank = |ch: char| ch.is_whitespace() || ch == '\u{feff}';
    let start = line.len() - line.trim_start_matches(blank).len();
    start..line.trim_end_matches(blank).len()
}

/// 一覧に表示する部分を切り出し、その中の一致の範囲とともに返す。`shown` は前後の空白を除いた
/// 範囲で、空白を含む一致と、空の一致の直後の1文字は除かない。
fn snippet(line: &str, shown: Range<usize>, matched: Range<usize>) -> (String, Range<usize>) {
    let mut start = shown.start.min(matched.start);
    // 空の一致の直後の空白を除くと、行末の一致と同じ表示になる。
    let next = matched
        .is_empty()
        .then(|| line[matched.end..].graphemes(true).next())
        .flatten();
    let end = shown.end.max(matched.end + next.map_or(0, str::len));
    // 長い行の一致ごとに行全体を走査しないように、一致の位置から前後へ数える。
    let head = &line[start..matched.start];
    let context = fitting_len(head.graphemes(true).rev(), SNIPPET_CONTEXT_COLUMNS);
    let cut_head = context < head.len();
    if cut_head {
        start = matched.start - context;
    }
    let shown_end = start + fitting_len(line[start..end].graphemes(true), SNIPPET_COLUMNS);

    let mut snippet = String::from(if cut_head { "…" } else { "" });
    let offset = snippet.len();
    // タブなどの制御文字は1行の一覧に表示できないため、同じバイト数の空白にする。
    snippet.extend(
        line[start..shown_end]
            .chars()
            .map(|ch| if ch.is_ascii_control() { ' ' } else { ch }),
    );
    if shown_end < end {
        snippet.push('…');
    }
    let highlight = offset + matched.start - start..offset + matched.end.min(shown_end) - start;
    (snippet, highlight)
}

/// `graphemes` を順に数えて、`columns` 表示列に収まる分のバイト数。
pub(crate) fn fitting_len<'a>(graphemes: impl Iterator<Item = &'a str>, columns: usize) -> usize {
    graphemes
        .scan(0, |used, grapheme| {
            // 幅のない書記素が続いても走査が終わるように、1列以上として数える。
            *used += grapheme.width().max(1);
            (*used <= columns).then_some(grapheme.len())
        })
        .sum()
}

/// 検索するファイルの本文。大きすぎる、バイナリ、UTF-8でない、読めない場合は `None`。
fn read_searchable(path: &Path) -> Option<String> {
    let file = File::open(path).ok()?;
    if file.metadata().ok()?.len() > FILE_SIZE_LIMIT as u64 {
        return None;
    }
    // 開いた後に大きくなっても、上限を超えて読み込まない。
    let mut bytes = Vec::new();
    file.take(FILE_SIZE_LIMIT as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    let probe = &bytes[..bytes.len().min(BINARY_PROBE_LEN)];
    if bytes.len() > FILE_SIZE_LIMIT || probe.contains(&0) {
        return None;
    }
    String::from_utf8(bytes).ok()
}

/// 走査で見つけた `entry` と同じファイルを開いている未保存の文書。
fn overlay_for<'a>(entry: &DirEntry, overlays: &'a [GrepOverlay]) -> Option<&'a GrepOverlay> {
    // パスの解決はファイルシステムを参照するため、同じファイルを指す可能性がある項目だけ解決する。
    let may_match = overlays.iter().any(|overlay| {
        entry.path_is_symlink()
            || overlay
                .canonical_path
                .file_name()
                .is_some_and(|name| name.eq_ignore_ascii_case(entry.file_name()))
    });
    if !may_match {
        return None;
    }
    let canonical = normalize_path(entry.path());
    overlays
        .iter()
        .find(|overlay| overlay.canonical_path == canonical)
}

/// 検索ルートからの相対パス `relative` にファイルを保存しても、走査の対象にならないか。
pub(crate) fn is_excluded(root: &Path, relative: &Path) -> bool {
    let in_repository = is_in_git_repository(root);
    let mut path = root.to_path_buf();
    let mut components = relative.components().peekable();
    while let Some(component) = components.next() {
        if component.as_os_str() == ".git" {
            return true;
        }
        path.push(component);
        if is_ignored(root, &path, components.peek().is_some(), in_repository) {
            return true;
        }
    }
    false
}

/// `path` を、走査と同じ優先順の無視規則（`.ignore`、`.gitignore`、`.git/info/exclude`、
/// グローバルgitignore）で照合する。まだないパスは走査できないため、ここで調べる。
fn is_ignored(root: &Path, path: &Path, is_dir: bool, in_repository: bool) -> bool {
    let mut directories = Vec::new();
    let mut repository = None;
    for directory in path.ancestors().skip(1) {
        directories.push(directory);
        if directory.join(".git").exists() {
            repository = Some(directory);
            break;
        }
        if !in_repository && directory == root {
            break;
        }
    }
    let per_directory = [".ignore", ".gitignore"].into_iter().flat_map(|name| {
        directories
            .iter()
            .map(move |directory| Gitignore::new(directory.join(name)).0)
    });
    let exclude = repository.into_iter().map(|repository| {
        let mut builder = GitignoreBuilder::new(repository);
        builder.add(repository.join(".git/info/exclude"));
        builder.build().unwrap_or_else(|_| Gitignore::empty())
    });
    let global = std::iter::once_with(|| GitignoreBuilder::new(root).build_global().0);
    for rules in per_directory.chain(exclude).chain(global) {
        match rules.matched(path, is_dir) {
            Match::Ignore(_) => return true,
            Match::Whitelist(_) => return false,
            Match::None => {}
        }
    }
    false
}
