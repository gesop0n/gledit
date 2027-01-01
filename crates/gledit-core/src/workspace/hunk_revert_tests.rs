//! `<Space>hr` のハンクの差し戻し（ADR-0047）の振る舞い。

use std::fs;
use std::path::{Path, PathBuf};

use super::Workspace;
use super::editing_tests::{TempDir, open, press, run_with_line_diff, type_keys};
use super::lifecycle_tests::{read, status, text};
use super::lsp_sync_tests::{Server, Session, incremental};
use crate::effect::RequestId;
use crate::{
    DIFF_LINE_LIMIT, DocumentDiff, DocumentHunk, DocumentId, HunkRestoration, HunkRevertError,
    KeyEvent, WorkspaceEffect, WorkspaceEvent, parse_document_diff,
};

const HEAD: &str = "a\nb\nc\n";
const SAVED: &str = "a\nB\nc\n";
const DIFF: &str = "@@ -2 +2 @@\n-b\n+B\n";
const REVERTED: &str = "Reverted hunk (not saved; u to undo)";

/// UIの `git` が返す内容。
#[derive(Clone)]
pub(super) struct GitContent {
    /// `HEAD` のコミット。
    oid: String,
    /// `HEAD` の内容。
    original: String,
    saved: String,
    /// `original` から `saved` への `git diff -U0` のハンク。
    hunks: Vec<DocumentHunk>,
}

impl GitContent {
    pub(super) fn new(original: &str, saved: &str, diff: &str) -> Self {
        let DocumentDiff::Hunks(hunks) = parse_document_diff(diff.as_bytes(), DIFF_LINE_LIMIT)
        else {
            panic!("the diff has hunks: {diff}");
        };
        Self {
            oid: "head1".to_string(),
            original: original.to_string(),
            saved: saved.to_string(),
            hunks,
        }
    }

    pub(super) fn diff(&self) -> DocumentDiff {
        DocumentDiff::Hunks(self.hunks.clone())
    }

    pub(super) fn head(&self) -> Option<String> {
        Some(self.oid.clone())
    }

    pub(super) fn restore(
        &self,
        hunk: Option<&DocumentHunk>,
    ) -> Result<HunkRestoration, HunkRevertError> {
        HunkRestoration::new(
            self.oid.clone(),
            &self.saved,
            &self.original,
            &self.hunks,
            hunk,
        )
    }
}

/// UIの代わりに外部処理を実行し、`git` の要求には `git` の内容を返す。
fn drive(ws: &mut Workspace, git: &GitContent) {
    loop {
        let effects = ws.take_effects();
        if effects.is_empty() {
            break;
        }
        for effect in effects {
            let event = match effect {
                WorkspaceEffect::LoadDocumentDiff {
                    request,
                    document,
                    path,
                    ..
                } => Some(WorkspaceEvent::DocumentDiffLoaded {
                    request,
                    document,
                    path,
                    result: Ok(git.diff()),
                    head: git.head(),
                }),
                WorkspaceEffect::LoadHunkRevert {
                    request,
                    document,
                    path,
                    hunk,
                    ..
                } => Some(WorkspaceEvent::HunkRevertLoaded {
                    request,
                    document,
                    path,
                    result: git.restore(hunk.as_ref()),
                }),
                effect => effect.run(),
            };
            if let Some(event) = event {
                ws.handle_event(event);
            }
        }
    }
}

fn press_git(ws: &mut Workspace, git: &GitContent, keys: &str) {
    for ch in keys.chars() {
        type_keys(ws, &ch.to_string());
        drive(ws, git);
    }
}

/// 保存済みの内容を持つファイルを開き、行の差分の取得を終える。
fn opened(git: &GitContent) -> (TempDir, PathBuf, Workspace) {
    let dir = TempDir::new();
    let path = dir.file("a.txt", &git.saved);
    let mut ws = Workspace::new();
    ws.open_path(&path, None, None);
    drive(&mut ws, git);
    (dir, path, ws)
}

