//! プロジェクトGrepのピッカー（ADR-0019）の振る舞い。

use std::fs;
use std::sync::atomic::Ordering;

use super::editing_tests::{TempDir, press, run_effects, type_keys};
use super::lifecycle_tests::{active_title, deliver, edit, perform, point, status, text, titles};
use super::picker_tests::{labels, project, selected_label, write};
use super::{Overlay, Workspace};
use crate::{
    KeyEvent, PaneFocus, Point, REGEX_LINE_LIMIT, VimOutcome, WorkspaceEffect, WorkspaceEvent,
};

/// `<Space>/` で開き、検索語を確定して結果の反映まで進める。
fn grep(ws: &mut Workspace, query: &str) {
    press(ws, " /");
    search(ws, query);
}

fn search(ws: &mut Workspace, text: &str) {
    ws.commit_text_input(text);
    run_effects(ws);
}

fn erase(ws: &mut Workspace) {
    while !ws.picker().unwrap().query.is_empty() {
        press(ws, "\x08");
    }
}

/// 検索語を入れ直した結果の行。
fn research(ws: &mut Workspace, query: &str) -> Vec<String> {
    erase(ws);
    search(ws, query);
    labels(ws)
}

/// 行の表示のうち、強調する文字。
fn highlighted(ws: &mut Workspace) -> Vec<String> {
    ws.picker_rows(0..usize::MAX)
        .into_iter()
        .map(|row| {
            row.label
                .chars()
                .enumerate()
                .filter_map(|(index, ch)| row.highlights.contains(&index).then_some(ch))
                .collect()
        })
        .collect()
}

#[test]
fn space_slash_searches_fixed_strings_with_smart_case_and_marks_each_match() {
    let dir = project(&[]);
    write(&dir, "b.rs", "\tlet NEEDLE = needle.len();  \n");
    write(&dir, "src/a.rs", "// 針 (needle)\n\nfn Needle() {}\n");
    let mut ws = Workspace::new_in_directory(&dir.0);

    press(&mut ws, " /");
    assert_eq!(ws.overlay(), Some(Overlay::GrepPicker));
    assert!(ws.accepts_text_input());
    assert!(labels(&mut ws).is_empty());

    search(&mut ws, "needle");
    assert_eq!(
        labels(&mut ws),
        [
            "b.rs:1  let NEEDLE = needle.len();",
            "b.rs:1  let NEEDLE = needle.len();",
            "src/a.rs:1  // 針 (needle)",
            "src/a.rs:3  fn Needle() {}",
        ]
    );
    assert_eq!(
        highlighted(&mut ws),
        ["NEEDLE", "needle", "needle", "Needle"]
    );
    assert_eq!(ws.picker().unwrap().matched, 4);

    assert_eq!(research(&mut ws, "Needle"), ["src/a.rs:3  fn Needle() {}"]);
    // 正規表現の記号もそのまま照合する。
    assert_eq!(
        research(&mut ws, "(needle)"),
        ["src/a.rs:1  // 針 (needle)"]
    );
    assert_eq!(research(&mut ws, "針"), ["src/a.rs:1  // 針 (needle)"]);
    assert!(research(&mut ws, "needle\n\nfn").is_empty());

    press(&mut ws, "\x1b");
    assert_eq!(ws.overlay(), None);
}

#[test]
fn an_empty_query_requests_no_search_and_clears_the_results() {
    let dir = project(&[]);
    write(&dir, "a.txt", "x\n");
    let mut ws = Workspace::new_in_directory(&dir.0);

    press(&mut ws, " /");
    assert!(ws.take_effects().is_empty());
    search(&mut ws, "x");
    assert_eq!(labels(&mut ws).len(), 1);

    press(&mut ws, "\x08");
    assert!(labels(&mut ws).is_empty());
    assert!(!ws.picker().unwrap().filtering);
    press(&mut ws, "\n");
    assert_eq!(ws.overlay(), Some(Overlay::GrepPicker));
}

