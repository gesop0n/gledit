//! 起動後の作業ディレクトリの切り替え（ADR-0029）の振る舞い。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::json;

use super::editing_tests::{TempDir, open, press, run_effects, type_keys};
use super::git_tests::porcelain;
use super::lifecycle_tests::{active_title, deliver, edit, perform, read, status, text, titles};
use super::lsp_tests::{only_started, request_id, response};
use super::picker_tests::{labels, project, write};
use super::{Focus, Overlay, PaneFocus, Workspace};
use crate::{
    DIFF_LINE_LIMIT, GitStatus, JsonRpcMessage, LspCommand, LspEvent, RequestId, VimMode,
    WorkspaceEffect, WorkspaceEvent, file_uri, parse_git_status, parse_unified_diff,
};

/// UIと同じように、切り替えが返す要求を実行して反映する。
fn switch(ws: &mut Workspace, dir: &TempDir) {
    let events = perform(ws.switch_working_directory(dir.0.clone()));
    deliver(ws, events);
    run_effects(ws);
}

#[test]
fn switching_keeps_tabs_panes_unsaved_edits_and_running_saves() {
    let old = TempDir::new();
    let new = TempDir::new();
    let a = old.file("a.txt", "a");
    let b = old.file("b.txt", "b");
    new.file("c.txt", "c");
    let mut ws = Workspace::new_in_directory(&old.0);
    edit(&mut ws, &a);
    press(&mut ws, "Aunsaved\x1b");
    press(&mut ws, ":vsplit b.txt\n");
    press(&mut ws, "Asaving\x1b");
    type_keys(&mut ws, ":w\n");
    let saving = ws.take_effects();
    let panes = ws.pane_tree().panes();
    let tabs = titles(&ws);

    let events = perform(ws.switch_working_directory(new.0.clone()));
    deliver(&mut ws, events);
    let events = perform(saving);
    deliver(&mut ws, events);
    run_effects(&mut ws);

    assert_eq!(ws.working_directory(), Some(new.0.as_path()));
    assert_eq!(ws.project_scope().workspace_root, new.0);
    assert_eq!(ws.pane_tree().panes(), panes);
    assert_eq!(titles(&ws), tabs);
    assert_eq!(active_title(&ws), "b.txt");
    assert_eq!(read(&b), "bsaving");
    assert!(!ws.document().is_dirty());

    // 以降の相対パスは、切り替えた先を基準にする。開いていた文書は元のファイルのままになる。
    press(&mut ws, ":e c.txt\n");
    assert_eq!(text(&ws), "c");
    edit(&mut ws, &a);
    assert_eq!(text(&ws), "aunsaved");
    assert!(ws.document().is_dirty());
    assert_eq!(read(&a), "a");
}

#[test]
fn the_new_directory_is_shown_with_its_name_even_when_the_path_is_long() {
    let dir = TempDir::new();
    let mut ws = Workspace::new();

    switch(&mut ws, &dir);
    let name = dir.0.file_name().unwrap().to_str().unwrap().to_string();
    assert!(status(&ws).starts_with("[Directory] "), "{}", status(&ws));
    assert!(status(&ws).ends_with(&name), "{}", status(&ws));

    let long = dir.0.join("x".repeat(80)).join("日本語のプロジェクト");
    let effects = ws.switch_working_directory(long);
    assert!(
        !effects
            .iter()
            .any(|effect| matches!(effect, WorkspaceEffect::ReadDirectory { .. }))
    );
    assert!(status(&ws).starts_with("[Directory] …"), "{}", status(&ws));
    assert!(
        status(&ws).ends_with("日本語のプロジェクト"),
        "{}",
        status(&ws)
    );
    assert!(status(&ws).chars().count() <= 72, "{}", status(&ws));
}

/// サイドバーの行の名前。
fn rows(ws: &Workspace) -> Vec<String> {
    let view = ws.file_tree().expect("the sidebar is shown");
    view.rows.iter().map(|row| row.name.clone()).collect()
}

fn header(ws: &Workspace) -> String {
    ws.file_tree().expect("the sidebar is shown").header
}

fn name_of(dir: &TempDir) -> String {
    dir.0.file_name().unwrap().to_str().unwrap().to_string()
}