/// 本文は末尾の改行を持たない。
fn buffer_of(content: &str) -> &str {
    content
        .strip_suffix("\r\n")
        .or_else(|| content.strip_suffix('\n'))
        .unwrap_or(content)
}

struct Case {
    name: &'static str,
    head: &'static str,
    saved: &'static str,
    diff: &'static str,
    /// 差し戻しを要求する前に押すキー。
    goto: &'static str,
    /// 差し戻した後に保存すると書き込まれる内容。
    written: &'static str,
}

#[test]
fn space_hr_restores_the_head_lines_of_the_hunk_as_one_unsaved_undo_step() {
    let cases = [
        Case {
            name: "modified line",
            head: HEAD,
            saved: SAVED,
            diff: DIFF,
            goto: "2G",
            written: HEAD,
        },
        Case {
            name: "added lines",
            head: "a\nb\n",
            saved: "a\nx\ny\nb\n",
            diff: "@@ -1,0 +2,2 @@\n+x\n+y\n",
            goto: "3G",
            written: "a\nb\n",
        },
        Case {
            name: "added first line",
            head: "a\n",
            saved: "x\na\n",
            diff: "@@ -0,0 +1 @@\n+x\n",
            goto: "",
            written: "a\n",
        },
        Case {
            name: "added last lines",
            head: "a\n",
            saved: "a\nx\ny\n",
            diff: "@@ -1,0 +2,2 @@\n+x\n+y\n",
            goto: "G",
            written: "a\n",
        },
        Case {
            name: "deleted lines",
            head: "a\nb\nc\nd\n",
            saved: "a\nd\n",
            diff: "@@ -2,2 +1,0 @@\n-b\n-c\n",
            goto: "",
            written: "a\nb\nc\nd\n",
        },
        Case {
            name: "deleted first line",
            head: "a\nb\nc\n",
            saved: "b\nc\n",
            diff: "@@ -1 +0,0 @@\n-a\n",
            goto: "",
            written: "a\nb\nc\n",
        },
        Case {
            name: "deleted last lines",
            head: "a\nb\nc\n",
            saved: "a\n",
            diff: "@@ -2,2 +1,0 @@\n-b\n-c\n",
            goto: "",
            written: "a\nb\nc\n",
        },
        Case {
            name: "deletions above and below the cursor line",
            head: "x\na\ny\n",
            saved: "a\n",
            diff: "@@ -1 +0,0 @@\n-x\n@@ -3 +1,0 @@\n-y\n",
            goto: "",
            written: "a\ny\n",
        },
        Case {
            name: "one of two hunks",
            head: "a\nb\nc\nd\n",
            saved: "A\nb\nc\nD\n",
            diff: "@@ -1 +1 @@\n-a\n+A\n@@ -4 +4 @@\n-d\n+D\n",
            goto: "4G",
            written: "A\nb\nc\nd\n",
        },
        Case {
            name: "all lines added to an empty file",
            head: "",
            saved: "a\nb\n",
            diff: "@@ -0,0 +1,2 @@\n+a\n+b\n",
            goto: "",
            written: "",
        },
        Case {
            name: "all lines deleted",
            head: "a\nb\n",
            saved: "",
            diff: "@@ -1,2 +0,0 @@\n-a\n-b\n",
            goto: "",
            written: "a\nb\n",
        },
        Case {
            name: "empty line added to an empty file",
            head: "",
            saved: "\n",
            diff: "@@ -0,0 +1 @@\n+\n",
            goto: "",
            written: "",
        },
        Case {
            name: "empty line deleted",
            head: "\n",
            saved: "",
            diff: "@@ -1 +0,0 @@\n-\n",
            goto: "",
            written: "\n",
        },
        Case {
            name: "last empty line deleted",
            head: "a\n\n",
            saved: "a\n",
            diff: "@@ -2 +1,0 @@\n-\n",
            goto: "",
            written: "a\n\n",
        },
        Case {
            name: "last empty line added",
            head: "a\n",
            saved: "a\n\n",
            diff: "@@ -1,0 +2 @@\n+\n",
            goto: "G",
            written: "a\n",
        },
        Case {
            name: "line with the only different line ending",
            head: "a\r\nb\r\nc\r\n",
            saved: "a\r\nB\nc\r\n",
            diff: "@@ -2 +2 @@\n-b\r\n+B\n",
            goto: "2G",
            written: "a\r\nb\r\nc\r\n",
        },
        Case {
            name: "CRLF line",
            head: "a\r\nb\r\nc\r\n",
            saved: "a\r\nB\r\nc\r\n",
            diff: "@@ -2 +2 @@\n-b\r\n+B\r\n",
            goto: "2G",
            written: "a\r\nb\r\nc\r\n",
        },
        Case {
            name: "CRLF lines deleted at the end without a final newline",
            head: "a\r\nb\r\nc",
            saved: "a\r\n",
            diff: "@@ -2,2 +1,0 @@\n-b\r\n-c\n\\ No newline at end of file\n",
            goto: "",
            written: "a\r\nb\r\nc",
        },
        Case {
            name: "line endings of the whole file",
            head: "a\r\nb\r\n",
            saved: "a\nb\n",
            diff: "@@ -1,2 +1,2 @@\n-a\r\n-b\r\n+a\n+b\n",
            goto: "",
            written: "a\r\nb\r\n",
        },
        Case {
            name: "only the final newline was added",
            head: "a\nb",
            saved: "a\nb\n",
            diff: "@@ -2 +2 @@\n-b\n\\ No newline at end of file\n+b\n",
            goto: "2G",
            written: "a\nb",
        },
        Case {
            name: "only the final newline was removed",
            head: "a\nb\n",
            saved: "a\nb",
            diff: "@@ -2 +2 @@\n-b\n+b\n\\ No newline at end of file\n",
            goto: "2G",
            written: "a\nb\n",
        },
        Case {
            name: "appended lines without a final newline",
            head: "a\n",
            saved: "a\nx\ny",
            diff: "@@ -1,0 +2,2 @@\n+x\n+y\n\\ No newline at end of file\n",
            goto: "G",
            written: "a\n",
        },
        Case {
            name: "appended line after a last line without a newline",
            head: "a\nb",
            saved: "a\nb\nc",
            diff: "@@ -2 +2,2 @@\n-b\n\\ No newline at end of file\n+b\n+c\n\\ No newline at end of file\n",
            goto: "G",
            written: "a\nb",
        },
    ];

    for case in cases {
        let git = GitContent::new(case.head, case.saved, case.diff);
        let (_dir, path, mut ws) = opened(&git);
        let before = text(&ws);

        press_git(&mut ws, &git, &format!("{} hr", case.goto));

        assert_eq!(status(&ws), REVERTED, "{}", case.name);
        assert_eq!(text(&ws), buffer_of(case.written), "{}", case.name);
        assert!(ws.document().is_dirty(), "{}", case.name);
        assert_eq!(read(&path), case.saved, "{}", case.name);

        press(&mut ws, "u");
        assert_eq!(text(&ws), before, "{}", case.name);
        assert!(!ws.document().is_dirty(), "{}", case.name);

        press(&mut ws, "\x12:w\n");
        assert_eq!(read(&path), case.written, "{}", case.name);
    }
}

