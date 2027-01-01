//! ファイルツリーのGit状態表示と、フォーカス復帰時の読み直し（ADR-0033）の振る舞い。

use std::fs;
use std::path::{Path, PathBuf};

use super::Workspace;
use super::editing_tests::{TempDir, press, run_effects, type_keys};
use super::git_tests::porcelain;
use super::lifecycle_tests::{deliver, perform, status};
use super::picker_tests::{project, write};
use crate::{FileTreeRowKind, GitStatus, WorkspaceEffect, WorkspaceEvent, parse_git_status};

/// `repository` で `changes`（`XY パス` のNUL区切り）がある場合の `git status` の結果。
fn changed(repository: &Path, changes: &str) -> Result<GitStatus, String> {
    Ok(GitStatus {
        contains_workspace_root: true,
        ..parse_git_status(
            fs::canonicalize(repository).unwrap(),
            &porcelain("main", changes),
        )
    })
}

/// UIの代わりに要求がなくなるまで処理し、`git status` には `report` を返す。
fn settle_with(ws: &mut Workspace, report: &Result<GitStatus, String>) {
    loop {
        let effects = ws.take_effects();
        if effects.is_empty() {
            break;
        }
        for effect in effects {
            let event = match effect {
                WorkspaceEffect::LoadGitStatus { request, .. } => {
                    Some(WorkspaceEvent::GitStatusLoaded {
                        request,
                        result: report.clone(),
                    })
                }
                effect => effect.run(),
            };
            if let Some(event) = event {
                ws.handle_event(event);
            }
        }
    }
}

/// ウィンドウへ戻り、`repository` の `changes` を反映する。
fn refocus(ws: &mut Workspace, repository: &Path, changes: &str) {
    ws.check_external_changes();
    settle_with(ws, &changed(repository, changes));
}

fn tree_in(dir: &TempDir) -> Workspace {
    let mut ws = Workspace::new_in_directory(&dir.0);
    press(&mut ws, " e");
    ws
}

/// サイドバーの行。ディレクトリは展開の状態を `▾` / `▸` で示し、段ごとに2字下げる。
fn rows(ws: &Workspace) -> Vec<String> {
    let view = ws.file_tree().expect("the sidebar is shown");
    view.rows
        .iter()
        .map(|row| {
            let indent = "  ".repeat(row.depth);
            let marker = match row.kind {
                FileTreeRowKind::File => "",
                FileTreeRowKind::Directory { expanded: true } => "▾ ",
                FileTreeRowKind::Directory { expanded: false } => "▸ ",
            };
            format!("{indent}{marker}{}", row.label())
        })
        .collect()
}

fn selected(ws: &Workspace) -> String {
    ws.file_tree()
        .expect("the sidebar is shown")
        .selected_path
        .unwrap_or_default()
}

fn select(ws: &mut Workspace, label: &str) {
    press(ws, "gg");
    let count = ws.file_tree().expect("the sidebar is shown").rows.len();
    for _ in 0..count {
        if selected(ws) == label {
            return;
        }
        press(ws, "j");
    }
    panic!("no row {label:?} in {:?}", rows(ws));
}

/// 要求されたディレクトリの読み込みの対象を、`dir` からの相対パスで返す。
fn requested_directories(ws: &mut Workspace, dir: &TempDir) -> Vec<PathBuf> {
    ws.take_effects()
        .into_iter()
        .filter_map(|effect| match effect {
            WorkspaceEffect::ReadDirectory { path, .. } => {
                Some(path.strip_prefix(&dir.0).unwrap().to_path_buf())
            }
            _ => None,
        })
        .collect()
}

