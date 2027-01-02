//! プロジェクト横断置換（ADR-0058）の振る舞い。

use std::fs;
use std::path::Path;

use super::Workspace;
use super::editing_tests::{TempDir, press, run_effects};
use super::lifecycle_tests::{deliver, edit, perform, read, status, text};
use crate::{
    KeyEvent, MULTI_FILE_EDIT_COUNT_LIMIT, MULTI_FILE_EDIT_FILE_LIMIT,
    MULTI_FILE_EDIT_FILE_SIZE_LIMIT, Overlay, ReplacePreview, ReplacePreviewId, VimMode,
    VimOutcome, WorkspaceEvent,
};

/// `files` を持つGitリポジトリを作り、`opened` を順に開いた、そのディレクトリのワークスペース。
fn project(files: &[(&str, &str)], opened: &[&str]) -> (TempDir, Workspace) {
    let dir = TempDir::new();
    fs::create_dir(dir.0.join(".git")).unwrap();
    for (name, content) in files {
        let path = dir.0.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }
    let mut ws = Workspace::new_in_directory(&dir.0);
    for name in opened {
        edit(&mut ws, &dir.0.join(name));
    }
    (dir, ws)
}

fn replace(ws: &mut Workspace, arguments: &str) {
    press(ws, &format!(":replace{arguments}\n"));
}

/// `<Space>/` で `query` を入力する。
fn grep(ws: &mut Workspace, query: &str) {
    press(ws, " /");
    press(ws, query);
}

fn ctrl(ws: &mut Workspace, ch: char) -> VimOutcome {
    let outcome = ws.handle_key(KeyEvent::ctrl_char(ch));
    run_effects(ws);
    outcome
}

#[track_caller]
fn preview(ws: &Workspace) -> ReplacePreview {
    assert_eq!(
        ws.overlay(),
        Some(Overlay::ReplacePreview),
        "{}",
        status(ws)
    );
    ws.replace_preview().cloned().unwrap()
}

/// `(ラベル, 置き換えの数, 開いている文書)`。
fn files(preview: &ReplacePreview) -> Vec<(&str, usize, bool)> {
    preview
        .files
        .iter()
        .map(|file| (file.label.as_str(), file.changes, file.open))
        .collect()
}

/// ファイルの抜粋の、置き換える前と後の行。
fn lines(preview: &ReplacePreview, file: usize) -> Vec<(usize, &str, &str)> {
    preview.files[file]
        .samples
        .iter()
        .map(|sample| {
            (
                sample.line,
                sample.before.text.as_str(),
                sample.after.text.as_str(),
            )
        })
        .collect()
}

#[track_caller]
fn assert_rejected(ws: &Workspace, reason: &str) {
    assert_eq!(ws.overlay(), None);
    assert!(ws.multi_file_edit_preview().is_none());
    assert!(
        status(ws).starts_with("Replace canceled, nothing changed:") && status(ws).contains(reason),
        "{}",
        status(ws)
    );
}

#[test]
fn a_replace_previews_open_and_unopened_files_and_applies_them_after_confirmation() {
    let (dir, mut ws) = project(
        &[
            ("open.txt", "old one\nkeep\nold two old\n"),
            ("sub/closed.txt", "the old value\n"),
            ("other.txt", "nothing\n"),
        ],
        &["open.txt"],
    );

    replace(&mut ws, "/old/new");
    let shown = preview(&ws);

    assert_eq!(
        files(&shown),
        [("open.txt", 3, true), ("sub/closed.txt", 1, false)]
    );
    assert_eq!(shown.change_count(), 4);
    assert_eq!(
        lines(&shown, 0),
        [(1, "old one", "new one"), (3, "old two old", "new two new")]
    );
    assert_eq!(shown.files[0].samples[1].before.highlights, [0..3, 8..11]);
    assert_eq!(shown.files[0].samples[1].after.highlights, [0..3, 8..11]);
    assert_eq!(
        shown.warning.as_deref(),
        Some("1 unopened file will be saved directly and cannot be undone with u")
    );
    assert_eq!(read(&dir.0.join("sub/closed.txt")), "the old value\n");

    press(&mut ws, "y");

    assert_eq!(ws.overlay(), None);
    assert_eq!(status(&ws), "Edited 2 files (1 saved, 1 unsaved)");
    assert_eq!(read(&dir.0.join("sub/closed.txt")), "the new value\n");
    assert_eq!(text(&ws), "new one\nkeep\nnew two new");
    assert_eq!(
        read(&dir.0.join("open.txt")),
        "old one\nkeep\nold two old\n"
    );
    assert!(ws.document().is_dirty());
    press(&mut ws, "u");
    assert_eq!(text(&ws), "old one\nkeep\nold two old");
}

