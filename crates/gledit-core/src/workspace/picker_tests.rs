//! ファイル名検索とタブ一覧のピッカー（ADR-0011）の振る舞い。

use std::fs;
use std::path::PathBuf;

use super::editing_tests::{TempDir, open, press, run_effects, type_keys};
use super::lifecycle_tests::{
    active_title, deliver, edit, open_all, perform, point, status, text, titles,
};
use super::{Overlay, Workspace};
use crate::{KeyEvent, Point, VimMode, WorkspaceEffect};

/// `.git` を持つディレクトリに `files` を作る。
pub(super) fn project(files: &[&str]) -> TempDir {
    let dir = TempDir::new();
    fs::create_dir(dir.0.join(".git")).unwrap();
    for file in files {
        write(&dir, file, "");
    }
    dir
}

pub(super) fn write(dir: &TempDir, name: &str, content: &str) -> PathBuf {
    let path = dir.0.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    dir.file(name, content)
}

pub(super) fn labels(ws: &mut Workspace) -> Vec<String> {
    ws.picker_rows(0..usize::MAX)
        .into_iter()
        .map(|row| row.label)
        .collect()
}

pub(super) fn selected_label(ws: &mut Workspace) -> String {
    ws.picker_rows(0..usize::MAX)
        .into_iter()
        .find(|row| row.selected)
        .expect("a row is selected")
        .label
}

fn find_files(ws: &mut Workspace) {
    ws.open_file_picker();
    run_effects(ws);
}

/// 文字列を検索欄へ確定し、絞り込みの完了まで進める。
fn search(ws: &mut Workspace, text: &str) {
    ws.commit_text_input(text);
    run_effects(ws);
}

#[test]
fn the_file_picker_lists_hidden_files_but_not_ignored_files_or_git_internals() {
    let dir = project(&[
        ".git/config",
        ".github/ci.yml",
        "src/main.rs",
        "target/debug/gle",
        "notes.tmp",
    ]);
    write(&dir, ".gitignore", "target/\n*.tmp\n");
    let mut ws = Workspace::new_in_directory(&dir.0);

    find_files(&mut ws);

    assert_eq!(
        labels(&mut ws),
        [".github/ci.yml", ".gitignore", "src/main.rs"]
    );
    assert!(!ws.picker().unwrap().loading);
}

#[test]
fn typing_filters_by_every_word_with_smart_case_and_marks_the_matched_characters() {
    let dir = project(&[
        "src/lib.rs",
        "src/Main.rs",
        "docs/main.md",
        "資料/設計メモ.md",
    ]);
    let mut ws = Workspace::new_in_directory(&dir.0);
    ws.open_file_picker();
    assert!(ws.picker().unwrap().loading);
    // 列挙が終わる前に入力した検索語でも絞り込む。
    type_keys(&mut ws, "rs main");
    run_effects(&mut ws);
    assert_eq!(labels(&mut ws), ["src/Main.rs"]);
    assert_eq!(ws.picker().unwrap().matched, 1);
    assert_eq!(ws.picker().unwrap().total, 4);

    press(&mut ws, "\x08\x08\x08\x08\x08\x08\x08Main");
    assert_eq!(labels(&mut ws), ["src/Main.rs"]);
    assert_eq!(ws.picker_rows(0..1)[0].highlights, [4, 5, 6, 7]);

    press(&mut ws, "\x08\x08\x08\x08");
    search(&mut ws, "メモ");
    assert_eq!(labels(&mut ws), ["資料/設計メモ.md"]);
    assert_eq!(ws.picker_rows(0..1)[0].highlights, [5, 6]);

    // 日本語IMEが入力する全角スペースも、語の区切りにする。
    search(&mut ws, "\u{3000}資料");
    assert_eq!(labels(&mut ws), ["資料/設計メモ.md"]);
}

#[test]
fn text_still_being_composed_does_not_filter_the_list() {
    let dir = project(&["a.txt", "b.txt"]);
    let mut ws = Workspace::new_in_directory(&dir.0);
    find_files(&mut ws);

    ws.update_composition("びー", 0..6);
    assert_eq!(labels(&mut ws), ["a.txt", "b.txt"]);
}

