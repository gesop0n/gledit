//! 外部処理の完了前に、利用者の操作や別の要求が重なった場合の振る舞い（ADR-0009）。

use std::fs;

use super::Workspace;
use super::editing_tests::{TempDir, open, press, run_effects, type_keys};
use super::lifecycle_tests::{
    active_title, deliver, edit, open_all, perform, point, read, status, text, titles,
};
use crate::{Point, VimMode};

#[test]
fn a_failed_save_cancels_the_pending_close_even_if_the_queued_save_succeeds() {
    // 1つ目は失敗する保存を含む操作、2つ目はその完了前に予約する操作。
    for (first, then) in [
        (":wq {backup}\n", None),
        (":w {backup}\n", Some(":wqa\n")),
        (":w {backup}\n", Some(":qa!\n")),
    ] {
        let dir = TempDir::new();
        let a = dir.file("a.txt", "a1");
        let b = dir.file("b.txt", "b1");
        let backup = dir.file("backup.txt", "keep");
        let mut ws = open_all(&[&a, &b]);

        let command = first.replace("{backup}", &backup.display().to_string());
        type_keys(&mut ws, &format!("x{command}"));
        let failing = ws.take_effects();
        ws.save(false);
        type_keys(&mut ws, then.unwrap_or_default());
        deliver(&mut ws, perform(failing));
        run_effects(&mut ws);

        assert_eq!(read(&b), "1", "{first:?} {then:?}");
        assert_eq!(read(&backup), "keep", "{first:?} {then:?}");
        assert_eq!(titles(&ws), ["a.txt", "b.txt"], "{first:?} {then:?}");
        assert!(!ws.should_quit(), "{first:?} {then:?}");
        assert!(status(&ws).contains("add !"), "{first:?} {then:?}");
    }
}

#[test]
fn another_operation_cancels_a_forced_quit_that_is_waiting_for_a_save() {
    for keys in ["Ahi", "x", "d", "j", "u", ":bn\n", ":wq\n"] {
        let dir = TempDir::new();
        let a = dir.file("a.txt", "abc\ndef");
        let mut ws = open_all(&[&a]);

        type_keys(&mut ws, "x:w\n:qa!\n");
        let save = ws.take_effects();
        type_keys(&mut ws, keys);
        assert!(status(&ws).contains("Quit canceled"), "{keys:?}");
        deliver(&mut ws, perform(save));
        // `:wq` はあらためて終了を要求する。
        if keys != ":wq\n" {
            run_effects(&mut ws);
            assert!(!ws.should_quit(), "{keys:?}");
        }
    }

    let dir = TempDir::new();
    let a = dir.file("a.txt", "abc");
    let mut ws = open_all(&[&a]);
    type_keys(&mut ws, "x:w\n:qa!\n");
    ws.save(false);
    run_effects(&mut ws);
    assert!(!ws.should_quit());
}

#[test]
fn opening_and_closing_the_command_line_keeps_a_waiting_forced_quit() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "abc");
    let mut ws = open_all(&[&a]);

    type_keys(&mut ws, "x:w\n:qa!\n:qa\x1b");
    run_effects(&mut ws);
    assert!(ws.should_quit());
}

#[test]
fn closing_one_of_several_tabs_cancels_a_waiting_forced_quit() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a1");
    let b = dir.file("b.txt", "b1");
    let mut ws = open_all(&[&a, &b]);

    type_keys(&mut ws, "x:w\n:qa!\n:q!\n");
    run_effects(&mut ws);
    assert_eq!(titles(&ws), ["a.txt"]);
    assert!(!ws.should_quit());
}

#[test]
fn write_and_quit_stays_open_while_text_is_being_composed() {
    for command in [":wq\n", ":wqa\n"] {
        let dir = TempDir::new();
        let a = dir.file("a.txt", "abc");
        let mut ws = open_all(&[&a]);

        type_keys(&mut ws, &format!("x{command}"));
        let save = ws.take_effects();
        type_keys(&mut ws, "A");
        ws.update_composition("にほん", 0..9);
        deliver(&mut ws, perform(save));

        assert!(!ws.should_quit(), "{command:?}");
        assert_eq!(ws.composition().unwrap().text, "にほん", "{command:?}");
    }
}

