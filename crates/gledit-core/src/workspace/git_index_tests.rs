//! Gitビューの `s` / `u` のステージングとアンステージ、区分を分けた変更一覧（ADR-0048）の振る舞い。

use std::fs;
use std::path::PathBuf;

use super::editing_tests::{TempDir, type_keys};
use super::git_tests::porcelain;
use super::lifecycle_tests::{edit, status};
use super::{GitViewState, PaneFocus, Workspace};
use crate::{
    DocumentDiff, FileDiff, GitDiffKind, GitIndexAction, GitIndexWrite, GitSection, GitStatus,
    RequestId, WorkspaceEffect, WorkspaceEvent, parse_git_status, parse_unified_diff,
};

/// `git` の代わりに、`output`（`git status --porcelain=v2 -z` の出力）の状態を返す
/// リポジトリ。
struct Repo {
    dir: TempDir,
    output: Vec<u8>,
}

/// 要求された外部処理のうち、テストが確かめるもの。
#[derive(Default)]
struct Requested {
    writes: Vec<(RequestId, GitIndexWrite)>,
    diffs: Vec<(PathBuf, GitDiffKind)>,
}

impl Repo {
    /// `short` は [`porcelain`] の省略表記。
    fn new(short: &str) -> Self {
        let dir = TempDir::new();
        dir.file("a.txt", "a\n");
        dir.file("b.txt", "b\n");
        Self {
            dir,
            output: porcelain("main", short),
        }
    }

    /// 省略表記で表せない状態を、porcelain v2の記録で返すリポジトリ。
    fn with_records(records: &[&str]) -> Self {
        let mut repo = Self::new("");
        repo.output = records
            .iter()
            .flat_map(|record| format!("{record}\0").into_bytes())
            .collect();
        repo
    }

    fn root(&self) -> PathBuf {
        fs::canonicalize(&self.dir.0).unwrap()
    }

    fn workspace(&self) -> Workspace {
        Workspace::new_in_directory(&self.dir.0)
    }

    fn opened(&self) -> Workspace {
        let mut ws = self.workspace();
        self.keys(&mut ws, " g");
        ws
    }

    fn status_event(&self, request: RequestId) -> WorkspaceEvent {
        WorkspaceEvent::GitStatusLoaded {
            request,
            result: Ok(GitStatus {
                contains_workspace_root: true,
                ..parse_git_status(self.root(), &self.output)
            }),
        }
    }

    /// インデックスの書き込み以外の要求がなくなるまで処理する。
    fn settle(&self, ws: &mut Workspace) -> Requested {
        let mut requested = Requested::default();
        loop {
            let effects = ws.take_effects();
            if effects.is_empty() {
                return requested;
            }
            for effect in effects {
                let event = match effect {
                    WorkspaceEffect::LoadGitStatus { request, .. } => {
                        Some(self.status_event(request))
                    }
                    WorkspaceEffect::LoadGitDiff {
                        request,
                        path,
                        kind,
                        ..
                    } => {
                        requested.diffs.push((path, kind));
                        Some(WorkspaceEvent::GitDiffLoaded {
                            request,
                            result: Ok(FileDiff::Empty),
                        })
                    }
                    WorkspaceEffect::LoadDocumentDiff {
                        request,
                        document,
                        path,
                        ..
                    } => Some(WorkspaceEvent::DocumentDiffLoaded {
                        request,
                        document,
                        path,
                        result: Ok(DocumentDiff::default()),
                        head: None,
                    }),
                    WorkspaceEffect::WriteGitIndex { request, write, .. } => {
                        requested.writes.push((request, write));
                        None
                    }
                    effect => effect.run(),
                };
                if let Some(event) = event {
                    ws.handle_event(event);
                }
            }
        }
    }

    fn keys(&self, ws: &mut Workspace, keys: &str) -> Requested {
        type_keys(ws, keys);
        self.settle(ws)
    }

