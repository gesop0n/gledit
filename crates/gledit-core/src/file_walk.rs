//! ファイル名検索とプロジェクトGrepの対象の列挙と、ファイルツリーの1階層の読み込み
//! （ADR-0011、ADR-0019、ADR-0026）。

use std::ffi::OsString;
use std::fs::FileType;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use ignore::{DirEntry, Walk, WalkBuilder};

use crate::exclude::{DirectoryFilter, ExclusionSource, SearchExcludes, SearchRules};
use crate::file_io::{FileIoError, normalize_path};

/// ディレクトリの直下の項目の種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirectoryEntryKind {
    Directory,
    /// ディレクトリを指すシンボリックリンク。
    SymlinkDirectory,
    File,
    /// ディレクトリ以外を指すシンボリックリンク。リンク先がないものを含む。
    SymlinkFile,
}

impl DirectoryEntryKind {
    /// ディレクトリか、ディレクトリを指すシンボリックリンク。
    pub fn is_directory(self) -> bool {
        matches!(self, Self::Directory | Self::SymlinkDirectory)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectoryEntry {
    pub name: OsString,
    pub kind: DirectoryEntryKind,
    /// ignore規則の対象。上位のディレクトリが対象の場合を含む（ADR-0060）。
    pub ignored: bool,
    /// プロジェクトの検索の対象から外れる場合の、その規則。
    pub search_exclusion: Option<ExclusionSource>,
}

/// 1つのディレクトリの直下。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectoryListing {
    /// ディレクトリのリンクを解決した表記。
    pub canonical_path: PathBuf,
    /// ディレクトリを先に、それぞれ大文字と小文字を区別しない名前順に並べる。
    pub entries: Vec<DirectoryEntry>,
}

/// 列挙した結果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileListing {
    /// 検索ルートからの相対パス。
    pub files: Vec<PathBuf>,
    /// 件数の上限に達して、残りを列挙しなかった。
    pub truncated: bool,
}

/// `root` 以下を、ファイル名順の深さ優先でたどる。`rules` で除外するものは除き、隠しファイルは
/// 含める。
pub(crate) fn walk(root: &Path, rules: &Arc<SearchRules>) -> Result<Walk, FileIoError> {
    // 走査の途中のエラーは読めない項目を飛ばすだけなので、ルートが読めるかは先に確かめる。
    std::fs::read_dir(root)?;

    let rules = Arc::clone(rules);
    let base = root.to_path_buf();
    Ok(WalkBuilder::new(root)
        // ignore規則は `rules` で適用する。
        .standard_filters(false)
        .filter_entry(move |entry| {
            let is_dir = entry.file_type().is_some_and(|kind| kind.is_dir());
            let excluded = entry
                .path()
                .strip_prefix(&base)
                .is_ok_and(|relative| rules.excludes(relative, is_dir));
            !(excluded || entry.path_is_symlink() && rules.excludes_link_target(entry.path()))
        })
        .sort_by_file_name(std::cmp::Ord::cmp)
        .build())
}

/// `directory` の直下を読む。`filter` で出さない項目は除き、残りには検索の対象から外す規則を
/// 付ける。
pub(crate) fn read_directory(
    root: &Path,
    directory: &Path,
    filter: &DirectoryFilter,
) -> Result<DirectoryListing, FileIoError> {
    let read = std::fs::read_dir(directory)?;
    let mut rules = filter.entry_rules(root, directory);
    let mut entries: Vec<DirectoryEntry> = read
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name();
            let kind = entry.file_type().ok()?;
            if rules.hides(&name, kind) {
                return None;
            }
            let search_exclusion = rules.exclusion(&name, kind.is_dir());
            let ignored = search_exclusion.is_some_and(ExclusionSource::is_ignore_rule);
            if ignored && !filter.shows_ignored() {
                return None;
            }
            Some(DirectoryEntry {
                kind: entry_kind(&entry.path(), kind),
                name,
                ignored,
                search_exclusion,
            })
        })
        .collect();
    entries.sort_by_cached_key(|entry| {
        (
            !entry.kind.is_directory(),
            entry.name.to_string_lossy().to_lowercase(),
            entry.name.clone(),
        )
    });
    Ok(DirectoryListing {
        canonical_path: normalize_path(directory),
        entries,
    })
}

fn entry_kind(path: &Path, kind: FileType) -> DirectoryEntryKind {
    if kind.is_dir() {
        DirectoryEntryKind::Directory
    } else if kind.is_symlink() {
        if path.is_dir() {
            DirectoryEntryKind::SymlinkDirectory
        } else {
            DirectoryEntryKind::SymlinkFile
        }
    } else {
        DirectoryEntryKind::File
    }
}

/// `root` 以下のファイルを列挙する。対象は [`walk`] と同じ。`cancel` が `true` になった場合は
/// 途中で打ち切る。
pub(crate) fn list_files(
    root: &Path,
    excludes: &SearchExcludes,
    limit: usize,
    cancel: &AtomicBool,
) -> Result<FileListing, FileIoError> {
    let walk = walk(root, &Arc::new(excludes.rules(root)))?;
    let mut listing = FileListing::default();
    for entry in walk {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let Ok(entry) = entry else {
            continue;
        };
        if !is_file(&entry) {
            continue;
        }
        let Ok(path) = entry.path().strip_prefix(root) else {
            continue;
        };
        if listing.files.len() == limit {
            listing.truncated = true;
            break;
        }
        listing.files.push(path.to_path_buf());
    }
    Ok(listing)
}

/// 通常のファイルと、ファイルを指すシンボリックリンク。
pub(crate) fn is_file(entry: &DirEntry) -> bool {
    entry
        .file_type()
        .is_some_and(|kind| kind.is_file() || (kind.is_symlink() && entry.path().is_file()))
}