#[test]
fn a_regex_replace_expands_captures_and_matches_empty_ranges() {
    let (dir, mut ws) = project(&[("a.txt", "width=10\nheight=20\n")], &[]);

    replace(&mut ws, r"/(?P<key>\w+)=(\d+)/$2 ${key} $$/r");
    press(&mut ws, "\n");

    assert_eq!(read(&dir.0.join("a.txt")), "10 width $\n20 height $\n");

    replace(&mut ws, "/^/> /r");
    let shown = preview(&ws);
    assert_eq!(files(&shown), [("a.txt", 2, false)]);
    assert!(shown.files[0].samples[0].before.highlights.is_empty());
    assert_eq!(
        shown.files[0].samples[0].after.highlights,
        std::slice::from_ref(&(0..2))
    );
    press(&mut ws, "y");

    assert_eq!(read(&dir.0.join("a.txt")), "> 10 width $\n> 20 height $\n");
}

#[test]
fn case_is_smart_by_default_and_the_flags_override_it() {
    for (arguments, expected) in [
        ("/abc/x", "x x x\n"),
        ("/Abc/x", "abc x ABC\n"),
        ("/Abc/x/i", "x x x\n"),
        ("/abc/x/I", "x Abc ABC\n"),
        ("#abc#x#", "x x x\n"),
    ] {
        let (dir, mut ws) = project(&[("a.txt", "abc Abc ABC\n")], &[]);

        replace(&mut ws, arguments);
        press(&mut ws, "y");

        assert_eq!(read(&dir.0.join("a.txt")), expected, "{arguments}");
    }
}

#[test]
fn ctrl_h_in_the_grep_picker_takes_over_the_query_and_the_regex_toggle() {
    let (dir, mut ws) = project(&[("a.txt", "v1.0 v1x0\n")], &[]);
    grep(&mut ws, "v1.0");

    assert_eq!(ctrl(&mut ws, 'h'), VimOutcome::Consumed);

    assert_eq!(ws.overlay(), None);
    assert_eq!(ws.vim().mode(), VimMode::Command);
    assert_eq!(ws.project_replacement_target(), Some(("v1.0", false)));
    press(&mut ws, "v2/$1\n");
    press(&mut ws, "y");
    assert_eq!(read(&dir.0.join("a.txt")), "v2/$1 v1x0\n");

    grep(&mut ws, r"v(\d)x");
    ctrl(&mut ws, 'r');
    ctrl(&mut ws, 'h');
    assert_eq!(ws.project_replacement_target(), Some((r"v(\d)x", true)));
    press(&mut ws, "w$1-\n");
    press(&mut ws, "y");
    assert_eq!(read(&dir.0.join("a.txt")), "v2/$1 w1-0\n");
}

#[test]
fn composing_text_keeps_ctrl_h_and_enter_in_the_input_method() {
    let (dir, mut ws) = project(&[("a.txt", "日本\n")], &[]);
    press(&mut ws, " /");
    ws.ime_replace_and_mark_text(None, "にほん", None);

    assert_eq!(ctrl(&mut ws, 'h'), VimOutcome::PassToIme);
    assert_eq!(ws.overlay(), Some(Overlay::GrepPicker));

    ws.ime_replace_text(None, "日本");
    run_effects(&mut ws);
    ctrl(&mut ws, 'h');
    ws.ime_replace_and_mark_text(None, "にっぽん", None);
    assert_eq!(ws.handle_key(KeyEvent::enter()), VimOutcome::PassToIme);
    assert_eq!(ws.project_replacement_target(), Some(("日本", false)));

    ws.ime_replace_text(None, "ニッポン");
    press(&mut ws, "\n");
    press(&mut ws, "y");
    assert_eq!(read(&dir.0.join("a.txt")), "ニッポン\n");
}

