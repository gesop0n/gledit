//! ファイルツリーの行に付ける、Gitの変更状態（ADR-0033）。

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::git::{GitStatus, GitStatusEntry};

/// ファイルツリーの行の変更状態。後に定義したものほど、同じ行では優先する。
///
/// ディレクトリの行は、配下の変更をまとめて [`Self::Conflict`]、[`Self::Modified`]、
/// [`Self::Untracked`] のいずれかになる。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum FileTreeGitStatus {
    Untracked,
    Modified,
    /// 名前の変更やコピーでできたファイルを含む。
    Added,
    Deleted,
    Conflict,
}

impl FileTreeGitStatus {
    /// 行の末尾に添える1文字。
    pub fn mark(self) -> char {
        match self {
            Self::Untracked => '?',
            Self::Modified => 'M',
            Self::Added => 'A',
            Self::Deleted => 'D',
            Self::Conflict => 'U',
        }
    }

    fn of(entry: &GitStatusEntry) -> Self {
        if entry.is_unmerged() {
            Self::Conflict
        } else if entry.is_untracked() {
            Self::Untracked
        } else if entry.is_deleted() {
            Self::Deleted
        } else if [entry.index, entry.worktree]
            .iter()
            .any(|code| matches!(code, 'A' | 'R' | 'C'))
        {
            Self::Added
        } else {
            Self::Modified
        }
    }

    fn in_directory(self) -> Self {
        match self {
            Self::Conflict | Self::Untracked => self,
            Self::Modified | Self::Added | Self::Deleted => Self::Modified,
        }
    }
}

/// 変更状態を、作業ツリー内の実パスごとに引けるようにしたもの。
#[derive(Debug, Default)]
pub(crate) struct GitMarks {
    files: HashMap<PathBuf, FileTreeGitStatus>,
    /// 変更のあるパスと、その上位のディレクトリ。
    directories: HashMap<PathBuf, FileTreeGitStatus>,
}

impl GitMarks {
    /// ワークスペースルートを含まないリポジトリの状態からは、何も作らない。
    pub(crate) fn new(status: &GitStatus) -> Self {
        let mut marks = Self::default();
        if !status.contains_workspace_root {
            return marks;
        }
        for entry in &status.entries {
            let change = FileTreeGitStatus::of(entry);
            let path = status.root.join(&entry.path);
            let file = marks.files.entry(path.clone()).or_insert(change);
            *file = change.max(*file);
            marks.add_to_directories(&status.root, &path, change);
            // 名前の変更では、移動元のディレクトリからもファイルがなくなる。コピーの元は残る。
            if let Some(source) = &entry.orig_path
                && (entry.index == 'R' || entry.worktree == 'R')
                && let Some(parent) = status.root.join(source).parent()
            {
                marks.add_to_directories(&status.root, parent, FileTreeGitStatus::Deleted);
            }
        }
        marks
    }

    fn add_to_directories(&mut self, root: &Path, path: &Path, change: FileTreeGitStatus) {
        let change = change.in_directory();
        for directory in path.ancestors().take_while(|&directory| directory != root) {
            match self.directories.get_mut(directory) {
                // 上位のディレクトリにも、同じか優先する状態を記録してある。
                Some(current) if *current >= change => break,
                Some(current) => *current = change,
                None => {
                    self.directories.insert(directory.to_path_buf(), change);
                }
            }
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.files.is_empty() && self.directories.is_empty()
    }

    pub(crate) fn file(&self, path: &Path) -> Option<FileTreeGitStatus> {
        self.files.get(path).copied()
    }

    pub(crate) fn directory(&self, path: &Path) -> Option<FileTreeGitStatus> {
        self.directories.get(path).copied()
    }
}