#[test]
fn the_search_covers_the_files_listed_by_the_file_picker() {
    let dir = project(&[]);
    for file in [
        ".env",
        "sub/kept.txt",
        "sub/skipped.tmp",
        "sub/target/out.txt",
        "outside.txt",
    ] {
        write(&dir, file, "needle");
    }
    write(&dir, ".git/config", "needle");
    // 検索ルートがリポジトリ内のサブディレクトリでも、上位の `.gitignore` を適用する。
    write(&dir, ".gitignore", "*.tmp\ntarget/\n");

    let mut ws = Workspace::new_in_directory(&dir.0);
    grep(&mut ws, "needle");
    assert_eq!(
        labels(&mut ws),
        [
            ".env:1  needle",
            "outside.txt:1  needle",
            "sub/kept.txt:1  needle"
        ]
    );

    let mut sub = Workspace::new_in_directory(&dir.0.join("sub"));
    grep(&mut sub, "needle");
    assert_eq!(labels(&mut sub), ["kept.txt:1  needle"]);
}

#[test]
fn binary_non_utf8_and_oversized_files_are_skipped() {
    const LIMIT: usize = 2 * 1024 * 1024;
    let dir = project(&[]);
    let sized = |len: usize| format!("needle\n{}", "a".repeat(len - 7));
    write(&dir, "at-limit.txt", &sized(LIMIT));
    write(&dir, "over-limit.txt", &sized(LIMIT + 1));
    write(&dir, "binary.bin", "needle\0");
    // NULの検査は先頭の8KiBだけにする。
    write(
        &dir,
        "late-nul.txt",
        &format!("needle\n{}\0", "a".repeat(8192)),
    );
    fs::write(dir.0.join("latin1.txt"), b"needle \xe9\n").unwrap();

    let mut ws = Workspace::new_in_directory(&dir.0);
    grep(&mut ws, "needle");

    assert_eq!(
        labels(&mut ws),
        ["at-limit.txt:1  needle", "late-nul.txt:1  needle"]
    );
}

#[test]
fn the_search_stops_as_soon_as_it_has_two_thousand_matches() {
    let dir = project(&[]);
    write(&dir, "a.txt", &"x\n".repeat(1999));
    let mut ws = Workspace::new_in_directory(&dir.0);

    grep(&mut ws, "x");
    assert_eq!(ws.picker().unwrap().matched, 1999);
    assert!(!ws.picker().unwrap().truncated);

    // 上限に達した時点で走査を打ち切るため、残りの一致の有無は調べない。
    write(&dir, "a.txt", &"x\n".repeat(2000));
    research(&mut ws, "x");
    assert_eq!(ws.picker().unwrap().matched, 2000);
    assert!(ws.picker().unwrap().truncated);

    research(&mut ws, "");
    assert!(!ws.picker().unwrap().truncated);
}

#[test]
fn long_lines_are_shortened_around_the_match() {
    let dir = project(&[]);
    let line = format!("{}needle{}", "前".repeat(100), "後".repeat(300));
    write(&dir, "a.txt", &line);
    let mut ws = Workspace::new_in_directory(&dir.0);

    grep(&mut ws, "needle");

    assert_eq!(
        labels(&mut ws),
        [format!(
            "a.txt:1  …{}needle{}…",
            "前".repeat(12),
            "後".repeat(35)
        )]
    );
    assert_eq!(highlighted(&mut ws), ["needle"]);
    press(&mut ws, "\n");
    assert_eq!(point(&ws), Point::new(0, 300));
}

