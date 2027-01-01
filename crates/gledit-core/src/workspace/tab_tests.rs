//! 同名タブの区別と、非表示タブの外部変更と削除からの保護（ADR-0011）の振る舞い。

use std::fs;

use super::Workspace;
use super::editing_tests::{TempDir, press, run_effects, type_keys};
use super::lifecycle_tests::{
    active_title, deliver, edit, open_all, perform, point, read, status, text, titles,
};
use crate::{Point, TabSummary};

fn tab(ws: &Workspace, index: usize) -> TabSummary {
    ws.tab_summaries().swap_remove(index)
}

fn check(ws: &mut Workspace) {
    ws.check_external_changes();
    run_effects(ws);
}

#[test]
fn tabs_with_the_same_file_name_show_the_shortest_distinguishing_parent() {
    let dir = TempDir::new();
    let paths = ["a/src/lib.rs", "b/src/lib.rs", "b/lib.rs", "main.rs"].map(|name| {
        let path = dir.0.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        dir.file(name, "")
    });
    let mut ws = open_all(&paths.each_ref().map(|path| path.as_path()));

    assert_eq!(
        titles(&ws),
        ["a/src/lib.rs", "b/src/lib.rs", "b/lib.rs", "main.rs"]
    );

    press(&mut ws, "1gt:bd\n1gt:bd\n");
    assert_eq!(titles(&ws), ["lib.rs", "main.rs"]);
}

#[test]
fn a_clean_hidden_tab_is_reloaded_silently_and_keeps_its_cursor() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "one\ntwo\nthree");
    let b = dir.file("b.txt", "b");
    let mut ws = open_all(&[&a, &b]);
    press(&mut ws, "gtjlgt");
    ws.open_path(&b, None, None);
    let before = status(&ws).to_string();

    fs::write(&a, "ONE\nTWO!\n").unwrap();
    check(&mut ws);

    assert_eq!(status(&ws), before);
    assert!(!tab(&ws, 0).external_conflict);
    press(&mut ws, "gt");
    assert_eq!(text(&ws), "ONE\nTWO!");
    assert_eq!(point(&ws), Point::new(1, 1));
}

#[test]
fn a_modified_hidden_tab_changed_on_disk_is_flagged_and_explains_itself_when_shown() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a1");
    let b = dir.file("b.txt", "b1");
    let mut ws = open_all(&[&a, &b]);
    press(&mut ws, "gtxgt");

    fs::write(&a, "from agent").unwrap();
    check(&mut ws);

    let hidden = tab(&ws, 0);
    assert!(hidden.external_conflict && !hidden.deleted);
    assert!(status(&ws).contains("Conflict in another tab"));
    assert!(status(&ws).contains("a.txt"));

    type_keys(&mut ws, "gt");
    assert_eq!(text(&ws), "1");
    assert!(status(&ws).contains(":e!") && status(&ws).contains(":w!"));
}

#[test]
fn reloading_the_shown_tab_keeps_the_notice_about_another_tab() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a1");
    let b = dir.file("b.txt", "b1");
    let mut ws = open_all(&[&a, &b]);
    press(&mut ws, "gtxgt");

    // 非表示タブの通知の後に、表示中のタブの再読み込みが終わる。
    fs::write(&a, "agent a").unwrap();
    fs::write(&b, "agent b").unwrap();
    check(&mut ws);

    assert_eq!(text(&ws), "agent b");
    assert!(status(&ws).contains("Reloaded from disk"));
    assert!(status(&ws).contains("Conflict in another tab"));
}

#[test]
fn a_notice_about_another_tab_does_not_replace_a_save_failure() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a1");
    let b = dir.file("b.txt", "b1");
    let mut ws = open_all(&[&a, &b]);
    press(&mut ws, "gtxgt");

    fs::write(&b, "agent b").unwrap();
    press(&mut ws, "x:w\n");
    fs::write(&a, "agent a").unwrap();
    check(&mut ws);

    assert!(status(&ws).contains("save aborted"));
    assert!(tab(&ws, 0).external_conflict);
}

