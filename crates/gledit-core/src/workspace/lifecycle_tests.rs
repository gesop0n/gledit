//! 複数文書のタブ操作、保存と終了（ADR-0008）、非同期結果の反映（ADR-0009）の振る舞い。

use std::fs;
use std::path::Path;

use super::Workspace;
use super::editing_tests::{TempDir, open, press, run_effects, type_keys};
use crate::{ByteOffset, Point, TaskSlot, VimMode, WorkspaceEffect, WorkspaceEvent};

pub(super) fn text(ws: &Workspace) -> String {
    let buf = ws.document().buffer();
    buf.slice_to_string(ByteOffset::ZERO..buf.byte_len())
}

pub(super) fn point(ws: &Workspace) -> Point {
    ws.document()
        .buffer()
        .byte_to_point(ws.view().selection().head)
}

pub(super) fn titles(ws: &Workspace) -> Vec<String> {
    ws.tab_summaries()
        .into_iter()
        .map(|tab| tab.title)
        .collect()
}

pub(super) fn active_title(ws: &Workspace) -> String {
    ws.tab_summaries()
        .into_iter()
        .find(|tab| tab.active)
        .unwrap()
        .title
}

pub(super) fn status(ws: &Workspace) -> &str {
    ws.status_message().unwrap_or_default()
}

pub(super) fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap()
}

pub(super) fn edit(ws: &mut Workspace, path: &Path) {
    press(ws, &format!(":e {}\n", path.display()));
}

pub(super) fn open_all(paths: &[&Path]) -> Workspace {
    let mut ws = open(paths[0], None, None);
    for path in &paths[1..] {
        edit(&mut ws, path);
    }
    ws
}

/// 保留中の外部処理を実行し、結果はまだ反映せずに返す。
pub(super) fn perform(effects: Vec<WorkspaceEffect>) -> Vec<WorkspaceEvent> {
    effects
        .into_iter()
        .filter_map(WorkspaceEffect::run)
        .collect()
}

pub(super) fn deliver(ws: &mut Workspace, events: Vec<WorkspaceEvent>) {
    for event in events {
        ws.handle_event(event);
    }
}

/// 保存の要求だけを取り出す。保存のたびに出るGit差分の要求は対象外とする。
fn take_saves(ws: &mut Workspace) -> Vec<WorkspaceEffect> {
    ws.take_effects()
        .into_iter()
        .filter(|effect| matches!(effect, WorkspaceEffect::SaveFile { .. }))
        .collect()
}

#[test]
fn opening_an_open_file_reuses_its_tab_and_moves_to_the_requested_position() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "one\ntwo\nthree\n");
    let b = dir.file("b.txt", "b\n");
    let mut ws = open_all(&[&a, &b]);
    let a_view = ws.tabs()[0];

    edit(&mut ws, &a);
    assert_eq!(ws.active_view_id(), a_view);
    assert_eq!(titles(&ws), ["a.txt", "b.txt"]);

    ws.open_path(&a, Some(3), Some(2));
    run_effects(&mut ws);
    assert_eq!(titles(&ws), ["a.txt", "b.txt"]);
    assert_eq!(point(&ws), Point::new(2, 1));
}

#[cfg(unix)]
#[test]
fn other_spellings_of_a_path_do_not_open_a_second_document() {
    use std::os::unix::fs::symlink;

    let dir = TempDir::new();
    dir.file("a.txt", "a");
    fs::create_dir(dir.0.join("sub")).unwrap();
    symlink(dir.0.join("a.txt"), dir.0.join("link.txt")).unwrap();
    symlink(dir.0.join("sub"), dir.0.join("alias")).unwrap();
    // リンク先がまだ存在しないシンボリックリンク。
    symlink("sub/later.txt", dir.0.join("dangling.txt")).unwrap();

    let mut ws = Workspace::new_in_directory(&dir.0);
    for spelling in ["a.txt", "link.txt", "./a.txt", "sub/../a.txt"] {
        press(&mut ws, &format!(":e {spelling}\n"));
    }
    assert_eq!(titles(&ws), ["a.txt"]);

    press(&mut ws, ":e sub/new.txt\n");
    press(&mut ws, ":e alias/new.txt\n");
    assert_eq!(titles(&ws), ["a.txt", "new.txt"]);

    press(&mut ws, ":e sub/later.txt\n");
    press(&mut ws, ":e dangling.txt\n");
    assert_eq!(titles(&ws), ["a.txt", "new.txt", "later.txt"]);
}