#[test]
fn wide_characters_before_the_match_are_cut_by_display_columns() {
    let dir = project(&[]);
    write(&dir, "a.txt", &format!("{}needle", "あ".repeat(40)));
    let mut ws = Workspace::new_in_directory(&dir.0);

    grep(&mut ws, "needle");

    let row = ws.picker_rows(0..1).remove(0);
    assert_eq!(row.label, format!("a.txt:1  …{}needle", "あ".repeat(12)));
    let start = "a.txt:1  …".chars().count() + 12;
    assert_eq!(row.highlights, (start..start + 6).collect::<Vec<_>>());
}

#[test]
fn a_long_path_is_shortened_from_the_front_to_keep_the_match_in_view() {
    let dir = project(&[]);
    write(
        &dir,
        "crates/a-very-long-crate-name/src/deeply/nested/modules/picker.rs",
        "needle",
    );
    let mut ws = Workspace::new_in_directory(&dir.0);

    grep(&mut ws, "needle");

    // `相対パス:行番号` は40表示列に収める。
    assert_eq!(
        labels(&mut ws),
        ["…e/src/deeply/nested/modules/picker.rs:1  needle"]
    );
    assert_eq!(highlighted(&mut ws), ["needle"]);
}

#[test]
fn results_follow_an_open_file_that_is_reloaded_under_the_picker() {
    let dir = project(&[]);
    let path = write(&dir, "a.txt", "one\nneedle\n");
    let mut ws = Workspace::new_in_directory(&dir.0);
    edit(&mut ws, &path);
    grep(&mut ws, "needle");
    assert_eq!(labels(&mut ws), ["a.txt:2  needle"]);

    fs::write(&path, "zero\none\nneedle\n").unwrap();
    ws.check_external_changes();
    run_effects(&mut ws);

    assert_eq!(labels(&mut ws), ["a.txt:3  needle"]);
    press(&mut ws, "\n");
    assert_eq!(point(&ws), Point::new(2, 0));
}

#[test]
fn results_follow_a_document_that_is_formatted_under_the_picker() {
    let dir = project(&[]);
    let path = write(&dir, "main.go", "package main\nvar needle = 1\n");
    let mut ws = Workspace::new_in_directory(&dir.0);
    edit(&mut ws, &path);
    type_keys(&mut ws, ":fmt\n");
    let format = ws.take_effects();
    let [
        WorkspaceEffect::FormatDocument {
            request,
            document,
            revision,
            ..
        },
    ] = format.as_slice()
    else {
        panic!("{format:?}");
    };
    grep(&mut ws, "needle");

    ws.handle_event(WorkspaceEvent::DocumentFormatted {
        request: *request,
        document: *document,
        revision: *revision,
        result: Ok("package main\n\nvar needle = 1\n".to_string()),
    });
    run_effects(&mut ws);

    assert_eq!(labels(&mut ws), ["main.go:3  var needle = 1"]);
    press(&mut ws, "\n");
    assert_eq!(point(&ws), Point::new(2, 4));
}

#[test]
fn returning_to_the_window_searches_again_and_keeps_the_selected_match() {
    let dir = project(&[]);
    write(&dir, "a.txt", "needle a");
    write(&dir, "b.txt", "needle b");
    let mut ws = Workspace::new_in_directory(&dir.0);
    grep(&mut ws, "needle");
    ws.handle_key(KeyEvent::ctrl_char('n'));

    // 開いていないファイルを、別のアプリが変更した。
    write(&dir, "a.txt", "needle a\nneedle new");
    write(&dir, "b.txt", "zero\nneedle b");
    ws.check_external_changes();
    run_effects(&mut ws);

    assert_eq!(
        labels(&mut ws),
        [
            "a.txt:1  needle a",
            "a.txt:2  needle new",
            "b.txt:2  needle b"
        ]
    );
    assert_eq!(selected_label(&mut ws), "b.txt:2  needle b");
}