#[test]
fn an_open_file_tree_moves_to_the_new_root_and_leaves_a_temporary_root() {
    let old = project(&["sub/old.txt"]);
    let new = project(&["new.txt"]);
    let mut ws = Workspace::new_in_directory(&old.0);
    press(&mut ws, " e]");
    assert_eq!(header(&ws), "sub");

    let effects = ws.switch_working_directory(new.0.clone());
    assert!(effects.iter().any(
        |effect| matches!(effect, WorkspaceEffect::ReadDirectory { path, .. } if *path == new.0)
    ));
    let events = perform(effects);
    deliver(&mut ws, events);

    assert_eq!(header(&ws), name_of(&new));
    assert_eq!(rows(&ws), ["new.txt"]);
    assert_eq!(ws.active_focus(), Focus::Pane(PaneFocus::FileTree));
}

#[test]
fn a_listing_of_the_previous_root_that_arrives_late_is_ignored() {
    let old = project(&["old.txt"]);
    let new = project(&["new.txt"]);
    let mut ws = Workspace::new_in_directory(&old.0);
    type_keys(&mut ws, " e");
    let late = ws.take_effects();

    switch(&mut ws, &new);
    let events = perform(late);
    deliver(&mut ws, events);

    assert_eq!(rows(&ws), ["new.txt"]);
}

#[test]
fn choosing_the_current_directory_again_reloads_the_tree_and_keeps_it_expanded() {
    let dir = project(&["sub/old.txt"]);
    let mut ws = Workspace::new_in_directory(&dir.0);
    press(&mut ws, " el");
    write(&dir, "sub/added.txt", "");

    switch(&mut ws, &dir);

    assert_eq!(rows(&ws), ["sub", "added.txt", "old.txt"]);
}

#[test]
fn a_closed_file_tree_starts_over_when_it_is_opened_after_a_switch() {
    let old = project(&["sub/old.txt"]);
    let new = project(&["new.txt"]);
    let mut ws = Workspace::new_in_directory(&old.0);
    press(&mut ws, " e]q");

    let effects = ws.switch_working_directory(new.0.clone());
    assert!(
        !effects
            .iter()
            .any(|effect| matches!(effect, WorkspaceEffect::ReadDirectory { .. }))
    );
    let events = perform(effects);
    deliver(&mut ws, events);
    assert!(ws.file_tree().is_none());

    // 前のディレクトリへ戻しても、閉じる前の一時ルートは残らない。
    switch(&mut ws, &old);
    press(&mut ws, " e");
    assert_eq!(header(&ws), name_of(&old));
    assert_eq!(rows(&ws), ["sub"]);
}

#[test]
fn the_new_entry_input_of_the_previous_root_is_closed() {
    let old = project(&["sub/old.txt"]);
    let new = project(&["new.txt"]);
    let mut ws = Workspace::new_in_directory(&old.0);
    press(&mut ws, " ea");
    assert_eq!(ws.vim().mode(), VimMode::Command);

    switch(&mut ws, &new);

    assert_eq!(ws.vim().mode(), VimMode::Normal);
    assert_eq!(rows(&ws), ["new.txt"]);
}

/// 要求に付いた打ち切りフラグ。
fn cancel_flag(effects: &[WorkspaceEffect]) -> Arc<AtomicBool> {
    effects
        .iter()
        .find_map(|effect| match effect {
            WorkspaceEffect::ListFiles { cancel, .. }
            | WorkspaceEffect::GrepProject { cancel, .. } => Some(cancel.clone()),
            _ => None,
        })
        .expect("a listing or a search was requested")
}

#[test]
fn the_file_picker_and_grep_of_the_previous_root_are_closed_and_their_results_ignored() {
    // ファイル名検索と、検索語を入力したGrep。
    for keys in [" f", " /needle"] {
        let old = project(&[]);
        let new = project(&[]);
        write(&old, "old.txt", "needle");
        write(&new, "new.txt", "needle");
        let mut ws = Workspace::new_in_directory(&old.0);
        type_keys(&mut ws, keys);
        let late = ws.take_effects();
        let cancel = cancel_flag(&late);

        switch(&mut ws, &new);
        assert_eq!(ws.overlay(), None, "{keys}");
        assert!(cancel.load(Ordering::Relaxed), "{keys}");

        // 開き直したピッカーに、後から届いた前のルートの結果は混ざらない。
        type_keys(&mut ws, keys);
        run_effects(&mut ws);
        cancel.store(false, Ordering::Relaxed);
        let events = perform(late);
        deliver(&mut ws, events);
        run_effects(&mut ws);

        let labels = labels(&mut ws);
        assert_eq!(labels.len(), 1, "{keys}: {labels:?}");
        assert!(labels[0].starts_with("new.txt"), "{keys}: {labels:?}");
    }
}