#[test]
fn selection_keys_move_through_the_matches_and_enter_opens_the_selected_file() {
    let dir = project(&["a.txt", "b.txt", "c.txt"]);
    let mut ws = Workspace::new_in_directory(&dir.0);
    find_files(&mut ws);

    for (key, expected) in [
        (KeyEvent::ctrl_char('n'), "b.txt"),
        (KeyEvent::ctrl_char('j'), "c.txt"),
        (KeyEvent::ctrl_char('p'), "b.txt"),
        (KeyEvent::ctrl_char('k'), "a.txt"),
        (
            KeyEvent::new(crate::KeyCode::Up, Default::default()),
            "c.txt",
        ),
        (
            KeyEvent::new(crate::KeyCode::Down, Default::default()),
            "a.txt",
        ),
        (KeyEvent::ctrl_char('n'), "b.txt"),
    ] {
        ws.handle_key(key);
        assert_eq!(selected_label(&mut ws), expected, "{key:?}");
    }
    press(&mut ws, "\n");

    assert_eq!(ws.overlay(), None);
    // 未編集の空の無名バッファは置き換える。
    assert_eq!(titles(&ws), ["b.txt"]);
}

#[test]
fn enter_without_a_match_keeps_the_picker_open() {
    let dir = project(&["a.txt"]);
    let mut ws = Workspace::new_in_directory(&dir.0);
    find_files(&mut ws);

    press(&mut ws, "zzz\n");

    assert_eq!(ws.overlay(), Some(Overlay::FilePicker));
    assert_eq!(ws.picker().unwrap().selected, None);
}

#[test]
fn choosing_a_file_from_insert_mode_commits_the_typed_text_and_shows_that_file() {
    let dir = project(&["a.txt", "b.txt"]);
    write(&dir, "b.txt", "from b");
    let mut ws = Workspace::new_in_directory(&dir.0);
    edit(&mut ws, &dir.0.join("a.txt"));
    press(&mut ws, "iabc");

    find_files(&mut ws);
    press(&mut ws, "b.txt\n");

    assert_eq!(active_title(&ws), "b.txt");
    assert_eq!(text(&ws), "from b");
    assert_eq!(ws.vim().mode(), VimMode::Normal);
    press(&mut ws, "  u");
    assert_eq!(text(&ws), "");
}

#[test]
fn choosing_an_open_file_moves_to_its_tab() {
    let dir = project(&["a.txt", "b.txt"]);
    let mut ws = Workspace::new_in_directory(&dir.0);
    edit(&mut ws, &dir.0.join("a.txt"));
    edit(&mut ws, &dir.0.join("b.txt"));

    find_files(&mut ws);
    press(&mut ws, "a.txt\n");

    assert_eq!(active_title(&ws), "a.txt");
    assert_eq!(titles(&ws), ["a.txt", "b.txt"]);
}

#[test]
fn a_file_load_that_finishes_while_a_picker_is_open_does_not_change_the_view_under_it() {
    let dir = project(&["a.txt", "b.txt"]);
    let mut ws = open(&dir.0.join("a.txt"), None, None);

    ws.open_path(&dir.0.join("b.txt"), None, None);
    let load = ws.take_effects();
    ws.open_file_picker();
    deliver(&mut ws, perform(load));

    assert_eq!(active_title(&ws), "a.txt");
    assert_eq!(titles(&ws), ["a.txt", "b.txt"]);
}