#[test]
fn a_waiting_enter_is_dropped_when_the_selected_match_is_gone() {
    let dir = project(&[]);
    write(&dir, "a.txt", "needle a");
    write(&dir, "b.txt", "needle b");
    let mut ws = Workspace::new_in_directory(&dir.0);
    grep(&mut ws, "needle");
    ws.handle_key(KeyEvent::ctrl_char('n'));

    write(&dir, "b.txt", "removed");
    ws.check_external_changes();
    ws.handle_key(KeyEvent::enter());
    run_effects(&mut ws);

    assert_eq!(ws.overlay(), Some(Overlay::GrepPicker));
    assert_eq!(selected_label(&mut ws), "a.txt:1  needle a");
    assert!(ws.accepts_text_input());
}

#[test]
fn unsaved_buffers_are_searched_instead_of_their_files() {
    let dir = project(&[]);
    write(&dir, "a.txt", "needle on disk\n");
    write(&dir, "c.txt", "needle c\n");
    fs::create_dir(dir.0.join("links")).unwrap();
    std::os::unix::fs::symlink("../a.txt", dir.0.join("links/a-link.txt")).unwrap();
    let mut ws = Workspace::new_in_directory(&dir.0);
    edit(&mut ws, &dir.0.join("a.txt"));
    press(&mut ws, "ccneedle edited\x1b");
    // まだディスクにないファイルも、ファイルの順に並べる。
    edit(&mut ws, &dir.0.join("b.txt"));
    press(&mut ws, "ineedle new\x1b");

    grep(&mut ws, "needle");

    assert_eq!(
        labels(&mut ws),
        [
            "a.txt:1  needle edited",
            "b.txt:1  needle new",
            "c.txt:1  needle c",
        ]
    );
    assert!(research(&mut ws, "disk").is_empty());

    research(&mut ws, "edited");
    press(&mut ws, "\n");
    assert_eq!(active_title(&ws), "a.txt");
    assert_eq!(text(&ws), "needle edited");
    assert_eq!(point(&ws), Point::new(0, 7));
}

#[test]
fn unsaved_buffers_that_would_not_be_searched_after_saving_are_left_out() {
    let dir = project(&[]);
    let outside = TempDir::new();
    write(&dir, ".gitignore", "*.log\nbuild/\n!kept.log\n");
    write(&dir, "existing.log", "");
    let mut ws = Workspace::new_in_directory(&dir.0);
    for path in [
        dir.0.join("existing.log"),
        dir.0.join("new.log"),
        dir.0.join("build/new.txt"),
        dir.0.join(".git/new.txt"),
        outside.0.join("new.txt"),
        dir.0.join("kept.log"),
        dir.0.join("src/new.txt"),
    ] {
        edit(&mut ws, &path);
        press(&mut ws, "ineedle\x1b");
    }

    grep(&mut ws, "needle");

    assert_eq!(
        labels(&mut ws),
        ["kept.log:1  needle", "src/new.txt:1  needle"]
    );
}

#[test]
fn enter_jumps_to_the_matched_byte_and_ctrl_o_returns() {
    let dir = project(&[]);
    write(&dir, "a.txt", "one\ntwo needle\n");
    write(&dir, "b.txt", "x\r\n\t日本語の needle\r\n");
    let mut ws = Workspace::new_in_directory(&dir.0);
    edit(&mut ws, &dir.0.join("a.txt"));
    press(&mut ws, "l");

    grep(&mut ws, "needle");
    press(&mut ws, "\n");
    assert_eq!(ws.overlay(), None);
    assert_eq!(point(&ws), Point::new(1, 4));
    ws.handle_key(KeyEvent::ctrl_char('o'));
    assert_eq!(point(&ws), Point::new(0, 1));

    grep(&mut ws, "needle");
    ws.handle_key(KeyEvent::ctrl_char('n'));
    press(&mut ws, "\n");
    assert_eq!(active_title(&ws), "b.txt");
    assert_eq!(point(&ws), Point::new(1, 14));
    ws.handle_key(KeyEvent::ctrl_char('o'));
    assert_eq!(active_title(&ws), "a.txt");
    assert_eq!(point(&ws), Point::new(0, 1));
}

