//! 保存時自動フォーマット（ADR-0049）の振る舞い。
//!
//! `gofmt` がなくても実行できるように、整形結果は [`WorkspaceEvent`] として渡す。

use std::fs;
use std::path::{Path, PathBuf};

use super::Workspace;
use super::editing_tests::{TempDir, press, run_effects, type_keys};
use super::lifecycle_tests::{edit, read, status, text, titles};
use crate::effect::RequestId;
use crate::{DocumentId, DocumentRevision, VimMode, WorkspaceEffect, WorkspaceEvent};

const ENABLED: &str = "[editor]\nformat_on_save = true\n";
const UNFORMATTED: &str = "package main\nfunc main(){}\n";
const FORMATTED: &str = "package main\n\nfunc main() {}\n";
/// `x` で先頭の1文字を消した `UNFORMATTED`。
const EDITED: &str = "ackage main\nfunc main(){}\n";

#[derive(Debug, Clone, Copy)]
struct Requested {
    request: RequestId,
    document: DocumentId,
    revision: DocumentRevision,
}

fn workspace(config: &str, path: &Path) -> Workspace {
    let mut ws = Workspace::new();
    ws.load_startup_config(Ok(Some(config.to_string())));
    ws.open_path(path, None, None);
    run_effects(&mut ws);
    ws
}

fn go_file(content: &str) -> (TempDir, PathBuf, Workspace) {
    let dir = TempDir::new();
    let path = dir.file("main.go", content);
    let ws = workspace(ENABLED, &path);
    (dir, path, ws)
}

/// 整形の要求だけを保留して返し、ほかの外部処理は要求がなくなるまで実行する。
fn settle(ws: &mut Workspace) -> Vec<Requested> {
    let mut formats = Vec::new();
    loop {
        let effects = ws.take_effects();
        if effects.is_empty() {
            return formats;
        }
        for effect in effects {
            match effect {
                WorkspaceEffect::FormatDocument {
                    request,
                    document,
                    revision,
                    ..
                } => formats.push(Requested {
                    request,
                    document,
                    revision,
                }),
                effect => {
                    if let Some(event) = effect.run() {
                        ws.handle_event(event);
                    }
                }
            }
        }
    }
}

fn requested(ws: &mut Workspace) -> Requested {
    let formats = settle(ws);
    let [requested] = formats[..] else {
        panic!("{formats:?}: {:?}", ws.status_message());
    };
    requested
}

fn finish(ws: &mut Workspace, requested: Requested, result: Result<&str, &str>) {
    ws.handle_event(WorkspaceEvent::DocumentFormatted {
        request: requested.request,
        document: requested.document,
        revision: requested.revision,
        result: result.map(str::to_string).map_err(str::to_string),
    });
}

#[test]
fn saving_writes_the_formatted_text_after_the_formatter_finishes() {
    let (_dir, path, mut ws) = go_file(UNFORMATTED);

    type_keys(&mut ws, ":w\n");
    let effects = ws.take_effects();
    let [effect] = &effects[..] else {
        panic!("{effects:?}");
    };
    // 後から出した整形の要求で置き換えると、保存が終わらなくなる。
    assert_eq!(effect.slot(), None);
    let WorkspaceEffect::FormatDocument {
        request,
        document,
        revision,
        ref formatter,
        for_save: true,
        ..
    } = *effect
    else {
        panic!("{effect:?}");
    };
    assert_eq!(formatter.program, "gofmt");
    assert_eq!(read(&path), UNFORMATTED);

    let requested = Requested {
        request,
        document,
        revision,
    };
    finish(&mut ws, requested, Ok(FORMATTED));
    assert!(settle(&mut ws).is_empty());

    assert_eq!(read(&path), FORMATTED);
    assert_eq!(text(&ws), FORMATTED.trim_end());
    assert!(!ws.document().is_dirty());
    assert!(status(&ws).starts_with("Written"), "{}", status(&ws));

    press(&mut ws, "u");
    assert_eq!(text(&ws), UNFORMATTED.trim_end());
    assert!(ws.document().is_dirty());
}