#[test]
fn the_tab_list_stays_open_and_names_the_files_from_the_new_root() {
    let old = project(&["a.txt"]);
    let new = project(&[]);
    let a = old.0.join("a.txt");
    let mut ws = Workspace::new_in_directory(&old.0);
    edit(&mut ws, &a);
    press(&mut ws, " b");
    assert_eq!(labels(&mut ws), ["a.txt"]);

    switch(&mut ws, &new);

    assert_eq!(ws.overlay(), Some(Overlay::BufferPicker));
    assert_eq!(labels(&mut ws), [a.display().to_string()]);
}

/// `git` の要求の識別子と、探し始めるディレクトリ。
fn status_request(effects: &[WorkspaceEffect]) -> (RequestId, PathBuf) {
    effects
        .iter()
        .find_map(|effect| match effect {
            WorkspaceEffect::LoadGitStatus { request, root, .. } => Some((*request, root.clone())),
            _ => None,
        })
        .expect("the git status was requested")
}

/// `dir` のリポジトリで、`name` だけが変更されているという結果。
fn modified(request: RequestId, dir: &TempDir, name: &str) -> WorkspaceEvent {
    WorkspaceEvent::GitStatusLoaded {
        request,
        result: Ok(GitStatus {
            contains_workspace_root: true,
            ..parse_git_status(dir.0.clone(), &porcelain("main", &format!(" M {name}\0")))
        }),
    }
}

fn changed_files(ws: &Workspace) -> Vec<PathBuf> {
    let view = ws.git_view().expect("the git view is shown");
    view.changes
        .iter()
        .map(|change| change.entry.path.clone())
        .collect()
}

#[test]
fn an_open_git_view_reloads_from_the_new_root_and_ignores_late_results() {
    let old = TempDir::new();
    let new = TempDir::new();
    let mut ws = Workspace::new_in_directory(&old.0);
    type_keys(&mut ws, " g");
    let (request, _) = status_request(&ws.take_effects());
    ws.handle_event(modified(request, &old, "old.txt"));
    let diff = ws
        .take_effects()
        .iter()
        .find_map(|effect| match effect {
            WorkspaceEffect::LoadGitDiff { request, .. } => Some(*request),
            _ => None,
        })
        .expect("the diff was requested");
    type_keys(&mut ws, "r");
    let (late_status, _) = status_request(&ws.take_effects());

    let (request, root) = status_request(&ws.switch_working_directory(new.0.clone()));
    assert_eq!(root, new.0);
    assert!(changed_files(&ws).is_empty());
    assert_eq!(ws.project_scope().git_root, None);

    ws.handle_event(modified(late_status, &old, "old.txt"));
    ws.handle_event(WorkspaceEvent::GitDiffLoaded {
        request: diff,
        result: Ok(parse_unified_diff(
            b"@@ -1 +1 @@\n-a\n+b\n",
            DIFF_LINE_LIMIT,
        )),
    });
    let view = ws.git_view().unwrap();
    assert!(view.changes.is_empty());
    assert!(view.diff.is_none());
    assert!(view.loading);

    ws.handle_event(modified(request, &new, "new.txt"));
    assert_eq!(changed_files(&ws), [PathBuf::from("new.txt")]);
    assert_eq!(ws.project_scope().git_root, Some(new.0.clone()));
}

#[test]
fn a_closed_git_view_replaces_the_previous_repository_with_the_new_one() {
    let old = TempDir::new();
    let new = TempDir::new();
    let mut ws = Workspace::new_in_directory(&old.0);
    type_keys(&mut ws, " g");
    let (request, _) = status_request(&ws.take_effects());
    ws.handle_event(modified(request, &old, "old.txt"));
    type_keys(&mut ws, "q");
    ws.take_effects();
    assert_eq!(ws.git_branch_label().as_deref(), Some("main"));
    ws.check_external_changes();
    let (late, _) = status_request(&ws.take_effects());

    let effects = ws.switch_working_directory(new.0.clone());
    // 前のリポジトリのブランチと変更は、新しい結果を待たずに消える。
    assert_eq!(ws.git_branch_label(), None);
    assert_eq!(ws.project_scope().git_root, None);
    let (request, root) = status_request(&effects);
    assert_eq!(root, new.0);
    ws.handle_event(modified(late, &old, "old.txt"));
    assert_eq!(ws.git_branch_label(), None);
    ws.handle_event(modified(request, &new, "new.txt"));
    assert_eq!(ws.git_status().map(|status| &status.root), Some(&new.0));

    type_keys(&mut ws, " g");
    assert_eq!(status_request(&ws.take_effects()).1, new.0);
    assert_eq!(changed_files(&ws), [PathBuf::from("new.txt")]);
}