#[test]
fn first_opened_file_replaces_only_an_untouched_empty_buffer() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a");

    let mut ws = Workspace::new();
    edit(&mut ws, &a);
    assert_eq!(titles(&ws), ["a.txt"]);

    let mut ws = Workspace::new();
    press(&mut ws, "ix\x1b");
    edit(&mut ws, &a);
    assert_eq!(titles(&ws), ["[No Name]", "a.txt"]);

    let mut ws = Workspace::from_text("scratch");
    edit(&mut ws, &a);
    assert_eq!(titles(&ws), ["[No Name]", "a.txt"]);

    // 読み込みが終わる前に入力したバッファは残す。
    let mut ws = Workspace::new();
    ws.open_path(&a, None, None);
    type_keys(&mut ws, "itext\x1b");
    run_effects(&mut ws);
    assert_eq!(titles(&ws), ["[No Name]", "a.txt"]);
}

#[test]
fn a_file_that_cannot_be_opened_leaves_the_tabs_as_they_are() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a");
    let binary = dir.file("bin.dat", "a\0b");
    let mut ws = open_all(&[&a]);

    edit(&mut ws, &binary);
    assert_eq!(titles(&ws), ["a.txt"]);
    assert!(status(&ws).contains("Failed to open"));
}

#[test]
fn tab_keys_and_buffer_commands_cycle_through_tabs() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a");
    let b = dir.file("b.txt", "b");
    let c = dir.file("c.txt", "c");
    let mut ws = open_all(&[&a, &b, &c]);

    for (keys, expected) in [
        ("gt", "a.txt"),
        ("gT", "c.txt"),
        (":bp\n", "b.txt"),
        (":bn\n", "c.txt"),
        ("2gt", "b.txt"),
        ("2gT", "c.txt"),
        // 存在しない番号のタブへは移らない。
        ("9gt", "c.txt"),
    ] {
        press(&mut ws, keys);
        assert_eq!(active_title(&ws), expected, "{keys:?}");
    }
    assert_eq!(text(&ws), "c");
}

#[test]
fn switching_tabs_during_insert_mode_commits_the_typed_text_as_one_undo_unit() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a");
    let b = dir.file("b.txt", "b");
    let mut ws = open_all(&[&a, &b]);
    let b_view = ws.active_view_id();
    press(&mut ws, "gt");

    type_keys(&mut ws, "Axy");
    ws.activate_view(b_view);
    run_effects(&mut ws);
    assert_eq!(active_title(&ws), "b.txt");
    assert_eq!(ws.vim().mode(), VimMode::Normal);

    press(&mut ws, "gT");
    assert_eq!(text(&ws), "axy");
    assert_eq!(point(&ws), Point::new(0, 2));
    press(&mut ws, "u");
    assert_eq!(text(&ws), "a");
    press(&mut ws, ".");
    assert_eq!(text(&ws), "axy");
}

#[test]
fn switching_tabs_discards_the_preedit_visual_selection_and_command_line() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "abc");
    let b = dir.file("b.txt", "b");
    let mut ws = open_all(&[&a, &b]);
    let (a_view, b_view) = (ws.tabs()[0], ws.tabs()[1]);

    press(&mut ws, "gti");
    ws.update_composition("にほん", 0..9);
    ws.activate_view(b_view);
    assert_eq!(ws.vim().mode(), VimMode::Normal);
    assert!(ws.composition().is_none());

    press(&mut ws, ":wq");
    ws.activate_view(a_view);
    assert_eq!(ws.vim().mode(), VimMode::Normal);
    assert_eq!(ws.vim().command_buffer(), "");
    assert_eq!(text(&ws), "abc");

    press(&mut ws, "vl");
    ws.activate_view(b_view);
    ws.activate_view(a_view);
    assert_eq!(ws.vim().mode(), VimMode::Normal);
    assert!(ws.view().selection().is_empty());
}

#[test]
fn register_and_dot_repeat_are_shared_between_documents() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "alpha");
    let b = dir.file("b.txt", "beta");
    let mut ws = open_all(&[&a, &b]);

    press(&mut ws, "gtyygtp");
    assert_eq!(text(&ws), "beta\nalpha");
    press(&mut ws, "xgt.");
    assert_eq!(text(&ws), "lpha");
}