#[test]
fn ctrl_h_without_a_usable_pattern_stays_in_the_grep_picker() {
    let (_dir, mut ws) = project(&[("a.txt", "(\n")], &[]);
    press(&mut ws, " /");

    ctrl(&mut ws, 'h');
    assert_eq!(ws.overlay(), Some(Overlay::GrepPicker));
    assert_eq!(status(&ws), "Type a search pattern before Ctrl+h");

    press(&mut ws, "(");
    ctrl(&mut ws, 'r');
    ctrl(&mut ws, 'h');
    assert_eq!(ws.overlay(), Some(Overlay::GrepPicker));
    assert!(status(&ws).starts_with("Invalid regex"), "{}", status(&ws));
}

#[test]
fn an_invalid_command_reports_the_reason_without_searching() {
    let (_dir, mut ws) = project(&[("a.txt", "a\n")], &[]);

    for (arguments, reason) in [
        ("/a", "Missing '/' after the search pattern"),
        ("//b", "Empty search pattern"),
        ("/a/b/c", "Unknown substitute flag: c"),
        ("/(/b/r", "Replace canceled, nothing changed: Invalid regex"),
    ] {
        press(&mut ws, &format!(":replace{arguments}"));
        press(&mut ws, "\n");

        assert_eq!(ws.overlay(), None, "{arguments}");
        assert!(status(&ws).starts_with(reason), "{}", status(&ws));
    }
}

#[test]
fn every_match_is_collected_beyond_the_grep_limit() {
    let many = "x\n".repeat(crate::GREP_HIT_LIMIT + 500);
    let (dir, mut ws) = project(&[("a.txt", &many), ("b.txt", "x\n")], &[]);

    replace(&mut ws, "/x/y");

    let shown = preview(&ws);
    assert_eq!(shown.change_count(), crate::GREP_HIT_LIMIT + 501);
    assert_eq!(shown.files[0].samples.len(), 3);
    press(&mut ws, "y");
    assert_eq!(read(&dir.0.join("a.txt")), many.replace('x', "y"));
    assert_eq!(read(&dir.0.join("b.txt")), "y\n");
}

#[test]
fn exceeding_a_limit_changes_no_file() {
    let too_many = "x".repeat(MULTI_FILE_EDIT_COUNT_LIMIT);
    let too_large = format!("x\n{}", "-".repeat(MULTI_FILE_EDIT_FILE_SIZE_LIMIT));
    for (name, content, reason) in [
        ("z.txt", &too_many, "more than 100000 matches"),
        ("z.txt", &too_large, "z.txt: file is larger than 8 MiB"),
    ] {
        let (dir, mut ws) = project(&[("a.txt", "x\n"), (name, content)], &["a.txt"]);

        replace(&mut ws, "/x/y");

        assert_rejected(&ws, reason);
        assert_eq!(read(&dir.0.join("a.txt")), "x\n");
        assert_eq!(text(&ws), "x");
    }

    let names: Vec<String> = (0..=MULTI_FILE_EDIT_FILE_LIMIT)
        .map(|index| format!("{index}.txt"))
        .collect();
    let contents: Vec<(&str, &str)> = names.iter().map(|name| (name.as_str(), "x\n")).collect();
    let (dir, mut ws) = project(&contents, &[]);
    replace(&mut ws, "/x/y");
    assert_rejected(&ws, "more than 1000 files would change");
    assert_eq!(read(&dir.0.join("0.txt")), "x\n");
}

#[test]
fn ignored_binary_and_non_utf8_files_and_large_files_without_a_match_are_left_alone() {
    let large = "-\n".repeat(MULTI_FILE_EDIT_FILE_SIZE_LIMIT / 2 + 1);
    let (dir, mut ws) = project(
        &[
            (".gitignore", "ignored.txt\n"),
            ("ignored.txt", "q\n"),
            ("binary.dat", "q\0\n"),
            ("large.txt", &large),
            ("a.txt", "q\n"),
        ],
        &[],
    );
    fs::write(dir.0.join("latin1.txt"), b"q\xe9\n").unwrap();

    replace(&mut ws, "/q/y");

    assert_eq!(files(&preview(&ws)), [("a.txt", 1, false)]);
    press(&mut ws, "y");
    assert_eq!(read(&dir.0.join("a.txt")), "y\n");
    assert_eq!(read(&dir.0.join("ignored.txt")), "q\n");
    assert_eq!(fs::read(dir.0.join("latin1.txt")).unwrap(), b"q\xe9\n");
}