    /// `keys` で要求した1件の書き込み。
    fn write(&self, ws: &mut Workspace, keys: &str) -> (RequestId, GitIndexWrite) {
        let mut writes = self.keys(ws, keys).writes;
        assert_eq!(writes.len(), 1, "{keys:?}: {:?}", ws.status_message());
        writes.remove(0)
    }
}

fn view(ws: &Workspace) -> GitViewState<'_> {
    ws.git_view().expect("the git view is open")
}

fn rows(ws: &Workspace) -> Vec<(GitSection, String)> {
    view(ws)
        .changes
        .iter()
        .map(|change| (change.section, change.entry.path.display().to_string()))
        .collect()
}

fn selected(ws: &Workspace) -> (GitSection, String) {
    let index = view(ws).selected.expect("a change is selected");
    rows(ws).swap_remove(index)
}

/// 確認中の内容を、向き、部分ステージ、未保存の順で返す。
fn confirmation(ws: &Workspace) -> Option<(GitIndexAction, bool, bool)> {
    let shown = view(ws).confirmation?;
    Some((shown.action, shown.partial, shown.unsaved))
}

fn written(result: Result<(), String>, request: RequestId) -> WorkspaceEvent {
    WorkspaceEvent::GitIndexWritten { request, result }
}

fn paths(names: &[&str]) -> Vec<PathBuf> {
    names.iter().map(PathBuf::from).collect()
}

#[test]
fn unstaged_and_staged_changes_are_listed_apart_and_compared_by_section() {
    use GitSection::{Staged, Unstaged};

    let repo = Repo::new("MM a.txt\0A  c.txt\0D  d.txt\0?? b.txt\0?? d.txt\0");
    let mut ws = repo.workspace();
    let mut diffs = repo.keys(&mut ws, " g").diffs;
    for _ in 0..5 {
        diffs.extend(repo.keys(&mut ws, "j").diffs);
    }

    assert_eq!(
        rows(&ws),
        [
            (Unstaged, "a.txt".to_string()),
            (Unstaged, "b.txt".to_string()),
            (Unstaged, "d.txt".to_string()),
            (Staged, "a.txt".to_string()),
            (Staged, "c.txt".to_string()),
            (Staged, "d.txt".to_string()),
        ]
    );
    let unstaged = GitDiffKind::Unstaged { orig_path: None };
    let staged = GitDiffKind::Staged { orig_path: None };
    let expected: Vec<(PathBuf, GitDiffKind)> = [
        ("a.txt", unstaged),
        ("b.txt", GitDiffKind::Untracked),
        ("d.txt", GitDiffKind::Untracked),
        ("a.txt", staged.clone()),
        ("c.txt", staged.clone()),
        ("d.txt", staged),
    ]
    .into_iter()
    .map(|(path, kind)| (PathBuf::from(path), kind))
    .collect();
    assert_eq!(diffs, expected);
}

#[test]
fn an_unresolved_conflict_is_neither_staged_nor_unstaged() {
    for code in ["UU", "AA", "DD", "AU", "UA", "DU", "UD"] {
        let repo = Repo::new(&format!("{code} a.txt\0"));
        let mut ws = repo.opened();

        for (key, verb) in [("s", "stage"), ("u", "unstage")] {
            let requested = repo.keys(&mut ws, key);

            assert!(requested.writes.is_empty(), "{code}");
            assert_eq!(confirmation(&ws), None, "{code}");
            let expected = format!("Cannot {verb} a.txt: unresolved merge conflict");
            assert_eq!(status(&ws), expected, "{code}");
        }
    }
}

#[test]
fn a_side_without_changes_is_explained_instead_of_written() {
    let repo = Repo::new(" M b.txt\0M  a.txt\0");
    let mut ws = repo.opened();

    assert!(repo.keys(&mut ws, "u").writes.is_empty());
    assert_eq!(status(&ws), "Nothing to unstage: b.txt");
    assert!(repo.keys(&mut ws, "js").writes.is_empty());
    assert_eq!(status(&ws), "Nothing to stage: a.txt");
}