#[test]
fn write_all_saves_every_modified_document() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a1");
    let b = dir.file("b.txt", "b1");
    let mut ws = open_all(&[&a, &b]);
    press(&mut ws, "xgtx");

    press(&mut ws, ":wa\n");
    assert_eq!((read(&a).as_str(), read(&b).as_str()), ("1", "1"));
    assert!(ws.tab_summaries().iter().all(|tab| !tab.dirty));
    assert_eq!(active_title(&ws), "a.txt");
}

#[test]
fn write_all_saves_nothing_while_a_modified_buffer_has_no_name() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a1");
    let mut ws = Workspace::new();
    press(&mut ws, "ix\x1b");
    edit(&mut ws, &a);
    press(&mut ws, "x");

    for command in [":wa\n", ":wa!\n", ":wqa\n"] {
        press(&mut ws, command);
        assert!(status(&ws).contains("No file name"), "{command:?}");
        assert_eq!(read(&a), "a1", "{command:?}");
        assert!(!ws.should_quit(), "{command:?}");
    }
}

#[test]
fn buffer_delete_keeps_unsaved_changes_unless_forced() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a1");
    let b = dir.file("b.txt", "b1");
    let mut ws = open_all(&[&a, &b]);
    press(&mut ws, "x");

    press(&mut ws, ":bd\n");
    assert_eq!(titles(&ws), ["a.txt", "b.txt"]);
    assert!(status(&ws).contains("Unsaved"));

    press(&mut ws, ":bd!\n");
    assert_eq!(titles(&ws), ["a.txt"]);
    assert_eq!(read(&b), "b1");
    edit(&mut ws, &b);
    assert_eq!(text(&ws), "b1");
}

#[test]
fn deleting_the_last_tab_leaves_an_empty_buffer_that_the_next_file_replaces() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a");
    let mut ws = open_all(&[&a]);

    press(&mut ws, ":bd\n");
    assert_eq!(titles(&ws), ["[No Name]"]);
    assert_eq!(text(&ws), "");
    assert!(!ws.should_quit());

    edit(&mut ws, &a);
    assert_eq!(titles(&ws), ["a.txt"]);
}

#[test]
fn closing_the_active_tab_returns_to_the_previously_active_one() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a");
    let b = dir.file("b.txt", "b");
    let c = dir.file("c.txt", "c");
    let mut ws = open_all(&[&a, &b, &c]);

    press(&mut ws, "1gt:bd\n");
    assert_eq!(titles(&ws), ["b.txt", "c.txt"]);
    assert_eq!(active_title(&ws), "c.txt");
}

#[test]
fn quit_closes_one_tab_at_a_time_and_quits_from_the_last() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a1");
    let b = dir.file("b.txt", "b1");
    let mut ws = open_all(&[&a, &b]);
    press(&mut ws, "x");

    press(&mut ws, ":q\n");
    assert_eq!(titles(&ws), ["a.txt", "b.txt"]);
    press(&mut ws, ":q!\n");
    assert_eq!(titles(&ws), ["a.txt"]);
    assert!(!ws.should_quit());
    press(&mut ws, ":q\n");
    assert!(ws.should_quit());
}

#[test]
fn write_and_quit_closes_the_tab_after_saving() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a1");
    let b = dir.file("b.txt", "b1");
    let mut ws = open_all(&[&a, &b]);

    press(&mut ws, "x:wq\n");
    assert_eq!(read(&b), "1");
    assert_eq!(titles(&ws), ["a.txt"]);
    assert!(!ws.should_quit());

    press(&mut ws, "x:x\n");
    assert_eq!(read(&a), "1");
    assert!(ws.should_quit());
}

#[test]
fn quitting_every_tab_is_refused_while_a_hidden_document_is_modified() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a1");
    let b = dir.file("b.txt", "b1");
    let mut ws = open_all(&[&a]);
    press(&mut ws, "x");
    edit(&mut ws, &b);

    press(&mut ws, ":qa\n");
    assert!(!ws.should_quit());
    assert!(status(&ws).contains("a.txt"));
    assert!(!ws.request_quit());

    press(&mut ws, ":qa!\n");
    assert!(ws.should_quit());
    assert_eq!(read(&a), "a1");
}