#[test]
fn no_match_is_reported_without_a_preview() {
    let (_dir, mut ws) = project(&[("a.txt", "abc\n")], &[]);

    replace(&mut ws, "/zzz/y");
    assert_eq!(ws.overlay(), None);
    assert_eq!(status(&ws), "No matches for zzz");

    replace(&mut ws, "/abc/abc");
    assert_eq!(ws.overlay(), None);
    assert_eq!(
        status(&ws),
        "Nothing to change: the replacement equals every match"
    );
}

#[test]
fn unsaved_text_of_open_documents_is_searched_instead_of_the_file() {
    let (dir, mut ws) = project(&[("a.txt", "saved\n")], &["a.txt"]);
    press(&mut ws, "ccedited x\x1b");
    edit(&mut ws, &dir.0.join("new.txt"));
    press(&mut ws, "inew x\x1b");

    replace(&mut ws, "/x/y");

    assert_eq!(
        files(&preview(&ws)),
        [("a.txt", 1, true), ("new.txt", 1, true)]
    );
    assert_eq!(preview(&ws).warning, None);
    press(&mut ws, "y");
    assert_eq!(text(&ws), "new y");
    assert!(!dir.0.join("new.txt").exists());
    assert_eq!(read(&dir.0.join("a.txt")), "saved\n");
}

#[test]
fn keys_cancel_or_scroll_the_preview_without_reaching_the_editor() {
    let (dir, mut ws) = project(&[("a.txt", "x\n")], &["a.txt"]);

    for cancel in ["n", "q", "\x1b"] {
        replace(&mut ws, "/x/y");
        preview(&ws);
        assert!(!ws.accepts_text_input());

        press(&mut ws, "iddj:u");
        assert_eq!(ws.vim().mode(), VimMode::Normal);
        assert_eq!(text(&ws), "x");
        press(&mut ws, cancel);

        assert_eq!(ws.overlay(), None);
        assert!(ws.multi_file_edit_preview().is_none());
        assert_eq!(status(&ws), "Replace canceled, nothing changed");
    }
    assert_eq!(read(&dir.0.join("a.txt")), "x\n");
}

#[test]
fn preview_scrolling_stays_within_the_rows_and_moves_by_half_a_page() {
    let (_dir, mut ws) = project(&[("a.txt", "x\n")], &[]);
    replace(&mut ws, "/x/y");
    assert_eq!(ws.fit_replace_preview(30, 10), 0);

    press(&mut ws, "jj");
    assert_eq!(ws.fit_replace_preview(30, 10), 2);
    ctrl(&mut ws, 'd');
    assert_eq!(ws.fit_replace_preview(30, 10), 7);
    press(&mut ws, "k");
    assert_eq!(ws.fit_replace_preview(30, 10), 6);
    ws.scroll_replace_preview(100);
    assert_eq!(ws.fit_replace_preview(30, 10), 20);
    ctrl(&mut ws, 'u');
    ws.scroll_replace_preview(-100);
    assert_eq!(ws.fit_replace_preview(30, 10), 0);
}

#[test]
fn escape_cancels_the_search_and_other_keys_do_not_wait_for_the_preview() {
    let (dir, mut ws) = project(&[("a.txt", "x\n")], &[]);
    for key in ":replace/x/y".chars() {
        press(&mut ws, &key.to_string());
    }
    ws.handle_key(KeyEvent::enter());
    let search = ws.take_effects();

    // 走査の結果を待つ間に打ったキーは、後から表示するプレビューを確定しない。
    ws.handle_key(KeyEvent::char('y'));
    ws.handle_key(KeyEvent::enter());
    ws.handle_key(KeyEvent::escape());
    deliver(&mut ws, perform(search));
    run_effects(&mut ws);

    assert_eq!(ws.overlay(), None);
    assert_eq!(status(&ws), "Replace canceled, nothing changed");
    assert_eq!(read(&dir.0.join("a.txt")), "x\n");
}

#[test]
fn a_file_changed_between_the_search_and_the_plan_cancels_the_replace() {
    let (dir, mut ws) = project(&[("a.txt", "x\n")], &[]);
    press(&mut ws, ":replace/x/y");
    ws.handle_key(KeyEvent::enter());
    let scanned = perform(ws.take_effects());

    fs::write(dir.0.join("a.txt"), "x x\n").unwrap();
    deliver(&mut ws, scanned);
    run_effects(&mut ws);

    assert_rejected(&ws, "files changed during the search");
    assert_eq!(read(&dir.0.join("a.txt")), "x x\n");
}

