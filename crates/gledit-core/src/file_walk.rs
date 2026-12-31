//! ファイル名検索とプロジェクトGrepの対象を列挙する（ADR-0011、ADR-0019）。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use ignore::{DirEntry, Walk, WalkBuilder};

use crate::file_io::FileIoError;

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

    let mut builder = WalkBuilder::new(root);
    // `ignore` は `require_git(false)` にするとリポジトリの境界でも上位の `.gitignore` を
    // 読み続けるため、リポジトリの外でだけ指定し、`root` より上位は読まない。
    if !is_in_git_repository(root) {
        builder.require_git(false).parents(false);
    }
    Ok(builder
        .hidden(false)
        // グローバルgitignoreのパス指定を、プロセスのカレントディレクトリではなく検索ルートを
        // 基準に照合する。
        .current_dir(root)
        .filter_entry(|entry| entry.file_name() != ".git")
        .sort_by_file_name(std::cmp::Ord::cmp)
        .build())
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