#[test]
fn an_already_formatted_buffer_is_written_without_a_new_undo_step() {
    let (_dir, path, mut ws) = go_file(UNFORMATTED);
    press(&mut ws, "x");

    type_keys(&mut ws, ":w\n");
    let requested = requested(&mut ws);
    finish(&mut ws, requested, Ok(EDITED));
    settle(&mut ws);

    assert_eq!(read(&path), EDITED);
    press(&mut ws, "u");
    assert_eq!(text(&ws), UNFORMATTED.trim_end());
}

#[test]
fn files_without_format_on_save_or_a_formatter_are_written_directly() {
    let cases = [
        ("", "main.go"),
        (
            "[editor]\nformat_on_save = true\n[languages.go]\nformat_on_save = false\n",
            "main.go",
        ),
        (
            "[editor]\nformat_on_save = true\n[languages.go]\nformatter = { enabled = false }\n",
            "main.go",
        ),
        (ENABLED, "notes.txt"),
    ];

    for (config, name) in cases {
        let dir = TempDir::new();
        let path = dir.file(name, "ab\n");
        let mut ws = workspace(config, &path);
        press(&mut ws, "x");

        type_keys(&mut ws, ":w\n");

        assert!(settle(&mut ws).is_empty(), "{config:?} {name}");
        assert_eq!(read(&path), "b\n", "{config:?} {name}");
    }
}

#[test]
fn the_format_skipping_commands_write_the_buffer_as_it_is() {
    for (command, quits) in [(":wnf\n", false), (":wqnf\n", true), (":wanf\n", false)] {
        let (_dir, path, mut ws) = go_file(UNFORMATTED);
        press(&mut ws, "x");

        type_keys(&mut ws, command);

        assert!(settle(&mut ws).is_empty(), "{command:?}");
        assert_eq!(read(&path), EDITED, "{command:?}");
        assert_eq!(ws.should_quit(), quits, "{command:?}");
    }

    let (dir, path, mut ws) = go_file(UNFORMATTED);
    let copy = dir.0.join("copy.go");
    type_keys(&mut ws, &format!(":wnf {}\n", copy.display()));
    assert!(settle(&mut ws).is_empty());
    assert_eq!(read(&copy), UNFORMATTED);
    assert_eq!(read(&path), UNFORMATTED);
}

#[test]
fn a_forced_write_overwrites_external_changes_after_formatting() {
    let (_dir, path, mut ws) = go_file(UNFORMATTED);
    fs::write(&path, "from agent\n").unwrap();

    type_keys(&mut ws, ":w\n");
    let first = requested(&mut ws);
    finish(&mut ws, first, Ok(FORMATTED));
    settle(&mut ws);
    assert!(status(&ws).contains("save aborted"), "{}", status(&ws));
    assert_eq!(read(&path), "from agent\n");

    type_keys(&mut ws, ":w!\n");
    let forced = requested(&mut ws);
    finish(&mut ws, forced, Ok(FORMATTED));
    settle(&mut ws);
    assert_eq!(read(&path), FORMATTED);
    assert!(!ws.has_external_conflict());
}

#[test]
fn the_forced_format_skipping_write_overwrites_external_changes_as_it_is() {
    let (_dir, path, mut ws) = go_file(UNFORMATTED);
    press(&mut ws, "x");
    fs::write(&path, "from agent\n").unwrap();

    type_keys(&mut ws, ":wnf!\n");

    assert!(settle(&mut ws).is_empty());
    assert_eq!(read(&path), EDITED);
}