#[test]
fn enter_before_the_results_waits_for_them_and_ignores_further_input() {
    let dir = project(&[]);
    write(&dir, "a.txt", "needle\nneedle\n");
    let mut ws = Workspace::new_in_directory(&dir.0);
    press(&mut ws, " /");

    type_keys(&mut ws, "needle");
    assert!(ws.picker().unwrap().filtering);
    ws.handle_key(KeyEvent::ctrl_char('n'));
    ws.handle_key(KeyEvent::enter());
    assert!(!ws.accepts_text_input());
    ws.commit_text_input("x");
    ws.paste_text("y");
    assert_eq!(ws.picker().unwrap().query, "needle");
    run_effects(&mut ws);

    assert_eq!(ws.overlay(), None);
    assert_eq!(point(&ws), Point::new(1, 0));
}

#[test]
fn escape_cancels_a_waiting_enter_and_the_search() {
    let dir = project(&[]);
    write(&dir, "a.txt", "needle");
    let mut ws = Workspace::new_in_directory(&dir.0);
    press(&mut ws, " /");
    type_keys(&mut ws, "needle\n");
    let effects = ws.take_effects();
    let Some(WorkspaceEffect::GrepProject { cancel, .. }) = effects.last() else {
        panic!("{effects:?}");
    };
    let cancel = cancel.clone();

    ws.handle_key(KeyEvent::escape());

    assert_eq!(ws.overlay(), None);
    assert!(cancel.load(Ordering::Relaxed));
    deliver(&mut ws, perform(effects));
    assert_eq!(ws.document().buffer().byte_len().0, 0);
    assert!(ws.file().is_none());
}

#[test]
fn a_new_query_cancels_the_running_search_and_drops_its_late_result() {
    let dir = project(&[]);
    write(&dir, "a.txt", "ab\nax\n");
    let mut ws = Workspace::new_in_directory(&dir.0);
    press(&mut ws, " /");
    ws.commit_text_input("a");
    let old = ws.take_effects();
    let [WorkspaceEffect::GrepProject { cancel, .. }] = old.as_slice() else {
        panic!("{old:?}");
    };
    let cancel = cancel.clone();

    ws.commit_text_input("b");
    assert!(cancel.load(Ordering::Relaxed));
    let new = ws.take_effects();
    deliver(&mut ws, perform(new));
    assert_eq!(labels(&mut ws), ["a.txt:1  ab"]);
    deliver(&mut ws, perform(old));
    assert_eq!(labels(&mut ws), ["a.txt:1  ab"]);
}

#[test]
fn text_still_being_composed_is_not_searched() {
    let dir = project(&[]);
    write(&dir, "a.txt", "検索\nけんさく\n");
    let mut ws = Workspace::new_in_directory(&dir.0);
    press(&mut ws, " /");

    ws.update_composition("けんさく", 0..12);
    assert!(ws.take_effects().is_empty());
    // 変換中のEscはIMEに渡し、ピッカーは閉じない。
    ws.handle_key(KeyEvent::escape());
    assert_eq!(ws.overlay(), Some(Overlay::GrepPicker));

    search(&mut ws, "検索");
    assert_eq!(selected_label(&mut ws), "a.txt:1  検索");
}

#[test]
fn space_slash_from_the_git_view_returns_to_the_editor_on_enter() {
    let dir = project(&[]);
    write(&dir, "a.txt", "needle");
    let mut ws = Workspace::new_in_directory(&dir.0);
    press(&mut ws, " g");

    grep(&mut ws, "needle");
    assert_eq!(ws.overlay(), Some(Overlay::GrepPicker));
    press(&mut ws, "\n");

    assert!(ws.git_view().is_none());
    assert_eq!(ws.active_focus(), super::Focus::Pane(PaneFocus::Editor));
    assert_eq!(active_title(&ws), "a.txt");
}