#[test]
fn a_file_closed_while_saving_is_reopened_after_that_save() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a1");
    let b = dir.file("b.txt", "b1");
    let mut ws = open_all(&[&a, &b]);

    type_keys(&mut ws, "x:w!\n");
    let save = ws.take_effects();
    type_keys(&mut ws, &format!(":bd!\n:e {}\n", b.display()));
    // 保存より先に読み込みを実行できると、保存前の内容を開いてしまう。
    let others = perform(ws.take_effects());
    deliver(&mut ws, others);
    assert_eq!(titles(&ws), ["a.txt"]);

    deliver(&mut ws, perform(save));
    run_effects(&mut ws);
    assert_eq!(active_title(&ws), "b.txt");
    assert_eq!(text(&ws), "1");
    press(&mut ws, "x:w\n");
    assert_eq!(read(&b), "");
}

#[cfg(unix)]
#[test]
fn a_load_that_read_the_file_before_a_detached_save_is_not_shown() {
    use std::os::unix::fs::symlink;

    // 読み込み結果が、保存の完了より先に届く場合と後に届く場合。
    for load_arrives_first in [true, false] {
        let dir = TempDir::new();
        let a = dir.file("a.txt", "a1");
        let b = dir.file("b.txt", "b1");
        let link = dir.0.join("link.txt");
        symlink(&b, &link).unwrap();
        let mut ws = open_all(&[&a, &b]);

        type_keys(&mut ws, "x:w\n");
        let save = ws.take_effects();
        type_keys(&mut ws, &format!(":bd!\n:e {}\n", link.display()));
        let stale = perform(ws.take_effects());
        if load_arrives_first {
            deliver(&mut ws, stale);
            deliver(&mut ws, perform(save));
        } else {
            deliver(&mut ws, perform(save));
            deliver(&mut ws, stale);
        }
        run_effects(&mut ws);

        assert_eq!(titles(&ws), ["a.txt", "link.txt"], "{load_arrives_first}");
        assert_eq!(text(&ws), "1", "{load_arrives_first}");
    }
}

#[test]
fn a_write_to_a_path_with_a_detached_save_runs_after_it() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a1");
    let b = dir.file("b.txt", "b1");
    let mut ws = open_all(&[&a, &b]);

    type_keys(&mut ws, "x:w!\n");
    let older = ws.take_effects();
    type_keys(&mut ws, &format!(":bd!\n:w! {}\n:qa!\n", b.display()));
    // 同時に書き込める場合は、新しい内容を書いた後に古い内容が上書きする。
    let newer = perform(ws.take_effects());
    deliver(&mut ws, newer);
    deliver(&mut ws, perform(older));
    assert!(!ws.should_quit());
    run_effects(&mut ws);

    assert_eq!(read(&b), "a1");
    assert!(ws.should_quit());
}

#[test]
fn a_waiting_naming_save_keeps_its_name_when_written_again() {
    let dir = TempDir::new();
    let b = dir.file("b.txt", "b1");
    let mut ws = open_all(&[&b]);

    type_keys(&mut ws, "x:w\n");
    let older = ws.take_effects();
    type_keys(
        &mut ws,
        &format!(":bd!\ninew\x1b:w! {}\n:w!\n", b.display()),
    );
    deliver(&mut ws, perform(older));
    run_effects(&mut ws);

    assert_eq!(read(&b), "new\n");
    assert_eq!(titles(&ws), ["b.txt"]);
    assert!(!ws.document().is_dirty());
}

#[cfg(unix)]
#[test]
fn a_file_being_named_by_a_save_is_not_opened_twice_through_a_link() {
    use std::os::unix::fs::symlink;

    let dir = TempDir::new();
    fs::create_dir(dir.0.join("sub")).unwrap();
    symlink(dir.0.join("sub"), dir.0.join("alias")).unwrap();
    let mut ws = Workspace::new_in_directory(&dir.0);

    type_keys(&mut ws, "ix\x1b:w sub/new.txt\n");
    let save = ws.take_effects();
    type_keys(&mut ws, ":e alias/new.txt\n");
    let load = perform(ws.take_effects());
    deliver(&mut ws, load);
    deliver(&mut ws, perform(save));
    run_effects(&mut ws);

    assert_eq!(titles(&ws), ["new.txt"]);
}

#[cfg(unix)]
#[test]
fn writing_through_a_link_to_the_own_file_saves_the_buffer() {
    use std::os::unix::fs::symlink;

    let dir = TempDir::new();
    let a = dir.file("a.txt", "a1");
    let link = dir.0.join("link.txt");
    symlink(&a, &link).unwrap();
    let mut ws = open_all(&[&a]);

    press(&mut ws, &format!("x:w {}\n", link.display()));
    assert_eq!(read(&a), "1");
    assert!(!ws.document().is_dirty());
    assert_eq!(titles(&ws), ["a.txt"]);

    // 別の表記で保存しても、自分のファイルの外部変更は検出する。
    fs::write(&a, "from agent").unwrap();
    type_keys(&mut ws, &format!("x:w {}\n", link.display()));
    run_effects(&mut ws);
    assert!(status(&ws).contains("save aborted"));
    assert!(ws.has_external_conflict());
    assert_eq!(read(&a), "from agent");
}

