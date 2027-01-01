//! `:fmt` による外部フォーマッタの適用（ADR-0014）の振る舞い。
//!
//! `gofmt` がなくても実行できるように、整形結果は [`WorkspaceEvent`] として渡す。

use std::path::PathBuf;
use std::time::{Duration, Instant};

use super::Workspace;
use super::editing_tests::{TempDir, open, press, run_with_line_diff, type_keys};
use super::lifecycle_tests::{edit, open_all, point, read, status, text};
use crate::effect::RequestId;
use crate::{
    DIFF_LINE_LIMIT, DocumentId, DocumentRevision, HunkTarget, Point, TaskSlot, VimMode,
    WorkspaceEffect, WorkspaceEvent, formatter_input, new_file_document_diff,
};

#[derive(Clone, Copy)]
struct Requested {
    request: RequestId,
    document: DocumentId,
    revision: DocumentRevision,
}

fn go_file(content: &str) -> (TempDir, PathBuf, Workspace) {
    let dir = TempDir::new();
    let path = dir.file("main.go", content);
    let ws = open(&path, None, None);
    (dir, path, ws)
}

fn request_effect(ws: &mut Workspace) -> WorkspaceEffect {
    type_keys(ws, ":fmt\n");
    let mut effects = ws.take_effects();
    assert_eq!(effects.len(), 1, "{:?}", ws.status_message());
    effects.remove(0)
}

fn request_format(ws: &mut Workspace) -> Requested {
    match request_effect(ws) {
        WorkspaceEffect::FormatDocument {
            request,
            document,
            revision,
            ..
        } => Requested {
            request,
            document,
            revision,
        },
        other => panic!("unexpected effect: {other:?}"),
    }
}

fn finish(ws: &mut Workspace, requested: Requested, result: Result<&str, &str>) {
    ws.handle_event(WorkspaceEvent::DocumentFormatted {
        request: requested.request,
        document: requested.document,
        revision: requested.revision,
        result: result.map(str::to_string).map_err(str::to_string),
    });
}

fn format_as(ws: &mut Workspace, formatted: &str) {
    let requested = request_format(ws);
    finish(ws, requested, Ok(formatted));
}

#[test]
fn fmt_requests_gofmt_for_a_go_file_on_a_cancelable_slot() {
    let (_dir, _path, mut ws) = go_file("x:=1\n");

    for command in [":fmt\n", ":format\n"] {
        type_keys(&mut ws, command);
        let effects = ws.take_effects();

        let [effect] = &effects[..] else {
            panic!("{command:?}: {effects:?}");
        };
        let WorkspaceEffect::FormatDocument {
            document,
            formatter,
            ..
        } = effect
        else {
            panic!("{command:?}: {effect:?}");
        };
        assert_eq!(formatter.program, "gofmt");
        assert_eq!(effect.slot(), Some(TaskSlot::Format(*document)));
    }
}

#[test]
fn a_formatted_result_is_applied_as_one_undo_unit() {
    let (_dir, _path, mut ws) = go_file("package main\nfunc main() {\nx:=1\n}\n");

    format_as(&mut ws, "package main\n\nfunc main() {\n\tx := 1\n}\n");
    assert_eq!(text(&ws), "package main\n\nfunc main() {\n\tx := 1\n}");
    assert_eq!(status(&ws), "Formatted");

    press(&mut ws, "u");
    assert_eq!(text(&ws), "package main\nfunc main() {\nx:=1\n}");
    press(&mut ws, "\x12");
    assert_eq!(text(&ws), "package main\n\nfunc main() {\n\tx := 1\n}");
}

#[test]
fn moved_added_and_removed_lines_are_applied_exactly_and_undone_at_once() {
    // 整形前の本文、整形の結果、反映した本文。
    let cases = [
        // 行の並べ替え。
        (
            "import (\n\"os\"\n\"fmt\"\n)\n",
            "import (\n\t\"fmt\"\n\t\"os\"\n)\n",
            "import (\n\t\"fmt\"\n\t\"os\"\n)",
        ),
        // 空行の削除と追加、末尾への行の追加。
        ("a\n\n\nb\nc\n", "a\nb\n\nc\nd\n", "a\nb\n\nc\nd"),
        // CRLFのファイルは、改行コードを保つ。
        ("x:=1\r\ny:=2\r\n", "x := 1\ny := 2\n", "x := 1\r\ny := 2"),
    ];

    for (content, formatted, expected) in cases {
        let (_dir, _path, mut ws) = go_file(content);
        let original = text(&ws);

        format_as(&mut ws, formatted);
        assert_eq!(text(&ws), expected, "{content:?}");

        press(&mut ws, "u");
        assert_eq!(text(&ws), original, "{content:?}");
    }
}