#[test]
fn write_all_and_quit_saves_every_document_before_quitting() {
    for command in [":wqa\n", ":xa\n"] {
        let dir = TempDir::new();
        let a = dir.file("a.txt", "a1");
        let b = dir.file("b.txt", "b1");
        let mut ws = open_all(&[&a, &b]);
        press(&mut ws, "xgtx");

        type_keys(&mut ws, command);
        let mut saves = perform(ws.take_effects());
        let last = saves.pop().unwrap();
        deliver(&mut ws, saves);
        assert!(!ws.should_quit(), "{command:?}");
        deliver(&mut ws, vec![last]);
        assert!(ws.should_quit(), "{command:?}");
        assert_eq!((read(&a).as_str(), read(&b).as_str()), ("1", "1"));
    }
}

#[test]
fn write_all_and_quit_stays_open_and_keeps_the_warning_when_a_save_fails() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a1");
    let b = dir.file("b.txt", "b1");
    let mut ws = open_all(&[&a, &b]);
    press(&mut ws, "xgtx");
    fs::write(&b, "from agent").unwrap();

    type_keys(&mut ws, ":wqa\n");
    let mut saves = perform(ws.take_effects());
    // 失敗の警告を先に表示し、後から届く成功で上書きされないことを確かめる。
    saves.reverse();
    deliver(&mut ws, saves);

    assert!(!ws.should_quit());
    assert!(status(&ws).contains("b.txt: File changed on disk"));
    assert_eq!(read(&a), "1");
    assert_eq!(read(&b), "from agent");
}

#[test]
fn edits_clamp_the_cursor_and_scroll_of_every_view_of_the_document() {
    let mut ws = Workspace::from_text("1\n2\n3\n4\n5\n6");
    let first = ws.active_view_id();
    let second = ws.add_view(ws.view().document_id()).unwrap();
    press(&mut ws, "G");
    ws.scroll_by_lines(5);

    ws.activate_view(first);
    press(&mut ws, "jdG");
    let other = ws.view_by_id(second).unwrap();
    assert_eq!(other.selection().head, ByteOffset::ZERO);
    assert_eq!(other.scroll_top_line(), 0);
}

#[test]
fn reloading_keeps_every_view_inside_the_new_content() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "1\n2\n3\n4\n5");
    let mut ws = open_all(&[&a]);
    let first = ws.active_view_id();
    let second = ws.add_view(ws.view().document_id()).unwrap();
    press(&mut ws, "G");
    ws.scroll_by_lines(4);
    ws.activate_view(first);
    run_effects(&mut ws);

    fs::write(&a, "x\ny").unwrap();
    ws.check_external_changes();
    run_effects(&mut ws);

    let other = ws.view_by_id(second).unwrap();
    assert_eq!(other.selection().head, ByteOffset(2));
    assert_eq!(other.scroll_top_line(), 1);
}

#[test]
fn a_modified_document_is_closed_freely_while_another_view_still_shows_it() {
    let mut ws = Workspace::from_text("abc");
    ws.add_view(ws.view().document_id()).unwrap();
    press(&mut ws, "x");

    press(&mut ws, ":bd\n");
    assert_eq!(ws.tabs().len(), 1);
    assert_eq!(text(&ws), "bc");
    press(&mut ws, ":bd\n");
    assert!(status(&ws).contains("Unsaved"));
}

#[test]
fn only_saves_are_never_replaced_by_a_newer_request() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a");

    let mut ws = Workspace::new();
    ws.open_path(&a, None, None);
    let effects = ws.take_effects();
    assert_eq!(effects[0].slot(), Some(TaskSlot::OpenFile));
    deliver(&mut ws, perform(effects));
    run_effects(&mut ws);

    type_keys(&mut ws, ":w\n");
    assert_eq!(ws.take_effects()[0].slot(), None);
}

#[test]
fn saves_of_a_document_run_one_at_a_time_and_the_queued_one_takes_the_latest_text() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "0\n");
    let mut ws = open_all(&[&a]);

    type_keys(&mut ws, "A1\x1b:w\n");
    let first = ws.take_effects();
    assert_eq!(first.len(), 1);
    type_keys(&mut ws, "A2\x1b:w\nA3\x1b:w\n");
    assert!(ws.take_effects().is_empty());

    deliver(&mut ws, perform(first));
    assert_eq!(read(&a), "01\n");
    assert!(ws.document().is_dirty());

    let follow_up = take_saves(&mut ws);
    assert_eq!(follow_up.len(), 1);
    deliver(&mut ws, perform(follow_up));
    assert_eq!(read(&a), "0123\n");
    assert!(!ws.document().is_dirty());
    assert!(take_saves(&mut ws).is_empty());
}

