//! `open` コマンドや Finder から `application:openURLs:` で届くファイルとディレクトリと、選択
//! ダイアログで選んだ対象（ADR-0029）。どの関数もファイルシステムを参照するため、UIスレッドの
//! 外で呼ぶ。

use std::path::{Path, PathBuf};

use gledit_core::{Workspace, fit_path, path_from_file_uri};

/// 選んだ対象を開けない理由に含めるパスの、表示列数の上限。
const FAILURE_PATH_COLUMNS: usize = 40;

/// 開く対象。コアはファイルシステムを参照しないため、ディレクトリかどうかはここで判定する。
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct OpenRequest {
    /// 最初に指定されたディレクトリ。作業ディレクトリは1つのため、2つ目以降は開かない。
    directory: Option<PathBuf>,
    files: Vec<PathBuf>,
}

impl OpenRequest {
    /// `file` URI 以外と壊れた URI は無視する。
    pub(crate) fn from_urls(urls: &[String]) -> Self {
        let (directories, files): (Vec<_>, Vec<_>) = urls
            .iter()
            .filter_map(|url| path_from_file_uri(url))
            .partition(|path| path.is_dir());
        Self {
            directory: directories
                .into_iter()
                .next()
                .map(|path| std::fs::canonicalize(&path).unwrap_or(path)),
            files,
        }
    }

    /// ファイルの選択ダイアログで選んだ `paths` のうち、ディレクトリ以外を開く対象にする。macOSは
    /// `.app` などのパッケージもファイルとして選択させるが、パッケージの中は作業ディレクトリに
    /// しない。開けるものがない場合は、表示する理由を返す。
    pub(crate) fn from_chosen_files(paths: Vec<PathBuf>) -> Result<Self, String> {
        let (directories, files): (Vec<_>, Vec<_>) =
            paths.into_iter().partition(|path| path.is_dir());
        match directories.first() {
            Some(directory) if files.is_empty() => Err(format!("Not a file: {}", shown(directory))),
            _ => Ok(Self {
                directory: None,
                files,
            }),
        }
    }

    pub(crate) fn open_in(self, workspace: &mut Workspace) {
        workspace.open_from_os(self.directory.as_deref(), self.files);
    }
}

/// 作業ディレクトリに選んだフォルダ `path` を、リンクを解決した表記にする。フォルダとして
/// 使えない場合は、表示する理由を返す。
pub(crate) fn resolve_folder(path: &Path) -> Result<PathBuf, String> {
    let resolved = std::fs::canonicalize(path)
        .map_err(|err| format!("Failed to open folder {}: {err}", shown(path)))?;
    if !resolved.is_dir() {
        return Err(format!("Not a folder: {}", shown(path)));
    }
    Ok(resolved)
}

fn shown(path: &Path) -> String {
    fit_path(&path.display().to_string(), FAILURE_PATH_COLUMNS)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use gledit_core::file_uri;

    use super::*;

    #[test]
    fn file_urls_are_split_into_one_directory_and_files_and_others_are_ignored() {
        let root = std::env::temp_dir().join(format!("gledit-open-url-{}", std::process::id()));
        let directory = root.join("日本語 の フォルダ");
        fs::create_dir_all(&directory).unwrap();
        let file = directory.join("100% #1.txt");
        fs::write(&file, "").unwrap();
        let new_file = root.join("new file.txt");
        let canonical = fs::canonicalize(&directory).unwrap();

        let request = OpenRequest::from_urls(&[
            "https://example.com/a.txt".to_string(),
            file_uri(&file),
            // Finderはディレクトリの URL の末尾に `/` を付ける。
            format!("{}/", file_uri(&directory)),
            file_uri(&root),
            "file:///broken%zz".to_string(),
            file_uri(&new_file).replacen("file://", "file://localhost", 1),
        ]);
        fs::remove_dir_all(&root).unwrap();

        assert_eq!(
            request,
            OpenRequest {
                directory: Some(canonical),
                files: vec![file, new_file],
            }
        );
    }

    #[test]
    fn directories_chosen_as_files_are_left_out() {
        let root = std::env::temp_dir().join(format!("gledit-chosen-{}", std::process::id()));
        let package = root.join("Sample.app");
        fs::create_dir_all(&package).unwrap();
        let file = root.join("a.txt");
        fs::write(&file, "").unwrap();

        let mixed = OpenRequest::from_chosen_files(vec![package.clone(), file.clone()]);
        let only_directories = OpenRequest::from_chosen_files(vec![package]);
        fs::remove_dir_all(&root).unwrap();

        assert_eq!(
            mixed,
            Ok(OpenRequest {
                directory: None,
                files: vec![file],
            })
        );
        let message = only_directories.unwrap_err();
        assert!(message.starts_with("Not a file: "), "{message}");
        assert!(message.ends_with("Sample.app"), "{message}");
    }

    #[test]
    fn a_chosen_folder_is_resolved_and_anything_else_is_explained() {
        let root = std::env::temp_dir().join(format!("gledit-folder-{}", std::process::id()));
        let directory = root.join("プロジェクト");
        fs::create_dir_all(&directory).unwrap();
        let file = root.join("a.txt");
        fs::write(&file, "").unwrap();
        let link = root.join("link");
        std::os::unix::fs::symlink(&directory, &link).unwrap();

        let resolved = resolve_folder(&link);
        let canonical = fs::canonicalize(&directory).unwrap();
        let not_a_folder = resolve_folder(&file).unwrap_err();
        let missing = resolve_folder(&root.join("missing")).unwrap_err();
        fs::remove_dir_all(&root).unwrap();

        assert_eq!(resolved, Ok(canonical));
        assert!(not_a_folder.starts_with("Not a folder: "), "{not_a_folder}");
        assert!(not_a_folder.ends_with("a.txt"), "{not_a_folder}");
        assert!(
            missing.starts_with("Failed to open folder ") && missing.contains("missing: "),
            "{missing}"
        );
    }
}