#[test]
fn line_marks_survive_formatting_that_splits_many_lines_and_its_undo_and_redo() {
    let targets = |ws: &Workspace| -> Vec<HunkTarget> {
        ws.document()
            .hunks()
            .iter()
            .map(|hunk| hunk.target)
            .collect()
    };
    // 行の差分の印が行ごとにある、未追跡のファイルに当たる。
    for count in [3, 5_000] {
        let content: String = (0..count)
            .map(|n| format!("if a=={n} {{return}}\n"))
            .collect();
        let formatted: String = (0..count)
            .map(|n| format!("if a == {n} {{\n\treturn\n}}\n"))
            .collect();
        let diff = new_file_document_diff(content.as_bytes(), DIFF_LINE_LIMIT);
        let added = diff.marks();
        let dir = TempDir::new();
        let path = dir.file("main.go", &content);
        let mut ws = Workspace::new();
        ws.open_path(&path, None, None);
        run_with_line_diff(&mut ws, &diff);

        let started = Instant::now();
        format_as(&mut ws, &formatted);
        assert_eq!(text(&ws), formatted.trim_end(), "{count}");
        let marks = ws.document().line_diffs().clone();
        let lines = ws.document().buffer().line_count();
        assert!(marks.keys().all(|&line| line < lines), "{count}");
        // 全体が1つの追加ハンクのため、分割した行もハンクに含まれる。
        let formatted_lines = HunkTarget::Lines {
            start: 0,
            count: lines,
        };
        assert_eq!(targets(&ws), [formatted_lines], "{count}");

        press(&mut ws, "u");
        assert_eq!(text(&ws), content.trim_end(), "{count}");
        assert_eq!(ws.document().line_diffs(), &added, "{count}");
        assert_eq!(
            targets(&ws),
            [HunkTarget::Lines { start: 0, count }],
            "{count}"
        );

        press(&mut ws, "\x12");
        assert_eq!(text(&ws), formatted.trim_end(), "{count}");
        assert_eq!(ws.document().line_diffs(), &marks, "{count}");
        assert_eq!(targets(&ws), [formatted_lines], "{count}");
        // 編集の数の2乗の時間がかかると、devビルドではこの何倍もかかる。
        assert!(started.elapsed() < Duration::from_secs(5), "{count}");

        if count == 3 {
            let moved: Vec<usize> = marks.into_keys().collect();
            assert_eq!(moved, [0, 3, 6]);
        }
    }
}

#[test]
fn the_cursor_stays_near_its_line_and_column() {
    let cases = [
        // 変更より後ろは同じ文字を指す。
        ("x:=1\nfoo()\n", "jl", "x := 1\nfoo()\n", Point::new(1, 1)),
        // 変更の中は行と列を保つ。
        (
            "a:=1\nkeep:=2\nb:=3\n",
            "jll",
            "a := 1\nkeep := 2\nb := 3\n",
            Point::new(1, 2),
        ),
        // 行が短くなった場合は行末へ寄せる。
        ("abc\n      def\n", "j$", "abc\ndef\n", Point::new(1, 2)),
    ];

    for (content, keys, formatted, expected) in cases {
        let (_dir, _path, mut ws) = go_file(content);
        press(&mut ws, keys);

        format_as(&mut ws, formatted);

        assert_eq!(point(&ws), expected, "{content:?} {keys:?}");
    }
}

#[test]
fn an_unchanged_result_does_not_modify_the_document() {
    let (_dir, _path, mut ws) = go_file("x := 1\n");

    format_as(&mut ws, "x := 1\n");

    assert_eq!(status(&ws), "Already formatted");
    assert!(!ws.document().is_dirty());
}

#[test]
fn an_empty_result_does_not_erase_a_buffer_with_content() {
    let (_dir, _path, mut ws) = go_file("x:=1\n");

    for output in ["", "\n", "  \r\n"] {
        format_as(&mut ws, output);

        assert_eq!(text(&ws), "x:=1", "{output:?}");
        assert_eq!(status(&ws), "Formatter returned empty output", "{output:?}");
        assert!(!ws.document().is_dirty(), "{output:?}");
    }
}

#[test]
fn a_result_with_a_nul_byte_is_rejected() {
    let (_dir, _path, mut ws) = go_file("x:=1\n");

    format_as(&mut ws, "x := 1\0\n");

    assert_eq!(text(&ws), "x:=1");
    assert_eq!(status(&ws), "Formatter returned a NUL byte");
    assert!(!ws.document().is_dirty());
}

#[test]
fn a_blank_buffer_accepts_an_empty_result() {
    let (_dir, _path, mut ws) = go_file("  \n\n");

    format_as(&mut ws, "");

    assert_eq!(text(&ws), "");
    assert_eq!(status(&ws), "Formatted");
}

#[test]
fn a_formatter_error_keeps_the_document_and_is_reported() {
    let (_dir, _path, mut ws) = go_file("func (\n");

    let requested = request_format(&mut ws);
    finish(&mut ws, requested, Err("gofmt: expected declaration"));

    assert_eq!(text(&ws), "func (");
    assert_eq!(status(&ws), "gofmt: expected declaration");
}

