//! Finderや `open` コマンドからディレクトリとファイルを開く振る舞い。

use std::fs;
use std::path::PathBuf;

use super::Workspace;
use super::editing_tests::{TempDir, open, press, run_effects, type_keys};
use super::lifecycle_tests::{active_title, edit, status, text, titles};
use crate::VimMode;

#[test]
fn every_requested_file_opens_in_order_and_the_last_one_is_shown() {
    let dir = TempDir::new();
    let files = ["a.txt", "日本語 の.txt", "c.txt"].map(|name| dir.file(name, name));
    let mut ws = Workspace::new();

    ws.open_from_os(None, files.to_vec());
    run_effects(&mut ws);

    assert_eq!(titles(&ws), ["a.txt", "日本語 の.txt", "c.txt"]);
    assert_eq!(active_title(&ws), "c.txt");
    assert_eq!(text(&ws), "c.txt");
}

#[test]
fn a_file_that_cannot_be_read_does_not_stop_the_rest() {
    let dir = TempDir::new();
    let binary = dir.0.join("binary");
    fs::write(&binary, [0xff, 0xfe, 0x00]).unwrap();
    let b = dir.file("b.txt", "b");
    let mut ws = Workspace::new();

    ws.open_from_os(None, vec![binary, b]);
    run_effects(&mut ws);

    assert_eq!(titles(&ws), ["b.txt"]);
    assert!(status(&ws).contains("Failed to open"), "{}", status(&ws));
}

#[test]
fn files_opened_while_editing_keep_the_unsaved_buffer_and_reuse_open_tabs() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a");
    let b = dir.file("b.txt", "b");
    let mut ws = open(&a, None, None);
    press(&mut ws, "x");

    ws.open_from_os(None, vec![b, a]);
    run_effects(&mut ws);

    assert_eq!(titles(&ws), ["a.txt", "b.txt"]);
    assert_eq!(active_title(&ws), "a.txt");
    assert_eq!(text(&ws), "");
    assert!(ws.document().is_dirty());
}

#[test]
fn files_arriving_in_insert_mode_open_behind_the_edited_buffer() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a");
    let mut ws = Workspace::new();
    press(&mut ws, "ihello");

    ws.open_from_os(None, vec![a]);
    run_effects(&mut ws);

    assert_eq!(titles(&ws), ["[No Name]", "a.txt"]);
    assert_eq!(active_title(&ws), "[No Name]");
    assert_eq!(text(&ws), "hello");
    assert!(matches!(ws.vim().mode(), VimMode::Insert));
}

#[test]
fn opening_another_file_while_waiting_keeps_the_remaining_files_behind_it() {
    let dir = TempDir::new();
    let [a, b, c] = ["a.txt", "b.txt", "c.txt"].map(|name| dir.file(name, name));
    let mut ws = Workspace::new();

    ws.open_from_os(None, vec![a, b]);
    type_keys(&mut ws, &format!(":e {}\n", c.display()));
    run_effects(&mut ws);

    assert_eq!(titles(&ws), ["c.txt", "a.txt", "b.txt"]);
    assert_eq!(active_title(&ws), "c.txt");
}

#[test]
fn the_search_root_follows_the_first_file_only_without_a_launch_directory() {
    let dir = TempDir::new();
    let project = TempDir::new();
    let a = dir.file("a.txt", "a");

    for (initial, root) in [("/", &dir.0), (project.0.to_str().unwrap(), &project.0)] {
        let mut ws = Workspace::new();
        ws.set_initial_directory(PathBuf::from(initial));
        ws.open_from_os(None, vec![a.clone()]);
        run_effects(&mut ws);

        assert_eq!(&ws.project_scope().workspace_root, root, "{initial}");
    }
}

#[test]
fn a_directory_becomes_the_working_directory_of_an_untouched_workspace() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a");

    let mut ws = Workspace::new();
    ws.open_from_os(Some(&dir.0), Vec::new());
    assert_eq!(ws.working_directory(), Some(dir.0.as_path()));
    assert!(status(&ws).contains("[Directory]"));

    let mut ws = Workspace::new();
    ws.open_from_os(Some(&dir.0), vec![a]);
    run_effects(&mut ws);
    assert_eq!(ws.working_directory(), Some(dir.0.as_path()));
    assert_eq!(titles(&ws), ["a.txt"]);
}

#[test]
fn a_directory_does_not_replace_a_workspace_that_is_in_use() {
    let dir = TempDir::new();
    let other = TempDir::new();
    let a = dir.file("a.txt", "a");

    let edited = {
        let mut ws = Workspace::new();
        press(&mut ws, "iunsaved\x1b");
        ws
    };
    let with_file = open(&a, None, None);
    let mut loading = Workspace::new();
    edit(&mut loading, &a);
    let mut waiting = Workspace::new();
    waiting.open_from_os(None, vec![a.clone()]);

    for mut ws in [edited, with_file, loading, waiting] {
        let before = text(&ws);
        ws.open_from_os(Some(&other.0), Vec::new());

        assert_eq!(ws.working_directory(), None);
        assert!(status(&ws).contains("directory not opened"));
        assert_eq!(text(&ws), before);
    }

    let mut ws = Workspace::new_in_directory(&dir.0);
    ws.open_from_os(Some(&other.0), Vec::new());
    assert_eq!(ws.working_directory(), Some(dir.0.as_path()));
}

#[test]
fn a_directory_is_not_opened_in_the_middle_of_an_operation() {
    let dir = TempDir::new();

    // コマンドの入力中、ファイル名検索、Gitビュー、オペレーター待ち、Insertモード。
    for keys in [":w! notes.txt", " f", " g", "d", "i"] {
        let mut ws = Workspace::new();
        type_keys(&mut ws, keys);

        ws.open_from_os(Some(&dir.0), Vec::new());

        assert_eq!(ws.working_directory(), None, "{keys}");
        assert!(status(&ws).contains("directory not opened"), "{keys}");
    }
}

#[test]
fn editing_while_waiting_keeps_the_edited_buffer_in_front() {
    for keys in ["x", "dd"] {
        let dir = TempDir::new();
        let [a, b, c] = ["a.txt", "b.txt", "c.txt"].map(|name| dir.file(name, name));
        let mut ws = open(&a, None, None);

        ws.open_from_os(None, vec![b, c]);
        type_keys(&mut ws, keys);
        run_effects(&mut ws);

        assert_eq!(titles(&ws), ["a.txt", "b.txt", "c.txt"], "{keys}");
        assert_eq!(active_title(&ws), "a.txt", "{keys}");
        assert!(ws.document().is_dirty(), "{keys}");
    }
}