#[test]
fn undo_after_saving_the_reverted_content_restores_the_final_newline_and_line_endings() {
    for (head, saved, diff) in [
        (
            "a\nb",
            "a\nb\n",
            "@@ -2 +2 @@\n-b\n\\ No newline at end of file\n+b\n",
        ),
        (
            "a\r\nb\r\n",
            "a\nb\n",
            "@@ -1,2 +1,2 @@\n-a\r\n-b\r\n+a\n+b\n",
        ),
    ] {
        let git = GitContent::new(head, saved, diff);
        let (_dir, path, mut ws) = opened(&git);
        press_git(&mut ws, &git, "G hr");
        press(&mut ws, ":w\n");
        assert_eq!(read(&path), head);

        press(&mut ws, "u");
        assert!(ws.document().is_dirty(), "{head:?}");
        press(&mut ws, ":w\n");

        assert_eq!(read(&path), saved);
    }
}

#[test]
fn a_hunk_is_reverted_after_saving_added_a_final_newline_to_a_file_without_one() {
    struct Case {
        /// 開くファイルの内容。末尾の改行はない。
        opened: &'static str,
        /// 末尾に改行を加えて保存するキー。
        keys: &'static str,
        saved: &'static str,
        head: &'static str,
        diff: &'static str,
        goto: &'static str,
        written: &'static str,
    }
    let cases = [
        Case {
            opened: "a",
            keys: "A\n\x1b:w\n",
            saved: "a\n",
            head: "a",
            diff: "@@ -1 +1 @@\n-a\n\\ No newline at end of file\n+a\n",
            goto: "gg",
            written: "a",
        },
        Case {
            opened: "a",
            keys: "A\nb\n\x1b:w\n",
            saved: "a\nb\n",
            head: "a",
            diff: "@@ -1 +1,2 @@\n-a\n\\ No newline at end of file\n+a\n+b\n",
            goto: "gg",
            written: "a",
        },
        Case {
            opened: "a",
            keys: "A\nb\n\x1b:w\n",
            saved: "a\nb\n",
            head: "a\n",
            diff: "@@ -1,0 +2 @@\n+b\n",
            goto: "2G",
            written: "a\n",
        },
        Case {
            opened: "a",
            keys: "A\n\x1b:w\n",
            saved: "a\n",
            head: "a\nb\n",
            diff: "@@ -2 +1,0 @@\n-b\n",
            goto: "gg",
            written: "a\nb\n",
        },
        Case {
            opened: "a\nb",
            keys: "GA\n\x1bggIX\x1b:w\n",
            saved: "Xa\nb\n",
            head: "a\nb\n",
            diff: "@@ -1 +1 @@\n-a\n+Xa\n",
            goto: "gg",
            written: "a\nb\n",
        },
    ];

    for case in cases {
        let git = GitContent::new(case.head, case.saved, case.diff);
        let dir = TempDir::new();
        let path = dir.file("a.txt", case.opened);
        let mut ws = Workspace::new();
        ws.open_path(&path, None, None);
        drive(&mut ws, &git);
        press_git(&mut ws, &git, case.keys);
        assert_eq!(read(&path), case.saved);
        let before = text(&ws);

        press_git(&mut ws, &git, &format!("{} hr", case.goto));

        assert_eq!(status(&ws), REVERTED, "{:?}", case.head);
        press(&mut ws, "u");
        assert_eq!(text(&ws), before, "{:?}", case.head);
        press(&mut ws, "\x12:w\n");
        assert_eq!(read(&path), case.written);
    }
}