#[test]
fn a_result_for_an_edited_buffer_is_discarded() {
    let (_dir, _path, mut ws) = go_file("x:=12\n");
    let requested = request_format(&mut ws);
    press(&mut ws, "$x");

    finish(&mut ws, requested, Ok("x := 12\n"));

    assert_eq!(text(&ws), "x:=1");
    assert_eq!(status(&ws), "Format canceled because the buffer changed");
}

#[test]
fn only_the_latest_request_is_applied() {
    let (_dir, _path, mut ws) = go_file("x:=1\n");
    let first = request_format(&mut ws);
    let second = request_format(&mut ws);

    finish(&mut ws, first, Ok("first\n"));
    assert_eq!(text(&ws), "x:=1");

    finish(&mut ws, second, Ok("second\n"));
    assert_eq!(text(&ws), "second");
}

#[test]
fn a_result_for_a_closed_document_is_ignored() {
    let dir = TempDir::new();
    let other = dir.file("a.txt", "a");
    let go = dir.file("main.go", "x:=1\n");
    let mut ws = open_all(&[&other, &go]);
    let requested = request_format(&mut ws);
    press(&mut ws, ":q\n");

    finish(&mut ws, requested, Ok("x := 1\n"));

    assert!(!ws.is_open(requested.document));
    assert_eq!(text(&ws), "a");
}

#[test]
fn a_result_applies_to_its_document_after_switching_tabs() {
    let dir = TempDir::new();
    let other = dir.file("a.txt", "a");
    let go = dir.file("main.go", "x:=1\n");
    let mut ws = open_all(&[&other, &go]);
    let requested = request_format(&mut ws);
    edit(&mut ws, &other);

    finish(&mut ws, requested, Ok("x := 1\n"));

    assert_eq!(text(&ws), "a");
    edit(&mut ws, &go);
    assert_eq!(text(&ws), "x := 1");
}

#[test]
fn a_result_arriving_in_insert_mode_is_undone_separately_from_the_typing() {
    let (_dir, _path, mut ws) = go_file("x:=1\n");
    let requested = request_format(&mut ws);
    press(&mut ws, "A");

    finish(&mut ws, requested, Ok("x := 1\n"));
    assert_eq!(ws.vim().mode(), VimMode::Insert);
    press(&mut ws, "0\x1b");
    assert_eq!(text(&ws), "x := 10");

    press(&mut ws, "u");
    assert_eq!(text(&ws), "x := 1");
    press(&mut ws, "u");
    assert_eq!(text(&ws), "x:=1");
}

#[test]
fn a_result_arriving_while_composing_is_discarded() {
    let (_dir, _path, mut ws) = go_file("x:=1\n");
    let requested = request_format(&mut ws);
    press(&mut ws, "i");
    ws.update_composition("に", 0..3);

    finish(&mut ws, requested, Ok("x := 1\n"));

    assert_eq!(text(&ws), "x:=1");
    assert_eq!(status(&ws), "Format canceled while composing text");
}

#[test]
fn line_endings_of_a_crlf_file_are_preserved() {
    let (_dir, path, mut ws) = go_file("a:=1\r\nb:=2\r\n");

    format_as(&mut ws, "a := 1\nb := 2\n");
    press(&mut ws, ":w\n");

    assert_eq!(read(&path), "a := 1\r\nb := 2\r\n");
}

#[test]
fn buffers_without_a_formatter_are_left_alone() {
    let dir = TempDir::new();
    let txt = dir.file("a.txt", "x");

    for (mut ws, message) in [
        (
            Workspace::from_text("x"),
            "No formatter for an unnamed buffer (:w <path> first)",
        ),
        (open(&txt, None, None), "No formatter configured for a.txt"),
    ] {
        type_keys(&mut ws, ":fmt\n");

        assert!(ws.take_effects().is_empty(), "{message}");
        assert_eq!(status(&ws), message);
        assert_eq!(text(&ws), "x");
    }
}

#[test]
fn lines_added_to_a_crlf_file_leave_a_formatted_buffer_unchanged() {
    let (_dir, _path, mut ws) = go_file("func f() {\r\n}\r\n");
    press(&mut ws, "ox := 1\x1bOy := 2\x1bA\nz := 3\x1b:w\n");

    format_as(&mut ws, "func f() {\n\ty := 2\n\tz := 3\n\tx := 1\n}\n");

    assert_eq!(status(&ws), "Already formatted");
    assert!(!ws.document().is_dirty());
}

#[test]
fn the_caller_runs_the_formatter_with_lf_input_ending_in_a_newline() {
    let (_dir, _path, mut ws) = go_file("a\r\nb\r\n");
    let effect = request_effect(&mut ws);

    let WorkspaceEffect::FormatDocument { snapshot, .. } = &effect else {
        panic!("unexpected effect: {effect:?}");
    };

    assert_eq!(formatter_input(snapshot), "a\nb\n");
    assert!(effect.run().is_none());
}
