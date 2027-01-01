// 統合テストのバイナリごとに使うヘルパーが異なる。
#![allow(dead_code)]

use std::fs;
use std::path::Path;

use doc_lint::{Diagnostic, Options, StyleTarget};
use tempfile::TempDir;

/// `adr` が作る本文のうち、`## 背景` の直下にある行番号。
pub const BODY_LINE: usize = 8;
pub const BODY: &str = "背景を書く。";

/// `docs/adr/` を持つ一時リポジトリ。
pub struct Repo {
    dir: TempDir,
}

impl Repo {
    pub fn new() -> Self {
        let repo = Self {
            dir: tempfile::tempdir().unwrap(),
        };
        repo.write("docs/adr/0000-template.md", "# 0000: タイトル\n");
        repo.write(
            "docs/adr/README.md",
            "# ADR\n\n[テンプレート](./0000-template.md)を使う。\n\n\
             | 番号 | タイトル | ステータス | 日付 |\n| --- | --- | --- | --- |\n",
        );
        repo
    }

    pub fn root(&self) -> &Path {
        self.dir.path()
    }

    pub fn write(&self, path: &str, content: &str) {
        let path = self.root().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    pub fn replace(&self, path: &str, from: &str, to: &str) {
        let content = fs::read_to_string(self.root().join(path)).unwrap();
        assert!(content.contains(from), "{path} に {from:?} がない");
        self.write(path, &content.replacen(from, to, 1));
    }

    /// 指摘のないADRと一覧テーブルの行を追加し、ADRのパスを返す。
    pub fn adr(&self, number: &str, status: &str) -> String {
        let file = format!("{number}-sample.md");
        let path = format!("docs/adr/{file}");
        self.write(
            &path,
            &format!(
                "# {number}: サンプル決定\n\n- ステータス: {status}\n- 日付: 2027-01-01\n\n\
                 ## 背景\n\n{BODY}\n\n## 検討した選択肢\n\n- 案Aを使う。\n\n\
                 ## 決定\n\n案Aを採用する。\n\n## 影響\n\n影響はない。\n"
            ),
        );
        let readme = fs::read_to_string(self.root().join("docs/adr/README.md")).unwrap();
        self.write(
            "docs/adr/README.md",
            &format!("{readme}| [{number}](./{file}) | サンプル決定 | {status} | 2027-01-01 |\n"),
        );
        path
    }

    pub fn lint(&self, style_target: StyleTarget) -> Vec<Diagnostic> {
        doc_lint::lint(&Options {
            root: self.root().to_path_buf(),
            style_target,
        })
        .unwrap()
        .diagnostics
    }

    /// 指摘を `(パス, 行, ルール)` にして返す。
    pub fn findings(&self, style_target: StyleTarget) -> Vec<(String, usize, &'static str)> {
        self.lint(style_target)
            .into_iter()
            .map(|d| (d.path, d.line, d.rule))
            .collect()
    }

    pub fn rules(&self, style_target: StyleTarget) -> Vec<&'static str> {
        self.lint(style_target)
            .into_iter()
            .map(|d| d.rule)
            .collect()
    }
}

/// `body` を背景の章に持つADRを検査し、指摘の `(行, ルール)` を返す。
pub fn check_body(body: &str) -> Vec<(usize, &'static str)> {
    let repo = Repo::new();
    let adr = repo.adr("0001", "採用");
    repo.replace(&adr, BODY, body);
    repo.lint(StyleTarget::All)
        .into_iter()
        .map(|d| (d.line, d.rule))
        .collect()
}