#[test]
fn a_file_changed_after_the_preview_is_not_overwritten() {
    let (dir, mut ws) = project(&[("a.txt", "x\n"), ("b.txt", "x\n")], &[]);
    replace(&mut ws, "/x/y");

    fs::write(dir.0.join("b.txt"), "external x\n").unwrap();
    press(&mut ws, "y");

    assert_eq!(
        status(&ws),
        "Edit canceled, nothing changed: b.txt: file changed on disk"
    );
    assert_eq!(read(&dir.0.join("a.txt")), "x\n");
    assert_eq!(read(&dir.0.join("b.txt")), "external x\n");
}

#[test]
fn a_reloaded_document_closes_the_preview() {
    let (dir, mut ws) = project(&[("a.txt", "x\n")], &["a.txt"]);
    replace(&mut ws, "/x/y");
    let id = preview(&ws).id;

    fs::write(dir.0.join("a.txt"), "reloaded x\n").unwrap();
    ws.check_external_changes();
    run_effects(&mut ws);

    assert_rejected(&ws, "buffers changed");
    assert!(!ws.apply_project_replace(id));
    assert_eq!(text(&ws), "reloaded x");
}

#[test]
fn only_the_previewed_plan_can_be_applied() {
    let (dir, mut ws) = project(&[("a.txt", "x\n")], &[]);
    replace(&mut ws, "/x/y");
    let first = preview(&ws).id;
    assert!(ws.cancel_project_replace());
    replace(&mut ws, "/x/z");
    let second = preview(&ws).id;

    assert_ne!(first, second);
    // 識別子を照合しない汎用の適用は、置換の計画を適用しない。
    assert!(!ws.apply_multi_file_edit());
    assert!(!ws.apply_project_replace(first));
    assert!(!ws.apply_project_replace(ReplacePreviewId(second.0 + 1)));
    assert_eq!(preview(&ws).id, second);
    assert!(ws.apply_project_replace(second));
    run_effects(&mut ws);
    assert_eq!(read(&dir.0.join("a.txt")), "z\n");
}

#[test]
fn switching_the_folder_discards_the_preview() {
    let (dir, mut ws) = project(&[("a.txt", "x\n")], &[]);
    let other = TempDir::new();
    replace(&mut ws, "/x/y");
    let id = preview(&ws).id;

    let effects = ws.switch_working_directory(other.0.clone());
    deliver(&mut ws, perform(effects));
    run_effects(&mut ws);

    assert_eq!(ws.overlay(), None);
    assert!(ws.multi_file_edit_preview().is_none());
    assert!(!ws.apply_project_replace(id));
    assert_eq!(read(&dir.0.join("a.txt")), "x\n");
}

#[cfg(unix)]
#[test]
fn a_symlink_leading_out_of_the_project_rejects_the_whole_replace() {
    let outside = TempDir::new();
    let target = outside.file("target.txt", "x\n");
    let (dir, mut ws) = project(&[("a.txt", "x\n")], &[]);
    std::os::unix::fs::symlink(&target, dir.0.join("link.txt")).unwrap();

    replace(&mut ws, "/x/y");

    assert_eq!(ws.overlay(), None);
    assert_eq!(
        status(&ws),
        format!(
            "Edit canceled, nothing changed: {}: outside the project",
            target.canonicalize().unwrap().display()
        )
    );
    assert_eq!(read(&dir.0.join("a.txt")), "x\n");
    assert_eq!(read(&target), "x\n");
}

#[test]
fn a_held_confirm_key_does_not_apply_the_preview() {
    let (dir, mut ws) = project(&[("a.txt", "x\n")], &[]);
    replace(&mut ws, "/x/y");
    let id = preview(&ws).id;

    // コマンドを確定した `Enter` を離す前にプレビューが開くと、繰り返しのキーが届く。
    for key in [KeyEvent::enter(), KeyEvent::char('y')] {
        assert_eq!(ws.handle_repeated_key(key), VimOutcome::Consumed);
        run_effects(&mut ws);
    }

    assert_eq!(preview(&ws).id, id);
    assert_eq!(read(&dir.0.join("a.txt")), "x\n");
    ws.fit_replace_preview(30, 10);
    ws.handle_repeated_key(KeyEvent::char('j'));
    assert_eq!(ws.fit_replace_preview(30, 10), 1);

    press(&mut ws, "y");
    assert_eq!(read(&dir.0.join("a.txt")), "y\n");
    edit(&mut ws, &dir.0.join("a.txt"));
    ws.handle_repeated_key(KeyEvent::char('x'));
    assert_eq!(text(&ws), "");
}

