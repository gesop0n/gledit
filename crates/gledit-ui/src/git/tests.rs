use std::collections::BTreeMap;
use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};

use gledit_core::{
    ByteOffset, DiffLineKind, DiffRow, DiffRowKind, GitBranch, KeyCode, KeyEvent, VimOutcome,
    Workspace, WorkspaceEffect,
};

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

fn git_output(dir: &TempDir, args: &[&str]) -> std::process::Output {
    Git::new(&CommandEnv::inherit(), "git")
        .command(&dir.0)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(["-c", "user.name=gle", "-c", "user.email=gle@example.com"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .unwrap()
}

/// 成功した `git` の標準出力を返す。
fn git(dir: &TempDir, args: &[&str]) -> String {
    let output = git_output(dir, args);
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn porcelain(dir: &TempDir) -> String {
    git(dir, &["status", "--porcelain", "-uall"])
}

/// `dir` のGitビューを開いた `Workspace`。
fn git_view_of(dir: &TempDir) -> Workspace {
    let mut ws = Workspace::new_in_directory(&dir.0);
    press(&mut ws, " g");
    ws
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
    settle_with(ws, &CommandEnv::inherit());
}

/// [`settle`] のうち、ハンクの差し戻しの読み取りだけを `revert_env` で実行する。
fn settle_with(ws: &mut Workspace, revert_env: &CommandEnv) {
    loop {
        let effects = ws.take_effects();
        if effects.is_empty() {
            break;
        }
        for effect in effects {
            let env = match effect {
                WorkspaceEffect::LoadHunkRevert { .. } => revert_env.clone(),
                _ => CommandEnv::inherit(),
            };
            if let Some(event) = crate::effects::run_effect(effect, &env) {
                ws.handle_event(event);
            }
        }
    }
}

fn staged_kind() -> GitDiffKind {
    GitDiffKind::Staged { orig_path: None }
}

fn unstaged_kind() -> GitDiffKind {
    GitDiffKind::Unstaged { orig_path: None }
}

const TEN_LINES: &str = "0\n1\n2\n3\n4\n5\n6\n7\n8\n9\n";

#[test]
fn the_changes_of_a_repository_are_listed_and_compared_by_section() {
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
    let modified = diff("sub/a b.txt", unstaged_kind());
    assert_eq!(lines(&modified, DiffRowKind::Removed), ["5"]);
    assert_eq!(lines(&modified, DiffRowKind::Added), ["five"]);
    assert_eq!(
        lines(&diff("削除.txt", unstaged_kind()), DiffRowKind::Removed),
        ["bye"]
    );
    assert_eq!(
        lines(
            &diff("sub/[new].txt", GitDiffKind::Untracked),
            DiffRowKind::Added
        ),
        ["x", "y"]
    );
    let renamed = GitDiffKind::Staged {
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

    let diff = |path: &str, kind: GitDiffKind| {
        load_diff(&CommandEnv::inherit(), &dir.0, Path::new(path), &kind).unwrap()
    };

    assert_eq!(
        lines(&diff("staged.txt", staged_kind()), DiffRowKind::Added),
        ["a"]
    );
    // 追加した後に削除したファイルは、ステージ済みが追加、未ステージが削除になる。
    assert_eq!(
        lines(&diff("gone.txt", staged_kind()), DiffRowKind::Added),
        ["g"]
    );
    assert_eq!(
        lines(&diff("gone.txt", unstaged_kind()), DiffRowKind::Removed),
        ["g"]
    );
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
    let selected = &view.changes[view.selected.unwrap()].entry;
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
        limit: 1024,
        ..Git::new(&env, "git")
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

/// [`settle`] しながら1キーずつ入力する。`\n` はEnter、`\x1b` はEsc。
fn press(ws: &mut Workspace, keys: &str) {
    for ch in keys.chars() {
        let key = match ch {
            '\n' => KeyEvent::enter(),
            '\x1b' => KeyEvent::escape(),
            _ => KeyEvent::new(KeyCode::Char(ch), Default::default()),
        };
        if ws.handle_key(key) == VimOutcome::ExpectTextInput {
            ws.commit_text_input(&ch.to_string());
        }
        settle(ws);
    }
}

fn open(path: &Path) -> Workspace {
    let mut ws = Workspace::new();
    ws.open_path(path, None, None);
    settle(&mut ws);
    ws
}

/// 利用者とシステムの設定が改行コードの変換を有効にしていても、テストの結果が変わらないように
/// したリポジトリ。
fn repository_with_autocrlf(autocrlf: &str) -> Option<TempDir> {
    let dir = repository()?;
    git(&dir, &["config", "core.autocrlf", autocrlf]);
    Some(dir)
}

#[test]
fn a_reverted_hunk_saves_the_same_bytes_as_head() {
    struct Case {
        autocrlf: &'static str,
        /// コミットする内容。
        committed: &'static str,
        saved: &'static str,
        goto: &'static str,
        /// 差し戻して保存した内容。
        written: &'static str,
    }
    let cases = [
        Case {
            autocrlf: "false",
            committed: "one\r\ntwo\r\nthree\r\n",
            saved: "one\r\nTWO\r\nthree\r\n",
            goto: "2G",
            written: "one\r\ntwo\r\nthree\r\n",
        },
        Case {
            autocrlf: "false",
            committed: "one\ntwo\nthree",
            saved: "one\n",
            goto: "",
            written: "one\ntwo\nthree",
        },
        Case {
            autocrlf: "false",
            committed: "one\r\ntwo",
            saved: "one\r\ntwo\r\n",
            goto: "2G",
            written: "one\r\ntwo",
        },
        // `HEAD` のblobはLFで、作業ツリーはCRLF。
        Case {
            autocrlf: "true",
            committed: "one\ntwo\nthree\n",
            saved: "one\r\nTWO\r\nthree\r\n",
            goto: "2G",
            written: "one\r\ntwo\r\nthree\r\n",
        },
    ];

    for case in cases {
        let Some(dir) = repository_with_autocrlf(case.autocrlf) else {
            return;
        };
        let path = dir.write("sub/a.txt", case.committed);
        commit(&dir);
        dir.write("sub/a.txt", case.saved);
        let index = fs::read(dir.0.join(".git/index")).unwrap();
        let mut ws = open(&path);

        press(&mut ws, &format!("{} hr", case.goto));

        assert_eq!(
            ws.status_message(),
            Some("Reverted hunk (not saved; u to undo)"),
            "{:?}",
            case.committed
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), case.saved);
        press(&mut ws, ":w\n");
        assert_eq!(fs::read_to_string(&path).unwrap(), case.written);
        assert_eq!(fs::read(dir.0.join(".git/index")).unwrap(), index);
    }
}

#[test]
fn a_hunk_of_a_renamed_file_is_restored_from_the_old_path() {
    let Some(dir) = repository_with_autocrlf("false") else {
        return;
    };
    dir.write("old.txt", TEN_LINES);
    commit(&dir);
    git(&dir, &["mv", "old.txt", "new.txt"]);
    let path = dir.write("new.txt", &TEN_LINES.replace("2\n", "two\n"));
    let mut ws = open(&path);

    press(&mut ws, "3G hr:w\n");

    assert_eq!(fs::read_to_string(&path).unwrap(), TEN_LINES);
}

/// `config/local.txt` を `config` へ移動して `git add -A` したリポジトリと、移動先のパス。
/// `status.renames` が `false` の一覧は、削除と追加に分かれる。
fn repository_with_a_file_moved_up(renames: &str) -> Option<(TempDir, PathBuf)> {
    let dir = repository_with_autocrlf("false")?;
    git(&dir, &["config", "status.renames", renames]);
    let old = dir.write("config/local.txt", TEN_LINES);
    commit(&dir);
    fs::remove_file(&old).unwrap();
    fs::remove_dir(dir.0.join("config")).unwrap();
    let path = dir.write("config", TEN_LINES);
    git(&dir, &["add", "-A"]);
    Some((dir, path))
}

#[test]
fn a_file_moved_out_of_a_directory_of_its_name_is_compared_with_the_old_path() {
    for renames in ["true", "false"] {
        let Some((_dir, path)) = repository_with_a_file_moved_up(renames) else {
            return;
        };
        let mut ws = open(&path);

        press(&mut ws, "3Gcwtwo\x1b:w\n");

        assert_eq!(
            *ws.document().line_diffs(),
            BTreeMap::from([(2, DiffLineKind::Modified)]),
            "{renames}"
        );

        press(&mut ws, "3G hr:w\n");

        assert_eq!(fs::read_to_string(&path).unwrap(), TEN_LINES, "{renames}");
    }
}

#[test]
fn a_change_to_a_file_moved_out_of_a_directory_of_its_name_is_staged() {
    for renames in ["true", "false"] {
        let Some((dir, path)) = repository_with_a_file_moved_up(renames) else {
            return;
        };
        let changed = TEN_LINES.replace("2\n", "two\n");
        fs::write(&path, &changed).unwrap();
        let mut ws = git_view_of(&dir);

        press(&mut ws, "sy");

        assert_eq!(ws.status_message(), Some("Staged config"), "{renames}");
        assert_eq!(staged_content(&dir, "config"), changed, "{renames}");
        assert_eq!(git(&dir, &["ls-files"]), "config\n", "{renames}");
    }
}

#[test]
fn a_file_moved_out_of_a_directory_of_its_name_is_unstaged_with_the_old_path() {
    let Some((dir, _path)) = repository_with_a_file_moved_up("true") else {
        return;
    };
    let mut ws = git_view_of(&dir);

    press(&mut ws, "u");

    assert_eq!(ws.status_message(), Some("Unstaged config"));
    assert_eq!(git(&dir, &["ls-files"]), "config/local.txt\n");
}

/// macOSの `git` は、分解された濁点を持つファイル名を合成して出力する。
#[test]
fn a_file_with_a_decomposed_name_is_compared_and_reverted() {
    let Some(dir) = repository_with_autocrlf("false") else {
        return;
    };
    let path = dir.write("\u{304b}\u{3099}.txt", TEN_LINES);
    commit(&dir);
    let mut ws = open(&path);

    press(&mut ws, "3Gcwtwo\x1b:w\n");

    assert_eq!(
        *ws.document().line_diffs(),
        BTreeMap::from([(2, DiffLineKind::Modified)])
    );

    press(&mut ws, "3G hr:w\n");

    assert_eq!(fs::read_to_string(&path).unwrap(), TEN_LINES);
}

#[test]
fn unsaved_changes_to_a_file_with_a_decomposed_name_are_confirmed_before_staging() {
    for deleted in [false, true] {
        let Some(dir) = repository_with_autocrlf("false") else {
            return;
        };
        let path = dir.write("\u{304b}\u{3099}.txt", TEN_LINES);
        commit(&dir);
        fs::write(&path, TEN_LINES.replace("2\n", "two\n")).unwrap();
        let mut ws = Workspace::new_in_directory(&dir.0);
        ws.open_path(&path, None, None);
        settle(&mut ws);
        press(&mut ws, "ccunsaved\x1b");
        if deleted {
            fs::remove_file(&path).unwrap();
        }

        press(&mut ws, " gs");

        let confirmation = ws.git_view().unwrap().confirmation;
        assert!(
            confirmation.is_some_and(|shown| shown.unsaved),
            "deleted: {deleted}, {:?}",
            ws.status_message()
        );
    }
}

#[test]
fn a_commit_made_after_the_diff_was_loaded_cancels_the_first_revert() {
    let Some(dir) = repository_with_autocrlf("false") else {
        return;
    };
    let path = dir.write("a.txt", "one\n");
    commit(&dir);
    dir.write("a.txt", "ONE\n");
    let mut ws = open(&path);
    dir.write("b.txt", "b\n");
    git(&dir, &["add", "b.txt"]);
    git(&dir, &["commit", "-q", "-m", "b"]);

    press(&mut ws, " hr");
    assert_eq!(
        ws.status_message(),
        Some("Hunk revert canceled: HEAD changed")
    );

    press(&mut ws, " hr:w\n");
    assert_eq!(fs::read_to_string(&path).unwrap(), "one\n");
}

fn text(ws: &Workspace) -> String {
    let buffer = ws.document().buffer();
    buffer.slice_to_string(ByteOffset::ZERO..buffer.byte_len())
}

/// `path` を開いてカーソル行の差し戻しを要求し、`reason` を表示して本文とファイルを変えないことを
/// 確かめる。
#[track_caller]
fn assert_not_reverted(path: &Path, reason: &str) {
    let content = fs::read_to_string(path).unwrap();
    let mut ws = open(path);
    let before = text(&ws);

    press(&mut ws, " hr");

    let message = format!("Cannot revert hunk: {reason}");
    assert_eq!(ws.status_message(), Some(message.as_str()));
    assert_eq!(text(&ws), before, "{reason}");
    assert!(!ws.document().is_dirty(), "{reason}");
    assert_eq!(fs::read_to_string(path).unwrap(), content, "{reason}");
}

#[test]
fn files_without_a_text_version_in_head_are_not_reverted() {
    let Some(dir) = repository_with_autocrlf("false") else {
        return;
    };
    let staged = dir.write("staged.txt", "a\n");
    git(&dir, &["add", "staged.txt"]);
    assert_not_reverted(&staged, "no commit yet");

    let binary = dir.write("binary.txt", "a\0\n");
    let latin1 = dir.0.join("latin1.txt");
    fs::write(&latin1, b"caf\xe9\n").unwrap();
    dir.write(".gitignore", "ignored.txt\n");
    commit(&dir);
    dir.write("binary.txt", "a\n");
    dir.write("latin1.txt", "cafe\n");
    let untracked = dir.write("untracked.txt", "a\n");
    let ignored = dir.write("ignored.txt", "a\n");
    let added = dir.write("added.txt", "unlike any other file\n");
    git(&dir, &["add", "added.txt"]);
    let outside = TempDir::new();
    let loose = outside.write("a.txt", "a\n");

    assert_not_reverted(&untracked, "untracked file");
    assert_not_reverted(&ignored, "untracked file");
    assert_not_reverted(&added, "file is not in HEAD");
    assert_not_reverted(&binary, "binary file");
    assert_not_reverted(&latin1, "file is not valid UTF-8");
    assert_not_reverted(&loose, "not in a git repository");
}

/// `HEAD` の内容を書き出すコマンドが実行されると `marker` を作るフィルタ `marker` を、
/// リポジトリに設定する。`clean` は行差分の取得でも実行されるため、何も作らない。
fn configure_filter(dir: &TempDir, marker: &Path) {
    let smudge = format!("touch '{}'; cat", marker.display());
    git(dir, &["config", "filter.marker.clean", "cat"]);
    git(dir, &["config", "filter.marker.smudge", &smudge]);
    git(dir, &["config", "filter.marker.required", "true"]);
}

#[test]
fn a_file_with_a_git_filter_is_not_reverted_and_the_filter_is_not_run_on_head() {
    let Some(dir) = repository_with_autocrlf("false") else {
        return;
    };
    let outside = TempDir::new();
    let marker = outside.0.join("ran");
    configure_filter(&dir, &marker);
    dir.write(".gitattributes", "*.txt filter=marker\n");
    let path = dir.write("a.txt", "one\n");
    commit(&dir);
    dir.write("a.txt", "ONE\n");
    let mut ws = open(&path);

    press(&mut ws, " hr");

    assert_eq!(
        ws.status_message(),
        Some("Cannot revert hunk: the file uses a git filter")
    );
    assert!(!ws.document().is_dirty());
    assert_eq!(fs::read_to_string(&path).unwrap(), "ONE\n");
    assert!(!marker.exists());
}

/// 差し戻しを要求し、`env` で読み取った結果を反映する。
fn revert_with(ws: &mut Workspace, env: &CommandEnv) {
    press(ws, " h");
    ws.handle_key(KeyEvent::new(KeyCode::Char('r'), Default::default()));
    settle_with(ws, env);
}

/// `condition` を満たす引数の `git` を実行する直前に `script` を実行する環境。読み取りの途中で、
/// 別のプロセスがリポジトリを変更した状況を作る。`condition` は引数の `$arg` を調べるシェルの
/// 条件で、`script` は本来の `git` を `"$git"` で実行する。
fn interrupted_env(dir: &TempDir, condition: &str, script: &str) -> CommandEnv {
    let found = Command::new("sh")
        .args(["-c", "command -v git"])
        .output()
        .unwrap();
    let git = String::from_utf8(found.stdout).unwrap();
    let body = format!(
        "#!/bin/sh\ngit='{}'\nfor arg; do\n  if {condition}; then\n    {script}\n  fi\ndone\n\
         exec \"$git\" \"$@\"\n",
        git.trim()
    );
    // このプロセスが書き込み用に開くと、並行するテストの `fork` が引き継いで実行に失敗する場合が
    // あるため、別のプロセスで書く。
    let status = Command::new("sh")
        .args(["-c", "printf '%s' \"$1\" > \"$2\" && chmod +x \"$2\"", "sh"])
        .arg(body)
        .arg(dir.0.join("git"))
        .status()
        .unwrap();
    assert!(status.success());
    let inherited = std::env::var_os("PATH").unwrap_or_default();
    let directories = std::iter::once(dir.0.clone()).chain(std::env::split_paths(&inherited));
    let path = std::env::join_paths(directories).unwrap();
    CommandEnv::new(BTreeMap::from([("PATH".into(), path)]))
}

#[test]
fn changes_made_while_the_contents_are_read_cancel_the_revert() {
    let Some(dir) = repository_with_autocrlf("false") else {
        return;
    };
    let path = dir.write("a.txt", "one\n");
    commit(&dir);
    let scripts = TempDir::new();
    let seen = scripts.0.join("seen");
    let commit = format!(
        "\"$git\" -C '{}' -c user.name=gle -c user.email=gle@example.com \
         -c commit.gpgsign=false commit -q --allow-empty -m moved",
        dir.0.display()
    );
    // `diff` は、保存済みのファイルを読んだ後に実行する。
    let at_diff = "[ \"$arg\" = diff ]";
    let at_head = "[ \"$arg\" = 'HEAD^{commit}' ]";
    // `HEAD` の2回目の参照は、すべての内容を読んだ後の確認。
    let after_first = format!(
        "if [ -e '{seen}' ]; then {commit}; fi; : > '{seen}'",
        seen = seen.display()
    );
    let rewrite = format!("printf 'two\\n' > '{}'", path.display());

    for (condition, script, reason) in [
        (at_diff, &rewrite, "the file changed while reading"),
        (at_diff, &commit, "HEAD changed while reading"),
        (at_head, &after_first, "HEAD changed while reading"),
    ] {
        dir.write("a.txt", "ONE\n");
        let mut ws = open(&path);

        revert_with(&mut ws, &interrupted_env(&scripts, condition, script));

        let message = format!("Hunk revert canceled: {reason}");
        assert_eq!(ws.status_message(), Some(message.as_str()), "{script}");
        assert_eq!(text(&ws), "ONE", "{script}");
        assert!(!ws.document().is_dirty(), "{script}");
    }
}

#[test]
fn a_filter_enabled_after_the_attribute_check_is_not_run() {
    let Some(dir) = repository_with_autocrlf("false") else {
        return;
    };
    let path = dir.write("a.txt", "one\n");
    commit(&dir);
    dir.write("a.txt", "ONE\n");
    let scripts = TempDir::new();
    let marker = scripts.0.join("ran");
    configure_filter(&dir, &marker);
    let mut ws = open(&path);
    let enable = format!(
        "printf '*.txt filter=marker\\n' > '{}/.gitattributes'",
        dir.0.display()
    );

    revert_with(
        &mut ws,
        &interrupted_env(&scripts, "[ \"$arg\" = cat-file ]", &enable),
    );

    assert_eq!(text(&ws), "one");
    assert!(dir.0.join(".gitattributes").exists());
    assert!(!marker.exists());
}

#[test]
fn a_final_newline_added_by_saving_is_reverted() {
    let Some(dir) = repository_with_autocrlf("false") else {
        return;
    };
    let path = dir.write("a.txt", "a");
    commit(&dir);
    let mut ws = open(&path);
    press(&mut ws, "A\n\x1b:w\n");
    assert_eq!(fs::read_to_string(&path).unwrap(), "a\n");

    press(&mut ws, "gg hr:w\n");

    assert_eq!(fs::read_to_string(&path).unwrap(), "a");
}

#[test]
fn a_file_is_staged_and_unstaged_from_the_change_list() {
    let Some(dir) = repository() else {
        return;
    };
    dir.write("kept.txt", "a\n");
    commit(&dir);
    dir.write("kept.txt", "b\n");
    // パス指定として解釈すると、`a[1].txt` は `a1.txt` にも一致する。
    dir.write("a1.txt", "1\n");
    dir.write("a[1].txt", "2\n");
    let mut ws = git_view_of(&dir);

    press(&mut ws, "jjs");

    assert_eq!(porcelain(&dir), "A  a[1].txt\n M kept.txt\n?? a1.txt\n");
    assert_eq!(ws.status_message(), Some("Staged a[1].txt"));

    press(&mut ws, "u");

    assert_eq!(porcelain(&dir), " M kept.txt\n?? a1.txt\n?? a[1].txt\n");
    assert_eq!(ws.status_message(), Some("Unstaged a[1].txt"));
}

#[test]
fn a_deleted_file_is_staged_and_unstaged() {
    let Some(dir) = repository() else {
        return;
    };
    let path = dir.write("gone.txt", "a\n");
    commit(&dir);
    fs::remove_file(&path).unwrap();
    let mut ws = git_view_of(&dir);

    press(&mut ws, "s");

    assert_eq!(porcelain(&dir), "D  gone.txt\n");
    let view = ws.git_view().unwrap();
    assert_eq!(
        lines(view.diff.unwrap().unwrap(), DiffRowKind::Removed),
        ["a"]
    );

    press(&mut ws, "u");

    assert_eq!(porcelain(&dir), " D gone.txt\n");
    assert!(!path.exists());
}

#[test]
fn unstaging_a_rename_restores_both_paths_in_the_index() {
    let Some(dir) = repository() else {
        return;
    };
    dir.write("old.txt", TEN_LINES);
    commit(&dir);
    git(&dir, &["mv", "old.txt", "new.txt"]);
    let mut ws = git_view_of(&dir);

    press(&mut ws, "u");

    assert_eq!(porcelain(&dir), " D old.txt\n?? new.txt\n");
}

#[test]
fn a_partially_staged_file_is_written_only_after_confirmation() {
    let Some(dir) = repository() else {
        return;
    };
    let path = dir.write("a.txt", "one\n");
    commit(&dir);
    dir.write("a.txt", "two\n");
    git(&dir, &["add", "a.txt"]);
    dir.write("a.txt", "three\n");
    let mut ws = git_view_of(&dir);

    press(&mut ws, "sn");

    assert_eq!(git(&dir, &["show", ":a.txt"]), "two\n");

    press(&mut ws, "sy");

    assert_eq!(git(&dir, &["show", ":a.txt"]), "three\n");
    assert_eq!(porcelain(&dir), "M  a.txt\n");

    dir.write("a.txt", "four\n");
    press(&mut ws, "q guy");

    assert_eq!(porcelain(&dir), " M a.txt\n");
    assert_eq!(fs::read_to_string(&path).unwrap(), "four\n");
}

#[test]
fn files_are_staged_and_unstaged_before_the_first_commit() {
    let Some(dir) = repository() else {
        return;
    };
    let path = dir.write("sub/a.txt", "a\n");
    let mut ws = git_view_of(&dir);

    press(&mut ws, "s");

    assert_eq!(porcelain(&dir), "A  sub/a.txt\n");
    let view = ws.git_view().unwrap();
    assert_eq!(
        lines(view.diff.unwrap().unwrap(), DiffRowKind::Added),
        ["a"]
    );

    press(&mut ws, "u");

    assert_eq!(porcelain(&dir), "?? sub/a.txt\n");
    assert_eq!(fs::read_to_string(&path).unwrap(), "a\n");
}

#[test]
fn a_partially_staged_file_is_unstaged_before_the_first_commit() {
    let Some(dir) = repository() else {
        return;
    };
    let path = dir.write("a.txt", "one\n");
    git(&dir, &["add", "a.txt"]);
    dir.write("a.txt", "two\n");
    let mut ws = git_view_of(&dir);

    press(&mut ws, "uy");

    assert_eq!(porcelain(&dir), "?? a.txt\n");
    assert_eq!(fs::read_to_string(&path).unwrap(), "two\n");
}

/// インデックスに記録している `path` の内容。
fn staged_content(dir: &TempDir, path: &str) -> String {
    git(dir, &["show", &format!(":{path}")])
}

#[test]
fn an_index_changed_after_the_confirmation_is_not_overwritten() {
    let Some(dir) = repository() else {
        return;
    };
    dir.write("a.txt", "base\n");
    commit(&dir);
    dir.write("a.txt", "listed\n");
    git(&dir, &["add", "a.txt"]);
    dir.write("a.txt", "worktree\n");
    let mut ws = git_view_of(&dir);
    press(&mut ws, "s");

    dir.write("a.txt", "external\n");
    git(&dir, &["add", "a.txt"]);
    dir.write("a.txt", "worktree\n");
    press(&mut ws, "y");

    assert_eq!(staged_content(&dir, "a.txt"), "external\n");
    assert_eq!(
        ws.status_message(),
        Some("Failed to stage a.txt: the file changed since it was listed; press s again")
    );
    // 取得し直した一覧で確認し直すと、書き込める。
    press(&mut ws, "sy");
    assert_eq!(staged_content(&dir, "a.txt"), "worktree\n");
}

#[test]
fn a_write_is_refused_when_the_repository_changed_after_it_was_listed() {
    let Some(dir) = repository() else {
        return;
    };
    dir.write("a.txt", "base\n");
    commit(&dir);

    dir.write("a.txt", "listed\n");
    git(&dir, &["add", "a.txt"]);
    let mut ws = git_view_of(&dir);
    dir.write("a.txt", "external\n");
    git(&dir, &["add", "a.txt"]);
    press(&mut ws, "u");
    assert_eq!(staged_content(&dir, "a.txt"), "external\n");

    // 作業ツリーだけが変わると、確認していない部分ステージになる。
    let mut ws = git_view_of(&dir);
    dir.write("a.txt", "worktree\n");
    press(&mut ws, "u");
    assert_eq!(staged_content(&dir, "a.txt"), "external\n");
    assert_eq!(
        ws.status_message(),
        Some("Failed to unstage a.txt: the file changed since it was listed; press u again")
    );

    // 競合中のファイルを `git add` すると、解決済みになる。
    commit(&dir);
    git(&dir, &["checkout", "-q", "-b", "other", "HEAD~1"]);
    dir.write("a.txt", "theirs\n");
    commit(&dir);
    git(&dir, &["checkout", "-q", "-b", "ours", "HEAD~1"]);
    dir.write("a.txt", "ours\n");
    commit(&dir);
    dir.write("a.txt", "listed\n");
    let mut ws = git_view_of(&dir);
    git(&dir, &["checkout", "-q", "a.txt"]);
    assert!(!git_output(&dir, &["merge", "other"]).status.success());
    press(&mut ws, "s");
    assert_eq!(porcelain(&dir), "UU a.txt\n");
    assert_eq!(
        ws.status_message(),
        Some("Failed to stage a.txt: unresolved merge conflict")
    );
}

#[test]
fn staging_a_file_that_turned_into_a_directory_leaves_the_files_inside_untracked() {
    let Some(dir) = repository() else {
        return;
    };
    let config = dir.write("config", "a\n");
    commit(&dir);
    fs::remove_file(&config).unwrap();
    // 一覧を取得した後にディレクトリになった場合も、書き込まない。
    let mut listed_as_deleted = git_view_of(&dir);
    dir.write("config/local.txt", "secret\n");
    let mut listed_as_directory = git_view_of(&dir);

    press(&mut listed_as_deleted, "s");
    press(&mut listed_as_directory, "s");

    assert_eq!(git(&dir, &["ls-files"]), "config\n");
    assert_eq!(
        listed_as_deleted.status_message(),
        Some("Failed to stage config: other paths under it would also be written")
    );
    assert_eq!(
        listed_as_directory.status_message(),
        Some("Cannot stage config: other paths under it would also be written")
    );
}

#[test]
fn a_file_deleted_after_it_was_listed_is_not_staged_as_deleted() {
    let Some(dir) = repository() else {
        return;
    };
    let path = dir.write("a.txt", "base\n");
    commit(&dir);
    for (staged, confirmation) in [(None, ""), (Some("staged\n"), "y")] {
        if let Some(content) = staged {
            dir.write("a.txt", content);
            git(&dir, &["add", "a.txt"]);
        }
        dir.write("a.txt", "worktree\n");
        let listed = git(&dir, &["ls-files", "--stage"]);
        let mut ws = git_view_of(&dir);
        fs::remove_file(&path).unwrap();

        press(&mut ws, "s");
        press(&mut ws, confirmation);

        assert_eq!(git(&dir, &["ls-files", "--stage"]), listed, "{staged:?}");
        assert_eq!(
            ws.status_message(),
            Some("Failed to stage a.txt: the file changed since it was listed; press s again"),
            "{staged:?}"
        );
    }
}

#[test]
fn staging_inside_a_directory_keeps_the_file_of_the_same_name_in_the_index() {
    let Some(dir) = repository() else {
        return;
    };
    let config = dir.write("config", "a\n");
    commit(&dir);
    dir.write("config", "staged\n");
    git(&dir, &["add", "config"]);
    fs::remove_file(&config).unwrap();
    dir.write("config/local.txt", "local\n");
    let mut ws = git_view_of(&dir);

    press(&mut ws, "js");

    assert_eq!(staged_content(&dir, "config"), "staged\n");
    assert_eq!(
        ws.status_message(),
        Some("Cannot stage config/local.txt: its parent path is a file in the index")
    );

    // 削除をステージした後は書き込める。一覧を取得した後にインデックスへ戻った場合は書き込まない。
    git(&dir, &["rm", "-q", "--cached", "config"]);
    press(&mut ws, "r");
    git(&dir, &["reset", "-q", "--", "config"]);
    press(&mut ws, "s");
    assert_eq!(git(&dir, &["ls-files"]), "config\n");
    assert_eq!(
        ws.status_message(),
        Some("Failed to stage config/local.txt: its parent path is a file in the index")
    );

    git(&dir, &["rm", "-q", "--cached", "config"]);
    press(&mut ws, "rs");
    assert_eq!(git(&dir, &["ls-files"]), "config/local.txt\n");
}

#[test]
fn a_diff_does_not_include_the_files_of_a_directory_with_the_same_name() {
    let Some(dir) = repository() else {
        return;
    };
    // 接頭辞の設定があっても、ファイル見出しで選べる。
    git(&dir, &["config", "diff.noprefix", "true"]);
    let config = dir.write("設定", "old\n");
    commit(&dir);
    fs::remove_file(&config).unwrap();
    dir.write("設定/local.txt", "new\n");
    git(&dir, &["add", "-A"]);

    let diff = load_diff(
        &CommandEnv::inherit(),
        &dir.0,
        Path::new("設定"),
        &staged_kind(),
    )
    .unwrap();

    assert_eq!(lines(&diff, DiffRowKind::Removed), ["old"]);
    assert_eq!(lines(&diff, DiffRowKind::Added), Vec::<&str>::new());
}

#[test]
fn a_file_moved_into_a_directory_of_its_name_is_compared_as_listed_without_renames() {
    let Some(dir) = repository() else {
        return;
    };
    // 一覧は、削除と追加に分ける。
    git(&dir, &["config", "status.renames", "false"]);
    let config = dir.write("config", "a\n");
    commit(&dir);
    fs::remove_file(&config).unwrap();
    dir.write("config/local.txt", "a\n");
    git(&dir, &["add", "-A"]);
    let mut ws = git_view_of(&dir);
    let shown = |ws: &Workspace| {
        let view = ws.git_view().unwrap();
        let path = view.changes[view.selected.unwrap()].entry.path.clone();
        let diff = view.diff.unwrap().unwrap();
        let removed = lines(diff, DiffRowKind::Removed).join("\n");
        let added = lines(diff, DiffRowKind::Added).join("\n");
        (path, removed, added)
    };

    assert_eq!(
        shown(&ws),
        (PathBuf::from("config"), "a".to_string(), String::new())
    );

    press(&mut ws, "j");

    assert_eq!(
        shown(&ws),
        (
            PathBuf::from("config/local.txt"),
            String::new(),
            "a".to_string()
        )
    );
}

#[test]
fn a_staged_diff_has_no_targets_when_the_unstaged_diff_is_cut_off() {
    let Some(dir) = repository() else {
        return;
    };
    dir.write("a.txt", "a\n");
    commit(&dir);
    dir.write("a.txt", "b\n");
    git(&dir, &["add", "a.txt"]);
    dir.write("a.txt", &"c\n".repeat(1_000));
    let env = CommandEnv::inherit();
    // ステージ済みの差分は収まり、未ステージの差分だけが打ち切られる上限。
    let limited = Git {
        limit: 1024,
        ..Git::new(&env, "git")
    };

    let diff = limited
        .diff(&dir.0, Path::new("a.txt"), &staged_kind())
        .unwrap();

    assert_eq!(lines(&diff, DiffRowKind::Added), ["b"]);
    assert!(diff.rows().iter().all(|row| row.target_line.is_none()));
}

#[test]
fn nothing_is_written_when_the_changes_are_too_many_to_check() {
    let Some(dir) = repository() else {
        return;
    };
    dir.write("a.txt", "a\n");
    let env = CommandEnv::inherit();
    let listed = load_status(&env, &dir.0, None).unwrap().entries;
    let limited = Git {
        limit: 32,
        ..Git::new(&env, "git")
    };

    let written = limited.write_index(
        &dir.0,
        &GitIndexWrite {
            action: GitIndexAction::Stage,
            paths: vec![PathBuf::from("a.txt")],
            listed,
            discards_partial: false,
        },
    );

    assert_eq!(written, Err("Too many changes to list".to_string()));
    assert_eq!(porcelain(&dir), "?? a.txt\n");
}

#[test]
fn a_new_file_at_the_source_of_a_rename_is_staged_alone() {
    let Some(dir) = repository() else {
        return;
    };
    dir.write("old.txt", TEN_LINES);
    commit(&dir);
    git(&dir, &["mv", "old.txt", "new.txt"]);
    dir.write("old.txt", "another\n");
    let mut ws = git_view_of(&dir);

    press(&mut ws, "sy");

    assert_eq!(ws.status_message(), Some("Staged old.txt"));
    assert_eq!(staged_content(&dir, "old.txt"), "another\n");
    assert_eq!(staged_content(&dir, "new.txt"), TEN_LINES);
    assert_eq!(porcelain(&dir), "A  new.txt\nM  old.txt\n");
}

#[test]
fn a_submodule_is_staged_only_after_its_changes_are_committed() {
    let Some(dir) = repository() else {
        return;
    };
    let file = dir.write("sub/f.txt", "a\n");
    git(&dir, &["-C", "sub", "init", "-q"]);
    git(&dir, &["-C", "sub", "add", "f.txt"]);
    git(&dir, &["-C", "sub", "commit", "-q", "-m", "first"]);
    git(&dir, &["add", "sub"]);
    git(&dir, &["commit", "-q", "-m", "add sub"]);
    fs::write(&file, "b\n").unwrap();
    let mut ws = git_view_of(&dir);

    press(&mut ws, "s");

    assert_eq!(
        ws.status_message(),
        Some("Cannot stage sub: only uncommitted changes inside the submodule")
    );

    git(&dir, &["-C", "sub", "commit", "-q", "-am", "second"]);
    press(&mut ws, "rs");

    assert_eq!(ws.status_message(), Some("Staged sub"));
    assert_eq!(porcelain(&dir), "M  sub\n");
}

#[test]
fn enter_in_a_staged_diff_moves_to_the_same_line_of_the_worktree() {
    let Some(dir) = repository() else {
        return;
    };
    dir.write("a.txt", TEN_LINES);
    commit(&dir);
    let staged = TEN_LINES.replace("5\n", "five\n");
    dir.write("a.txt", &staged);
    git(&dir, &["add", "a.txt"]);
    let cursor_line_after_enter = |worktree: &str| {
        dir.write("a.txt", worktree);
        let mut ws = git_view_of(&dir);
        // ステージ済みの行を選び、差分の `+five` の行から本文を開く。
        press(&mut ws, "jljjjjj\n");
        let head = ws.view().selection().head;
        ws.document().buffer().byte_to_point(head).line
    };

    assert_eq!(cursor_line_after_enter(&format!("x\ny\nz\n{staged}")), 8);
    // 対応する行を削除した場合は、その位置にある行へ移る。
    let removed = format!("x\n{}", staged.replace("five\n", ""));
    assert_eq!(cursor_line_after_enter(&removed), 6);
}