#[test]
fn a_hunk_of_a_buffer_whose_line_endings_were_normalized_by_saving_is_restored() {
    // 保存すると改行コードがそろうが、本文は読み込んだ改行コードを持ち続ける。
    let git = GitContent::new("a\nb\nC\n", "a\nb\nc\n", "@@ -3 +3 @@\n-C\n+c\n");
    let dir = TempDir::new();
    let path = dir.file("a.txt", "a\nb\r\nc\n");
    let mut ws = Workspace::new();
    ws.open_path(&path, None, None);
    drive(&mut ws, &git);
    press_git(&mut ws, &git, ":w\n");

    press_git(&mut ws, &git, "3G hr:w\n");

    assert_eq!(read(&path), "a\nb\nC\n");
}

#[test]
fn reverting_only_the_final_newline_sends_the_new_content_to_the_language_server() {
    let git = GitContent::new(
        "a\nb",
        "a\nb\n",
        "@@ -2 +2 @@\n-b\n\\ No newline at end of file\n+b\n",
    );
    let (mut session, _dir, commands) =
        Session::ready(Some(incremental()), &[("main.go", "a\nb\n")]);
    let mut server = Server::default();
    server.receive(&commands);
    session.git = Some(git);
    // 保存し直して、行の差分を取得する。
    server.receive(&session.press(":w\n"));
    let uri = session.uri();

    server.receive(&session.press("G hr"));
    server.receive(&session.elapse());
    assert_eq!(server.text(&uri), "a\nb");

    server.receive(&session.press("u"));
    server.receive(&session.elapse());
    assert_eq!(server.text(&uri), "a\nb\n");
}