#[test]
fn a_plain_write_queued_behind_the_naming_write_goes_to_the_new_name() {
    let dir = TempDir::new();
    let mut ws = Workspace::new_in_directory(&dir.0);

    type_keys(&mut ws, "ione\x1b:w new.txt\nA two\x1b:w\n");
    run_effects(&mut ws);
    assert_eq!(read(&dir.0.join("new.txt")), "one two\n");
    assert!(!ws.document().is_dirty());
}

#[test]
fn a_path_that_a_running_save_is_about_to_name_is_not_opened_again() {
    let dir = TempDir::new();
    let mut ws = Workspace::new_in_directory(&dir.0);

    type_keys(&mut ws, "ix\x1b:w new.txt\n");
    let save = ws.take_effects();
    type_keys(&mut ws, ":e new.txt\n");
    assert!(ws.take_effects().is_empty());

    deliver(&mut ws, perform(save));
    assert_eq!(titles(&ws), ["new.txt"]);
}

#[test]
fn writing_over_a_file_that_is_open_in_another_tab_is_refused() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a1");
    let b = dir.file("b.txt", "b1");
    let mut ws = open_all(&[&a, &b]);

    press(&mut ws, &format!(":w! {}\n", a.display()));
    assert!(status(&ws).contains("open in another tab"));
    assert_eq!(read(&a), "a1");
}

#[test]
fn text_typed_while_saving_stays_unsaved_and_undo_returns_to_the_saved_text() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "base");
    let mut ws = open_all(&[&a]);

    type_keys(&mut ws, "A1");
    ws.save(false);
    let save = ws.take_effects();
    type_keys(&mut ws, "2");
    deliver(&mut ws, perform(save));
    assert!(ws.document().is_dirty());
    assert!(status(&ws).contains("newer changes"));

    type_keys(&mut ws, "3\x1b");
    assert_eq!(text(&ws), "base123");
    press(&mut ws, "u");
    assert_eq!(text(&ws), "base1");
    assert!(!ws.document().is_dirty());
}

#[test]
fn leaving_insert_mode_before_a_save_finishes_keeps_the_saved_text_reachable() {
    for (typed, result) in [("\x1b", "base1"), ("2\x1b", "base12")] {
        let dir = TempDir::new();
        let a = dir.file("a.txt", "base");
        let mut ws = open_all(&[&a]);

        type_keys(&mut ws, "A1");
        ws.save(false);
        let save = ws.take_effects();
        type_keys(&mut ws, typed);
        deliver(&mut ws, perform(save));
        assert_eq!(text(&ws), result, "{typed:?}");
        assert_eq!(ws.document().is_dirty(), result != "base1", "{typed:?}");

        if result != "base1" {
            press(&mut ws, "u");
            assert_eq!(text(&ws), "base1", "{typed:?}");
            assert!(!ws.document().is_dirty(), "{typed:?}");
        }
        press(&mut ws, "u");
        assert_eq!(text(&ws), "base", "{typed:?}");
        assert!(ws.document().is_dirty(), "{typed:?}");
    }
}

#[test]
fn a_failed_naming_save_keeps_its_error_when_a_queued_write_has_no_name() {
    let dir = TempDir::new();
    let taken = dir.file("taken.txt", "keep me");
    let mut ws = Workspace::new_in_directory(&dir.0);

    type_keys(&mut ws, "ix\x1b:wq taken.txt\n:w\n");
    run_effects(&mut ws);

    assert!(status(&ws).contains("add !"));
    assert!(!ws.should_quit());
    assert_eq!(read(&taken), "keep me");
}

#[test]
fn undo_made_before_a_save_finishes_can_still_redo_to_the_saved_text() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "base");
    let mut ws = open_all(&[&a]);

    type_keys(&mut ws, "A1");
    ws.save(false);
    let save = ws.take_effects();
    type_keys(&mut ws, "2\x1bu");
    assert_eq!(text(&ws), "base");
    deliver(&mut ws, perform(save));
    assert!(ws.document().is_dirty());

    press(&mut ws, "\x12");
    assert_eq!(text(&ws), "base1");
    assert!(!ws.document().is_dirty());
    press(&mut ws, "\x12");
    assert_eq!(text(&ws), "base12");
    assert!(ws.document().is_dirty());
}