#[test]
fn zero_width_matches_fill_empty_files_and_empty_lines() {
    let (dir, mut ws) = project(
        &[("a.txt", ""), ("b.txt", "b\n\n"), ("open.txt", "")],
        &["open.txt"],
    );

    replace(&mut ws, "/^/X/r");

    let shown = preview(&ws);
    assert_eq!(
        files(&shown),
        [
            ("a.txt", 1, false),
            ("b.txt", 2, false),
            ("open.txt", 1, true)
        ]
    );
    assert_eq!(lines(&shown, 0), [(1, "", "X")]);
    assert_eq!(lines(&shown, 1), [(1, "b", "Xb"), (2, "", "X")]);
    assert_eq!(
        shown.files[0].samples[0].after.highlights,
        std::slice::from_ref(&(0..1))
    );
    press(&mut ws, "y");
    assert_eq!(read(&dir.0.join("a.txt")), "X\n");
    assert_eq!(read(&dir.0.join("b.txt")), "Xb\nX\n");
    assert_eq!(text(&ws), "X");
    press(&mut ws, ":w\n");
    assert_eq!(read(&dir.0.join("open.txt")), "X\n");
}

#[test]
fn a_replacement_that_cannot_keep_the_final_newline_rejects_every_file() {
    let (dir, mut ws) = project(&[("a.txt", "x\n"), ("b.txt", "xy\n")], &[]);

    replace(&mut ws, "/x//");

    assert_eq!(ws.overlay(), None);
    assert!(
        status(&ws).starts_with("Edit canceled, nothing changed: a.txt:"),
        "{}",
        status(&ws)
    );
    assert_eq!(read(&dir.0.join("b.txt")), "xy\n");
}

#[test]
fn ignore_rules_that_cannot_be_parsed_reject_the_replace() {
    // ルート、ルートより下、ルートより上の除外の規則と、`info/exclude`。
    for (rules, root) in [
        (".git/info/exclude", ""),
        (".gitignore", ""),
        ("sub/.gitignore", ""),
        (".gitignore", "sub"),
    ] {
        let (dir, _) = project(&[(rules, "{foo\n"), ("sub/a.txt", "x\n")], &[]);
        let mut ws = Workspace::new_in_directory(&dir.0.join(root));

        replace(&mut ws, "/x/y");

        assert_rejected(&ws, "invalid ignore rules");
        assert_eq!(read(&dir.0.join("sub/a.txt")), "x\n", "{rules} {root}");
    }
}

/// 入れ子のリポジトリより上位のgitの指定は照合に使わないが、`.ignore` は境界を越えて適用する。
#[test]
fn only_rules_that_apply_inside_a_nested_repository_can_reject_the_replace() {
    for (rules, applies) in [
        (".gitignore", false),
        (".git/info/exclude", false),
        (".ignore", true),
    ] {
        let (dir, _) = project(
            &[
                (rules, "{foo\n"),
                ("inner/.git/HEAD", ""),
                ("inner/a.txt", "x\n"),
            ],
            &[],
        );
        let mut ws = Workspace::new_in_directory(&dir.0.join("inner"));

        replace(&mut ws, "/x/y");

        if applies {
            assert_rejected(&ws, "invalid ignore rules");
        } else {
            assert_eq!(files(&preview(&ws)), [("a.txt", 1, false)], "{rules}");
        }
    }
}

#[test]
fn a_large_file_with_a_line_too_long_to_search_rejects_the_replace() {
    let long = "-".repeat(MULTI_FILE_EDIT_FILE_SIZE_LIMIT + 1);
    let (dir, mut ws) = project(&[("a.txt", "q\n"), ("long.txt", &long)], &[]);

    replace(&mut ws, "/q/y");

    assert_rejected(&ws, "long.txt: a line is longer than 8 MiB");
    assert_eq!(read(&dir.0.join("a.txt")), "q\n");
}