#[test]
fn a_failed_format_cancels_the_save_and_the_pending_close() {
    let failures = [
        (Err("gofmt timed out after 5s"), "timed out"),
        (Err("gofmt not found in PATH"), "not found"),
        (Ok(""), "empty output"),
        (Ok("package main\0\n"), "NUL byte"),
    ];

    for command in [":w\n", ":wq\n", ":x\n", ":wqa\n", ":xa\n"] {
        for (result, reason) in failures {
            let (_dir, path, mut ws) = go_file(UNFORMATTED);
            press(&mut ws, "x");

            type_keys(&mut ws, command);
            let requested = requested(&mut ws);
            finish(&mut ws, requested, result);

            assert!(settle(&mut ws).is_empty(), "{command:?} {reason}");
            let message = status(&ws);
            assert!(message.starts_with("Save canceled"), "{message}");
            assert!(message.contains(reason), "{command:?} {message}");
            assert_eq!(read(&path), UNFORMATTED, "{command:?} {reason}");
            assert_eq!(text(&ws), EDITED.trim_end(), "{command:?} {reason}");
            assert!(ws.document().is_dirty(), "{command:?} {reason}");
            assert!(!ws.should_quit(), "{command:?} {reason}");

            // 予約を解放しているため、続けて保存できる。
            type_keys(&mut ws, ":wnf\n");
            settle(&mut ws);
            assert_eq!(read(&path), EDITED, "{command:?} {reason}");
            assert!(!ws.should_quit(), "{command:?} {reason}");
        }
    }
}

#[test]
fn a_failed_format_also_cancels_the_saves_waiting_for_it() {
    let (_dir, path, mut ws) = go_file(UNFORMATTED);
    press(&mut ws, "x");

    type_keys(&mut ws, ":w\n");
    let requested = requested(&mut ws);
    type_keys(&mut ws, ":wq\n");
    finish(&mut ws, requested, Err("gofmt: expected declaration"));

    assert!(settle(&mut ws).is_empty());
    assert_eq!(read(&path), UNFORMATTED);
    assert!(!ws.should_quit());
}

#[test]
fn a_failed_format_is_not_retried_for_a_buffer_edited_in_the_meantime() {
    let failures = [
        (Err("gofmt timed out after 5s"), "timed out"),
        (Ok(""), "empty output"),
        (Ok("package main\0\n"), "NUL byte"),
    ];

    for (result, reason) in failures {
        let (_dir, path, mut ws) = go_file(UNFORMATTED);
        type_keys(&mut ws, ":w\n");
        let requested = requested(&mut ws);
        press(&mut ws, "x");
        type_keys(&mut ws, ":wq\n");

        finish(&mut ws, requested, result);

        assert!(settle(&mut ws).is_empty(), "{reason}");
        assert!(status(&ws).contains(reason), "{reason}: {}", status(&ws));
        assert_eq!(read(&path), UNFORMATTED, "{reason}");
        assert!(!ws.should_quit(), "{reason}");
    }
}

#[test]
fn write_and_quit_closes_after_the_formatted_text_is_written() {
    for command in [":wq\n", ":x\n", ":wqa\n", ":xa\n"] {
        let (_dir, path, mut ws) = go_file(UNFORMATTED);
        // `:wqa` は未保存の文書だけを保存する。
        press(&mut ws, "x");

        type_keys(&mut ws, command);
        let requested = requested(&mut ws);
        assert!(!ws.should_quit(), "{command:?}");
        finish(&mut ws, requested, Ok(FORMATTED));
        settle(&mut ws);

        assert!(ws.should_quit(), "{command:?}: {}", status(&ws));
        assert_eq!(read(&path), FORMATTED, "{command:?}");
    }
}

#[test]
fn write_all_formats_only_the_modified_documents() {
    for command in [":wa\n", ":wa!\n"] {
        let dir = TempDir::new();
        let a = dir.file("a.go", UNFORMATTED);
        let b = dir.file("b.go", UNFORMATTED);
        let clean = dir.file("c.go", UNFORMATTED);
        let mut ws = workspace(ENABLED, &a);
        press(&mut ws, "x");
        edit(&mut ws, &b);
        press(&mut ws, "x");
        edit(&mut ws, &clean);

        type_keys(&mut ws, command);
        let formats = settle(&mut ws);
        assert_eq!(formats.len(), 2, "{command:?}");
        for requested in formats {
            finish(&mut ws, requested, Ok(FORMATTED));
        }
        settle(&mut ws);

        assert_eq!(
            (read(&a).as_str(), read(&b).as_str()),
            (FORMATTED, FORMATTED)
        );
        assert_eq!(read(&clean), UNFORMATTED, "{command:?}");
        assert!(!ws.should_quit(), "{command:?}");
    }
}

