use std::collections::BTreeMap;
use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};

use gledit_core::{DiffLineKind, DiffRow, DiffRowKind, GitBranch, KeyEvent, Workspace};

use super::*;

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("gledit-git-test-{}-{unique}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        // `git` はシンボリックリンクを解決したパスを返す。
        Self(path.canonicalize().unwrap())
    }

    fn write(&self, name: &str, contents: &str) -> PathBuf {
        let path = self.0.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, contents).unwrap();
        path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// `git` がない環境（Nixのビルドサンドボックスなど）では `None`。
fn repository() -> Option<TempDir> {
    if Command::new("git").arg("--version").output().is_err() {
        eprintln!("git is not available; skipping");
        return None;
    }
    let dir = TempDir::new();
    git(&dir, &["init", "-q"]);
    Some(dir)
}

fn git(dir: &TempDir, args: &[&str]) {
    let output = Git::new(&CommandEnv::inherit(), "git")
        .command(&dir.0)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(["-c", "user.name=gle", "-c", "user.email=gle@example.com"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn commit(dir: &TempDir) {
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", "test"]);
}

fn lines(diff: &FileDiff, kind: DiffRowKind) -> Vec<&str> {
    diff.rows()
        .iter()
        .filter(|row: &&DiffRow| row.kind == kind)
        .map(|row| row.text.as_str())
        .collect()
}

/// `Workspace` の要求を、要求がなくなるまで実行して反映する。
fn settle(ws: &mut Workspace) {
    loop {
        let effects = ws.take_effects();
        if effects.is_empty() {
            break;
        }
        for event in effects
            .into_iter()
            .filter_map(|effect| crate::effects::run_effect(effect, &CommandEnv::inherit()))
        {
            ws.handle_event(event);
        }
    }
}

fn tracked() -> GitDiffKind {
    GitDiffKind::Tracked { orig_path: None }
}

const TEN_LINES: &str = "0\n1\n2\n3\n4\n5\n6\n7\n8\n9\n";

#[test]
fn the_changes_of_a_repository_are_listed_and_compared_with_head() {
    let Some(dir) = repository() else {
        return;
    };
    dir.write("sub/a b.txt", TEN_LINES);
    dir.write("削除.txt", "bye\n");
    dir.write("old.txt", TEN_LINES);
    commit(&dir);
    dir.write("sub/a b.txt", &TEN_LINES.replace("5\n", "five\n"));
    fs::remove_file(dir.0.join("削除.txt")).unwrap();
    git(&dir, &["mv", "old.txt", "new.txt"]);
    dir.write("sub/[new].txt", "x\ny\n");

    let status = load_status(&CommandEnv::inherit(), &dir.0.join("sub"), None).unwrap();

    assert_eq!(status.root, dir.0);
    let mut listed: Vec<String> = status
        .entries
        .iter()
        .map(|entry| format!("{}{} {}", entry.index, entry.worktree, entry.path.display()))
        .collect();
    listed.sort();
    assert_eq!(
        listed,
        [
            " D 削除.txt",
            " M sub/a b.txt",
            "?? sub/[new].txt",
            "R  new.txt",
        ]
    );

    let diff = |path: &str, kind: GitDiffKind| {
        load_diff(&CommandEnv::inherit(), &dir.0, Path::new(path), &kind).unwrap()
    };
    let modified = diff("sub/a b.txt", tracked());
    assert_eq!(lines(&modified, DiffRowKind::Removed), ["5"]);
    assert_eq!(lines(&modified, DiffRowKind::Added), ["five"]);
    assert_eq!(
        lines(&diff("削除.txt", tracked()), DiffRowKind::Removed),
        ["bye"]
    );
    assert_eq!(
        lines(
            &diff("sub/[new].txt", GitDiffKind::Untracked),
            DiffRowKind::Added
        ),
        ["x", "y"]
    );
    let renamed = GitDiffKind::Tracked {
        orig_path: Some(PathBuf::from("old.txt")),
    };
    assert_eq!(diff("new.txt", renamed), FileDiff::Empty);
}

#[test]
fn the_branch_is_reported_before_the_first_commit_after_switching_and_when_detached() {
    let Some(dir) = repository() else {
        return;
    };
    git(&dir, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    let branch = || {
        load_status(&CommandEnv::inherit(), &dir.0, None)
            .unwrap()
            .branch
    };
    let named = |name: &str| Some(GitBranch::Named(name.to_string()));
    assert_eq!(branch(), named("main"));

    dir.write("a.txt", "a\n");
    commit(&dir);
    git(&dir, &["checkout", "-q", "-b", "feature/日本語"]);
    assert_eq!(branch(), named("feature/日本語"));

    git(&dir, &["checkout", "-q", "--detach"]);
    let head = fs::read_to_string(dir.0.join(".git/HEAD")).unwrap();
    let short = head[..7].to_string();
    assert_eq!(branch(), Some(GitBranch::Detached(Some(short))));
}

#[cfg(unix)]
#[test]
fn a_repository_reports_whether_it_contains_the_searched_root() {
    let Some(dir) = repository() else {
        return;
    };
    dir.write("sub/a.txt", "a\n");
    let outside = TempDir::new();
    let link = outside.0.join("link");
    std::os::unix::fs::symlink(dir.0.join("sub"), &link).unwrap();
    let contains = |root: &Path, fallback: Option<&Path>| {
        load_status(&CommandEnv::inherit(), root, fallback)
            .unwrap()
            .contains_workspace_root
    };

    assert!(contains(&dir.0, None));
    // 作業ツリーのルートと表記が異なっても、含むと判定する。
    assert!(contains(&link, None));
    assert!(!contains(&outside.0, Some(&dir.0)));
}

#[test]
fn the_marks_of_a_saved_file_are_computed_against_head() {
    use DiffLineKind::{Added, DeletedBelow, Modified};

    let Some(dir) = repository() else {
        return;
    };
    let edited = dir.write("sub/edited.txt", TEN_LINES);
    let unchanged = dir.write("unchanged.txt", TEN_LINES);
    dir.write("old.txt", TEN_LINES);
    dir.write(".gitignore", "ignored.txt\n");
    commit(&dir);
    dir.write("sub/edited.txt", "0\none\n2\n3\n4\n6\n7\n8\n9\nten\n");
    git(&dir, &["mv", "old.txt", "new.txt"]);
    let renamed = dir.write("new.txt", &TEN_LINES.replace("2\n", "two\n"));
    let untracked = dir.write("untracked.txt", "x\ny\n");
    let ignored = dir.write("ignored.txt", "x\n");

    let diff = |path: &Path| {
        load_document_diff(&CommandEnv::inherit(), path.parent().unwrap(), path).unwrap()
    };
    let marks = |path: &Path| diff(path).marks().into_iter().collect::<Vec<_>>();
    let removed = |path: &Path| {
        diff(path)
            .hunks()
            .iter()
            .map(|hunk| hunk.removed_lines.clone())
            .collect::<Vec<_>>()
    };

    assert_eq!(
        marks(&edited),
        [(1, Modified), (4, DeletedBelow), (9, Added)]
    );
    assert_eq!(marks(&renamed), [(2, Modified)]);
    assert_eq!(marks(&untracked), [(0, Added), (1, Added)]);
    assert_eq!(marks(&unchanged), []);
    assert_eq!(removed(&edited), [vec!["1"], vec!["5"], vec![]]);
    assert_eq!(removed(&renamed), [vec!["2"]]);
    assert_eq!(removed(&untracked), [Vec::<String>::new()]);
    assert_eq!(marks(&ignored), []);
}

#[test]
fn a_repository_without_commits_is_compared_with_an_empty_tree() {
    let Some(dir) = repository() else {
        return;
    };
    let staged = dir.write("staged.txt", "a\n");
    dir.write("gone.txt", "g\n");
    git(&dir, &["add", "-A"]);
    fs::remove_file(dir.0.join("gone.txt")).unwrap();

    let diff = |path: &str| {
        load_diff(&CommandEnv::inherit(), &dir.0, Path::new(path), &tracked()).unwrap()
    };

    assert_eq!(lines(&diff("staged.txt"), DiffRowKind::Added), ["a"]);
    // 作業ツリーにないファイルは、インデックスの内容を表示する。
    assert_eq!(lines(&diff("gone.txt"), DiffRowKind::Added), ["g"]);
    assert_eq!(
        load_document_diff(&CommandEnv::inherit(), &dir.0, &staged)
            .unwrap()
            .marks(),
        BTreeMap::from([(0, DiffLineKind::Added)])
    );
}

#[test]
fn outside_a_repository_or_without_git_a_message_is_returned() {
    let Some(repository) = repository() else {
        return;
    };
    let outside = TempDir::new();
    let file = outside.write("a.txt", "a\n");

    assert_eq!(
        load_status(&CommandEnv::inherit(), &outside.0, None),
        Err(format!("Not a git repository: {}", outside.0.display()))
    );
    assert_eq!(
        load_document_diff(&CommandEnv::inherit(), &outside.0, &file),
        Ok(DocumentDiff::default())
    );
    // 検索ルートがリポジトリの外でも、開いている文書のディレクトリから見つける。
    let status = load_status(&CommandEnv::inherit(), &outside.0, Some(&repository.0)).unwrap();
    assert_eq!(status.root, repository.0);
    assert_eq!(
        Git::new(&CommandEnv::inherit(), "gledit-missing-git").status(&outside.0, None),
        Err("gledit-missing-git not found in PATH".to_string())
    );
}

#[test]
fn a_command_that_does_not_finish_in_time_is_killed() {
    let started = Instant::now();

    let result = capture(
        Command::new("sleep").arg("30"),
        Duration::from_millis(100),
        OUTPUT_LIMIT,
    );

    assert_eq!(
        result.err().map(|err| err.kind()),
        Some(ErrorKind::TimedOut)
    );
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[test]
fn a_copy_is_compared_without_the_changes_of_its_source() {
    let Some(dir) = repository() else {
        return;
    };
    git(&dir, &["config", "status.renames", "copies"]);
    git(&dir, &["config", "diff.renames", "copies"]);
    dir.write("source.txt", TEN_LINES);
    commit(&dir);
    dir.write("copy.txt", TEN_LINES);
    dir.write("source.txt", &TEN_LINES.replace("5\n", "five\n"));
    git(&dir, &["add", "-A"]);
    // 選ぶファイルの差分の取り方は、`Workspace` が変更一覧から決める。
    let mut ws = Workspace::new_in_directory(&dir.0);
    for ch in [' ', 'g'] {
        ws.handle_key(KeyEvent::char(ch));
        settle(&mut ws);
    }

    let view = ws.git_view().unwrap();
    let selected = &view.entries[view.selected.unwrap()];
    assert_eq!(
        (selected.index, selected.path.as_path()),
        ('C', Path::new("copy.txt"))
    );
    let diff = view.diff.unwrap().unwrap();
    assert_eq!(lines(diff, DiffRowKind::Added).len(), 10);
    assert_eq!(lines(diff, DiffRowKind::Removed), Vec::<&str>::new());
}

#[test]
fn a_diff_that_is_cut_off_or_too_long_is_omitted() {
    let Some(dir) = repository() else {
        return;
    };
    let changed = dir.write("changed.txt", &"a\n".repeat(1_000));
    let long = dir.write("long.txt", "");
    commit(&dir);
    dir.write("changed.txt", &"b\n".repeat(1_000));
    dir.write("long.txt", &"x\n".repeat(DIFF_LINE_LIMIT + 1));
    let untracked = dir.write("untracked.txt", &"x\n".repeat(1_000));
    let generated = dir.write("generated.txt", &"x\n".repeat(DIFF_LINE_LIMIT + 1));
    // 上限を小さくして、途中で切れた出力を作る。
    let env = CommandEnv::inherit();
    let limited = Git {
        env: &env,
        program: "git",
        limit: 1024,
    };

    let marked_lines = |path: &Path| {
        load_document_diff(&CommandEnv::inherit(), &dir.0, path)
            .unwrap()
            .marks()
            .len()
    };
    // 省略は、差分がない場合と区別する。
    let omitted = Ok(DocumentDiff::Omitted);

    assert_eq!(marked_lines(&changed), 1_000);
    assert_eq!(limited.document_diff(&dir.0, &changed), omitted);
    assert_eq!(marked_lines(&untracked), 1_000);
    assert_eq!(limited.document_diff(&dir.0, &untracked), omitted);
    for path in [long, generated] {
        assert_eq!(
            load_document_diff(&CommandEnv::inherit(), &dir.0, &path),
            omitted
        );
    }
}