#[test]
fn a_match_at_the_end_of_a_large_multibyte_file_is_found() {
    // 1行が13バイトのため、一定の大きさで読むと、多バイト文字の途中で区切れる。
    let lines = "ああああ\n".repeat(MULTI_FILE_EDIT_FILE_SIZE_LIMIT / 13 + 1);
    let large = format!("{lines}q");
    let (dir, mut ws) = project(&[("a.txt", "q\n"), ("large.txt", &large)], &[]);

    replace(&mut ws, "/q/y");

    assert_rejected(&ws, "large.txt: file is larger than 8 MiB");
    assert_eq!(read(&dir.0.join("a.txt")), "q\n");
}

/// 改行を含めて1行が1KiBで、置換の上限を超える大きさの内容。
fn large_lines() -> String {
    format!("{}\n", "-".repeat(1023)).repeat(MULTI_FILE_EDIT_FILE_SIZE_LIMIT / 1024 + 1)
}

#[test]
fn an_open_document_over_the_size_limit_is_checked_line_by_line() {
    let large = large_lines();
    let (_dir, mut ws) = project(&[("a.txt", "q\n"), ("large.txt", &large)], &["large.txt"]);

    replace(&mut ws, "/q/y");

    assert_eq!(files(&preview(&ws)), [("a.txt", 1, false)]);

    press(&mut ws, "n");
    press(&mut ws, "ggIq\x1b");
    replace(&mut ws, "/q/y");

    // 一致は未保存の内容にだけある。
    assert_rejected(&ws, "large.txt: file is larger than 8 MiB");
}

#[test]
fn an_open_document_with_a_line_too_long_to_search_rejects_the_replace() {
    let long = "-".repeat(MULTI_FILE_EDIT_FILE_SIZE_LIMIT + 1);
    let (dir, mut ws) = project(&[("a.txt", "q\n"), ("long.txt", &long)], &["long.txt"]);

    replace(&mut ws, "/q/y");

    assert_rejected(&ws, "long.txt: a line is longer than 8 MiB");
    assert_eq!(read(&dir.0.join("a.txt")), "q\n");
}

#[test]
fn a_trailing_empty_line_of_a_large_open_document_is_found() {
    let large = large_lines() + "\n";
    let (_dir, mut ws) = project(&[("large.txt", &large)], &["large.txt"]);

    replace(&mut ws, "/^$/X/r");

    assert_rejected(&ws, "large.txt: file is larger than 8 MiB");
}

/// グローバルの除外の規則は環境変数で指定するため、指定した別のプロセスで自身をもう一度実行する。
#[test]
fn a_global_exclude_rule_that_cannot_be_parsed_rejects_the_replace() {
    const ROOT: &str = "GLEDIT_TEST_ROOT_WITH_BROKEN_GLOBAL_EXCLUDES";
    if let Some(root) = std::env::var_os(ROOT) {
        let mut ws = Workspace::new_in_directory(Path::new(&root));
        replace(&mut ws, "/x/y");
        assert_rejected(&ws, "invalid ignore rules");
        return;
    }
    let (dir, _ws) = project(&[("a.txt", "x\n")], &[]);
    let config = TempDir::new();
    let excludes = config.file("excludes", "{foo\n");
    let gitconfig = config.file(
        "gitconfig",
        &format!("[core]\n\texcludesFile = {}\n", excludes.display()),
    );

    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            std::thread::current().name().unwrap(),
            "--exact",
            "--nocapture",
        ])
        .env(ROOT, &dir.0)
        .env("GIT_CONFIG_GLOBAL", gitconfig)
        .output()
        .unwrap();

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "{stdout}{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(read(&dir.0.join("a.txt")), "x\n");
}

/// `path` を開いて保存を要求し、ディスクの内容が変わって失敗した結果を、届けずに返す。
fn failed_save(ws: &mut Workspace, path: &Path) -> Vec<WorkspaceEvent> {
    edit(ws, path);
    press(ws, "x:w");
    ws.handle_key(KeyEvent::enter());
    let save = ws.take_effects();
    fs::write(path, "changed elsewhere\n").unwrap();
    perform(save)
}