#[test]
fn write_and_quit_is_abandoned_when_the_buffer_changes_while_saving() {
    // 2つ目は、編集を取り消して保存内容と同じになった場合。
    for typed in ["x", "xu"] {
        let dir = TempDir::new();
        let a = dir.file("a.txt", "abc");
        let mut ws = open_all(&[&a]);

        type_keys(&mut ws, "x:wq\n");
        let save = ws.take_effects();
        type_keys(&mut ws, typed);
        deliver(&mut ws, perform(save));

        assert!(!ws.should_quit(), "{typed}");
        assert!(status(&ws).contains("Not closed"), "{typed}");
        assert_eq!(read(&a), "bc", "{typed}");
    }
}

#[test]
fn write_and_quit_keeps_the_tab_when_the_save_fails() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a1");
    let b = dir.file("b.txt", "b1");
    let mut ws = open_all(&[&a, &b]);
    press(&mut ws, "x");
    fs::write(&b, "from agent").unwrap();

    press(&mut ws, ":wq\n");
    assert_eq!(titles(&ws), ["a.txt", "b.txt"]);
    assert!(status(&ws).contains("save aborted"));
    assert!(ws.has_external_conflict());

    // 未編集の文書でも、保存に失敗したら閉じない。
    press(&mut ws, "gt");
    fs::remove_file(&a).unwrap();
    press(&mut ws, ":wq\n");
    assert_eq!(titles(&ws), ["a.txt", "b.txt"]);
    assert!(status(&ws).contains("deleted"));
}

#[test]
fn quitting_and_closing_are_refused_while_a_save_is_running() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a");
    let mut ws = open_all(&[&a]);

    type_keys(&mut ws, ":w\n");
    let save = ws.take_effects();
    for command in [":q\n", ":qa\n", ":bd\n"] {
        type_keys(&mut ws, command);
        assert!(status(&ws).contains("Save in progress"), "{command:?}");
        assert!(!ws.should_quit(), "{command:?}");
    }
    assert!(!ws.request_quit());

    deliver(&mut ws, perform(save));
    assert!(ws.request_quit());
}

#[test]
fn forced_quit_waits_for_a_running_save_unless_repeated() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "abc");

    let mut ws = open_all(&[&a]);
    type_keys(&mut ws, "x:w\n:qa!\n");
    assert!(!ws.should_quit());
    run_effects(&mut ws);
    assert!(ws.should_quit());
    assert_eq!(read(&a), "bc");

    let mut ws = open_all(&[&a]);
    type_keys(&mut ws, "x:w\n:q!\n:q!\n");
    assert!(ws.should_quit());
}

#[test]
fn forced_quit_is_cancelled_when_the_awaited_save_fails() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "abc");
    let mut ws = open_all(&[&a]);
    fs::write(&a, "from agent").unwrap();

    type_keys(&mut ws, "x:w\n:qa!\n");
    run_effects(&mut ws);
    assert!(!ws.should_quit());
    assert!(status(&ws).contains("save aborted"));
}

#[test]
fn a_save_continues_after_its_tab_is_closed() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a1");
    let b = dir.file("b.txt", "b1");

    let mut ws = open_all(&[&a, &b]);
    type_keys(&mut ws, "x:w\n:bd!\n");
    run_effects(&mut ws);
    assert_eq!(titles(&ws), ["a.txt"]);
    assert_eq!(read(&b), "1");

    edit(&mut ws, &b);
    type_keys(&mut ws, "x:w\n:bd!\n");
    fs::write(&b, "from agent").unwrap();
    run_effects(&mut ws);
    assert!(status(&ws).contains("Save failed"));
    assert_eq!(read(&b), "from agent");
}

#[test]
fn only_the_latest_open_request_is_applied() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a");
    let b = dir.file("b.txt", "b");

    for latest_arrives_first in [true, false] {
        let mut ws = Workspace::new();
        ws.open_path(&a, None, None);
        let older = perform(ws.take_effects());
        ws.open_path(&b, None, None);
        let latest = perform(ws.take_effects());

        let (first, second) = if latest_arrives_first {
            (latest, older)
        } else {
            (older, latest)
        };
        deliver(&mut ws, first);
        deliver(&mut ws, second);
        assert_eq!(titles(&ws), ["b.txt"], "{latest_arrives_first}");
    }
}

#[test]
fn switching_to_an_open_file_supersedes_a_slower_open() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a");
    let b = dir.file("b.txt", "b");
    let mut ws = open_all(&[&a]);

    ws.open_path(&b, None, None);
    let slow = perform(ws.take_effects());
    ws.open_path(&a, None, None);
    deliver(&mut ws, slow);
    assert_eq!(titles(&ws), ["a.txt"]);
}