#[test]
fn a_deleted_hidden_file_keeps_its_tab_until_it_is_recreated_or_closed_by_force() {
    for (keys, recreated) in [(":w!\n", true), (":bd!\n", false)] {
        let dir = TempDir::new();
        let a = dir.file("a.txt", "a1");
        let b = dir.file("b.txt", "b1");
        let mut ws = open_all(&[&a, &b]);

        fs::remove_file(&a).unwrap();
        check(&mut ws);
        assert_eq!(titles(&ws), ["a.txt", "b.txt"]);
        assert!(tab(&ws, 0).deleted);
        assert!(status(&ws).contains("Deleted on disk in another tab"));

        press(&mut ws, "gt");
        assert!(ws.is_deleted_on_disk());
        assert!(status(&ws).contains(":w!") && status(&ws).contains(":bd!"));
        press(&mut ws, ":bd\n:q\n");
        assert_eq!(titles(&ws), ["a.txt", "b.txt"]);

        press(&mut ws, keys);
        assert_eq!(a.exists(), recreated, "{keys:?}");
        assert!(
            ws.tab_summaries().iter().all(|tab| !tab.deleted),
            "{keys:?}"
        );
    }
}

#[test]
fn quitting_is_refused_while_a_deleted_file_exists_only_in_the_editor() {
    for command in [":qa\n", ":wqa\n"] {
        let dir = TempDir::new();
        let a = dir.file("a.txt", "a1");
        let b = dir.file("b.txt", "b1");
        let mut ws = open_all(&[&a, &b]);
        fs::remove_file(&a).unwrap();
        check(&mut ws);

        press(&mut ws, command);
        assert!(!ws.should_quit(), "{command:?}");
        assert!(status(&ws).contains("deleted"), "{command:?}");
        assert!(!ws.request_quit(), "{command:?}");
    }

    for command in [":qa!\n", ":wqa!\n"] {
        let dir = TempDir::new();
        let a = dir.file("a.txt", "a1");
        let mut ws = open_all(&[&a]);
        fs::remove_file(&a).unwrap();
        check(&mut ws);

        press(&mut ws, command);
        assert!(ws.should_quit(), "{command:?}");
    }
}

#[test]
fn a_deleted_file_that_comes_back_is_no_longer_marked() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a1");
    let b = dir.file("b.txt", "b1");
    let mut ws = open_all(&[&a, &b]);
    fs::remove_file(&a).unwrap();
    check(&mut ws);

    fs::write(&a, "restored").unwrap();
    check(&mut ws);

    assert!(!tab(&ws, 0).deleted);
    press(&mut ws, "gt");
    assert_eq!(text(&ws), "restored");
}

#[test]
fn the_newly_shown_tab_explains_its_state_after_closing_the_active_one() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a1");
    let b = dir.file("b.txt", "b1");
    let mut ws = Workspace::new();
    edit(&mut ws, &a);
    edit(&mut ws, &b);
    fs::remove_file(&a).unwrap();
    check(&mut ws);

    type_keys(&mut ws, ":bd\n");

    assert_eq!(active_title(&ws), "a.txt");
    assert!(status(&ws).contains("File deleted on disk"));
    assert_eq!(read(&b), "b1");
}

#[test]
fn quitting_does_not_offer_to_recreate_a_hidden_file_from_the_shown_tab() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a1");
    let b = dir.file("b.txt", "b1");
    let mut ws = open_all(&[&a, &b]);
    press(&mut ws, "x");
    fs::remove_file(&a).unwrap();
    check(&mut ws);

    press(&mut ws, ":qa\n");
    let warning = status(&ws).to_string();
    assert!(warning.contains("a.txt was deleted on disk"), "{warning}");
    assert!(warning.contains("switch to that tab"), "{warning}");
    assert!(warning.contains("unsaved changes in b.txt"), "{warning}");
    assert!(warning.contains(":qa!"), "{warning}");
    assert!(!warning.contains(":w!"), "{warning}");
    assert!(!ws.request_quit());
    assert_eq!(status(&ws), warning);

    press(&mut ws, ":wqa\n");
    assert!(!ws.should_quit());
    assert!(status(&ws).contains("switch to that tab"));
    assert!(!status(&ws).contains(":w!"));

    press(&mut ws, "gt:qa\n");
    assert!(status(&ws).contains(":w! to recreate"));
}

#[test]
fn an_aborted_save_of_a_hidden_tab_asks_to_switch_to_it_first() {
    for delete in [true, false] {
        let dir = TempDir::new();
        let a = dir.file("a.txt", "a1");
        let b = dir.file("b.txt", "b1");
        let mut ws = open_all(&[&a, &b]);
        press(&mut ws, "gtxgt");
        if delete {
            fs::remove_file(&a).unwrap();
        } else {
            fs::write(&a, "agent").unwrap();
        }

        press(&mut ws, ":wa\n");

        assert!(status(&ws).contains("a.txt"), "{delete}");
        assert!(status(&ws).contains("switch to that tab"), "{delete}");
    }
}