#[test]
fn a_save_error_stays_through_applying_and_failing_to_apply() {
    for (external, outcome) in [
        (None, ""),
        (
            Some("b.txt"),
            "; Edit canceled, nothing changed: b.txt: file changed on disk",
        ),
    ] {
        let (dir, mut ws) = project(
            &[("a.txt", "x\n"), ("b.txt", "x\n"), ("locked.txt", "lock\n")],
            &[],
        );
        let save = failed_save(&mut ws, &dir.0.join("locked.txt"));
        replace(&mut ws, "/x/y");
        preview(&ws);
        deliver(&mut ws, save);
        let error = status(&ws).to_string();
        assert!(error.contains("save aborted"), "{error}");

        if let Some(name) = external {
            fs::write(dir.0.join(name), "external x\n").unwrap();
        }
        press(&mut ws, "y");

        assert_eq!(status(&ws), format!("{error}{outcome}"));
        let applied = if external.is_none() { "y\n" } else { "x\n" };
        assert_eq!(read(&dir.0.join("a.txt")), applied);
    }
}

#[cfg(unix)]
#[test]
fn a_save_error_stays_when_the_search_or_the_plan_fails() {
    let outside = TempDir::new();
    let target = outside.file("target.txt", "x\n");
    for (rules, failure) in [
        (
            "{foo\n",
            "; Replace canceled, nothing changed: invalid ignore rules",
        ),
        ("", "; Edit canceled, nothing changed: "),
    ] {
        let (dir, mut ws) = project(&[(".gitignore", rules), ("locked.txt", "lock\n")], &[]);
        std::os::unix::fs::symlink(&target, dir.0.join("link.txt")).unwrap();
        let save = failed_save(&mut ws, &dir.0.join("locked.txt"));
        press(&mut ws, ":replace/x/y");
        ws.handle_key(KeyEvent::enter());
        let search = ws.take_effects();
        deliver(&mut ws, save);
        let error = status(&ws).to_string();
        assert!(error.contains("save aborted"), "{error}");

        deliver(&mut ws, perform(search));
        run_effects(&mut ws);

        assert_eq!(ws.overlay(), None);
        assert!(
            status(&ws).starts_with(&format!("{error}{failure}")),
            "{}",
            status(&ws)
        );
    }
}

#[test]
fn typing_a_command_keeps_a_save_failure_until_the_command_replaces_it() {
    let (dir, mut ws) = project(&[("locked.txt", "lock\n")], &[]);
    let save = failed_save(&mut ws, &dir.0.join("locked.txt"));
    deliver(&mut ws, save);
    let error = status(&ws).to_string();
    assert!(error.contains("save aborted"), "{error}");

    press(&mut ws, ":");
    assert_eq!(status(&ws), error);
    press(&mut ws, "w!\n");

    assert!(!status(&ws).contains("save aborted"), "{}", status(&ws));
}

#[test]
fn the_reason_nothing_was_replaced_follows_a_save_failure_once() {
    for (command, reason) in [
        (":replace//y\n", "Empty search pattern"),
        (":replace/zzz/y\n", "No matches for zzz"),
        (":s/zzz/y\n", "Pattern not found: zzz"),
    ] {
        let (dir, mut ws) = project(&[("locked.txt", "lock\n")], &[]);
        let save = failed_save(&mut ws, &dir.0.join("locked.txt"));
        deliver(&mut ws, save);
        let error = status(&ws).to_string();
        assert!(error.contains("save aborted"), "{error}");

        press(&mut ws, command);
        press(&mut ws, command);

        assert_eq!(status(&ws), format!("{error}; {reason}"), "{command:?}");
    }
}

#[test]
fn the_reason_a_replace_was_canceled_is_not_shown_over_the_next_one() {
    let canceled = "Edit canceled, nothing changed: b.txt: file changed on disk";
    for save_fails in [false, true] {
        let (dir, mut ws) = project(
            &[("a.txt", "x\n"), ("b.txt", "x\n"), ("locked.txt", "lock\n")],
            &[],
        );
        let mut error = String::new();
        if save_fails {
            let save = failed_save(&mut ws, &dir.0.join("locked.txt"));
            deliver(&mut ws, save);
            error = status(&ws).to_string();
        }
        replace(&mut ws, "/x/y");
        fs::write(dir.0.join("b.txt"), "external x\n").unwrap();
        press(&mut ws, "y");
        assert!(status(&ws).ends_with(canceled), "{}", status(&ws));

        replace(&mut ws, "/x/y");
        press(&mut ws, "y");

        assert_eq!(read(&dir.0.join("a.txt")), "y\n");
        assert!(!status(&ws).contains(canceled), "{}", status(&ws));
        assert!(status(&ws).starts_with(&error), "{}", status(&ws));
    }
}