#[test]
fn switching_to_a_hidden_tab_checks_it_for_external_changes() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a");
    let b = dir.file("b.txt", "b");
    let mut ws = open_all(&[&a, &b]);

    fs::write(&a, "from agent").unwrap();
    press(&mut ws, "gt");
    assert_eq!(text(&ws), "from agent");
}

#[test]
fn regaining_focus_checks_every_open_file() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a1");
    let b = dir.file("b.txt", "b1");
    let mut ws = open_all(&[&a, &b]);
    press(&mut ws, "gtxgt");

    fs::write(&a, "agent a").unwrap();
    fs::write(&b, "agent b").unwrap();
    ws.check_external_changes();
    run_effects(&mut ws);

    assert_eq!(text(&ws), "agent b");
    let a_tab = &ws.tab_summaries()[0];
    assert!(a_tab.external_conflict && a_tab.dirty);
}

#[test]
fn a_check_result_arriving_after_an_edit_marks_a_conflict_instead_of_reloading() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "mine");
    let mut ws = open_all(&[&a]);

    fs::write(&a, "from agent").unwrap();
    ws.check_external_changes();
    let checked = perform(ws.take_effects());
    type_keys(&mut ws, "x");
    deliver(&mut ws, checked);

    // 行差分の要求は出るが、再読み込みはしない。
    assert!(
        ws.take_effects()
            .iter()
            .all(|effect| matches!(effect, WorkspaceEffect::LoadDocumentDiff { .. }))
    );
    assert!(ws.has_external_conflict());
    assert_eq!(text(&ws), "ine");
}

#[test]
fn a_reload_result_arriving_after_an_edit_does_not_overwrite_it() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "mine");
    let mut ws = open_all(&[&a]);

    fs::write(&a, "from agent").unwrap();
    ws.check_external_changes();
    let checked = perform(ws.take_effects());
    deliver(&mut ws, checked);
    let reload = ws.take_effects();
    type_keys(&mut ws, "x");
    deliver(&mut ws, perform(reload));

    assert!(ws.has_external_conflict());
    assert_eq!(text(&ws), "ine");
}

#[test]
fn forced_reload_discards_only_the_edits_made_before_it_was_requested() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "mine");
    let mut ws = open_all(&[&a]);

    type_keys(&mut ws, "x:e!\n");
    let reload = ws.take_effects();
    type_keys(&mut ws, "x");
    deliver(&mut ws, perform(reload));
    assert_eq!(text(&ws), "ne");
    assert!(!ws.has_external_conflict());

    press(&mut ws, ":e!\n");
    assert_eq!(text(&ws), "mine");
    assert!(!ws.document().is_dirty());
}

#[test]
fn a_reload_overtaken_by_a_newer_one_is_ignored() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "v1");
    let mut ws = open_all(&[&a]);

    type_keys(&mut ws, ":e\n");
    let older = perform(ws.take_effects());
    fs::write(&a, "v2 newer").unwrap();
    type_keys(&mut ws, ":e\n");
    let latest = perform(ws.take_effects());

    deliver(&mut ws, latest);
    deliver(&mut ws, older);
    assert_eq!(text(&ws), "v2 newer");
}

#[test]
fn a_check_requested_before_a_save_does_not_report_the_saved_file_as_changed() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "abc");
    let mut ws = open_all(&[&a]);

    ws.check_external_changes();
    let check = ws.take_effects();
    type_keys(&mut ws, "x:w\n");
    run_effects(&mut ws);
    // 保存後のディスクを、保存前の情報と比較した結果が届く。
    deliver(&mut ws, perform(check));

    assert!(ws.take_effects().is_empty());
    assert!(!ws.has_external_conflict());
    assert_eq!(text(&ws), "bc");
}

#[test]
fn results_for_a_closed_document_are_discarded() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a");
    let b = dir.file("b.txt", "b");
    let mut ws = open_all(&[&a, &b]);

    fs::write(&b, "from agent").unwrap();
    ws.check_external_changes();
    let checks = ws.take_effects();
    type_keys(&mut ws, ":bd\n");
    deliver(&mut ws, perform(checks));
    run_effects(&mut ws);

    assert_eq!(titles(&ws), ["a.txt"]);
    assert_eq!(text(&ws), "a");
}