#[test]
fn notices_follow_tabs_whose_files_return_to_the_saved_content() {
    for restored in ["a1", "new content"] {
        let dir = TempDir::new();
        let a = dir.file("a.txt", "a1");
        let b = dir.file("b.txt", "b1");
        let c = dir.file("c.txt", "c1");
        let mut ws = open_all(&[&a, &b, &c]);
        press(&mut ws, "2gt");
        fs::remove_file(&a).unwrap();
        fs::remove_file(&c).unwrap();
        check(&mut ws);

        fs::write(&c, "c1").unwrap();
        check(&mut ws);
        assert_eq!(status(&ws), "Deleted on disk in another tab: a.txt");

        fs::write(&a, restored).unwrap();
        check(&mut ws);
        assert_eq!(ws.status_message(), None, "{restored}");
    }
}

#[test]
fn the_shown_tabs_guidance_goes_away_when_the_external_change_is_reverted() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a1");
    let mut ws = open_all(&[&a]);
    press(&mut ws, "x");
    fs::write(&a, "agent").unwrap();
    check(&mut ws);
    assert!(status(&ws).contains(":e!"));

    fs::write(&a, "a1").unwrap();
    check(&mut ws);

    assert_eq!(ws.status_message(), None);
}

#[test]
fn a_recovered_tab_does_not_clear_a_save_failure() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a1");
    let b = dir.file("b.txt", "b1");
    let mut ws = open_all(&[&a, &b]);
    fs::remove_file(&a).unwrap();
    check(&mut ws);
    fs::write(&b, "agent").unwrap();
    press(&mut ws, "x:w\n");

    fs::write(&a, "a1").unwrap();
    check(&mut ws);

    assert!(!tab(&ws, 0).deleted);
    assert!(status(&ws).contains("save aborted"));
}

#[test]
fn the_shown_tab_and_another_tab_are_both_reported_in_either_arrival_order() {
    for reverse in [false, true] {
        let dir = TempDir::new();
        let a = dir.file("a.txt", "a1");
        let b = dir.file("b.txt", "b1");
        let mut ws = open_all(&[&a, &b]);
        press(&mut ws, "gtxgtx");
        fs::remove_file(&a).unwrap();
        fs::write(&b, "agent").unwrap();

        ws.check_external_changes();
        let mut events = perform(ws.take_effects());
        if reverse {
            events.reverse();
        }
        deliver(&mut ws, events);

        let notice = status(&ws);
        assert!(notice.contains(":e!"), "{notice}");
        assert!(
            notice.contains("Deleted on disk in another tab: a.txt"),
            "{notice}"
        );

        press(&mut ws, "gt");
        let notice = status(&ws);
        assert!(notice.contains(":bd!"), "{notice}");
        assert!(
            notice.contains("Conflict in another tab: b.txt"),
            "{notice}"
        );
    }
}

#[test]
fn an_aborted_save_warning_follows_the_file_that_is_restored() {
    for (restored, expected) in [
        (
            "agent",
            Some("File changed on disk; save aborted (:w! to overwrite, :e! to reload)"),
        ),
        ("a1", None),
    ] {
        let dir = TempDir::new();
        let a = dir.file("a.txt", "a1");
        let mut ws = open_all(&[&a]);
        press(&mut ws, "x");
        fs::remove_file(&a).unwrap();
        press(&mut ws, ":w\n");
        assert!(status(&ws).contains(":w! to recreate"));

        fs::write(&a, restored).unwrap();
        check(&mut ws);

        assert_eq!(ws.status_message(), expected, "{restored}");
    }
}

#[test]
fn a_failure_listed_after_an_aborted_save_warning_outlives_the_warning() {
    const CHANGED: &str = "File changed on disk; save aborted (:w! to overwrite, :e! to reload)";
    const FAILURE: &str = "Empty search pattern";
    for (restored, warning) in [("agent", Some(CHANGED)), ("a1", None)] {
        let dir = TempDir::new();
        let a = dir.file("a.txt", "a1");
        let mut ws = open_all(&[&a]);
        press(&mut ws, "x");
        fs::remove_file(&a).unwrap();
        press(&mut ws, ":w\n");
        press(&mut ws, ":replace//y\n");
        assert!(status(&ws).contains(":w! to recreate"), "{}", status(&ws));

        fs::write(&a, restored).unwrap();
        check(&mut ws);

        let expected = match warning {
            Some(warning) => format!("{warning}; {FAILURE}"),
            None => FAILURE.to_string(),
        };
        assert_eq!(status(&ws), expected, "{restored}");

        // 次のコマンドを入力し始めると、理由だけが消える。
        press(&mut ws, ":");
        assert_eq!(status(&ws), warning.unwrap_or_default(), "{restored}");
    }
}

