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