#[test]
fn the_search_root_is_chosen_at_launch_and_does_not_follow_opened_files() {
    let dir = project(&[
        "top.txt",
        "sub/inner.txt",
        "sub/deep/leaf.txt",
        "sub/cache.tmp",
        "sub/local.txt",
    ]);
    // 検索ルートがリポジトリ内のサブディレクトリでも、上位の `.gitignore` を適用する。
    write(&dir, ".gitignore", "*.tmp\n/sub/local.txt\n");

    // `gle <file>`
    let mut ws = Workspace::new();
    ws.set_initial_directory(dir.0.clone());
    ws.open_launch_file(&dir.0.join("sub/inner.txt"), None, None);
    run_effects(&mut ws);
    edit(&mut ws, &dir.0.join("sub/deep/leaf.txt"));
    find_files(&mut ws);
    assert_eq!(labels(&mut ws), ["deep/leaf.txt", "inner.txt"]);

    // 引数なし、`gle <directory>`
    let mut unnamed = Workspace::new();
    unnamed.set_initial_directory(dir.0.clone());
    for mut ws in [unnamed, Workspace::new_in_directory(&dir.0)] {
        edit(&mut ws, &dir.0.join("sub/deep/leaf.txt"));
        find_files(&mut ws);
        assert_eq!(
            labels(&mut ws),
            [
                ".gitignore",
                "sub/deep/leaf.txt",
                "sub/inner.txt",
                "top.txt"
            ]
        );
    }
}

#[test]
fn gitignore_is_applied_outside_a_git_repository() {
    let dir = TempDir::new();
    for file in ["kept.txt", "notes.tmp", "target/debug/gle"] {
        write(&dir, file, "");
    }
    write(&dir, ".gitignore", "target/\n*.tmp\n");
    let mut ws = Workspace::new_in_directory(&dir.0);

    find_files(&mut ws);

    assert_eq!(labels(&mut ws), [".gitignore", "kept.txt"]);
}

#[test]
fn a_gitignore_above_the_project_does_not_hide_its_files() {
    let outer = TempDir::new();
    write(&outer, ".gitignore", "*.txt\n");
    fs::create_dir_all(outer.0.join("repository/.git")).unwrap();
    for project in ["repository", "plain"] {
        for file in ["kept.txt", "sub/kept.txt", "notes.tmp"] {
            write(&outer, &format!("{project}/{file}"), "");
        }
        write(&outer, &format!("{project}/.gitignore"), "*.tmp\n");
    }

    for (root, expected) in [
        (
            "repository",
            &[".gitignore", "kept.txt", "sub/kept.txt"][..],
        ),
        ("repository/sub", &["kept.txt"]),
        ("plain", &[".gitignore", "kept.txt", "sub/kept.txt"]),
    ] {
        let mut ws = Workspace::new_in_directory(&outer.0.join(root));
        find_files(&mut ws);
        assert_eq!(labels(&mut ws), expected, "{root}");
    }
}

#[test]
fn filtering_runs_as_an_effect_and_only_the_result_for_the_latest_query_is_shown() {
    for older_first in [true, false] {
        let dir = project(&["a.txt", "ab.txt", "c.txt"]);
        let mut ws = Workspace::new_in_directory(&dir.0);
        find_files(&mut ws);

        type_keys(&mut ws, "a");
        let older = ws.take_effects();
        type_keys(&mut ws, "b");
        let newer = ws.take_effects();
        // 結果が届くまでは、直前の候補を表示する。
        assert!(ws.picker().unwrap().filtering);
        assert_eq!(labels(&mut ws), ["a.txt", "ab.txt", "c.txt"]);

        let (first, second) = if older_first {
            (older, newer)
        } else {
            (newer, older)
        };
        deliver(&mut ws, perform(first));
        deliver(&mut ws, perform(second));

        assert_eq!(labels(&mut ws), ["ab.txt"], "{older_first}");
        assert!(!ws.picker().unwrap().filtering, "{older_first}");
    }
}

#[test]
fn clearing_the_query_shows_every_file_at_once_and_drops_the_running_filter() {
    let dir = project(&["a.txt", "b.txt"]);
    let mut ws = Workspace::new_in_directory(&dir.0);
    find_files(&mut ws);

    type_keys(&mut ws, "a");
    let running = ws.take_effects();
    type_keys(&mut ws, "\x08");
    assert!(!ws.picker().unwrap().filtering);
    deliver(&mut ws, perform(running));

    assert_eq!(labels(&mut ws), ["a.txt", "b.txt"]);
}