#[test]
fn a_partially_staged_file_is_written_only_after_y() {
    let repo = Repo::new("MM a.txt\0");
    let mut ws = repo.opened();

    for cancel in ["n", "\x1b", "q"] {
        assert!(repo.keys(&mut ws, "s").writes.is_empty());
        assert_eq!(
            confirmation(&ws),
            Some((GitIndexAction::Stage, true, false))
        );

        assert!(repo.keys(&mut ws, cancel).writes.is_empty(), "{cancel:?}");

        assert_eq!(confirmation(&ws), None, "{cancel:?}");
        assert_eq!(ws.active_focus(), super::Focus::Pane(PaneFocus::GitChanges));
    }

    let (_, write) = repo.write(&mut ws, "uy");
    assert_eq!(
        (write.action, write.paths, write.discards_partial),
        (GitIndexAction::Unstage, paths(&["a.txt"]), true)
    );
}

#[test]
fn unsaved_changes_in_an_open_document_are_confirmed_before_writing() {
    let repo = Repo::new(" M a.txt\0 M b.txt\0");
    let mut ws = repo.workspace();
    edit(&mut ws, &repo.dir.0.join("a.txt"));
    repo.keys(&mut ws, "x g");

    assert!(repo.keys(&mut ws, "s").writes.is_empty());
    assert_eq!(
        confirmation(&ws),
        Some((GitIndexAction::Stage, false, true))
    );
    let (request, write) = repo.write(&mut ws, "y");
    assert!(!write.discards_partial);

    // 未保存の変更がない文書は、確認せずに書き込む。
    ws.handle_event(written(Ok(()), request));
    repo.settle(&mut ws);
    let (_, write) = repo.write(&mut ws, "js");
    assert_eq!(write.paths, paths(&["b.txt"]));
}

#[test]
fn unsaved_changes_are_confirmed_for_a_decomposed_name_even_after_deletion() {
    // macOSで分解された名前のファイルを開くと、文書のパスは分解されたまま、`git` の出力は合成される。
    let (composed, decomposed) = ("\u{304c}.txt", "\u{304b}\u{3099}.txt");
    for (code, deleted) in [(" M", false), (" D", true)] {
        let repo = Repo::new(&format!("{code} {composed}\0"));
        let path = repo.dir.file(decomposed, "a\n");
        let mut ws = repo.workspace();
        ws.open_path(&path, None, None);
        repo.settle(&mut ws);
        repo.keys(&mut ws, "x");
        if deleted {
            fs::remove_file(&path).unwrap();
        }
        repo.keys(&mut ws, " g");

        assert!(repo.keys(&mut ws, "s").writes.is_empty(), "{code}");
        assert_eq!(
            confirmation(&ws),
            Some((GitIndexAction::Stage, false, true)),
            "{code}"
        );
    }
}

#[cfg(unix)]
#[test]
fn unsaved_changes_are_confirmed_for_a_decomposed_name_under_a_non_utf8_parent() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let root = PathBuf::from(OsStr::from_bytes(b"/non-utf8-\xff-repo"));
    let decomposed = root.join("\u{304b}\u{3099}.txt");
    let composed = "\u{304c}.txt";
    let mut ws = Workspace::new();
    ws.open_path(&decomposed, None, None);
    let load_request = ws
        .take_effects()
        .into_iter()
        .find_map(|effect| match effect {
            WorkspaceEffect::LoadFile { request, .. } => Some(request),
            _ => None,
        })
        .expect("a file load request");
    let meta = crate::FileMeta {
        path: decomposed.clone(),
        canonical_path: decomposed,
        format: crate::FileFormat::default(),
        fingerprint: crate::FileFingerprint::from_bytes(b"a\n", None),
        existed_on_disk: true,
    };
    ws.handle_event(WorkspaceEvent::FileLoaded {
        request: load_request,
        canonical_path: meta.canonical_path.clone(),
        result: Ok(("a".to_string(), meta)),
    });
    let _ = ws.take_effects();

    type_keys(&mut ws, "x g");
    let status_request = ws
        .take_effects()
        .into_iter()
        .find_map(|effect| match effect {
            WorkspaceEffect::LoadGitStatus { request, .. } => Some(request),
            _ => None,
        })
        .expect("a git status request");
    let status = parse_git_status(root, &porcelain("main", &format!(" D {composed}\0")));
    ws.handle_event(WorkspaceEvent::GitStatusLoaded {
        request: status_request,
        result: Ok(status),
    });
    let _ = ws.take_effects();

    type_keys(&mut ws, "s");
    let writes: Vec<_> = ws
        .take_effects()
        .into_iter()
        .filter(|effect| matches!(effect, WorkspaceEffect::WriteGitIndex { .. }))
        .collect();
    assert!(writes.is_empty());
    assert_eq!(
        confirmation(&ws),
        Some((GitIndexAction::Stage, false, true))
    );
}