#[test]
fn files_show_their_change_and_collapsed_directories_gather_the_strongest_one() {
    let dir = project(&[
        "added.txt",
        "clean.txt",
        "conflict.txt",
        "modified.txt",
        "removed.txt",
        "untracked.txt",
        "clean/file",
        "conflicted/both",
        "conflicted/edited",
        "deleted/kept",
        "fresh/new",
        "staged/new",
        "tracked/edited",
        "tracked/new",
    ]);
    let mut ws = tree_in(&dir);

    // `removed.txt` は、インデックスからの削除と未追跡の両方を持つ。
    refocus(
        &mut ws,
        &dir.0,
        "A  added.txt\0UU conflict.txt\0 M modified.txt\0D  removed.txt\0?? removed.txt\0\
         ?? untracked.txt\0AA conflicted/both\0 M conflicted/edited\0 D deleted/gone\0\
         ?? fresh/new\0A  staged/new\0 M tracked/edited\0?? tracked/new\0",
    );

    assert_eq!(
        rows(&ws),
        [
            "▸ clean",
            "▸ conflicted U",
            "▸ deleted M",
            "▸ fresh ?",
            "▸ staged M",
            "▸ tracked M",
            "added.txt A",
            "clean.txt",
            "conflict.txt U",
            "modified.txt M",
            "removed.txt D",
            "untracked.txt ?",
        ]
    );

    for directory in ["conflicted/", "staged/", "tracked/"] {
        select(&mut ws, directory);
        press(&mut ws, "\n");
    }
    assert_eq!(
        rows(&ws)[1..10],
        [
            "▾ conflicted U",
            "  both U",
            "  edited M",
            "▸ deleted M",
            "▸ fresh ?",
            "▾ staged M",
            "  new A",
            "▾ tracked M",
            "  edited M",
        ]
    );
}

#[test]
fn a_joined_row_gathers_the_changes_below_every_directory_in_it() {
    let dir = project(&["pkg/core/src/lib.rs"]);
    let mut ws = tree_in(&dir);
    press(&mut ws, "\n");

    // 途中のディレクトリから削除したファイルは、一覧に現れない。
    for gone in ["pkg/gone.rs", "pkg/core/gone.rs", "pkg/core/src/gone.rs"] {
        refocus(&mut ws, &dir.0, &format!(" D {gone}\0"));
        assert_eq!(rows(&ws), ["▾ pkg/core/src M", "  lib.rs"], "{gone}");
    }
}

#[test]
fn a_rename_marks_the_directory_it_left_and_the_new_file() {
    let dir = project(&["new/b.rs", "new/keep", "old/keep", "old/other"]);
    let mut ws = tree_in(&dir);
    select(&mut ws, "new/");
    press(&mut ws, "\n");

    refocus(&mut ws, &dir.0, "R  new/b.rs\0old/a.rs\0");

    assert_eq!(rows(&ws), ["▾ new M", "  b.rs A", "  keep", "▸ old M"]);
}

#[test]
fn marks_are_dropped_for_another_repository_and_for_a_failed_status() {
    let dir = project(&["a"]);
    let mut ws = tree_in(&dir);
    let marked = changed(&dir.0, " M a\0");
    let elsewhere = marked.clone().map(|status| GitStatus {
        contains_workspace_root: false,
        ..status
    });

    for report in [elsewhere, Err("Not a git repository".to_string())] {
        refocus(&mut ws, &dir.0, " M a\0");
        assert_eq!(rows(&ws), ["a M"]);

        ws.check_external_changes();
        settle_with(&mut ws, &report);

        assert_eq!(rows(&ws), ["a"], "{report:?}");
    }
}

#[test]
fn a_status_loaded_before_the_sidebar_opens_is_shown() {
    let dir = project(&["a"]);
    let mut ws = Workspace::new_in_directory(&dir.0);
    ws.load_startup_git_status();
    settle_with(&mut ws, &changed(&dir.0, " M a\0"));

    press(&mut ws, " e");

    assert_eq!(rows(&ws), ["a M"]);
}

#[test]
fn marks_of_the_previous_directory_do_not_stay_after_switching() {
    let parent = TempDir::new();
    let repository = parent.0.join("repository");
    fs::create_dir_all(repository.join(".git")).unwrap();
    fs::write(repository.join("a"), "").unwrap();
    let mut ws = Workspace::new_in_directory(&repository);
    press(&mut ws, " e");
    refocus(&mut ws, &repository, " M a\0");
    assert_eq!(rows(&ws), ["a M"]);

    let effects = ws.switch_working_directory(parent.0.clone());
    // 切り替え先の状態が届く前に、一覧だけを読み込む。
    deliver(&mut ws, perform(effects));
    press(&mut ws, "\n");

    assert_eq!(rows(&ws), ["▾ repository", "  a"]);
}