#[test]
fn selecting_and_confirming_before_the_filter_finishes_apply_to_the_typed_query() {
    let dir = project(&["a.txt", "b1.txt", "b2.txt"]);
    let mut ws = Workspace::new_in_directory(&dir.0);
    find_files(&mut ws);

    type_keys(&mut ws, "b");
    ws.handle_key(KeyEvent::ctrl_char('n'));
    type_keys(&mut ws, "\n");
    assert_eq!(ws.overlay(), Some(Overlay::FilePicker));
    // 確定を待つ間の入力は、確定する候補を変えない。
    type_keys(&mut ws, "zz\x08");
    run_effects(&mut ws);

    assert_eq!(ws.overlay(), None);
    assert_eq!(active_title(&ws), "b2.txt");
}

#[test]
fn escape_cancels_a_confirmation_that_is_waiting_for_the_filter() {
    let dir = project(&["a.txt"]);
    let mut ws = Workspace::new_in_directory(&dir.0);
    find_files(&mut ws);

    type_keys(&mut ws, "a\n\x1b");
    run_effects(&mut ws);

    assert_eq!(ws.overlay(), None);
    assert_eq!(titles(&ws), ["[No Name]"]);
}

#[test]
fn selecting_and_confirming_while_files_are_being_listed_apply_once_the_list_arrives() {
    for (query, expected) in [("b", "b2.txt"), ("", "b1.txt")] {
        let dir = project(&["a.txt", "b1.txt", "b2.txt"]);
        let mut ws = Workspace::new_in_directory(&dir.0);
        ws.open_file_picker();

        type_keys(&mut ws, query);
        ws.handle_key(KeyEvent::ctrl_char('n'));
        type_keys(&mut ws, "\n");
        assert!(ws.picker().unwrap().loading);
        type_keys(&mut ws, "zz");
        run_effects(&mut ws);

        assert_eq!(ws.overlay(), None, "{query:?}");
        assert_eq!(active_title(&ws), expected, "{query:?}");
    }
}

#[test]
fn text_input_is_ignored_while_a_confirmation_waits_for_the_results() {
    // 絞り込みを待つ場合と、列挙を待つ場合。
    for listed in [true, false] {
        let dir = project(&["a.txt", "b.txt"]);
        let mut ws = Workspace::new_in_directory(&dir.0);
        ws.open_file_picker();
        if listed {
            run_effects(&mut ws);
        }
        type_keys(&mut ws, "b\n");
        assert!(!ws.accepts_text_input(), "{listed}");

        ws.commit_text_input("zz");
        ws.update_composition("にほん", 0..9);
        ws.ime_replace_and_mark_text(Some(0..1), "x", None);
        ws.ime_replace_text(Some(0..1), "x");
        let picker = ws.picker().unwrap();
        assert_eq!(
            (picker.query.as_str(), picker.preedit),
            ("b", None),
            "{listed}"
        );
        run_effects(&mut ws);

        assert_eq!(active_title(&ws), "b.txt", "{listed}");
    }
}

#[test]
fn typing_while_files_are_being_listed_discards_the_earlier_selection_move() {
    let dir = project(&["a.txt", "b1.txt", "b2.txt"]);
    let mut ws = Workspace::new_in_directory(&dir.0);
    ws.open_file_picker();

    ws.handle_key(KeyEvent::ctrl_char('n'));
    type_keys(&mut ws, "b\n");
    run_effects(&mut ws);

    assert_eq!(active_title(&ws), "b1.txt");
}

#[test]
fn escape_cancels_a_confirmation_that_is_waiting_for_the_file_list() {
    let dir = project(&["a.txt"]);
    let mut ws = Workspace::new_in_directory(&dir.0);
    ws.open_file_picker();

    type_keys(&mut ws, "\n\x1b");
    run_effects(&mut ws);

    assert_eq!(ws.overlay(), None);
    assert_eq!(titles(&ws), ["[No Name]"]);
}