#[test]
fn write_all_and_quit_waits_for_every_formatted_document() {
    let dir = TempDir::new();
    let a = dir.file("a.go", UNFORMATTED);
    let b = dir.file("b.go", UNFORMATTED);
    let mut ws = workspace(ENABLED, &a);
    press(&mut ws, "x");
    edit(&mut ws, &b);
    press(&mut ws, "x");

    type_keys(&mut ws, ":wqa\n");
    let formats = settle(&mut ws);
    let [first, second] = formats[..] else {
        panic!("{formats:?}");
    };
    finish(&mut ws, first, Ok(FORMATTED));
    settle(&mut ws);
    assert!(!ws.should_quit());
    finish(&mut ws, second, Ok(FORMATTED));
    settle(&mut ws);

    assert!(ws.should_quit(), "{}", status(&ws));
    assert_eq!(
        (read(&a).as_str(), read(&b).as_str()),
        (FORMATTED, FORMATTED)
    );
}

#[test]
fn write_all_and_quit_stays_open_when_one_document_cannot_be_formatted() {
    let dir = TempDir::new();
    let a = dir.file("a.go", UNFORMATTED);
    let b = dir.file("b.go", UNFORMATTED);
    let mut ws = workspace(ENABLED, &a);
    press(&mut ws, "x");
    edit(&mut ws, &b);
    press(&mut ws, "x");

    type_keys(&mut ws, ":wqa\n");
    let formats = settle(&mut ws);
    let [first, second] = formats[..] else {
        panic!("{formats:?}");
    };
    finish(&mut ws, first, Err("gofmt: expected declaration"));
    finish(&mut ws, second, Ok(FORMATTED));
    settle(&mut ws);

    assert!(!ws.should_quit());
    assert!(
        status(&ws).contains("expected declaration"),
        "{}",
        status(&ws)
    );
    assert_eq!(
        (read(&a).as_str(), read(&b).as_str()),
        (UNFORMATTED, FORMATTED)
    );
}

#[test]
fn editing_while_formatting_cancels_the_save_and_the_pending_close() {
    for command in [":w\n", ":wq\n", ":wqa\n"] {
        let (_dir, path, mut ws) = go_file(UNFORMATTED);
        press(&mut ws, "x");

        type_keys(&mut ws, command);
        let requested = requested(&mut ws);
        press(&mut ws, "x");
        finish(&mut ws, requested, Ok(FORMATTED));

        assert!(settle(&mut ws).is_empty(), "{command:?}");
        assert!(status(&ws).contains("buffer changed"), "{}", status(&ws));
        assert_eq!(text(&ws), "ckage main\nfunc main(){}", "{command:?}");
        assert_eq!(read(&path), UNFORMATTED, "{command:?}");
        assert!(!ws.should_quit(), "{command:?}");
    }
}

#[test]
fn composing_when_the_format_finishes_cancels_the_save() {
    let (_dir, path, mut ws) = go_file(UNFORMATTED);
    press(&mut ws, "x");

    type_keys(&mut ws, ":wq\n");
    let requested = requested(&mut ws);
    press(&mut ws, "i");
    ws.update_composition("に", 0..3);
    finish(&mut ws, requested, Ok(FORMATTED));

    assert!(settle(&mut ws).is_empty());
    assert!(status(&ws).contains("composing"), "{}", status(&ws));
    assert_eq!(text(&ws), EDITED.trim_end());
    assert_eq!(read(&path), UNFORMATTED);
    assert!(!ws.should_quit());
}