/// 差し戻しを要求せず、`message` を表示して本文を変えないことを確かめる。
#[track_caller]
fn assert_refused(ws: &mut Workspace, message: &str) {
    ws.take_effects();
    let before = text(ws);

    type_keys(ws, " hr");

    assert_eq!(status(ws), message);
    assert_eq!(text(ws), before, "{message}");
    assert!(
        !ws.take_effects()
            .iter()
            .any(|effect| matches!(effect, WorkspaceEffect::LoadHunkRevert { .. })),
        "{message}"
    );
}

#[test]
fn space_hr_refuses_documents_and_lines_that_cannot_be_reverted() {
    type Setup = fn(&mut Workspace, &Path);
    let cases: [(&str, Setup); 6] = [
        (
            "Cannot revert hunk: unsaved changes (save first)",
            |ws, _| press(ws, "2Gx"),
        ),
        (
            "Cannot revert hunk: the file changed on disk",
            |ws, path| {
                press(ws, "2Gx");
                fs::write(path, "external\n").unwrap();
                ws.check_external_changes();
                press(ws, "0");
            },
        ),
        (
            "Cannot revert hunk: the file was deleted on disk",
            |ws, path| {
                press(ws, "2G");
                fs::remove_file(path).unwrap();
                ws.check_external_changes();
                press(ws, "0");
            },
        ),
        ("Cannot revert hunk: save in progress", |ws, _| {
            press(ws, "2G");
            type_keys(ws, ":w\n");
        }),
        ("No git hunk at cursor", |ws, _| press(ws, "3G")),
        ("Cannot revert hunk: git diff is still loading", |ws, _| {
            press(ws, "2G");
            // 保存の完了まで実行し、保存後の差分の取得には応答しない。
            press(ws, ":w\n");
        }),
    ];

    for (message, setup) in cases {
        let git = GitContent::new(HEAD, SAVED, DIFF);
        let (_dir, path, mut ws) = opened(&git);
        setup(&mut ws, &path);

        assert_refused(&mut ws, message);
    }
}

#[test]
fn space_hr_refuses_buffers_without_a_saved_file() {
    let mut unnamed = Workspace::from_text("a");
    assert_refused(&mut unnamed, "Cannot revert hunk: the buffer has no file");

    let dir = TempDir::new();
    let mut new_file = open(&dir.0.join("new.txt"), None, None);
    assert_refused(
        &mut new_file,
        "Cannot revert hunk: the file is not saved yet",
    );
}

/// 応答を待っている差し戻しの要求。
struct Request {
    request: RequestId,
    document: DocumentId,
    path: PathBuf,
    hunk: Option<DocumentHunk>,
}

impl Request {
    fn send(ws: &mut Workspace) -> Self {
        type_keys(ws, " hr");
        ws.take_effects()
            .into_iter()
            .find_map(|effect| match effect {
                WorkspaceEffect::LoadHunkRevert {
                    request,
                    document,
                    path,
                    hunk,
                    ..
                } => Some(Self {
                    request,
                    document,
                    path,
                    hunk,
                }),
                _ => None,
            })
            .expect("a revert request")
    }

    /// `git` の内容から組み立てた結果を返す。
    fn respond(&self, ws: &mut Workspace, git: &GitContent) {
        self.deliver(ws, git.restore(self.hunk.as_ref()));
    }

    fn deliver(&self, ws: &mut Workspace, result: Result<HunkRestoration, HunkRevertError>) {
        ws.handle_event(WorkspaceEvent::HunkRevertLoaded {
            request: self.request,
            document: self.document,
            path: self.path.clone(),
            result,
        });
    }
}