#[test]
fn an_aborted_save_warning_of_a_hidden_tab_follows_its_restored_file() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a1");
    let b = dir.file("b.txt", "b1");
    let mut ws = open_all(&[&a, &b]);
    press(&mut ws, "gtxgt");
    fs::remove_file(&a).unwrap();
    press(&mut ws, ":wa\n");

    fs::write(&a, "agent").unwrap();
    check(&mut ws);

    let warning = status(&ws);
    assert!(warning.contains("a.txt"), "{warning}");
    assert!(
        warning.contains("File changed on disk; save aborted (switch to that tab"),
        "{warning}"
    );
}

#[test]
fn clearing_an_aborted_save_warning_shows_the_warnings_it_was_hiding() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a1");
    let b = dir.file("b.txt", "b1");
    let mut ws = open_all(&[&b, &a]);
    press(&mut ws, "x");
    fs::remove_file(&a).unwrap();
    press(&mut ws, ":w\n");
    fs::remove_file(&b).unwrap();
    check(&mut ws);
    assert!(status(&ws).contains("save aborted"));

    fs::write(&a, "a1").unwrap();
    check(&mut ws);

    assert_eq!(status(&ws), "Deleted on disk in another tab: b.txt");
}

#[test]
fn a_reload_after_an_aborted_save_replaces_its_warning() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a1");
    let mut ws = open_all(&[&a]);
    fs::remove_file(&a).unwrap();
    press(&mut ws, ":w\n");

    fs::write(&a, "agent").unwrap();
    check(&mut ws);

    assert_eq!(text(&ws), "agent");
    assert_eq!(status(&ws), "Reloaded from disk");
}

#[test]
fn a_refusal_over_a_deleted_file_goes_away_when_the_file_is_restored() {
    // 表示中のタブ、タブの切り替え、断られる操作。`None` は `Cmd+Q`。
    for (switch, command) in [
        ("", Some(":qa\n")),
        ("", Some(":wqa\n")),
        ("", None),
        ("x", Some(":qa\n")),
        ("gt", Some(":bd\n")),
        ("gt", Some(":q\n")),
    ] {
        let dir = TempDir::new();
        let a = dir.file("a.txt", "a1");
        let b = dir.file("b.txt", "b1");
        let mut ws = open_all(&[&a, &b]);
        fs::remove_file(&a).unwrap();
        check(&mut ws);
        press(&mut ws, switch);
        match command {
            Some(command) => press(&mut ws, command),
            None => assert!(!ws.request_quit()),
        }
        assert!(status(&ws).contains("deleted on disk"), "{command:?}");

        fs::write(&a, "a1").unwrap();
        check(&mut ws);

        assert_eq!(ws.status_message(), None, "{switch}{command:?}");
    }
}

#[test]
fn an_automatic_reload_that_fails_does_not_replace_a_save_failure() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a1");
    let b = dir.file("b.txt", "b1");
    let mut ws = open_all(&[&a, &b]);
    fs::write(&b, "agent").unwrap();
    press(&mut ws, "x:w\n");
    let warning = status(&ws).to_string();
    assert!(warning.contains("save aborted"), "{warning}");

    fs::write(&a, [0xff, 0xfe, 0x00]).unwrap();
    check(&mut ws);

    assert_eq!(status(&ws), warning);
    assert!(tab(&ws, 0).external_conflict);
}

#[test]
fn a_conflict_over_a_file_the_buffer_never_created_ends_when_that_file_is_removed() {
    // 食い違いに気付くのは、外部変更の確認か保存のどちらか。
    for found_by_saving in [false, true] {
        let dir = TempDir::new();
        let path = dir.0.join("new.txt");
        let mut ws = open_all(&[&path]);
        press(&mut ws, "imine\x1b");
        fs::write(&path, "theirs").unwrap();
        if found_by_saving {
            press(&mut ws, ":w\n");
        } else {
            check(&mut ws);
        }
        assert!(tab(&ws, 0).external_conflict, "{found_by_saving}");

        fs::remove_file(&path).unwrap();
        check(&mut ws);

        assert!(!tab(&ws, 0).external_conflict, "{found_by_saving}");
        assert_eq!(ws.status_message(), None, "{found_by_saving}");
        press(&mut ws, ":w\n");
        assert_eq!(read(&path), "mine\n", "{found_by_saving}");
    }
}