#[test]
fn a_save_requested_while_formatting_runs_after_the_running_one() {
    let (_dir, path, mut ws) = go_file(UNFORMATTED);

    type_keys(&mut ws, ":w\n");
    let first = requested(&mut ws);
    type_keys(&mut ws, ":w\n:wq\n");
    assert!(settle(&mut ws).is_empty());

    finish(&mut ws, first, Ok(FORMATTED));
    let second = requested(&mut ws);
    assert_eq!(read(&path), FORMATTED);
    assert!(!ws.should_quit());

    finish(&mut ws, second, Ok(FORMATTED));
    assert!(settle(&mut ws).is_empty());
    assert!(ws.should_quit(), "{}", status(&ws));
}

#[test]
fn a_save_requested_after_an_edit_replaces_the_stale_one() {
    let (_dir, path, mut ws) = go_file(UNFORMATTED);

    type_keys(&mut ws, ":w\n");
    let stale = requested(&mut ws);
    press(&mut ws, "x");
    type_keys(&mut ws, ":wq\n");
    finish(&mut ws, stale, Ok(FORMATTED));

    let latest = requested(&mut ws);
    assert_eq!(read(&path), UNFORMATTED);
    finish(&mut ws, latest, Ok("ackage main\n"));
    settle(&mut ws);

    assert_eq!(read(&path), "ackage main\n");
    assert!(ws.should_quit(), "{}", status(&ws));
}

#[test]
fn an_unnamed_buffer_is_formatted_for_the_name_it_takes() {
    let dir = TempDir::new();
    let path = dir.0.join("main.go");
    let mut ws = Workspace::new_in_directory(&dir.0);
    ws.load_startup_config(Ok(Some(ENABLED.to_string())));
    press(&mut ws, "ipackage main\x1b");

    type_keys(&mut ws, ":w main.go\n");
    let stale = requested(&mut ws);
    type_keys(&mut ws, "A //\x1b:w\n");
    finish(&mut ws, stale, Ok("package main\n"));
    // 名前を付ける保存を置き換えた `:w` にも、その名前を引き継ぐ。
    let latest = requested(&mut ws);
    assert!(!path.exists());
    finish(&mut ws, latest, Ok("package main //\n"));
    settle(&mut ws);

    assert_eq!(read(&path), "package main //\n");
    assert_eq!(titles(&ws), ["main.go"]);
    assert!(!ws.document().is_dirty());
    // 同じ保存先を引き継いだため、取り消しは知らせない。
    assert!(status(&ws).starts_with("Written"), "{}", status(&ws));
}

#[test]
fn a_later_save_does_not_inherit_the_forced_overwrite_of_a_stale_one() {
    let dir = TempDir::new();
    let taken = dir.file("taken.go", "package taken\n");
    let mut ws = Workspace::new_in_directory(&dir.0);
    ws.load_startup_config(Ok(Some(ENABLED.to_string())));
    press(&mut ws, "ipackage main\x1b");

    type_keys(&mut ws, ":w! taken.go\n");
    let stale = requested(&mut ws);
    type_keys(&mut ws, "A //\x1b:w\n");
    finish(&mut ws, stale, Ok("package main\n"));
    let latest = requested(&mut ws);
    finish(&mut ws, latest, Ok("package main //\n"));
    settle(&mut ws);

    assert_eq!(read(&taken), "package taken\n");
    assert!(
        status(&ws).contains("add ! to overwrite"),
        "{}",
        status(&ws)
    );
}

