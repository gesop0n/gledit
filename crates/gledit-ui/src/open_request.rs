//! `open` コマンドや Finder から `application:openURLs:` で届くファイルとディレクトリ。

use std::path::PathBuf;

use gledit_core::{Workspace, path_from_file_uri};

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

    pub(crate) fn open_in(self, workspace: &mut Workspace) {
        workspace.open_from_os(self.directory.as_deref(), self.files);
    }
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
}
