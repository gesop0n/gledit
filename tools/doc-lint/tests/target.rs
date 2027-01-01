mod common;

use std::path::PathBuf;
use std::process::Command;

use common::{BODY, Repo};
use doc_lint::{Error, Options, StyleTarget};

/// 文章の指摘が1件出るADRを追加する。
fn adr_with_issue(repo: &Repo, number: &str, status: &str) -> String {
    let path = repo.adr(number, status);
    repo.replace(&path, BODY, "手元");
    path
}

fn flagged_paths(repo: &Repo, style_target: StyleTarget) -> Vec<String> {
    repo.lint(style_target)
        .into_iter()
        .map(|d| d.path)
        .collect()
}

fn git(repo: &Repo, args: &[&str]) {
    // gitフックから `cargo test` を実行した場合に、実リポジトリを操作しないようにする。
    let status = Command::new("git")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .arg("-C")
        .arg(repo.root())
        .args(["-c", "user.name=test", "-c", "user.email=test@example.com"])
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

fn commit_all(repo: &Repo) {
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-qm", "test"]);
}

#[test]
fn outside_git_only_proposed_adrs_are_style_checked() {
    let repo = Repo::new();
    adr_with_issue(&repo, "0001", "採用");
    let proposed = adr_with_issue(&repo, "0002", "提案中");

    assert_eq!(
        flagged_paths(&repo, StyleTarget::ChangedOrProposed),
        [proposed]
    );
}

#[test]
fn in_git_modified_untracked_and_renamed_adrs_are_style_checked() {
    let repo = Repo::new();
    git(&repo, &["init", "-q"]);
    adr_with_issue(&repo, "0001", "採用");
    let modified = adr_with_issue(&repo, "0002", "採用");
    adr_with_issue(&repo, "0003", "採用");
    commit_all(&repo);
    assert_eq!(
        flagged_paths(&repo, StyleTarget::ChangedOrProposed),
        [""; 0]
    );

    repo.replace(&modified, "影響はない。", "影響は小さい。");
    git(
        &repo,
        &["mv", "docs/adr/0003-sample.md", "docs/adr/0003-renamed.md"],
    );
    repo.replace("docs/adr/README.md", "0003-sample.md", "0003-renamed.md");
    let untracked = adr_with_issue(&repo, "0004", "採用");

    assert_eq!(
        flagged_paths(&repo, StyleTarget::ChangedOrProposed),
        [modified, "docs/adr/0003-renamed.md".to_string(), untracked]
    );
}

#[test]
fn status_only_update_of_a_committed_adr_is_not_style_checked() {
    let repo = Repo::new();
    git(&repo, &["init", "-q"]);
    let replaced = adr_with_issue(&repo, "0001", "採用");
    repo.adr("0002", "採用");
    commit_all(&repo);

    repo.replace(
        &replaced,
        "ステータス: 採用",
        "ステータス: 0002により置き換え",
    );
    repo.replace("docs/adr/README.md", "| 採用 |", "| 0002により置き換え |");
    assert_eq!(
        flagged_paths(&repo, StyleTarget::ChangedOrProposed),
        [""; 0]
    );

    repo.replace(&replaced, "影響はない。", "影響は小さい。");
    assert_eq!(
        flagged_paths(&repo, StyleTarget::ChangedOrProposed),
        [replaced]
    );
}

#[test]
fn root_below_the_git_top_level_compares_with_head_of_that_root() {
    let repo = Repo::new();
    git(&repo, &["init", "-q"]);
    let adr = "sub/docs/adr/0001-sample.md";
    repo.write(adr, "# 0001: サンプル決定\n\n- ステータス: 採用\n\n手元\n");
    let style_checked = || {
        doc_lint::lint(&Options {
            root: repo.root().join("sub"),
            style_target: StyleTarget::ChangedOrProposed,
        })
        .unwrap()
        .diagnostics
        .iter()
        .any(|d| d.rule == "style-forbidden-words")
    };
    assert!(style_checked());

    commit_all(&repo);
    repo.replace(adr, "ステータス: 採用", "ステータス: 0001により置き換え");
    assert!(!style_checked());

    repo.replace(adr, "手元", "手元の値");
    assert!(style_checked());
}

#[test]
fn specified_files_are_the_only_style_targets() {
    let repo = Repo::new();
    let adopted = adr_with_issue(&repo, "0001", "採用");
    adr_with_issue(&repo, "0002", "提案中");

    let target = StyleTarget::Files(vec![
        PathBuf::from(&adopted),
        repo.root().join(&adopted),
        PathBuf::from("docs/adr/README.md"),
    ]);

    assert_eq!(flagged_paths(&repo, target), [adopted]);
}

#[test]
fn specifying_a_file_that_is_not_an_adr_is_an_error() {
    let repo = Repo::new();
    repo.adr("0001", "採用");
    repo.write("docs/other.md", "# other\n");

    for file in ["docs/adr/0009-none.md", "docs/other.md"] {
        let result = doc_lint::lint(&Options {
            root: repo.root().to_path_buf(),
            style_target: StyleTarget::Files(vec![PathBuf::from(file)]),
        });

        assert!(matches!(result, Err(Error::NotAnAdr(_))), "{file}");
    }
}

#[test]
fn all_style_checks_every_adr() {
    let repo = Repo::new();
    let first = adr_with_issue(&repo, "0001", "採用");
    let second = adr_with_issue(&repo, "0002", "提案中");

    assert_eq!(flagged_paths(&repo, StyleTarget::All), [first, second]);
}

#[test]
fn structure_checks_cover_adrs_outside_the_style_targets() {
    let repo = Repo::new();
    let adopted = repo.adr("0001", "採用");
    let specified = repo.adr("0002", "採用");
    repo.replace(&adopted, "## 影響", "## 結果");

    assert_eq!(
        flagged_paths(&repo, StyleTarget::Files(vec![PathBuf::from(specified)])),
        [adopted]
    );
}