#[test]
fn a_save_as_replaced_by_a_later_save_is_reported_and_stays_open() {
    for command in [":w\n", ":wq\n", ":wqa\n"] {
        let (dir, path, mut ws) = go_file(UNFORMATTED);
        let other = dir.0.join("other.go");

        type_keys(&mut ws, &format!(":w {}\n", other.display()));
        let stale = requested(&mut ws);
        press(&mut ws, "x");
        type_keys(&mut ws, command);
        finish(&mut ws, stale, Ok(FORMATTED));
        let latest = requested(&mut ws);
        finish(&mut ws, latest, Ok("ackage main\n"));
        settle(&mut ws);

        assert_eq!(read(&path), "ackage main\n", "{command:?}");
        assert!(!other.exists(), "{command:?}");
        let canceled = format!("Save to {} canceled", other.display());
        assert!(
            status(&ws).contains(&canceled),
            "{command:?}: {}",
            status(&ws)
        );
        assert!(!ws.should_quit(), "{command:?}");
    }
}

#[test]
fn formatting_keeps_the_line_ending_of_the_file() {
    let (_dir, path, mut ws) = go_file("package main\r\nfunc main(){}\r\n");

    type_keys(&mut ws, ":w\n");
    let requested = requested(&mut ws);
    finish(&mut ws, requested, Ok(FORMATTED));
    settle(&mut ws);

    assert_eq!(read(&path), "package main\r\n\r\nfunc main() {}\r\n");
}

#[test]
fn saving_in_insert_mode_keeps_typing_and_formatting_as_separate_undo_steps() {
    let (_dir, path, mut ws) = go_file("x:=1\n");

    type_keys(&mut ws, "A0");
    ws.save(false);
    let requested = requested(&mut ws);
    finish(&mut ws, requested, Ok("x := 10\n"));
    settle(&mut ws);

    assert_eq!(ws.vim().mode(), VimMode::Insert);
    assert_eq!(read(&path), "x := 10\n");
    assert!(!ws.document().is_dirty());
    press(&mut ws, "\x1bu");
    assert_eq!(text(&ws), "x:=10");
    press(&mut ws, "u");
    assert_eq!(text(&ws), "x:=1");
}

#[test]
fn closing_reloading_and_quitting_are_refused_while_formatting() {
    let (_dir, path, mut ws) = go_file(UNFORMATTED);

    type_keys(&mut ws, ":w\n");
    let requested = requested(&mut ws);
    for command in [":q\n", ":qa\n", ":bd\n", ":e!\n"] {
        type_keys(&mut ws, command);
        assert!(status(&ws).contains("Save in progress"), "{command:?}");
        assert!(!ws.should_quit(), "{command:?}");
    }
    assert!(!ws.request_quit());

    type_keys(&mut ws, ":qa!\n");
    assert!(!ws.should_quit());
    finish(&mut ws, requested, Ok(FORMATTED));
    assert!(!ws.should_quit());
    settle(&mut ws);

    assert!(ws.should_quit());
    assert_eq!(read(&path), FORMATTED);
}

#[test]
fn a_forced_quit_waiting_for_the_formatter_is_canceled_when_it_fails() {
    let (_dir, path, mut ws) = go_file(UNFORMATTED);
    press(&mut ws, "x");

    type_keys(&mut ws, ":w\n");
    let requested = requested(&mut ws);
    type_keys(&mut ws, ":qa!\n");
    finish(&mut ws, requested, Err("gofmt: expected declaration"));
    settle(&mut ws);

    assert!(!ws.should_quit());
    assert_eq!(read(&path), UNFORMATTED);
}

#[test]
fn force_closing_a_document_while_formatting_cancels_its_save() {
    let dir = TempDir::new();
    let text_file = dir.file("a.txt", "a");
    let go = dir.file("main.go", UNFORMATTED);
    let mut ws = workspace(ENABLED, &text_file);
    edit(&mut ws, &go);

    type_keys(&mut ws, ":w\n");
    let requested = requested(&mut ws);
    type_keys(&mut ws, ":bd!\n");
    assert!(
        status(&ws).contains("closed while formatting"),
        "{}",
        status(&ws)
    );

    finish(&mut ws, requested, Ok(FORMATTED));
    assert!(settle(&mut ws).is_empty());
    assert_eq!(read(&go), UNFORMATTED);
    assert!(ws.request_quit());
}

