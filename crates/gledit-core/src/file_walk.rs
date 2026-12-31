//! ファイル名検索とプロジェクトGrepの対象の列挙と、ファイルツリーの1階層の読み込み
//! （ADR-0011、ADR-0019、ADR-0026）。

use std::ffi::OsString;
use std::fs::FileType;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use ignore::{DirEntry, Walk, WalkBuilder};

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

/// `root` 以下を、ファイル名順の深さ優先でたどる。`.gitignore` とグローバルgitignoreに一致する
/// ものと `.git` は除き、隠しファイルは含める。
pub(crate) fn walk(root: &Path) -> Result<Walk, FileIoError> {
    // 走査の途中のエラーは読めない項目を飛ばすだけなので、ルートが読めるかは先に確かめる。
    std::fs::read_dir(root)?;

    Ok(builder(root)
        .filter_entry(|entry| entry.file_name() != ".git")
        .sort_by_file_name(std::cmp::Ord::cmp)
        .build())
}

/// `root` 以下を、gitignoreを適用してたどる。隠しファイルは含める。
fn builder(root: &Path) -> WalkBuilder {
    let mut builder = WalkBuilder::new(root);
    // `ignore` は `require_git(false)` にするとリポジトリの境界でも上位の `.gitignore` を
    // 読み続けるため、リポジトリの外でだけ指定し、`root` より上位は読まない。
    if !is_in_git_repository(root) {
        builder.require_git(false).parents(false);
    }
    builder
        .hidden(false)
        // グローバルgitignoreのパス指定を、プロセスのカレントディレクトリではなく検索ルートを
        // 基準に照合する。
        .current_dir(root);
    builder
}

/// `directory` の直下を読む。`show_hidden` でなければ、隠しファイルと、`root` から見た
/// gitignoreに一致するものを除く。
pub(crate) fn read_directory(
    root: &Path,
    directory: &Path,
    show_hidden: bool,
) -> Result<DirectoryListing, FileIoError> {
    let read = std::fs::read_dir(directory)?;
    let mut entries: Vec<DirectoryEntry> = if show_hidden {
        read.filter_map(Result::ok)
            .filter_map(|entry| {
                let kind = entry.file_type().ok()?;
                Some(directory_entry(&entry.path(), entry.file_name(), kind))
            })
            .collect()
    } else {
        visible_entries(root, directory)
    };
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

/// 途中のディレクトリの `.gitignore` を適用するため、`root` から `directory` までの経路だけを
/// たどる。
fn visible_entries(root: &Path, directory: &Path) -> Vec<DirectoryEntry> {
    // `ignore` はシンボリックリンクの先をたどらないため、経路にリンクがあればそこから始める。
    let start = directory
        .ancestors()
        .take_while(|&ancestor| ancestor != root && ancestor.starts_with(root))
        .find(|ancestor| ancestor.is_symlink())
        .unwrap_or(root);
    let depth = directory
        .strip_prefix(start)
        .map_or(0, |rest| rest.components().count())
        + 1;
    let target = directory.to_path_buf();
    builder(start)
        .max_depth(Some(depth))
        .filter_entry(move |entry| {
            if entry.depth() == 0 {
                true
            } else if entry.path().parent() == Some(&target) {
                !entry.file_name().as_encoded_bytes().starts_with(b".")
            } else {
                target.starts_with(entry.path())
            }
        })
        .build()
        .filter_map(Result::ok)
        .filter(|entry| entry.depth() == depth)
        .filter_map(|entry| {
            let kind = entry.file_type()?;
            Some(directory_entry(
                entry.path(),
                entry.file_name().to_os_string(),
                kind,
            ))
        })
        .collect()
}

fn directory_entry(path: &Path, name: OsString, kind: FileType) -> DirectoryEntry {
    let kind = if kind.is_dir() {
        DirectoryEntryKind::Directory
    } else if kind.is_symlink() {
        if path.is_dir() {
            DirectoryEntryKind::SymlinkDirectory
        } else {
            DirectoryEntryKind::SymlinkFile
        }
    } else {
        DirectoryEntryKind::File
    };
    DirectoryEntry { name, kind }
}

/// `root` 以下のファイルを列挙する。対象は [`walk`] と同じ。`cancel` が `true` になった場合は
/// 途中で打ち切る。
pub(crate) fn list_files(
    root: &Path,
    limit: usize,
    cancel: &AtomicBool,
) -> Result<FileListing, FileIoError> {
    let walk = walk(root)?;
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

/// `ignore` が上位の `.gitignore` を探すときと同じく、シンボリックリンクを解決してから調べる。
pub(crate) fn is_in_git_repository(root: &Path) -> bool {
    root.canonicalize()
        .is_ok_and(|root| root.ancestors().any(|dir| dir.join(".git").exists()))
}

/// 通常のファイルと、ファイルを指すシンボリックリンク。
pub(crate) fn is_file(entry: &DirEntry) -> bool {
    entry
        .file_type()
        .is_some_and(|kind| kind.is_file() || (kind.is_symlink() && entry.path().is_file()))
}
