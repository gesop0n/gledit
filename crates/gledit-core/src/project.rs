//! 機能ごとに使うプロジェクトルート（ADR-0017）。
//!
//! - ワークスペースルート: 起動時に固定し、ファイル名検索とプロジェクトGrepが使う（ADR-0011）。
//! - Gitルート: 呼び出し側が `git rev-parse --show-toplevel` で見つける（ADR-0016）。
//! - LSPプロジェクトルート: 文書の言語ごとのルートマーカーから決める。

use std::path::{Path, PathBuf};

use crate::language::LanguageId;

/// 言語ごとのルートマーカーの優先順位。先の組のマーカーは、後の組より遠いディレクトリに
/// あっても優先する。`go.work` は複数の `go.mod` を束ねるため、`go.mod` より先にする。
const LSP_ROOT_MARKERS: &[(&str, &[&[&str]])] = &[
    ("go", &[&["go.work"], &["go.mod"]]),
    ("rust", &[&["Cargo.toml"]]),
    ("cpp", &[&["compile_commands.json"], &["CMakeLists.txt"]]),
    ("nix", &[&["flake.nix"]]),
];

/// 言語のマーカーがない場合に使うマーカー。
const COMMON_ROOT_MARKERS: &[&str] = &[".git"];

/// 用途ごとのプロジェクトルート。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectScope {
    /// ファイル名検索とプロジェクトGrepのルート。
    pub workspace_root: PathBuf,
    /// 変更一覧を取得できたリポジトリの作業ツリーのルート。取得する前は `None`。
    pub git_root: Option<PathBuf>,
}

impl ProjectScope {
    /// 絶対パス `document` のLSPプロジェクトルート。
    ///
    /// ファイルシステムは呼び出し側が参照する。`exists` は、渡されたパスのファイルかディレクトリが
    /// あるかを返す。マーカーがどこにもなければ、`document` を含む場合はワークスペースルート、
    /// 含まない場合は `document` の親ディレクトリを返す。
    pub fn lsp_root(
        &self,
        document: &Path,
        language: Option<&LanguageId>,
        mut exists: impl FnMut(&Path) -> bool,
    ) -> PathBuf {
        let parent = document.parent().unwrap_or(document);
        let tiers = language
            .and_then(|language| {
                LSP_ROOT_MARKERS
                    .iter()
                    .find(|(id, _)| *id == language.as_str())
            })
            .map_or(&[][..], |(_, tiers)| tiers);
        for markers in tiers.iter().chain([&COMMON_ROOT_MARKERS]) {
            let found = parent
                .ancestors()
                .find(|directory| markers.iter().any(|marker| exists(&directory.join(marker))));
            if let Some(root) = found {
                return root.to_path_buf();
            }
        }
        if parent.starts_with(&self.workspace_root) {
            self.workspace_root.clone()
        } else {
            parent.to_path_buf()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root_of(document: &str, language: &str, files: &[&str]) -> PathBuf {
        let scope = ProjectScope {
            workspace_root: PathBuf::from("/repo"),
            git_root: None,
        };
        let language = LanguageId::new(language);
        scope.lsp_root(Path::new(document), Some(&language), |path| {
            files.iter().any(|file| Path::new(file) == path)
        })
    }

    #[test]
    fn the_nearest_language_marker_wins_over_the_repository_root() {
        for (language, marker) in [
            ("go", "go.mod"),
            ("rust", "Cargo.toml"),
            ("cpp", "CMakeLists.txt"),
            ("nix", "flake.nix"),
        ] {
            let marker = format!("/repo/service/{marker}");
            assert_eq!(
                root_of("/repo/service/src/main", language, &[&marker, "/repo/.git"]),
                PathBuf::from("/repo/service"),
                "{language}"
            );
        }
    }

    #[test]
    fn a_higher_priority_marker_wins_even_when_it_is_farther_away() {
        assert_eq!(
            root_of(
                "/repo/mod/a.go",
                "go",
                &["/repo/mod/go.mod", "/repo/go.work"]
            ),
            PathBuf::from("/repo")
        );
        assert_eq!(
            root_of(
                "/repo/lib/a.cpp",
                "cpp",
                &["/repo/lib/CMakeLists.txt", "/repo/compile_commands.json"]
            ),
            PathBuf::from("/repo")
        );
    }

    #[test]
    fn markers_of_other_languages_are_ignored() {
        assert_eq!(
            root_of(
                "/repo/tool/a.rs",
                "rust",
                &["/repo/tool/go.mod", "/repo/.git"]
            ),
            PathBuf::from("/repo")
        );
    }

    #[test]
    fn without_markers_it_falls_back_to_the_workspace_and_then_the_parent() {
        assert_eq!(root_of("/repo/a/b.go", "go", &[]), PathBuf::from("/repo"));
        assert_eq!(
            root_of("/elsewhere/a/b.go", "go", &[]),
            PathBuf::from("/elsewhere/a")
        );
    }
}