#[test]
fn a_save_error_is_not_replaced_by_the_new_directory_or_a_dialog_failure() {
    let dir = TempDir::new();
    let mut ws = Workspace::new();
    // 名前のないバッファを `:wa` で保存できない失敗。
    press(&mut ws, "ix\x1b:wa\n");
    let error = status(&ws).to_string();
    assert!(error.starts_with("No file name"), "{error}");

    switch(&mut ws, &dir);
    ws.report_open_failure("Failed to open folder".to_string());

    assert_eq!(status(&ws), error);
    assert_eq!(ws.working_directory(), Some(dir.0.as_path()));

    press(&mut ws, "x");
    ws.report_open_failure("Failed to open folder".to_string());
    assert_eq!(status(&ws), "Failed to open folder");
}

#[test]
fn errors_from_loading_the_new_directory_do_not_replace_a_save_error() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a");
    let mut ws = Workspace::new_in_directory(&dir.0);
    edit(&mut ws, &a);
    press(&mut ws, "x");
    type_keys(&mut ws, ":w\n");
    let saving = ws.take_effects();
    // 保存先をディレクトリにして失敗させる。失敗は、ファイルツリーとGitビューを表示した後に届く。
    std::fs::remove_file(&a).unwrap();
    std::fs::create_dir(&a).unwrap();
    press(&mut ws, " e");
    press(&mut ws, " g");
    deliver(&mut ws, perform(saving));
    let error = status(&ws).to_string();
    assert!(error.starts_with("Save failed: "), "{error}");

    let missing = dir.0.join("missing");
    let effects = ws.switch_working_directory(missing.clone());
    // 保存の失敗で出た前のディレクトリの要求も残っているため、切り替え先の要求を選ぶ。
    let request = effects
        .iter()
        .find_map(|effect| match effect {
            WorkspaceEffect::LoadGitStatus { request, root, .. } if *root == missing => {
                Some(*request)
            }
            _ => None,
        })
        .expect("the git status of the new root was requested");
    let listings = effects
        .into_iter()
        .filter(|effect| matches!(effect, WorkspaceEffect::ReadDirectory { .. }))
        .collect();
    let events = perform(listings);
    assert!(matches!(
        events[..],
        [WorkspaceEvent::DirectoryLoaded { result: Err(_), .. }]
    ));
    deliver(&mut ws, events);
    ws.handle_event(WorkspaceEvent::GitStatusLoaded {
        request,
        result: Err("Not a git repository".to_string()),
    });

    assert_eq!(status(&ws), error);
    assert_eq!(
        ws.git_view().and_then(|view| view.error),
        Some("Not a git repository")
    );
}

#[test]
fn an_ex_command_typed_for_the_previous_directory_is_not_run_in_the_new_one() {
    let old = TempDir::new();
    let new = TempDir::new();
    old.file("config.toml", "old");
    let target = new.file("config.toml", "new");
    let mut ws = Workspace::new_in_directory(&old.0);
    press(&mut ws, "idraft\x1b");
    type_keys(&mut ws, ":w! config.toml");

    switch(&mut ws, &new);
    assert_eq!(ws.vim().mode(), VimMode::Normal);
    assert!(status(&ws).starts_with("[Directory] "), "{}", status(&ws));
    press(&mut ws, "\n");

    assert_eq!(read(&target), "new");
    assert!(ws.document().is_dirty());
}

#[test]
fn switching_keeps_the_insert_and_search_input_of_the_open_document() {
    let old = TempDir::new();
    let new = TempDir::new();
    let mut ws = open(&old.file("a.txt", "one\ntwo"), None, None);

    press(&mut ws, "i");
    switch(&mut ws, &new);
    assert_eq!(ws.vim().mode(), VimMode::Insert);

    press(&mut ws, "\x1b");
    type_keys(&mut ws, "/two");
    switch(&mut ws, &old);
    assert_eq!(ws.vim().mode(), VimMode::Command);
    press(&mut ws, "\n");
    press(&mut ws, "x");
    assert_eq!(text(&ws), "one\nwo");
}