#[test]
fn a_reason_reported_by_git_is_shown_and_the_buffer_is_kept() {
    for reason in [
        "not in a git repository",
        "untracked file",
        "binary file",
        "file is not valid UTF-8",
    ] {
        // `git` の管理外のファイルは、行の差分を持たない。
        let git = GitContent::new(HEAD, SAVED, "");
        let (_dir, _path, mut ws) = opened(&git);
        let request = Request::send(&mut ws);

        request.deliver(&mut ws, Err(HunkRevertError::Refused(reason.to_string())));

        assert_eq!(status(&ws), format!("Cannot revert hunk: {reason}"));
        assert_eq!(text(&ws), buffer_of(SAVED));
    }

    let git = GitContent::new(SAVED, SAVED, "");
    let (_dir, _path, mut ws) = opened(&git);
    press_git(&mut ws, &git, " hr");
    assert_eq!(status(&ws), "No git hunk at cursor");
}

#[test]
fn responses_that_no_longer_match_the_document_are_discarded() {
    type Change = fn(&mut Workspace, &mut GitContent);
    let canceled = |reason: &str| format!("Hunk revert canceled: {reason}");
    let cases: [(String, Change); 11] = [
        (canceled("the buffer changed"), |ws, _| press(ws, "x")),
        (canceled("the buffer changed"), |ws, _| press(ws, "xu")),
        (canceled("the view changed"), |ws, _| press(ws, "i")),
        (canceled("the view changed"), |ws, _| press(ws, "j")),
        (canceled("a command is being typed"), |ws, _| press(ws, "2")),
        (canceled("a command is being typed"), |ws, _| press(ws, " ")),
        (canceled("save in progress"), |ws, _| type_keys(ws, ":w\n")),
        (canceled("HEAD changed"), |_, git| {
            git.oid = "head2".to_string();
        }),
        (canceled("the file changed on disk"), |_, git| {
            *git = GitContent::new(HEAD, "a\nBB\nc\n", "@@ -2 +2 @@\n-b\n+BB\n");
        }),
        (canceled("the git diff changed"), |_, git| {
            *git = GitContent::new(HEAD, SAVED, "@@ -1,2 +2 @@\n-a\n-b\n+B\n");
        }),
        (
            canceled("the git diff does not match the file"),
            |_, git| {
                git.saved = "a\nB\nC\n".to_string();
            },
        ),
    ];

    for (message, change) in cases {
        let mut git = GitContent::new(HEAD, SAVED, DIFF);
        let (_dir, _path, mut ws) = opened(&git);
        press_git(&mut ws, &git, "2G");
        let request = Request::send(&mut ws);
        change(&mut ws, &mut git);
        let before = text(&ws);

        request.respond(&mut ws, &git);

        assert_eq!(status(&ws), message);
        assert_eq!(text(&ws), before, "{message}");
    }
}

#[test]
fn a_response_does_not_interrupt_an_operator_that_is_waiting_for_a_motion() {
    let git = GitContent::new(HEAD, SAVED, DIFF);
    let (_dir, _path, mut ws) = opened(&git);
    press_git(&mut ws, &git, "2G");
    let request = Request::send(&mut ws);
    type_keys(&mut ws, "d");

    request.respond(&mut ws, &git);
    press(&mut ws, "d");

    assert_eq!(text(&ws), "a\nc");
}

#[test]
fn a_response_after_switching_to_another_pane_of_the_same_document_is_discarded() {
    let git = GitContent::new(HEAD, SAVED, DIFF);
    let (_dir, _path, mut ws) = opened(&git);
    press_git(&mut ws, &git, "2G:vsplit\n");
    let request = Request::send(&mut ws);
    ws.handle_key(KeyEvent::ctrl_char('w'));
    press(&mut ws, "w");

    request.respond(&mut ws, &git);

    assert_eq!(status(&ws), "Hunk revert canceled: the view changed");
    assert_eq!(text(&ws), buffer_of(SAVED));
}