#[cfg(unix)]
#[test]
fn changes_match_through_links_to_the_workspace_and_inside_it() {
    let dir = project(&["sub/file"]);
    std::os::unix::fs::symlink("sub", dir.0.join("alias")).unwrap();
    let links = TempDir::new();
    let workspace = links.0.join("workspace");
    std::os::unix::fs::symlink(&dir.0, &workspace).unwrap();
    let mut ws = Workspace::new_in_directory(&workspace);
    press(&mut ws, " e");

    refocus(&mut ws, &dir.0, "?? alias\0 M sub/file\0");
    assert_eq!(rows(&ws), ["▸ alias ?", "▸ sub M"]);

    press(&mut ws, "\n");
    assert_eq!(rows(&ws), ["▾ alias ?", "  file M", "▸ sub M"]);
}

#[test]
fn the_mark_is_within_reach_of_horizontal_scrolling() {
    let name = "a-file-name-that-does-not-fit-in-the-sidebar.txt";
    let dir = project(&[name]);
    let mut ws = tree_in(&dir);
    ws.set_file_tree_viewport(10, 8.0);
    let scrolled_to_the_end = |ws: &mut Workspace| {
        ws.scroll_file_tree_by(0, 10_000.0);
        ws.file_tree().unwrap().scroll_left
    };
    let without_mark = scrolled_to_the_end(&mut ws);

    refocus(&mut ws, &dir.0, &format!(" M {name}\0"));
    let with_mark = scrolled_to_the_end(&mut ws);
    assert_eq!(with_mark - without_mark, 2.0 * 8.0);

    // 印が消えたら、右端を超えた位置は戻す。
    refocus(&mut ws, &dir.0, "");
    assert_eq!(ws.file_tree().unwrap().scroll_left, without_mark);
}

#[test]
fn regaining_focus_rereads_the_listing_and_keeps_expansion_and_selection() {
    let dir = project(&["d/a", "d/b", "z"]);
    let mut ws = tree_in(&dir);
    press(&mut ws, "\n");
    select(&mut ws, "d/b");

    fs::remove_file(dir.0.join("d/a")).unwrap();
    write(&dir, "d/c", "");
    refocus(&mut ws, &dir.0, " D d/a\0?? d/c\0");

    assert_eq!(rows(&ws), ["▾ d M", "  b", "  c ?", "z"]);
    assert_eq!(selected(&ws), "d/b");

    // 選択中のファイルがなくなった場合は、同じ位置の行を選ぶ。
    fs::remove_file(dir.0.join("d/b")).unwrap();
    refocus(&mut ws, &dir.0, "");

    assert_eq!(rows(&ws), ["▾ d", "  c", "z"]);
    assert_eq!(selected(&ws), "d/c");
}

#[test]
fn regaining_focus_reads_only_loaded_directories_of_an_open_sidebar() {
    let dir = project(&["a/x", "b/y"]);
    let mut ws = Workspace::new_in_directory(&dir.0);
    ws.check_external_changes();
    assert!(requested_directories(&mut ws, &dir).is_empty());

    press(&mut ws, " e\n");
    ws.check_external_changes();
    assert_eq!(
        requested_directories(&mut ws, &dir),
        [PathBuf::new(), PathBuf::from("a")]
    );

    press(&mut ws, "q");
    ws.check_external_changes();
    assert!(requested_directories(&mut ws, &dir).is_empty());
}

#[test]
fn the_delete_confirmation_and_name_inputs_postpone_the_reread() {
    let dir = project(&["a"]);
    let mut ws = tree_in(&dir);

    for (start, cancel) in [("d", "n"), ("a", "\x1b"), ("R", "\x1b")] {
        type_keys(&mut ws, start);
        ws.check_external_changes();
        assert!(requested_directories(&mut ws, &dir).is_empty(), "{start:?}");
        press(&mut ws, cancel);
    }

    ws.check_external_changes();
    assert_eq!(requested_directories(&mut ws, &dir), [PathBuf::new()]);
}