#[test]
fn switching_cancels_a_forced_quit_that_waits_for_a_save() {
    let old = TempDir::new();
    let new = TempDir::new();
    let mut ws = open(&old.file("a.txt", "a"), None, None);
    press(&mut ws, "x");
    type_keys(&mut ws, ":w\n");
    let saving = ws.take_effects();
    type_keys(&mut ws, ":qa!\n");

    switch(&mut ws, &new);
    let events = perform(saving);
    deliver(&mut ws, events);

    assert!(!ws.should_quit());
}

/// UIの代わりに外部処理を実行して、言語サーバーへの指示を返す。応答の時間切れは起こさない。
fn drive_server(ws: &mut Workspace, root: &Path) -> Vec<LspCommand> {
    let mut commands = Vec::new();
    loop {
        let effects = ws.take_effects();
        if effects.is_empty() {
            return commands;
        }
        for effect in effects {
            match effect {
                WorkspaceEffect::Lsp(command) => commands.push(command),
                WorkspaceEffect::ResolveLspRoot {
                    request, document, ..
                } => ws.handle_event(WorkspaceEvent::LspRootResolved {
                    request,
                    document,
                    root: root.to_path_buf(),
                }),
                WorkspaceEffect::ScheduleLspRequestTimeout { .. }
                | WorkspaceEffect::ScheduleLspSync { .. } => {}
                effect => {
                    if let Some(event) = effect.run() {
                        ws.handle_event(event);
                    }
                }
            }
        }
    }
}

/// `root` の `main.go` で定義ジャンプを要求し、`before_response` を呼んでから、`targets` を候補とする
/// 応答を届ける。
fn go_to_definition(
    root: &Path,
    targets: &[&Path],
    before_response: impl FnOnce(&mut Workspace),
) -> Workspace {
    let mut ws = Workspace::new_in_directory(root);
    ws.open_path(&root.join("main.go"), None, None);
    let server = only_started(&drive_server(&mut ws, root));
    let from_server = |ws: &mut Workspace, message: Option<JsonRpcMessage>| {
        let (server_id, generation) = (server.server, server.generation);
        ws.handle_event(WorkspaceEvent::Lsp(match message {
            Some(message) => LspEvent::Message {
                server: server_id,
                generation,
                message,
            },
            None => LspEvent::Started {
                server: server_id,
                generation,
            },
        }));
        drive_server(ws, root)
    };
    let commands = from_server(&mut ws, None);
    let capabilities = json!({"capabilities": {"definitionProvider": true}});
    let initialize = request_id(&commands, "initialize");
    from_server(&mut ws, Some(response(initialize, capabilities)));
    type_keys(&mut ws, "gd");
    let commands = drive_server(&mut ws, root);
    let definition = request_id(&commands, "textDocument/definition");

    before_response(&mut ws);
    let start = json!({"line": 0, "character": 0});
    let locations: Vec<_> = targets
        .iter()
        .map(|path| json!({"uri": file_uri(path), "range": {"start": start, "end": start}}))
        .collect();
    from_server(&mut ws, Some(response(definition, json!(locations))));
    ws
}

#[test]
fn a_definition_response_requested_before_switching_does_not_move_the_view() {
    let old = TempDir::new();
    let new = TempDir::new();
    old.file("main.go", "package main\n");
    old.file("other.go", "package main\n");
    let root = old.0.canonicalize().unwrap();

    let ws = go_to_definition(&root, &[&root.join("other.go")], |ws| switch(ws, &new));

    assert_eq!(titles(&ws), ["main.go"]);
}

#[test]
fn the_definition_candidates_of_the_previous_root_are_closed() {
    let old = TempDir::new();
    let new = TempDir::new();
    old.file("main.go", "package main\n");
    old.file("one.go", "package main\n");
    old.file("two.go", "package main\n");
    let root = old.0.canonicalize().unwrap();
    let mut ws = go_to_definition(&root, &[&root.join("one.go"), &root.join("two.go")], |_| {});
    assert_eq!(labels(&mut ws), ["one.go:1", "two.go:1"]);

    switch(&mut ws, &new);

    assert_eq!(ws.overlay(), None);
}