#[test]
fn a_response_read_before_head_moved_is_discarded_after_the_diff_is_reloaded() {
    let git = GitContent::new(HEAD, SAVED, DIFF);
    let (_dir, _path, mut ws) = opened(&git);
    press_git(&mut ws, &git, "2G");
    let request = Request::send(&mut ws);
    let mut moved = git.clone();
    moved.oid = "head2".to_string();
    // 保存し直すと行の差分を取得し直し、移った後の `HEAD` が基準になる。
    press_git(&mut ws, &moved, ":w\n");

    request.respond(&mut ws, &git);

    assert_eq!(status(&ws), "Hunk revert canceled: HEAD changed");
    assert_eq!(text(&ws), buffer_of(SAVED));
}

#[test]
fn a_response_is_discarded_when_head_was_unknown_at_the_request() {
    let git = GitContent::new(HEAD, SAVED, DIFF);
    let dir = TempDir::new();
    let path = dir.file("a.txt", SAVED);
    let mut ws = Workspace::new();
    ws.open_path(&path, None, None);
    run_with_line_diff(&mut ws, &git.diff());
    press(&mut ws, "2G");
    let request = Request::send(&mut ws);

    request.respond(&mut ws, &git);

    assert_eq!(status(&ws), "Hunk revert canceled: HEAD changed");
    assert_eq!(text(&ws), buffer_of(SAVED));
}

#[test]
fn a_hunk_is_refused_when_one_line_ending_cannot_preserve_the_result() {
    for (original, saved, diff) in [
        // 対象外の行の改行コードが、保存すると変わる。
        ("a\nb\nc\r\n", "a\nB\nc\r\n", DIFF),
        // 差し戻す行の改行コードが、保存すると失われる。
        ("a\nb\r\nc\n", SAVED, "@@ -2 +2 @@\n-b\r\n+B\n"),
    ] {
        let git = GitContent::new(original, saved, diff);
        let (_dir, _path, mut ws) = opened(&git);

        press_git(&mut ws, &git, "2G hr");

        assert_eq!(
            status(&ws),
            "Cannot revert hunk: mixed LF and CRLF line endings cannot be saved"
        );
        assert_eq!(text(&ws), buffer_of(saved));
        assert!(!ws.document().is_dirty());
    }
}

#[test]
fn a_hunk_that_changes_nothing_is_not_reported_as_reverted() {
    let git = GitContent::new("a\n", "a\n", "@@ -1 +1 @@\n-a\n+a\n");
    let (_dir, _path, mut ws) = opened(&git);

    press_git(&mut ws, &git, " hr");

    assert_eq!(status(&ws), "Hunk revert canceled: nothing to revert");
    assert!(!ws.document().is_dirty());
}

#[test]
fn only_the_response_to_the_latest_request_is_applied() {
    let git = GitContent::new(HEAD, SAVED, DIFF);
    let (_dir, _path, mut ws) = opened(&git);
    press_git(&mut ws, &git, "2G");
    let first = Request::send(&mut ws);
    let second = Request::send(&mut ws);

    first.respond(&mut ws, &git);
    assert_eq!(text(&ws), buffer_of(SAVED));

    second.respond(&mut ws, &git);
    assert_eq!(text(&ws), buffer_of(HEAD));
}

#[test]
fn a_response_for_a_tab_that_is_no_longer_shown_does_not_change_it() {
    let git = GitContent::new(HEAD, SAVED, DIFF);
    let (dir, _path, mut ws) = opened(&git);
    let other = dir.file("b.txt", "other\n");
    press_git(&mut ws, &git, "2G");
    let request = Request::send(&mut ws);
    press(&mut ws, &format!(":e {}\n", other.display()));

    request.respond(&mut ws, &git);

    let message = status(&ws);
    assert!(
        message.ends_with("Hunk revert canceled: the view changed"),
        "{message}"
    );
    press(&mut ws, ":bp\n");
    assert_eq!(text(&ws), buffer_of(SAVED));
    assert!(!ws.document().is_dirty());
}