#[test]
fn a_file_deleted_after_the_search_is_not_opened_as_a_new_file() {
    let dir = project(&[]);
    let path = write(&dir, "a.txt", "needle");
    let mut ws = Workspace::new_in_directory(&dir.0);
    grep(&mut ws, "needle");
    fs::remove_file(path).unwrap();

    press(&mut ws, "\n");

    assert!(ws.file().is_none());
    assert_eq!(titles(&ws), ["[No Name]"]);
    assert!(
        status(&ws).starts_with("File not found: "),
        "{}",
        status(&ws)
    );
}

#[test]
fn a_match_in_an_unsaved_new_file_moves_to_its_buffer() {
    let dir = project(&[]);
    let mut ws = Workspace::new_in_directory(&dir.0);
    edit(&mut ws, &dir.0.join("new.txt"));
    press(&mut ws, "ione needle\x1b0");

    grep(&mut ws, "needle");
    press(&mut ws, "\n");

    assert_eq!(active_title(&ws), "new.txt");
    assert_eq!(point(&ws), Point::new(0, 4));
    assert_eq!(text(&ws), "one needle");
    assert!(!ws.is_deleted_on_disk());
}

#[test]
fn ctrl_r_searches_the_same_query_as_a_regex_and_the_next_picker_starts_as_a_fixed_string() {
    let dir = project(&[]);
    write(&dir, "a.txt", "foo(1)\nfo+ Foo1\n");
    let mut ws = Workspace::new_in_directory(&dir.0);
    grep(&mut ws, "fo+");
    assert!(!ws.picker().unwrap().regex);
    assert_eq!(labels(&mut ws), ["a.txt:2  fo+ Foo1"]);

    press(&mut ws, "\x12");
    assert!(ws.picker().unwrap().regex);
    assert_eq!(ws.picker().unwrap().query, "fo+");
    assert_eq!(
        labels(&mut ws),
        ["a.txt:1  foo(1)", "a.txt:2  fo+ Foo1", "a.txt:2  fo+ Foo1",]
    );
    assert_eq!(highlighted(&mut ws), ["foo", "fo", "Foo"]);
    assert_eq!(research(&mut ws, r"\(\d\)$"), ["a.txt:1  foo(1)"]);

    press(&mut ws, "\x12");
    assert!(labels(&mut ws).is_empty());

    press(&mut ws, "\x12\x1b /");
    assert!(!ws.picker().unwrap().regex);
}

#[test]
fn an_invalid_regex_in_the_picker_is_shown_without_searching_and_enter_does_nothing() {
    let dir = project(&[]);
    write(&dir, "a.txt", "(a)\n");
    let mut ws = Workspace::new_in_directory(&dir.0);
    grep(&mut ws, "(a");
    assert_eq!(labels(&mut ws).len(), 1);

    type_keys(&mut ws, "\x12");
    let effects = ws.take_effects();

    assert!(effects.is_empty(), "{effects:?}");
    let picker = ws.picker().unwrap();
    assert_eq!(
        picker.error.as_deref(),
        Some("Invalid regex: unclosed group")
    );
    assert!(!picker.filtering);
    assert!(labels(&mut ws).is_empty());
    press(&mut ws, "\n");
    assert_eq!(ws.overlay(), Some(Overlay::GrepPicker));

    search(&mut ws, ")");
    assert_eq!(ws.picker().unwrap().error, None);
    assert_eq!(labels(&mut ws), ["a.txt:1  (a)"]);
}

#[test]
fn ctrl_r_is_left_to_the_input_method_while_composing_a_grep_query() {
    let dir = project(&[]);
    let mut ws = Workspace::new_in_directory(&dir.0);
    press(&mut ws, " /");
    ws.update_composition("けんさく", 0..12);

    let outcome = ws.handle_key(KeyEvent::ctrl_char('r'));

    assert_eq!(outcome, VimOutcome::PassToIme);
    assert!(!ws.picker().unwrap().regex);
}

