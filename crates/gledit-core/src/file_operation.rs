//! ファイルツリーから行う作成、リネーム、削除（ADR-0026）。

use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Component, Path, PathBuf};

use crate::file_io::{FileIoError, normalize_path};

/// 削除を確認した時点の、項目の種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    File,
    Symlink,
    Directory,
}

/// 絶対パスで指定するファイル操作。対象を置くディレクトリがリンクを解決するとワークスペースの外に
/// ある場合は実行しない。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileOperation {
    /// 空のファイルを作る。足りない親ディレクトリも作る。
    CreateFile { path: PathBuf },
    /// ディレクトリを作る。足りない親ディレクトリも作る。
    CreateDirectory { path: PathBuf },
    /// `to` がすでにある場合と、開いているファイルを指す場合は上書きしない。
    Rename { from: PathBuf, to: PathBuf },
    /// 種類が `kind` と違う場合は削除しない。ディレクトリは中身ごと削除し、シンボリックリンクは
    /// リンクだけを削除する。
    Delete { path: PathBuf, kind: EntryKind },
}

/// 開いている文書のファイルか、実行中の保存の書き込み先。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenPath {
    /// 開いた表記の絶対パス。
    pub path: PathBuf,
    /// 開いた時点でリンクを解決した表記。
    pub canonical_path: PathBuf,
    /// 削除や移動で失う恐れのある内容があるか。
    pub unsaved: bool,
}

/// 実行したリネーム。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Renamed {
    /// 親ディレクトリのリンクを解決した、変更前の表記。
    pub from: PathBuf,
    /// 親ディレクトリのリンクを解決した、変更後の表記。
    pub to: PathBuf,
    /// 移動した開いているファイルごとの、変更前の表記と、変更後のパスを解決した表記。
    pub relinked: Vec<(PathBuf, PathBuf)>,
}

/// リネームした場合だけ値を持つ。
pub type FileOperationResult = Result<Option<Renamed>, FileIoError>;

/// `open_paths` のうち、未保存の内容があるものは削除も移動もせず、移動しないものは上書きしない。
pub(crate) fn run(
    operation: &FileOperation,
    workspace_root: &Path,
    open_paths: &[OpenPath],
) -> FileOperationResult {
    let root = fs::canonicalize(workspace_root)?;
    match operation {
        FileOperation::CreateFile { path } => {
            ensure_inside(&root, path)?;
            create_parents(path)?;
            fs::File::create_new(path)?;
        }
        FileOperation::CreateDirectory { path } => {
            ensure_inside(&root, path)?;
            create_parents(path)?;
            fs::create_dir(path)?;
        }
        FileOperation::Rename { from, to } => {
            ensure_inside(&root, from)?;
            ensure_inside(&root, to)?;
            ensure_saved(from, open_paths)?;
            let resolved_from = resolve_parent(from);
            let resolved_to = resolve_parent(to);
            let (moved, others): (Vec<&OpenPath>, Vec<&OpenPath>) =
                open_paths.iter().partition(|open| {
                    open.path.starts_with(from) || open.canonical_path.starts_with(&resolved_from)
                });
            // 大文字と小文字だけを変える場合、移動先は移動元と同じファイルを指す。
            if !is_case_change(from, to)
                && others.iter().any(|open| points_into(open, &resolved_to))
            {
                return Err(FileIoError::OpenElsewhere);
            }
            rename_without_replacing(from, to)?;
            // 相対リンクは、移動すると参照先が変わる。
            let relinked = moved
                .into_iter()
                .filter_map(|open| {
                    let rest = open
                        .path
                        .strip_prefix(from)
                        .or_else(|_| open.canonical_path.strip_prefix(&resolved_from))
                        .ok()?;
                    Some((open.path.clone(), normalize_path(&rebase(to, rest))))
                })
                .collect();
            return Ok(Some(Renamed {
                from: resolved_from,
                to: resolve_parent(to),
                relinked,
            }));
        }
        FileOperation::Delete { path, kind } => {
            ensure_inside(&root, path)?;
            let metadata = fs::symlink_metadata(path)?;
            let current = if metadata.is_symlink() {
                EntryKind::Symlink
            } else if metadata.is_dir() {
                EntryKind::Directory
            } else {
                EntryKind::File
            };
            if current != *kind {
                return Err(FileIoError::EntryChanged);
            }
            ensure_saved(path, open_paths)?;
            match kind {
                EntryKind::Directory => fs::remove_dir_all(path)?,
                EntryKind::File | EntryKind::Symlink => fs::remove_file(path)?,
            }
        }
    }
    Ok(None)
}