#[test]
fn the_list_being_reloaded_is_not_written_from() {
    let repo = Repo::new("MM a.txt\0 M b.txt\0");
    let mut ws = repo.opened();

    type_keys(&mut ws, "r");
    for keys in ["s", "u", "js"] {
        type_keys(&mut ws, keys);
        assert_eq!(status(&ws), "Git status is loading", "{keys:?}");
        assert_eq!(confirmation(&ws), None, "{keys:?}");
    }
    assert!(repo.settle(&mut ws).writes.is_empty());

    // 確認した後に取得し直しを始めた場合も、確定しない。
    repo.keys(&mut ws, "kks");
    ws.load_startup_git_status();
    type_keys(&mut ws, "y");
    assert_eq!(status(&ws), "Git status is loading");
    assert!(repo.settle(&mut ws).writes.is_empty());
}

#[test]
fn a_reload_of_the_list_cancels_the_confirmation() {
    let repo = Repo::new("MM a.txt\0");
    let mut ws = repo.opened();
    repo.keys(&mut ws, "s");

    ws.load_startup_git_status();
    repo.settle(&mut ws);

    assert_eq!(confirmation(&ws), None);
    assert_eq!(status(&ws), "Git status was reloaded; press s again");
    assert!(repo.keys(&mut ws, "y").writes.is_empty());
}