#[test]
fn the_picker_takes_input_again_when_a_waiting_confirmation_finds_nothing() {
    let listed = project(&["a.txt"]);
    let missing = listed.0.join("missing");
    for root in [listed.0.clone(), missing] {
        let mut ws = Workspace::new_in_directory(&root);
        ws.open_file_picker();

        type_keys(&mut ws, "zzz\n");
        run_effects(&mut ws);
        assert_eq!(ws.overlay(), Some(Overlay::FilePicker), "{root:?}");
        press(&mut ws, "y");

        assert_eq!(ws.picker().unwrap().query, "zzzy", "{root:?}");
    }
}

#[test]
fn a_listing_that_hits_the_file_limit_is_reported() {
    let dir = project(&["a.txt", "b.txt", "c.txt"]);
    let mut ws = Workspace::new_in_directory(&dir.0);
    ws.open_file_picker();
    for mut effect in ws.take_effects() {
        if let WorkspaceEffect::ListFiles { limit, .. } = &mut effect {
            *limit = 2;
        }
        ws.handle_event(effect.run().expect("an event"));
    }

    assert_eq!(labels(&mut ws).len(), 2);
    assert!(ws.picker().unwrap().truncated);
    assert!(status(&ws).contains("truncated"));
}

#[test]
fn closing_the_picker_stops_its_walk_and_a_late_result_is_ignored() {
    let dir = project(&["a.txt"]);
    let mut ws = Workspace::new_in_directory(&dir.0);
    ws.open_file_picker();
    let stale = ws.take_effects();
    let [WorkspaceEffect::ListFiles { cancel, .. }] = stale.as_slice() else {
        panic!("a walk was not requested: {stale:?}");
    };
    let cancel = cancel.clone();

    press(&mut ws, "\x1b");
    assert!(cancel.load(std::sync::atomic::Ordering::Relaxed));

    ws.open_file_picker();
    deliver(&mut ws, perform(stale));
    assert!(ws.picker().unwrap().loading);
    assert_eq!(labels(&mut ws), [""; 0]);

    run_effects(&mut ws);
    assert_eq!(labels(&mut ws), ["a.txt"]);
}

#[test]
fn a_directory_that_cannot_be_listed_is_reported() {
    let dir = TempDir::new();
    let mut ws = Workspace::new_in_directory(&dir.0.join("missing"));

    find_files(&mut ws);

    assert!(ws.picker().unwrap().error.is_some());
    assert!(status(&ws).contains("Failed to list files"));
}

#[test]
fn the_buffer_picker_lists_tabs_with_their_state_and_enter_switches_to_one() {
    let dir = project(&["a/lib.rs", "b/lib.rs", "c.txt"]);
    let mut ws = Workspace::new_in_directory(&dir.0);
    for name in ["a/lib.rs", "b/lib.rs", "c.txt"] {
        edit(&mut ws, &dir.0.join(name));
    }
    press(&mut ws, "ix\x1b");

    press(&mut ws, " b");
    assert_eq!(labels(&mut ws), ["a/lib.rs", "b/lib.rs", "c.txt"]);
    assert_eq!(selected_label(&mut ws), "c.txt");
    let dirty: Vec<bool> = ws.picker_rows(0..3).iter().map(|row| row.dirty).collect();
    assert_eq!(dirty, [false, false, true]);

    press(&mut ws, "b/\n");
    assert_eq!(ws.overlay(), None);
    assert_eq!(active_title(&ws), "b/lib.rs");
}

#[test]
fn the_buffer_picker_follows_tabs_closed_by_a_finishing_save() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a1");
    let b = dir.file("b.txt", "b1");
    let mut ws = open_all(&[&a, &b]);

    type_keys(&mut ws, "x:wq\n");
    let save = ws.take_effects();
    press(&mut ws, " b");
    deliver(&mut ws, perform(save));

    assert_eq!(ws.picker().unwrap().matched, 1);
    press(&mut ws, "\n");
    assert_eq!(active_title(&ws), "a.txt");
    assert_eq!(point(&ws), Point::new(0, 0));
}