#[cfg(unix)]
#[test]
fn writing_through_a_link_to_a_file_open_in_another_tab_is_refused() {
    use std::os::unix::fs::symlink;

    let dir = TempDir::new();
    let a = dir.file("a.txt", "a1");
    let b = dir.file("b.txt", "b1");
    let link = dir.0.join("link.txt");
    symlink(&a, &link).unwrap();
    let mut ws = open_all(&[&a, &b]);

    press(&mut ws, &format!(":w! {}\n", link.display()));
    assert!(status(&ws).contains("open in another tab"));
    assert_eq!(read(&a), "a1");
}

#[cfg(unix)]
#[test]
fn forced_edit_through_a_link_to_the_current_file_discards_the_changes() {
    use std::os::unix::fs::symlink;

    let dir = TempDir::new();
    let a = dir.file("a.txt", "a1");
    let link = dir.0.join("link.txt");
    symlink(&a, &link).unwrap();
    let mut ws = open_all(&[&a]);

    press(&mut ws, &format!("x:e! {}\n", link.display()));
    assert_eq!(text(&ws), "a1");
    assert!(!ws.document().is_dirty());
    assert_eq!(titles(&ws), ["a.txt"]);
}

#[test]
fn a_load_finishing_after_the_user_moved_on_opens_in_the_background() {
    for keys in ["gt", "gtgT", "A", ":ab", "v"] {
        let dir = TempDir::new();
        let a = dir.file("a.txt", "a");
        let b = dir.file("b.txt", "b");
        let c = dir.file("c.txt", "one\ntwo");
        let mut ws = open_all(&[&a, &b]);

        ws.open_path(&c, Some(2), None);
        let load = ws.take_effects();
        type_keys(&mut ws, keys);
        let before = (active_title(&ws), ws.vim().mode());
        deliver(&mut ws, perform(load));

        assert_eq!((active_title(&ws), ws.vim().mode()), before, "{keys:?}");
        assert_eq!(titles(&ws), ["a.txt", "b.txt", "c.txt"], "{keys:?}");
        assert!(status(&ws).contains("background"), "{keys:?}");
        ws.activate_view(ws.tabs()[2]);
        assert_eq!(point(&ws), Point::new(1, 0), "{keys:?}");
    }
}

#[test]
fn a_background_load_keeps_the_empty_buffer_being_edited() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a");
    let mut ws = Workspace::new();

    ws.open_path(&a, None, None);
    type_keys(&mut ws, "i");
    run_effects(&mut ws);

    assert_eq!(titles(&ws), ["[No Name]", "a.txt"]);
    assert_eq!(active_title(&ws), "[No Name]");
    assert_eq!(ws.vim().mode(), VimMode::Insert);
}

#[test]
fn an_external_change_is_applied_only_after_the_composition_ends() {
    for commit in [true, false] {
        let dir = TempDir::new();
        let a = dir.file("a.txt", "mine");
        let mut ws = open(&a, None, None);

        type_keys(&mut ws, "A");
        ws.update_composition("にほん", 0..9);
        fs::write(&a, "from agent").unwrap();
        ws.check_external_changes();
        run_effects(&mut ws);
        assert_eq!(ws.composition().unwrap().text, "にほん");
        assert_eq!(text(&ws), "mine");

        if commit {
            ws.ime_replace_text(None, "日本");
            run_effects(&mut ws);
            assert_eq!(text(&ws), "mine日本");
            assert!(ws.has_external_conflict());
        } else {
            ws.cancel_composition();
            run_effects(&mut ws);
            assert_eq!(text(&ws), "from agent");
            assert!(!ws.has_external_conflict());
        }
    }
}

#[test]
fn a_reload_arriving_during_composition_keeps_the_preedit_and_runs_again_later() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "mine");
    let mut ws = open(&a, None, None);

    fs::write(&a, "from agent").unwrap();
    ws.check_external_changes();
    let checked = perform(ws.take_effects());
    deliver(&mut ws, checked);
    let reload = ws.take_effects();
    type_keys(&mut ws, "A");
    ws.update_composition("にほん", 0..9);
    deliver(&mut ws, perform(reload));
    run_effects(&mut ws);
    assert_eq!(ws.composition().unwrap().text, "にほん");
    assert_eq!(text(&ws), "mine");

    ws.cancel_composition();
    run_effects(&mut ws);
    assert_eq!(text(&ws), "from agent");
}