#[test]
fn a_save_waiting_for_the_same_file_starts_when_the_formatting_one_is_canceled() {
    for cancel in ["failure", "close"] {
        let dir = TempDir::new();
        let a = dir.file("a.go", UNFORMATTED);
        let b = dir.file("b.txt", "b");
        let out = dir.0.join("out.go");
        let mut ws = workspace(ENABLED, &b);
        edit(&mut ws, &a);

        type_keys(&mut ws, &format!(":w {}\n", out.display()));
        let requested = requested(&mut ws);
        // 同じファイルへの書き込みは、整形中の予約が解放されるまで待つ。
        edit(&mut ws, &b);
        type_keys(&mut ws, &format!(":wnf {}\n", out.display()));
        assert!(!out.exists(), "{cancel}");

        if cancel == "failure" {
            finish(&mut ws, requested, Err("gofmt: failed"));
        } else {
            edit(&mut ws, &a);
            type_keys(&mut ws, ":bd!\n");
        }
        settle(&mut ws);

        assert_eq!(read(&out), "b", "{cancel}");
    }
}

#[test]
fn a_file_opened_while_its_formatted_save_is_pending_is_loaded_afterwards() {
    let (dir, _path, mut ws) = go_file(UNFORMATTED);
    let copy = dir.file("copy.go", "old\n");

    type_keys(&mut ws, &format!(":w! {}\n", copy.display()));
    let requested = requested(&mut ws);
    type_keys(&mut ws, &format!(":e {}\n", copy.display()));
    assert!(settle(&mut ws).is_empty());
    assert_eq!(titles(&ws), ["main.go"]);

    finish(&mut ws, requested, Err("gofmt: failed"));
    settle(&mut ws);

    assert_eq!(titles(&ws), ["main.go", "copy.go"]);
    assert_eq!(text(&ws), "old");
}

#[test]
fn opening_the_destination_of_a_failed_format_keeps_the_failure_message() {
    // 読み込みの結果が、整形の失敗より先に届く場合と後に届く場合。
    for loaded_first in [true, false] {
        let (dir, _path, mut ws) = go_file(UNFORMATTED);
        let copy = dir.0.join("copy.go");
        type_keys(&mut ws, &format!(":w {}\n", copy.display()));
        let requested = requested(&mut ws);
        type_keys(&mut ws, &format!(":e {}\n", copy.display()));
        if loaded_first {
            assert!(settle(&mut ws).is_empty());
        }

        finish(&mut ws, requested, Err("gofmt: failed"));
        settle(&mut ws);

        assert_eq!(titles(&ws), ["main.go", "copy.go"], "{loaded_first}");
        let message = status(&ws);
        assert!(message.contains("gofmt: failed"), "{message}");
        assert!(message.contains(":wnf"), "{message}");
    }
}

#[test]
fn manual_format_is_refused_while_a_save_is_formatting() {
    let (_dir, _path, mut ws) = go_file(UNFORMATTED);

    type_keys(&mut ws, ":w\n");
    let requested = requested(&mut ws);
    type_keys(&mut ws, ":fmt\n");

    assert!(settle(&mut ws).is_empty());
    assert!(status(&ws).contains("Save in progress"), "{}", status(&ws));
    finish(&mut ws, requested, Ok(FORMATTED));
    settle(&mut ws);
    assert!(!ws.document().is_dirty());
}

#[test]
fn a_manual_format_requested_before_saving_does_not_cancel_the_save() {
    let (_dir, path, mut ws) = go_file(UNFORMATTED);

    type_keys(&mut ws, ":fmt\n");
    let manual = requested(&mut ws);
    type_keys(&mut ws, ":w\n");
    let saving = requested(&mut ws);

    finish(&mut ws, manual, Ok("package other\n"));
    assert_eq!(text(&ws), UNFORMATTED.trim_end());
    finish(&mut ws, saving, Ok(FORMATTED));
    settle(&mut ws);

    assert_eq!(read(&path), FORMATTED);
}