/// `path` を置くディレクトリが、リンクを解決しても `root` の中にあることを確かめる。`path` 自体が
/// リンクの場合はリンクだけを操作するため、解決しない。
fn ensure_inside(root: &Path, path: &Path) -> Result<(), FileIoError> {
    let existing = path
        .ancestors()
        .skip(1)
        .find(|ancestor| fs::symlink_metadata(ancestor).is_ok())
        .ok_or(FileIoError::OutsideWorkspace)?;
    if fs::canonicalize(existing)?.starts_with(root) {
        Ok(())
    } else {
        Err(FileIoError::OutsideWorkspace)
    }
}

/// 未保存の内容があるファイルが `target` かその配下にある場合は失敗する。`target` がリンクの
/// 場合は、リンクだけを操作するため解決しない。
fn ensure_saved(target: &Path, open_paths: &[OpenPath]) -> Result<(), FileIoError> {
    let resolved = resolve_parent(target);
    if open_paths
        .iter()
        .any(|open| open.unsaved && points_into(open, &resolved))
    {
        return Err(FileIoError::UnsavedChanges);
    }
    Ok(())
}

/// `open` が `base` かその配下を指すか。開いた後にリンク先が変わることがあるため、開いた表記は
/// 実行する時点で解決し直す。
fn points_into(open: &OpenPath, base: &Path) -> bool {
    is_within(&open.path, base)
        || is_within(&open.canonical_path, base)
        || is_within(&normalize_path(&open.path), base)
}

/// macOSの既定は大文字と小文字を区別しないため、区別せずに比べる。区別するボリュームでは、
/// 別のファイルも同じと判定して操作を断る。
fn is_within(path: &Path, base: &Path) -> bool {
    if !cfg!(target_os = "macos") {
        return path.starts_with(base);
    }
    let lowercase = |part: Component| part.as_os_str().to_string_lossy().to_lowercase();
    let mut parts = path.components();
    base.components().all(|expected| {
        parts
            .next()
            .is_some_and(|part| lowercase(part) == lowercase(expected))
    })
}

/// `base` の下の `rest`。`rest` が空なら `base`。
pub(crate) fn rebase(base: &Path, rest: &Path) -> PathBuf {
    // `join` は空のパスを追加すると末尾に区切り文字を付ける。
    if rest.as_os_str().is_empty() {
        base.to_path_buf()
    } else {
        base.join(rest)
    }
}

/// `to` がすでにある場合は、上書きせずに失敗する。
fn rename_without_replacing(from: &Path, to: &Path) -> io::Result<()> {
    if is_case_change(from, to) {
        return fs::rename(from, to);
    }
    // 存在を確認してから `rename` すると、その間に作られたファイルを上書きする。通常ファイルは、
    // 存在の確認と名前の追加を一度に行う `hard_link` を使う。
    if fs::symlink_metadata(from)?.is_file() {
        match fs::hard_link(from, to) {
            Ok(()) => {
                return fs::remove_file(from).inspect_err(|_| {
                    // 元の名前を消せなければ追加した名前を取り消し、元の状態に戻す。
                    let _ = fs::remove_file(to);
                });
            }
            // ハードリンクを作れないファイルシステムでは、確認してからリネームする。
            Err(err)
                if matches!(
                    err.kind(),
                    ErrorKind::Unsupported
                        | ErrorKind::CrossesDevices
                        | ErrorKind::PermissionDenied
                ) => {}
            Err(err) => return Err(err),
        }
    }
    if fs::symlink_metadata(to).is_ok() {
        return Err(ErrorKind::AlreadyExists.into());
    }
    fs::rename(from, to)
}

fn create_parents(path: &Path) -> Result<(), FileIoError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    Ok(())
}

/// リンク自体を対象にするため、親ディレクトリだけを解決する。
fn resolve_parent(path: &Path) -> PathBuf {
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => normalize_path(parent).join(name),
        _ => path.to_path_buf(),
    }
}

/// macOSの既定のように大文字と小文字を区別しないファイルシステムでは、大文字と小文字だけを変える
/// リネームの先は、元のファイルとして見つかる。
#[cfg(unix)]
fn is_case_change(from: &Path, to: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;

    let lowercase = |path: &Path| {
        path.file_name()
            .map(|name| name.to_string_lossy().to_lowercase())
    };
    let identity = |path: &Path| {
        fs::symlink_metadata(path)
            .ok()
            .map(|meta| (meta.dev(), meta.ino()))
    };
    from.parent() == to.parent()
        && lowercase(from) == lowercase(to)
        && identity(from) == identity(to)
}

#[cfg(not(unix))]
fn is_case_change(_from: &Path, _to: &Path) -> bool {
    false
}