#[test]
fn a_directory_removed_elsewhere_disappears_without_an_error() {
    let dir = project(&["d/x", "z"]);
    let mut ws = tree_in(&dir);
    press(&mut ws, "\n");
    fs::remove_dir_all(dir.0.join("d")).unwrap();

    ws.check_external_changes();
    let mut results = perform(ws.take_effects());
    // 削除したディレクトリの失敗が、親の一覧より先に届く。
    results.reverse();
    deliver(&mut ws, results);

    assert_eq!(rows(&ws), ["z"]);
    assert_eq!(status(&ws), "");
}

#[test]
fn a_failed_reread_keeps_the_save_error() {
    let dir = project(&["a"]);
    let mut ws = tree_in(&dir);
    ws.save(false);
    assert_eq!(status(&ws), "No file name");
    fs::remove_dir_all(&dir.0).unwrap();

    ws.check_external_changes();
    run_effects(&mut ws);

    assert_eq!(status(&ws), "No file name");
}

#[test]
fn the_wheel_position_survives_the_reread() {
    let files: Vec<String> = (0..20).map(|index| format!("f{index:02}")).collect();
    let files: Vec<&str> = files.iter().map(String::as_str).collect();
    let dir = project(&files);
    let mut ws = tree_in(&dir);
    ws.set_file_tree_viewport(4, 8.0);
    ws.scroll_file_tree_by(8, 0.0);

    write(&dir, "f99", "");
    refocus(&mut ws, &dir.0, "?? f99\0");

    let view = ws.file_tree().unwrap();
    assert_eq!((view.scroll_top, view.selected), (8, Some(0)));
    assert_eq!(rows(&ws).last().unwrap(), "f99 ?");
}

#[test]
fn a_delete_confirmation_survives_leaving_the_window() {
    let dir = project(&["a"]);
    let mut ws = tree_in(&dir);
    // 入力途中のキー列は破棄するため、次の `d` は削除の確認を始める。
    type_keys(&mut ws, "z");
    ws.on_focus_lost();
    type_keys(&mut ws, "d");

    ws.on_focus_lost();
    ws.check_external_changes();

    assert_eq!(ws.file_tree().unwrap().confirm_delete.as_deref(), Some("a"));
    assert!(requested_directories(&mut ws, &dir).is_empty());
    press(&mut ws, "y");
    assert!(!dir.0.join("a").exists());
}

#[test]
fn saving_a_new_file_while_the_sidebar_is_closed_reads_no_directory() {
    let dir = project(&["a"]);
    let mut ws = tree_in(&dir);
    press(&mut ws, "q:e b\n");

    type_keys(&mut ws, ":w\n");
    let saved = perform(ws.take_effects());
    deliver(&mut ws, saved);

    assert!(dir.0.join("b").exists());
    assert!(requested_directories(&mut ws, &dir).is_empty());
    press(&mut ws, " e");
    assert_eq!(rows(&ws), ["a", "b"]);
}

#[test]
fn results_arriving_after_the_sidebar_closes_start_no_further_reads() {
    // 連結表示のために子を読む読み込みと、完了後に親を読み直すファイル操作。
    for (keys, reopened) in [("\n", &["▾ d/e", "  f", "x"][..]), ("jdy", &["▸ d"][..])] {
        let dir = project(&["d/e/f", "x"]);
        let mut ws = tree_in(&dir);
        type_keys(&mut ws, keys);
        let running = perform(ws.take_effects());
        type_keys(&mut ws, "q");

        deliver(&mut ws, running);

        assert!(requested_directories(&mut ws, &dir).is_empty(), "{keys:?}");
        press(&mut ws, " e");
        assert_eq!(rows(&ws), reopened, "{keys:?}");
    }
}

#[cfg(unix)]
#[test]
fn a_joined_row_through_a_link_gathers_the_changes_of_every_joined_level() {
    let dir = project(&["real/sub/leaf/file"]);
    std::os::unix::fs::symlink("real", dir.0.join("alias")).unwrap();
    let mut ws = tree_in(&dir);
    press(&mut ws, "\n");
    assert_eq!(rows(&ws), ["▾ alias/sub/leaf", "  file", "▸ real"]);

    for gone in ["real/sub/gone", "real/gone", "real/sub/leaf/gone"] {
        refocus(&mut ws, &dir.0, &format!(" D {gone}\0"));
        assert_eq!(
            rows(&ws),
            ["▾ alias/sub/leaf M", "  file", "▸ real M"],
            "{gone}"
        );
    }
}