#[test]
fn a_check_requested_during_a_save_or_reload_runs_after_it() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "mine");
    let mut ws = open(&a, None, None);

    type_keys(&mut ws, ":w\n");
    let saved = perform(ws.take_effects());
    fs::write(&a, "from agent").unwrap();
    ws.check_external_changes();
    deliver(&mut ws, saved);
    run_effects(&mut ws);
    assert_eq!(text(&ws), "from agent");

    edit(&mut ws, &a);
    type_keys(&mut ws, ":e\n");
    let reloaded = perform(ws.take_effects());
    fs::write(&a, "newer from agent").unwrap();
    ws.check_external_changes();
    deliver(&mut ws, reloaded);
    run_effects(&mut ws);
    assert_eq!(text(&ws), "newer from agent");

    // 保存の失敗の表示は、後から実行した確認の結果で置き換えない。
    type_keys(&mut ws, "x");
    fs::write(&a, "changed again").unwrap();
    type_keys(&mut ws, ":w\n");
    let failing = ws.take_effects();
    ws.check_external_changes();
    deliver(&mut ws, perform(failing));
    run_effects(&mut ws);
    assert!(status(&ws).contains("save aborted"));
}

#[cfg(unix)]
#[test]
fn writing_the_former_target_of_a_retargeted_link_writes_that_file() {
    use std::os::unix::fs::symlink;

    let dir = TempDir::new();
    let a = dir.file("a.txt", "abc");
    let b = dir.file("b.txt", "b1");
    let current = dir.0.join("current.txt");
    symlink(&a, &current).unwrap();
    let resolved_a = a.canonicalize().unwrap();
    let mut ws = open_all(&[&current]);

    // リンク先を指定しても、リンクが指している間は自分のファイルへの保存になる。
    press(&mut ws, &format!("x:w {}\n", resolved_a.display()));
    assert_eq!(read(&a), "bc");
    assert!(!ws.document().is_dirty());

    fs::remove_file(&current).unwrap();
    symlink(&b, &current).unwrap();
    press(&mut ws, &format!("x:w! {}\n", resolved_a.display()));
    assert_eq!(read(&a), "c");
    assert_eq!(read(&b), "b1");
    assert!(ws.document().is_dirty());
}

#[test]
fn a_load_finishing_between_the_keys_of_a_command_does_not_interrupt_it() {
    for (first, rest, expected, column) in [
        ("f", "c", "ab cd", 3),
        ("d", "w", "cd", 0),
        ("2", "x", " cd", 0),
    ] {
        let dir = TempDir::new();
        let a = dir.file("a.txt", "ab cd");
        let c = dir.file("c.txt", "new");
        let mut ws = open_all(&[&a]);

        ws.open_path(&c, None, None);
        let load = ws.take_effects();
        type_keys(&mut ws, first);
        deliver(&mut ws, perform(load));
        type_keys(&mut ws, rest);

        assert_eq!(active_title(&ws), "a.txt", "{first}{rest}");
        assert_eq!(text(&ws), expected, "{first}{rest}");
        assert_eq!(point(&ws), Point::new(0, column), "{first}{rest}");
        press(&mut ws, "gt");
        assert_eq!(text(&ws), "new", "{first}{rest}");
    }
}

#[test]
fn a_reload_finishing_after_a_failed_save_keeps_the_warning() {
    // 保存の失敗と、名前のないバッファがあるための一括保存の拒否。
    for (unnamed, warning) in [(false, "save aborted"), (true, "No file name")] {
        let dir = TempDir::new();
        let a = dir.file("a.txt", "a1");
        let b = dir.file("b.txt", "b1");
        let mut ws = Workspace::new();
        if unnamed {
            press(&mut ws, "ix\x1b");
        }
        edit(&mut ws, &a);
        edit(&mut ws, &b);
        press(&mut ws, "x");

        fs::write(&a, "agent a").unwrap();
        fs::write(&b, "agent b").unwrap();
        ws.check_external_changes();
        let checks = perform(ws.take_effects());
        deliver(&mut ws, checks);
        let reload = ws.take_effects();
        type_keys(&mut ws, ":wqa\n");
        let save = perform(ws.take_effects());
        deliver(&mut ws, save);
        deliver(&mut ws, perform(reload));

        assert!(status(&ws).contains(warning), "{}", status(&ws));
        press(&mut ws, "gT");
        assert_eq!(text(&ws), "agent a", "{warning}");
    }
}