#[test]
fn zero_width_regex_matches_are_listed_once_per_position_and_can_be_opened() {
    let dir = project(&[]);
    write(&dir, "a.txt", "日本\n\nab\n");
    let mut ws = Workspace::new_in_directory(&dir.0);
    press(&mut ws, " /\x12");

    // 同じ行の一致は、何文字目かと、その位置の文字の強調で区別できる。
    search(&mut ws, "z*");
    assert_eq!(
        labels(&mut ws),
        [
            "a.txt:1:1  日本",
            "a.txt:1:2  日本",
            "a.txt:1:3  日本",
            "a.txt:2:1  ",
            "a.txt:3:1  ab",
            "a.txt:3:2  ab",
            "a.txt:3:3  ab",
        ]
    );
    assert_eq!(highlighted(&mut ws), ["日", "本", "", "", "a", "b", ""]);

    assert_eq!(
        research(&mut ws, "$"),
        ["a.txt:1:3  日本", "a.txt:2:1  ", "a.txt:3:3  ab"]
    );
    press(&mut ws, "\n");
    assert_eq!(point(&ws), Point::new(0, 3));
}

#[test]
fn a_zero_width_match_before_a_trailing_blank_differs_from_the_one_at_the_end_of_the_line() {
    let dir = project(&[]);
    write(&dir, "a.txt", "ab \n");
    let mut ws = Workspace::new_in_directory(&dir.0);
    press(&mut ws, " /\x12");

    search(&mut ws, "z*");

    // 3文字目の一致は後ろの空白を記号にして強調し、行末の一致には強調する文字がない。
    assert_eq!(
        labels(&mut ws),
        [
            "a.txt:1:1  ab",
            "a.txt:1:2  ab",
            "a.txt:1:3  ab␣",
            "a.txt:1:4  ab ",
        ]
    );
    assert_eq!(highlighted(&mut ws), ["a", "b", "␣", ""]);
}

#[test]
fn searching_again_keeps_the_selected_one_of_matches_that_look_alike_on_a_line() {
    let dir = project(&[]);
    write(&dir, "a.txt", "    \n");
    let mut ws = Workspace::new_in_directory(&dir.0);
    press(&mut ws, " /\x12");
    search(&mut ws, "z*");
    ws.handle_key(KeyEvent::ctrl_char('n'));
    ws.handle_key(KeyEvent::ctrl_char('n'));
    assert_eq!(selected_label(&mut ws), "a.txt:1:3  ␣");

    ws.check_external_changes();
    run_effects(&mut ws);
    assert_eq!(selected_label(&mut ws), "a.txt:1:3  ␣");

    // 行がずれても、同じ位置の一致を選ぶ。
    write(&dir, "a.txt", "x\n    \n");
    ws.check_external_changes();
    run_effects(&mut ws);
    assert_eq!(selected_label(&mut ws), "a.txt:2:3  ␣");
}

#[test]
fn a_regex_grep_meeting_a_line_over_the_limit_is_aborted_without_partial_hits() {
    let dir = project(&[]);
    let long = "n".repeat(REGEX_LINE_LIMIT + 1);
    write(&dir, "a.txt", "needle\n");
    write(&dir, "b.txt", &format!("needle\n{long}\n"));
    write(&dir, "c.txt", "needle\n");
    let mut ws = Workspace::new_in_directory(&dir.0);
    press(&mut ws, " /");
    search(&mut ws, "needle");
    assert_eq!(labels(&mut ws).len(), 3);

    press(&mut ws, "\x12");

    assert!(labels(&mut ws).is_empty());
    assert_eq!(
        ws.picker().unwrap().error,
        Some(format!(
            "b.txt: Line 2 is too long for regex search (limit: {REGEX_LINE_LIMIT} bytes)"
        ))
    );
}