#[test]
fn moving_the_input_or_saving_the_document_cancels_the_confirmation() {
    type Interruption = (&'static str, fn(&mut Workspace));
    let interruptions: [Interruption; 3] = [
        ("focus lost", |ws| ws.on_focus_lost()),
        ("file picker", |ws| {
            ws.open_file_picker();
            type_keys(ws, "\x1b");
        }),
        ("save", |ws| ws.save(false)),
    ];
    for (name, interrupt) in interruptions {
        let repo = Repo::new(" M a.txt\0");
        let mut ws = repo.workspace();
        edit(&mut ws, &repo.dir.0.join("a.txt"));
        repo.keys(&mut ws, "x g");
        repo.keys(&mut ws, "s");
        assert!(confirmation(&ws).is_some(), "{name}");

        interrupt(&mut ws);
        // 保存の完了は返さず、開始した時点で取り消されることを確かめる。
        ws.take_effects();

        assert_eq!(confirmation(&ws), None, "{name}");
        assert!(repo.keys(&mut ws, "y").writes.is_empty(), "{name}");
    }
}

#[test]
fn a_file_that_turned_into_a_directory_is_not_written() {
    let repo = Repo::new(" D a.txt\0?? a.txt/local.txt\0");
    let mut ws = repo.opened();

    assert!(repo.keys(&mut ws, "s").writes.is_empty());

    assert_eq!(
        status(&ws),
        "Cannot stage a.txt: other paths under it would also be written"
    );
}

#[test]
fn a_staged_removal_under_a_file_does_not_block_staging_it() {
    let hash = "1".repeat(40);
    // `a.txt/local.txt` から `a.txt` への移動は、`status.renames` の設定で出力が分かれる。
    let renamed = format!("2 RM N... 100644 100644 100644 {hash} {hash} R100 a.txt");
    for repo in [
        Repo::with_records(&[&renamed, "a.txt/local.txt"]),
        Repo::new("AM a.txt\0D  a.txt/local.txt\0"),
    ] {
        let mut ws = repo.opened();

        let (_, write) = repo.write(&mut ws, "sy");

        assert_eq!(write.paths, paths(&["a.txt"]));
    }
}

#[test]
fn a_write_that_would_remove_a_file_at_a_parent_path_is_refused() {
    for (records, key, verb) in [
        (" D a.txt\0?? a.txt/local.txt\0", "js", "stage"),
        ("MD a.txt\0?? a.txt/local.txt\0", "js", "stage"),
        ("A  a.txt\0D  a.txt/local.txt\0", "ju", "unstage"),
    ] {
        let repo = Repo::new(records);
        let mut ws = repo.opened();

        assert!(repo.keys(&mut ws, key).writes.is_empty(), "{records:?}");

        assert_eq!(
            status(&ws),
            format!("Cannot {verb} a.txt/local.txt: its parent path is a file in the index"),
            "{records:?}"
        );
    }

    // 祖先の削除をステージ済みなら、インデックスから失うものはない。
    let repo = Repo::new("D  a.txt\0?? a.txt/local.txt\0");
    let mut ws = repo.opened();
    let (_, write) = repo.write(&mut ws, "s");
    assert_eq!(write.paths, paths(&["a.txt/local.txt"]));
}

#[test]
fn a_row_whose_line_is_unknown_opens_the_file_without_jumping() {
    let repo = Repo::new("M  a.txt\0");
    let mut ws = repo.workspace();
    type_keys(&mut ws, " g");
    loop {
        let effects = ws.take_effects();
        if effects.is_empty() {
            break;
        }
        for effect in effects {
            let event = match effect {
                WorkspaceEffect::LoadGitStatus { request, .. } => Some(repo.status_event(request)),
                WorkspaceEffect::LoadGitDiff { request, .. } => {
                    let mut diff = parse_unified_diff(b"@@ -0,0 +1 @@\n+a\n", 10);
                    diff.follow_worktree(None);
                    Some(WorkspaceEvent::GitDiffLoaded {
                        request,
                        result: Ok(diff),
                    })
                }
                effect => effect.run(),
            };
            if let Some(event) = event {
                ws.handle_event(event);
            }
        }
    }

    repo.keys(&mut ws, "lj\n");

    assert!(ws.git_view().is_none());
    assert_eq!(
        status(&ws),
        "Unstaged diff is too large; did not jump to the line"
    );
}

#[test]
fn a_new_file_at_the_source_of_a_rename_is_staged_alone_after_confirmation() {
    let repo = Repo::new("R  b.txt\0a.txt\0?? a.txt\0");
    let mut ws = repo.opened();
    assert_eq!(selected(&ws), (GitSection::Unstaged, "a.txt".to_string()));

    assert!(repo.keys(&mut ws, "u").writes.is_empty());
    assert_eq!(status(&ws), "Nothing to unstage: a.txt");
    assert!(repo.keys(&mut ws, "s").writes.is_empty());
    assert_eq!(
        confirmation(&ws),
        Some((GitIndexAction::Stage, true, false))
    );
    let (_, write) = repo.write(&mut ws, "y");

    assert_eq!(write.paths, paths(&["a.txt"]));
}

#[test]
fn a_submodule_with_only_uncommitted_changes_is_not_staged() {
    let record =
        |state: &str| format!("1 .M {state} 160000 160000 160000 1111111 1111111 vendor/lib");
    for state in ["S.M.", "S..U", "S.MU"] {
        let repo = Repo::with_records(&[&record(state)]);
        let mut ws = repo.opened();

        assert!(repo.keys(&mut ws, "s").writes.is_empty(), "{state}");

        assert_eq!(
            status(&ws),
            "Cannot stage vendor/lib: only uncommitted changes inside the submodule",
            "{state}"
        );
    }

    let repo = Repo::with_records(&[&record("SCM.")]);
    let mut ws = repo.opened();
    let (_, write) = repo.write(&mut ws, "s");
    assert_eq!(write.paths, paths(&["vendor/lib"]));
}

#[test]
fn only_one_index_write_runs_in_a_repository_at_a_time() {
    let repo = Repo::new("?? a.txt\0?? b.txt\0");
    let mut ws = repo.opened();
    let (request, _) = repo.write(&mut ws, "s");
    assert!(view(&ws).updating);

    for keys in ["s", "js", "u"] {
        assert!(repo.keys(&mut ws, keys).writes.is_empty(), "{keys:?}");
        assert_eq!(status(&ws), "Git index update in progress", "{keys:?}");
    }

    ws.handle_event(written(Ok(()), request));
    repo.settle(&mut ws);
    assert!(!view(&ws).updating);
    let (_, write) = repo.write(&mut ws, "s");
    assert_eq!(write.paths, paths(&["b.txt"]));
}

#[test]
fn a_finished_write_reloads_the_list_the_diff_every_gutter_and_the_tree() {
    let mut repo = Repo::new("?? a.txt\0");
    let mut ws = repo.workspace();
    edit(&mut ws, &repo.dir.0.join("b.txt"));
    edit(&mut ws, &repo.dir.0.join("a.txt"));
    repo.keys(&mut ws, " e g");
    let (request, write) = repo.write(&mut ws, "s");
    assert_eq!(
        (write.action, write.paths),
        (GitIndexAction::Stage, paths(&["a.txt"]))
    );

    repo.output = porcelain("main", "A  a.txt\0");
    ws.handle_event(written(Ok(()), request));

    assert_eq!(status(&ws), "Staged a.txt");
    let effects = ws.take_effects();
    let mut gutters: Vec<PathBuf> = effects
        .iter()
        .filter_map(|effect| match effect {
            WorkspaceEffect::LoadDocumentDiff { path, .. } => Some(path.clone()),
            _ => None,
        })
        .collect();
    gutters.sort();
    assert_eq!(
        gutters,
        [repo.root().join("a.txt"), repo.root().join("b.txt")]
    );
    let reload = effects
        .iter()
        .find_map(|effect| match effect {
            WorkspaceEffect::LoadGitStatus { request, .. } => Some(*request),
            _ => None,
        })
        .expect("the status is reloaded");
    ws.handle_event(repo.status_event(reload));
    // 選択中のファイルは、移った区分でも選び続ける。
    assert_eq!(selected(&ws), (GitSection::Staged, "a.txt".to_string()));
    assert_eq!(
        repo.settle(&mut ws).diffs,
        [(
            PathBuf::from("a.txt"),
            GitDiffKind::Staged { orig_path: None }
        )]
    );
    // サイドバーはGitビューを閉じると表示する。
    repo.keys(&mut ws, "q");
    let labels: Vec<String> = ws
        .file_tree()
        .expect("the sidebar is shown")
        .rows
        .iter()
        .map(|row| row.label().into_owned())
        .collect();
    assert_eq!(labels, ["a.txt A", "b.txt"]);
}

#[test]
fn a_failed_write_is_reported_and_the_state_is_still_reloaded() {
    let repo = Repo::new("?? a.txt\0");
    let mut ws = repo.opened();
    let (request, _) = repo.write(&mut ws, "s");

    ws.handle_event(written(Err("git: index.lock exists".to_string()), request));

    assert_eq!(status(&ws), "Failed to stage a.txt: git: index.lock exists");
    assert!(
        ws.take_effects()
            .iter()
            .any(|effect| matches!(effect, WorkspaceEffect::LoadGitStatus { .. }))
    );
}

#[test]
fn unstaging_a_rename_restores_the_source_as_well() {
    let repo = Repo::new("R  b.txt\0a.txt\0");
    let mut ws = repo.opened();

    let (_, write) = repo.write(&mut ws, "u");

    assert_eq!(write.paths, paths(&["b.txt", "a.txt"]));
}

#[test]
fn the_diff_view_does_not_write_the_index() {
    let repo = Repo::new("MM a.txt\0");
    let mut ws = repo.opened();

    assert!(repo.keys(&mut ws, "lsu").writes.is_empty());

    assert_eq!(confirmation(&ws), None);
}
