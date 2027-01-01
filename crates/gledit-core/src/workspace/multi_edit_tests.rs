//! 複数ファイルの編集の計画と適用（ADR-0051）の振る舞い。

use std::fs;
use std::path::{Path, PathBuf};

use super::Workspace;
use super::editing_tests::{TempDir, press, run_effects, type_keys};
use super::lifecycle_tests::{deliver, edit, perform, read, status, text};
use super::lsp_sync_tests::{Server, Session, incremental};
use crate::{
    ByteOffset, FileEdits, MULTI_FILE_EDIT_COUNT_LIMIT, MULTI_FILE_EDIT_FILE_LIMIT,
    MULTI_FILE_EDIT_FILE_SIZE_LIMIT, MultiFileEditError, MultiFileEditOutcome, MultiFileEditReport,
    Point, RangeError, SourceEdits, TextEdit, Utf16Edit, Utf16Position, VimMode,
};

/// `(開始行, 開始列, 終了行, 終了列, 置き換える文字列)`。
type Change<'a> = (usize, usize, usize, usize, &'a str);

fn utf16(path: &Path, changes: &[Change]) -> FileEdits {
    let edits = changes
        .iter()
        .map(
            |&(line, character, end_line, end_character, new_text)| Utf16Edit {
                range: Utf16Position { line, character }..Utf16Position {
                    line: end_line,
                    character: end_character,
                },
                new_text: new_text.to_string(),
            },
        )
        .collect();
    FileEdits {
        path: path.to_path_buf(),
        edits: SourceEdits::Utf16(edits),
    }
}

fn bytes(path: &Path, changes: &[(usize, usize, &str)]) -> FileEdits {
    let edits = changes
        .iter()
        .map(|&(start, end, new_text)| TextEdit::new(ByteOffset(start)..ByteOffset(end), new_text))
        .collect();
    FileEdits {
        path: path.to_path_buf(),
        edits: SourceEdits::Bytes(edits),
    }
}

/// `files` を作り、`opened` を順に開いた、一時ディレクトリをルートにするワークスペース。
fn project(files: &[(&str, &str)], opened: &[&str]) -> (TempDir, Workspace) {
    let dir = TempDir::new();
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

#[track_caller]
fn plan(ws: &mut Workspace, files: Vec<FileEdits>) {
    let root = ws.project_scope().workspace_root;
    assert!(ws.plan_multi_file_edit(&root, files));
    run_effects(ws);
}

#[track_caller]
fn apply(ws: &mut Workspace, files: Vec<FileEdits>) {
    plan(ws, files);
    assert!(ws.apply_multi_file_edit(), "{:?}", ws.status_message());
    run_effects(ws);
}

#[track_caller]
fn canceled(ws: &Workspace) -> &MultiFileEditError {
    match ws.multi_file_edit_outcome() {
        Some(MultiFileEditOutcome::Canceled(error)) => error,
        outcome => panic!("not canceled: {outcome:?} ({:?})", ws.status_message()),
    }
}

#[track_caller]
fn applied(ws: &Workspace) -> &MultiFileEditReport {
    match ws.multi_file_edit_outcome() {
        Some(MultiFileEditOutcome::Applied(report)) => report,
        outcome => panic!("not applied: {outcome:?} ({:?})", ws.status_message()),
    }
}

fn canonical(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap()
}

/// `directory` 以下に残っている一時ファイル。
fn temporary_files(directory: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in fs::read_dir(directory).unwrap().map(Result::unwrap) {
        let path = entry.path();
        if entry.file_type().unwrap().is_dir() {
            found.extend(temporary_files(&path));
        } else if entry
            .file_name()
            .to_string_lossy()
            .starts_with(".gledit-tmp-")
        {
            found.push(path);
        }
    }
    found
}

#[test]
fn open_buffers_stay_unsaved_and_undoable_while_unopened_files_are_saved() {
    const OPEN: &str = "package main\nvar old = 1\n";
    let (mut session, dir, commands) =
        Session::ready_in_directory(Some(incremental()), &[("a.go", OPEN)]);
    let mut server = Server::default();
    server.receive(&commands);
    let (a, b) = (dir.0.join("a.go"), dir.file("b.go", "var x = old\n"));

    let commands = {
        let files = vec![
            utf16(&a, &[(1, 4, 1, 7, "new")]),
            bytes(&b, &[(8, 11, "new")]),
        ];
        assert!(session.ws.plan_multi_file_edit(&dir.0, files));
        let mut commands = session.drive();
        let preview = session.ws.multi_file_edit_preview().unwrap();
        assert_eq!(preview.change_count(), 2);
        assert_eq!(preview.open_files().collect::<Vec<_>>(), [canonical(&a)]);
        assert_eq!(
            preview.unopened_files().collect::<Vec<_>>(),
            [canonical(&b)]
        );
        assert!(preview.warning().unwrap().contains("cannot be undone"));
        // 確認するまで、文書もファイルも変更しない。
        assert_eq!(session.text(), "package main\nvar old = 1");
        assert_eq!(read(&b), "var x = old\n");

        assert!(session.ws.apply_multi_file_edit());
        commands.extend(session.drive());
        commands.extend(session.elapse());
        commands
    };
    server.receive(&commands);

    assert_eq!(session.text(), "package main\nvar new = 1");
    assert!(session.ws.document().is_dirty());
    assert_eq!(read(&a), OPEN);
    assert_eq!(server.text(&session.uri()), "package main\nvar new = 1\n");
    assert_eq!(read(&b), "var x = new\n");
    assert_eq!(
        *applied(&session.ws),
        MultiFileEditReport {
            edited: vec![canonical(&a)],
            saved: vec![canonical(&b)],
            ..MultiFileEditReport::default()
        }
    );
    assert_eq!(status(&session.ws), "Edited 2 files (1 saved, 1 unsaved)");
    assert!(temporary_files(&dir.0).is_empty());

    let mut commands = session.press("u");
    commands.extend(session.elapse());
    server.receive(&commands);
    assert_eq!(session.text(), "package main\nvar old = 1");
    assert!(!session.ws.document().is_dirty());
    assert_eq!(server.text(&session.uri()), OPEN);
    assert_eq!(read(&b), "var x = new\n");
}

#[test]
fn one_undo_restores_every_change_to_a_document_and_views_keep_their_text() {
    let (dir, mut ws) = project(&[("a.txt", "one\ntwo\nthree\n")], &["a.txt"]);
    let a = dir.0.join("a.txt");
    press(&mut ws, "jjA!");

    apply(
        &mut ws,
        vec![utf16(&a, &[(0, 0, 0, 0, "zero\n"), (1, 0, 1, 3, "2")])],
    );

    assert_eq!(text(&ws), "zero\none\n2\nthree!");
    assert_eq!(ws.vim().mode(), VimMode::Insert);
    press(&mut ws, "?\x1b");
    assert_eq!(text(&ws), "zero\none\n2\nthree!?");
    assert_eq!(
        ws.document()
            .buffer()
            .byte_to_point(ws.view().selection().head),
        Point::new(3, 6)
    );
    // 入力、編集、その前の入力を、それぞれ1回で戻す。
    press(&mut ws, "u");
    assert_eq!(text(&ws), "zero\none\n2\nthree!");
    press(&mut ws, "u");
    assert_eq!(text(&ws), "one\ntwo\nthree!");
    press(&mut ws, "u");
    assert_eq!(text(&ws), "one\ntwo\nthree");
}

#[cfg(unix)]
#[test]
fn spellings_of_one_file_are_merged_into_a_single_target() {
    let (dir, mut ws) = project(&[("a.txt", "one two three\n")], &[]);
    let (a, link) = (dir.0.join("a.txt"), dir.0.join("link.txt"));
    std::os::unix::fs::symlink("a.txt", &link).unwrap();

    plan(
        &mut ws,
        vec![
            utf16(&a, &[(0, 0, 0, 3, "1")]),
            utf16(&link, &[(0, 4, 0, 7, "2")]),
        ],
    );
    let preview = ws.multi_file_edit_preview().unwrap();
    assert_eq!((preview.files.len(), preview.change_count()), (1, 2));
    assert!(ws.apply_multi_file_edit());
    run_effects(&mut ws);
    assert_eq!(read(&a), "1 2 three\n");
    assert!(fs::symlink_metadata(&link).unwrap().is_symlink());

    // 走査がリンクと実体の両方を返すと同じ指定が2回届くため、1回だけ適用する。
    apply(
        &mut ws,
        vec![
            utf16(&a, &[(0, 0, 0, 0, ">")]),
            utf16(&link, &[(0, 0, 0, 0, ">")]),
        ],
    );
    assert_eq!(read(&a), ">1 2 three\n");

    // リンクの表記で開いていても、開いている文書として編集する。
    edit(&mut ws, &link);
    apply(&mut ws, vec![utf16(&a, &[(0, 0, 0, 1, "")])]);
    assert_eq!(text(&ws), "1 2 three");
    assert_eq!(read(&a), ">1 2 three\n");
    assert_eq!(applied(&ws).edited, [canonical(&a)]);
}

#[cfg(unix)]
#[test]
fn files_outside_the_project_cancel_the_whole_edit() {
    let (dir, mut ws) = project(&[("a.txt", "a\n")], &[]);
    let outside = TempDir::new();
    let secret = outside.file("secret.txt", "s\n");
    let link = dir.0.join("link.txt");
    std::os::unix::fs::symlink(&secret, &link).unwrap();

    for target in [&secret, &link] {
        plan(
            &mut ws,
            vec![
                utf16(&dir.0.join("a.txt"), &[(0, 0, 0, 1, "b")]),
                utf16(target, &[(0, 0, 0, 1, "b")]),
            ],
        );
        assert_eq!(
            *canceled(&ws),
            MultiFileEditError::OutsideProject(canonical(&secret))
        );
        assert!(!ws.apply_multi_file_edit());
    }
    assert_eq!(read(&dir.0.join("a.txt")), "a\n");
    assert_eq!(read(&secret), "s\n");
}

#[test]
fn unreadable_kinds_of_files_cancel_the_whole_edit() {
    let (dir, mut ws) = project(&[("ok.txt", "ok\n"), ("locked.txt", "x\n")], &[]);
    let ok = dir.0.join("ok.txt");
    let binary = dir.file("binary.dat", "a\0b");
    let latin = dir.0.join("latin.txt");
    fs::write(&latin, [b'a', 0xff]).unwrap();
    let locked = dir.0.join("locked.txt");
    let mut permissions = fs::metadata(&locked).unwrap().permissions();
    permissions.set_readonly(true);
    fs::set_permissions(&locked, permissions).unwrap();
    let missing = dir.0.join("missing.txt");

    let bad = |path: &Path| {
        vec![
            utf16(&ok, &[(0, 0, 0, 2, "no")]),
            bytes(path, &[(0, 0, "x")]),
        ]
    };
    let check = |ws: &mut Workspace, path: &Path, expected: fn(PathBuf) -> MultiFileEditError| {
        plan(ws, bad(path));
        assert_eq!(*canceled(ws), expected(canonical(path)));
        assert!(status(ws).starts_with("Edit canceled"), "{}", status(ws));
        assert_eq!(read(&ok), "ok\n");
    };
    check(&mut ws, &binary, MultiFileEditError::Binary);
    check(&mut ws, &latin, MultiFileEditError::InvalidUtf8);
    check(&mut ws, &locked, MultiFileEditError::ReadOnly);
    // 開いている文書でも、読み取り専用のファイルは対象にしない。
    edit(&mut ws, &locked);
    check(&mut ws, &locked, MultiFileEditError::ReadOnly);

    plan(&mut ws, bad(&missing));
    assert!(matches!(
        canceled(&ws),
        MultiFileEditError::Unreadable { .. }
    ));
}

#[test]
fn an_invalid_range_in_any_file_cancels_the_whole_edit() {
    const CONTENT: &str = "a😀b\nc\n";
    let (dir, mut ws) = project(&[("ok.txt", "ok\n"), ("a.txt", CONTENT)], &[]);
    let (ok, a) = (dir.0.join("ok.txt"), dir.0.join("a.txt"));
    let cases = [
        (utf16(&a, &[(0, 2, 0, 3, "")]), RangeError::SplitCharacter),
        (utf16(&a, &[(3, 0, 3, 0, "x")]), RangeError::OutOfRange),
        (utf16(&a, &[(1, 0, 1, 2, "")]), RangeError::OutOfRange),
        (utf16(&a, &[(1, 1, 1, 0, "")]), RangeError::Reversed),
        (
            utf16(&a, &[(0, 0, 0, 3, "x"), (0, 1, 0, 4, "y")]),
            RangeError::Overlapping,
        ),
        // 置き換えの範囲の内側への挿入も、重複にする。
        (
            utf16(&a, &[(0, 0, 0, 3, "x"), (0, 1, 0, 1, "y")]),
            RangeError::Overlapping,
        ),
        (bytes(&a, &[(2, 2, "x")]), RangeError::SplitCharacter),
        (bytes(&a, &[(0, 100, "x")]), RangeError::OutOfRange),
        (bytes(&a, &[(3, 1, "x")]), RangeError::SplitCharacter),
        (bytes(&a, &[(5, 1, "x")]), RangeError::Reversed),
    ];

    for opened in [false, true] {
        if opened {
            edit(&mut ws, &a);
        }
        for (invalid, expected) in cases.clone() {
            let valid = utf16(&ok, &[(0, 0, 0, 2, "no")]);
            plan(&mut ws, vec![valid, invalid.clone()]);
            assert_eq!(
                *canceled(&ws),
                MultiFileEditError::InvalidRange {
                    path: canonical(&a),
                    error: expected
                },
                "{invalid:?}"
            );
            assert!(ws.multi_file_edit_preview().is_none());
        }
    }
    plan(&mut ws, vec![bytes(&a, &[(0, 0, "\0")])]);
    assert_eq!(
        *canceled(&ws),
        MultiFileEditError::NulInNewText(canonical(&a))
    );
    assert!(!ws.document().is_dirty());
    assert_eq!((read(&ok), read(&a)), ("ok\n".into(), CONTENT.into()));
}

#[test]
fn inserts_keep_their_order_and_crlf_without_a_final_newline_is_preserved() {
    const CONTENT: &str = "a\r\nb";
    // 改行は `\n` で指定しても、ファイルの改行コードにそろえる。
    let changes: &[Change] = &[(1, 0, 1, 0, "x\n"), (1, 0, 1, 0, "y\n"), (1, 0, 1, 1, "B")];
    let (dir, mut ws) = project(
        &[("open.txt", CONTENT), ("closed.txt", CONTENT)],
        &["open.txt"],
    );
    let (open, closed) = (dir.0.join("open.txt"), dir.0.join("closed.txt"));

    apply(
        &mut ws,
        vec![utf16(&open, changes), utf16(&closed, changes)],
    );

    assert_eq!(read(&closed), "a\r\nx\r\ny\r\nB");
    press(&mut ws, ":w\n");
    assert_eq!(read(&open), "a\r\nx\r\ny\r\nB");
}

#[test]
fn edits_that_would_change_the_final_newline_are_rejected() {
    for (content, change) in [
        ("a\n", (0, 1, 1, 0, "")),
        ("a\r\nb\r\n", (2, 0, 2, 0, "c")),
        ("a", (0, 1, 0, 1, "\n")),
    ] {
        for opened in [false, true] {
            let opened: &[&str] = if opened { &["a.txt"] } else { &[] };
            let (dir, mut ws) = project(&[("a.txt", content)], opened);
            let a = dir.0.join("a.txt");

            plan(&mut ws, vec![utf16(&a, &[change])]);

            assert_eq!(
                *canceled(&ws),
                MultiFileEditError::FinalNewline(canonical(&a)),
                "{content:?} {change:?}"
            );
            assert_eq!(read(&a), content);
        }
    }
}

#[test]
fn edits_around_the_final_newline_of_a_buffer_are_saved_as_requested() {
    // (内容, 置き換え, 保存する内容)
    let cases: [(&str, &[Change], &str); 5] = [
        ("a\nb\n", &[(2, 0, 2, 0, "c\n")], "a\nb\nc\n"),
        ("a\nb\n", &[(1, 0, 2, 0, "")], "a\n"),
        (
            "a\nb\n",
            &[(0, 0, 0, 1, "A"), (1, 0, 2, 0, "B\nC\n")],
            "A\nB\nC\n",
        ),
        ("a\nb\n", &[(0, 0, 2, 0, "")], ""),
        ("", &[(0, 0, 0, 0, "new\n")], "new\n"),
    ];
    for (content, changes, saved) in cases {
        let (dir, mut ws) = project(&[("a.txt", content)], &["a.txt"]);
        let a = dir.0.join("a.txt");

        apply(&mut ws, vec![utf16(&a, changes)]);
        press(&mut ws, ":w\n");
        assert_eq!(read(&a), saved, "{content:?} {changes:?}");

        press(&mut ws, "u:w\n");
        assert_eq!(read(&a), content, "{content:?} {changes:?}");
    }
}

#[test]
fn changes_that_leave_the_content_as_it_was_are_not_listed() {
    let (dir, mut ws) = project(&[("a.txt", "a\n")], &[]);

    plan(
        &mut ws,
        vec![utf16(&dir.0.join("a.txt"), &[(0, 0, 0, 1, "a")])],
    );

    assert!(ws.multi_file_edit_preview().unwrap().files.is_empty());
}

#[test]
fn applying_is_canceled_when_a_target_changed_after_planning() {
    type Disturb = fn(&mut Workspace, &Path, &Path);
    type Expected = fn(PathBuf, PathBuf) -> MultiFileEditError;
    // (適用の前の操作, 中止する理由)。1つ目のパスは開いている文書、2つ目は開いていない
    // ファイル。
    let cases: [(Disturb, Expected); 7] = [
        (
            |ws, _, _| press(ws, "x"),
            |open, _| MultiFileEditError::DocumentChanged(open),
        ),
        (
            |ws, _, closed| edit(ws, closed),
            |_, closed| MultiFileEditError::OpenStateChanged(closed),
        ),
        (
            |ws, _, _| press(ws, ":bd\n"),
            |open, _| MultiFileEditError::OpenStateChanged(open),
        ),
        (
            |ws, _, _| ws.save(false),
            |open, _| MultiFileEditError::Saving(open),
        ),
        (
            |_, open, _| fs::write(open, "external\n").unwrap(),
            |open, _| MultiFileEditError::ExternalChange(open),
        ),
        (
            |_, _, closed| fs::write(closed, "external\n").unwrap(),
            |_, closed| MultiFileEditError::ExternalChange(closed),
        ),
        (
            |ws, _, _| {
                press(ws, "i");
                ws.update_composition("に", 0..3);
            },
            |open, _| MultiFileEditError::Composing(open),
        ),
    ];
    for (disturb, expected) in cases {
        let (dir, mut ws) = project(
            &[("open.txt", "one\n"), ("closed.txt", "two\n")],
            &["open.txt"],
        );
        let (open, closed) = (dir.0.join("open.txt"), dir.0.join("closed.txt"));
        let paths = (canonical(&open), canonical(&closed));
        plan(
            &mut ws,
            vec![
                utf16(&open, &[(0, 0, 0, 0, "X")]),
                utf16(&closed, &[(0, 0, 0, 0, "X")]),
            ],
        );

        disturb(&mut ws, &open, &closed);
        ws.apply_multi_file_edit();
        run_effects(&mut ws);

        assert_eq!(*canceled(&ws), expected(paths.0, paths.1));
        assert!(!read(&open).starts_with('X'));
        assert!(!read(&closed).starts_with('X'));
        assert!(!text(&ws).starts_with('X'), "{}", text(&ws));
        assert!(temporary_files(&dir.0).is_empty());
    }
}

#[test]
fn changes_made_while_temporary_files_are_written_cancel_the_edit_and_remove_them() {
    let (dir, mut ws) = project(
        &[("open.txt", "one\n"), ("closed.txt", "two\n")],
        &["open.txt"],
    );
    let (open, closed) = (dir.0.join("open.txt"), dir.0.join("closed.txt"));
    plan(
        &mut ws,
        vec![
            utf16(&open, &[(0, 0, 0, 0, "X")]),
            utf16(&closed, &[(0, 0, 0, 0, "X")]),
        ],
    );
    assert!(ws.apply_multi_file_edit());
    let staged = perform(ws.take_effects());
    assert_eq!(temporary_files(&dir.0).len(), 1);

    press(&mut ws, "x");
    deliver(&mut ws, staged);
    run_effects(&mut ws);

    assert_eq!(
        *canceled(&ws),
        MultiFileEditError::DocumentChanged(canonical(&open))
    );
    assert_eq!(text(&ws), "ne");
    assert_eq!(read(&closed), "two\n");
    assert!(temporary_files(&dir.0).is_empty());
}

#[test]
fn a_discarded_edit_leaves_no_temporary_files() {
    let (dir, mut ws) = project(&[("a.txt", "one\n")], &[]);
    let a = dir.0.join("a.txt");
    plan(&mut ws, vec![utf16(&a, &[(0, 0, 0, 0, "X")])]);
    assert!(ws.apply_multi_file_edit());
    let staged = perform(ws.take_effects());
    // 適用中は、次の計画を受け付けない。
    assert!(!ws.plan_multi_file_edit(&dir.0, Vec::new()));

    ws.cancel_multi_file_edit();
    deliver(&mut ws, staged);
    run_effects(&mut ws);

    assert_eq!(read(&a), "one\n");
    assert!(ws.multi_file_edit_outcome().is_none());
    assert!(temporary_files(&dir.0).is_empty());
    assert!(ws.request_quit());
}

#[test]
fn opening_a_file_being_replaced_waits_for_the_new_content_and_quitting_waits() {
    let (dir, mut ws) = project(&[("a.txt", "one\n")], &[]);
    let a = dir.0.join("a.txt");
    plan(&mut ws, vec![utf16(&a, &[(0, 0, 0, 0, "X")])]);
    assert!(ws.apply_multi_file_edit());
    let stage = ws.take_effects();
    assert!(!ws.request_quit());

    ws.open_path(&a, None, None);
    let load = perform(ws.take_effects());
    deliver(&mut ws, load);
    assert!(ws.file().is_none());

    let staged = perform(stage);
    deliver(&mut ws, staged);
    run_effects(&mut ws);

    assert_eq!(text(&ws), "Xone");
    assert!(ws.request_quit());
}

#[cfg(unix)]
fn set_directory_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

#[cfg(unix)]
#[test]
fn failing_to_write_one_temporary_file_removes_the_others_and_changes_nothing() {
    let (dir, mut ws) = project(
        &[
            ("open.txt", "o\n"),
            ("a.txt", "a\n"),
            ("locked/b.txt", "b\n"),
        ],
        &["open.txt"],
    );
    let (a, b) = (dir.0.join("a.txt"), dir.0.join("locked/b.txt"));
    let insert = |path: &Path| utf16(path, &[(0, 0, 0, 0, "X")]);
    plan(
        &mut ws,
        vec![insert(&dir.0.join("open.txt")), insert(&a), insert(&b)],
    );
    set_directory_mode(&dir.0.join("locked"), 0o555);

    assert!(ws.apply_multi_file_edit());
    run_effects(&mut ws);
    set_directory_mode(&dir.0.join("locked"), 0o755);

    assert!(
        matches!(canceled(&ws), MultiFileEditError::TempFile { path, .. } if *path == canonical(&b)),
        "{:?}",
        ws.status_message()
    );
    assert_eq!(text(&ws), "o");
    assert_eq!((read(&a), read(&b)), ("a\n".into(), "b\n".into()));
    assert!(temporary_files(&dir.0).is_empty());
}

/// `open.txt`（開いている）、`a.txt`、`sub/b.txt`、`c.txt` を編集し、置き換えの直前に
/// `disturb` を実行する。
#[cfg(unix)]
fn fail_while_replacing(disturb: impl FnOnce(&Path)) -> (TempDir, Workspace) {
    let (dir, mut ws) = project(
        &[
            ("open.txt", "o\n"),
            ("a.txt", "a\n"),
            ("sub/b.txt", "b\n"),
            ("c.txt", "c\n"),
        ],
        &["open.txt"],
    );
    let files = ["open.txt", "a.txt", "sub/b.txt", "c.txt"]
        .map(|name| utf16(&dir.0.join(name), &[(0, 0, 0, 0, "X")]));
    plan(&mut ws, files.into());
    assert!(ws.apply_multi_file_edit());
    let staged = perform(ws.take_effects());
    deliver(&mut ws, staged);
    let verified = perform(ws.take_effects());
    deliver(&mut ws, verified);

    disturb(&dir.0);
    run_effects(&mut ws);
    (dir, ws)
}

#[cfg(unix)]
#[track_caller]
fn assert_partially_applied(dir: &Path, ws: &Workspace, reason: &str, leftover: usize) {
    let report = applied(ws);
    assert_eq!(report.edited, [canonical(&dir.join("open.txt"))]);
    assert_eq!(report.saved, [canonical(&dir.join("a.txt"))]);
    let failed = report.failed.as_ref().unwrap();
    assert_eq!(failed.path, canonical(&dir.join("sub/b.txt")));
    assert!(failed.message.contains(reason), "{}", failed.message);
    assert_eq!(report.not_saved, [canonical(&dir.join("c.txt"))]);
    assert_eq!(report.leftover.len(), leftover);
    let expected = format!(
        "Edit failed: saved 1 (a.txt); failed 1 (sub/b.txt: {}); not saved 1 (c.txt); \
         edited but unsaved 1 (open.txt)",
        failed.message
    );
    match report.leftover.first() {
        Some(left) => assert!(
            status(ws).starts_with(&format!(
                "{expected}; temporary files left {leftover} (sub/"
            )) && status(ws).ends_with(&format!("{})", left.message)),
            "{}",
            status(ws)
        ),
        None => assert_eq!(status(ws), expected),
    }
    // 完了した分は元に戻さない。
    assert_eq!(text(ws), "Xo");
    assert_eq!(read(&dir.join("a.txt")), "Xa\n");
    assert_eq!(read(&dir.join("c.txt")), "c\n");
}

#[cfg(unix)]
#[test]
fn an_io_error_while_replacing_stops_and_reports_every_file() {
    let (dir, ws) = fail_while_replacing(|dir| set_directory_mode(&dir.join("sub"), 0o555));
    set_directory_mode(&dir.0.join("sub"), 0o755);

    // 書き込めないディレクトリの一時ファイルは削除もできないため、残ったことを知らせる。
    assert_partially_applied(&dir.0, &ws, "I/O error", 1);
    assert_eq!(read(&dir.0.join("sub/b.txt")), "b\n");
}

#[cfg(unix)]
#[test]
fn a_change_by_another_process_while_replacing_is_not_overwritten() {
    let (dir, ws) = fail_while_replacing(|dir| {
        fs::write(dir.join("sub/b.txt"), "written by another\n").unwrap();
    });

    assert_partially_applied(&dir.0, &ws, "changed on disk", 0);
    assert_eq!(read(&dir.0.join("sub/b.txt")), "written by another\n");
    assert!(temporary_files(&dir.0).is_empty());
}

#[test]
fn a_write_failure_listed_after_a_save_warning_stays_when_the_warned_file_returns() {
    let (dir, mut ws) = project(&[("warned.txt", "w"), ("a.txt", "a\n")], &["warned.txt"]);
    let (warned, a) = (dir.0.join("warned.txt"), dir.0.join("a.txt"));
    press(&mut ws, "x");
    fs::remove_file(&warned).unwrap();
    press(&mut ws, ":w\n");
    plan(&mut ws, vec![utf16(&a, &[(0, 0, 0, 0, "X")])]);
    assert!(ws.apply_multi_file_edit());
    let staged = perform(ws.take_effects());
    deliver(&mut ws, staged);
    let verified = perform(ws.take_effects());
    deliver(&mut ws, verified);
    fs::write(&a, "written by another\n").unwrap();
    run_effects(&mut ws);
    assert!(
        status(&ws).contains(":w! to recreate); Edit failed:"),
        "{}",
        status(&ws)
    );

    fs::write(&warned, "w").unwrap();
    ws.check_external_changes();
    run_effects(&mut ws);
    press(&mut ws, ":");

    assert!(status(&ws).starts_with("Edit failed:"), "{}", status(&ws));
}

#[test]
fn a_write_failure_stays_while_another_tab_keeps_a_disk_warning() {
    let (dir, mut ws) = project(
        &[("other.txt", "o"), ("warned.txt", "w"), ("a.txt", "a\n")],
        &["other.txt", "warned.txt"],
    );
    let [other, warned, a] = ["other.txt", "warned.txt", "a.txt"].map(|name| dir.0.join(name));
    press(&mut ws, "x");
    fs::remove_file(&warned).unwrap();
    press(&mut ws, ":w\n");
    fs::remove_file(&other).unwrap();
    ws.check_external_changes();
    run_effects(&mut ws);
    plan(&mut ws, vec![utf16(&a, &[(0, 0, 0, 0, "X")])]);
    assert!(ws.apply_multi_file_edit());
    let staged = perform(ws.take_effects());
    deliver(&mut ws, staged);
    let verified = perform(ws.take_effects());
    deliver(&mut ws, verified);
    fs::write(&a, "written by another\n").unwrap();
    run_effects(&mut ws);
    let (_, breakdown) = status(&ws).split_once("Edit failed:").unwrap();
    let expected = format!("Deleted on disk in another tab: other.txt; Edit failed:{breakdown}");

    // 警告が解消した後の確認でも、通知を作り直す。
    fs::write(&warned, "w").unwrap();
    for _ in 0..2 {
        ws.check_external_changes();
        run_effects(&mut ws);
    }
    press(&mut ws, ":");

    assert_eq!(status(&ws), expected);
}

/// 適用の途中で、利用者や別のプロセスが割り込む時点。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum At {
    /// 計画を作り、適用を指示する前。
    Planned,
    /// 一時ファイルを書き出し、その結果を反映する前。
    Staged,
    /// 対象を確かめ直し、その結果を反映する前。
    Verified,
}

const EVERY_TIME: [At; 3] = [At::Planned, At::Staged, At::Verified];

/// `files` を適用し、`at` の時点で `disturb` を実行する。
#[track_caller]
fn apply_interrupted(
    ws: &mut Workspace,
    files: Vec<FileEdits>,
    at: At,
    disturb: impl FnOnce(&mut Workspace),
) {
    plan(ws, files);
    if at == At::Planned {
        disturb(ws);
        ws.apply_multi_file_edit();
    } else {
        assert!(ws.apply_multi_file_edit(), "{:?}", ws.status_message());
        let staged = perform(ws.take_effects());
        if at == At::Staged {
            disturb(ws);
            deliver(ws, staged);
        } else {
            deliver(ws, staged);
            let verified = perform(ws.take_effects());
            disturb(ws);
            deliver(ws, verified);
        }
    }
    run_effects(ws);
}

/// 保留中の外部処理を1段だけ実行して、結果を反映する。
fn step(ws: &mut Workspace) {
    let events = perform(ws.take_effects());
    deliver(ws, events);
}

/// ファイルの先頭に `X` を挿入する。
fn mark(path: &Path) -> FileEdits {
    utf16(path, &[(0, 0, 0, 0, "X")])
}

/// `at` より後で妨害した場合は置き換えの直前に失敗し、それ以前なら全体を中止する。どちらでも
/// `target` は置き換えない。
#[track_caller]
fn assert_not_replaced(ws: &Workspace, at: At, target: &Path, error: MultiFileEditError) {
    if at == At::Verified {
        let failed = applied(ws).failed.as_ref().expect("the replacement fails");
        assert_eq!(failed.path, target, "{at:?}");
        assert_eq!(failed.message, error.reason(), "{at:?}");
    } else {
        assert_eq!(*canceled(ws), error, "{at:?}");
    }
}

/// `sub` を `moved` に移し、同じ内容のファイルがある `outside` へのリンクに差し替える。
#[cfg(unix)]
fn swap_for_link(project: &Path, outside: &Path) {
    fs::rename(project.join("sub"), project.join("moved")).unwrap();
    std::os::unix::fs::symlink(outside, project.join("sub")).unwrap();
}

#[cfg(unix)]
#[test]
fn a_parent_directory_swapped_for_a_link_never_lets_the_edit_leave_the_project() {
    for at in EVERY_TIME {
        let (dir, mut ws) = project(&[("sub/a.txt", "a\n")], &[]);
        let outside = TempDir::new();
        let secret = outside.file("a.txt", "a\n");
        let a = dir.0.join("sub/a.txt");
        let planned = canonical(&a);

        apply_interrupted(&mut ws, vec![mark(&a)], at, |_| {
            swap_for_link(&dir.0, &outside.0);
        });

        let error = MultiFileEditError::OutsideProject(canonical(&secret));
        assert_not_replaced(&ws, at, &planned, error);
        assert_eq!(read(&secret), "a\n", "{at:?}");
        assert!(temporary_files(&outside.0).is_empty(), "{at:?}");
        // ディレクトリと一緒に移された一時ファイルは削除できないため、知らせる。
        let reported = status(&ws).to_lowercase().contains("temporary file");
        assert_eq!(reported, at != At::Planned, "{at:?}: {}", status(&ws));
    }
    // 開いている文書は、本文を変更する前に確かめる。
    for at in [At::Planned, At::Staged] {
        let (dir, mut ws) = project(&[("sub/a.txt", "a\n")], &["sub/a.txt"]);
        let outside = TempDir::new();
        let secret = outside.file("a.txt", "a\n");
        let a = dir.0.join("sub/a.txt");

        apply_interrupted(&mut ws, vec![mark(&a)], at, |_| {
            swap_for_link(&dir.0, &outside.0);
        });

        assert_eq!(
            *canceled(&ws),
            MultiFileEditError::OutsideProject(canonical(&secret)),
            "{at:?}"
        );
        assert_eq!(text(&ws), "a", "{at:?}");
    }
}

#[cfg(unix)]
#[test]
fn a_buffer_whose_file_is_outside_the_project_is_not_edited_through_a_hard_link() {
    let (dir, mut ws) = project(&[], &[]);
    let outside = TempDir::new();
    let original = outside.file("a.txt", "a\n");
    let inside = dir.0.join("a.txt");
    fs::hard_link(&original, &inside).unwrap();
    edit(&mut ws, &original);

    plan(&mut ws, vec![mark(&inside)]);

    assert_eq!(
        *canceled(&ws),
        MultiFileEditError::OutsideProject(canonical(&original))
    );
}

#[test]
fn every_target_is_verified_again_before_any_buffer_is_changed() {
    for target in ["open.txt", "b.txt"] {
        // 一時ファイルの書き出しを終えた後、結果を反映する前にディスクが変わる。
        let (dir, mut ws) = project(&[("open.txt", "one\n"), ("b.txt", "two\n")], &["open.txt"]);
        let (open, b) = (dir.0.join("open.txt"), dir.0.join("b.txt"));
        let changed = dir.0.join(target);

        apply_interrupted(&mut ws, vec![mark(&open), mark(&b)], At::Staged, |_| {
            fs::write(&changed, "external\n").unwrap();
        });

        assert_eq!(
            *canceled(&ws),
            MultiFileEditError::ExternalChange(canonical(&changed))
        );
        assert_eq!(text(&ws), "one", "{target}");
        assert!(!ws.document().is_dirty(), "{target}");
        assert_eq!(read(&changed), "external\n");
        assert!(temporary_files(&dir.0).is_empty());
    }
}

#[test]
fn a_quit_waiting_for_saves_is_canceled_before_the_buffers_are_edited() {
    for command in [":qa!\n", ":wq\n", ":wqa\n"] {
        for at in [At::Staged, At::Verified] {
            let (dir, mut ws) =
                project(&[("open.txt", "one\n"), ("b.txt", "two\n")], &["open.txt"]);
            let (open, b) = (dir.0.join("open.txt"), dir.0.join("b.txt"));

            apply_interrupted(&mut ws, vec![mark(&open), mark(&b)], at, |ws| {
                press(ws, command);
                assert!(!ws.should_quit(), "{command:?} {at:?}");
            });

            assert!(!ws.should_quit(), "{command:?} {at:?}");
            assert_eq!(text(&ws), "Xone", "{command:?} {at:?}");
            assert!(ws.document().is_dirty());
            assert_eq!(read(&b), "Xtwo\n");
            assert!(
                status(&ws).ends_with("Quit canceled"),
                "{command:?} {at:?}: {}",
                status(&ws)
            );
        }
    }
}

#[test]
fn a_quit_waiting_for_another_save_is_canceled_when_the_edit_fails() {
    /// `:wqa` の保存が終わっていない間に編集が失敗するまでの操作。
    type Fail = fn(&mut Workspace, &Path);
    let cases: [Fail; 2] = [
        // 計画を作れない。
        |ws, target| plan(ws, vec![bytes(target, &[(100, 100, "x")])]),
        // 適用する直前の確認で中止する。
        |ws, target| {
            plan(ws, vec![mark(target)]);
            fs::remove_file(target).unwrap();
            fs::create_dir(target).unwrap();
            assert!(ws.apply_multi_file_edit());
            run_effects(ws);
        },
    ];
    for fail in cases {
        let (dir, mut ws) = project(&[("dirty.txt", "d\n"), ("b.txt", "b\n")], &["dirty.txt"]);
        press(&mut ws, "x");
        type_keys(&mut ws, ":wqa\n");
        let save = ws.take_effects();

        fail(&mut ws, &dir.0.join("b.txt"));
        canceled(&ws);
        deliver(&mut ws, perform(save));
        run_effects(&mut ws);

        assert!(!ws.should_quit(), "{:?}", ws.status_message());
    }
}

#[test]
fn a_forced_quit_is_canceled_when_preparing_or_verifying_fails() {
    for fails_while_preparing in [true, false] {
        let (dir, mut ws) = project(&[("open.txt", "one\n"), ("b.txt", "two\n")], &["open.txt"]);
        let (open, b) = (dir.0.join("open.txt"), dir.0.join("b.txt"));
        plan(&mut ws, vec![mark(&open), mark(&b)]);
        assert!(ws.apply_multi_file_edit());
        type_keys(&mut ws, ":qa!\n");
        assert!(!ws.should_quit());

        if fails_while_preparing {
            fs::write(&b, "external\n").unwrap();
            run_effects(&mut ws);
        } else {
            let staged = perform(ws.take_effects());
            fs::write(&b, "external\n").unwrap();
            deliver(&mut ws, staged);
            run_effects(&mut ws);
        }

        assert_eq!(
            *canceled(&ws),
            MultiFileEditError::ExternalChange(canonical(&b))
        );
        assert!(!ws.should_quit(), "{fails_while_preparing}");
    }
}

#[test]
fn a_load_started_before_a_file_was_replaced_is_read_again() {
    // 置き換える前に読み込んだ結果が、適用のどの時点で届くか。
    for at in [Some(At::Staged), Some(At::Verified), None] {
        let (dir, mut ws) = project(&[("a.txt", "one\n")], &[]);
        let a = dir.0.join("a.txt");
        ws.open_path(&a, None, None);
        let stale = perform(ws.take_effects());

        plan(&mut ws, vec![mark(&a)]);
        assert!(ws.apply_multi_file_edit());
        let mut stale = Some(stale);
        let staged = perform(ws.take_effects());
        if at == Some(At::Staged) {
            deliver(&mut ws, stale.take().unwrap());
        }
        deliver(&mut ws, staged);
        let verified = perform(ws.take_effects());
        if at == Some(At::Verified) {
            deliver(&mut ws, stale.take().unwrap());
        }
        deliver(&mut ws, verified);
        step(&mut ws);
        if let Some(stale) = stale {
            deliver(&mut ws, stale);
        }
        assert!(ws.file().is_none(), "{at:?}: {}", text(&ws));

        run_effects(&mut ws);
        assert_eq!(text(&ws), "Xone", "{at:?}");
    }
}

#[cfg(unix)]
#[test]
fn saving_under_another_name_waits_while_the_file_is_being_replaced() {
    for command in [":w! link.txt\n", ":w! ./a.txt\n"] {
        for at in [At::Staged, At::Verified] {
            let (dir, mut ws) = project(&[("a.txt", "a\n"), ("c.txt", "c\n")], &["c.txt"]);
            let a = dir.0.join("a.txt");
            std::os::unix::fs::symlink("a.txt", dir.0.join("link.txt")).unwrap();

            apply_interrupted(&mut ws, vec![mark(&a)], at, |ws| {
                press(ws, command);
                assert_eq!(read(&a), "a\n", "{command:?} {at:?}");
            });

            let report = applied(&ws);
            assert_eq!(report.saved, [canonical(&a)], "{command:?} {at:?}");
            assert!(report.failed.is_none());
            // 待たせた保存は、置き換えの後に実行する。
            assert_eq!(read(&a), "c\n", "{command:?} {at:?}");
        }
    }
}

#[cfg(unix)]
fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[cfg(unix)]
#[test]
fn temporary_and_replaced_files_have_the_permissions_of_the_original() {
    for original in [0o600, 0o640, 0o755] {
        let (dir, mut ws) = project(&[("a.txt", "a\n")], &[]);
        let a = dir.0.join("a.txt");
        set_directory_mode(&a, original);
        plan(&mut ws, vec![mark(&a)]);
        assert!(ws.apply_multi_file_edit());
        let staged = perform(ws.take_effects());

        assert_eq!(mode(&temporary_files(&dir.0)[0]), original);

        deliver(&mut ws, staged);
        run_effects(&mut ws);
        assert_eq!((read(&a), mode(&a)), ("Xa\n".into(), original));
    }
}

#[cfg(unix)]
#[test]
fn a_change_of_permissions_is_not_overwritten() {
    for at in EVERY_TIME {
        let (dir, mut ws) = project(&[("a.txt", "a\n")], &[]);
        let a = dir.0.join("a.txt");
        set_directory_mode(&a, 0o644);

        apply_interrupted(&mut ws, vec![mark(&a)], at, |_| {
            set_directory_mode(&a, 0o600)
        });

        let error = MultiFileEditError::ExternalChange(canonical(&a));
        assert_not_replaced(&ws, at, &canonical(&a), error);
        assert_eq!((read(&a), mode(&a)), ("a\n".into(), 0o600), "{at:?}");
        assert!(temporary_files(&dir.0).is_empty());
    }
}

#[test]
fn a_file_replaced_or_touched_with_the_same_content_is_not_overwritten() {
    type Disturb = fn(&Path);
    let cases: [Disturb; 2] = [
        // 同じ内容の別のファイルに差し替える。
        |path| {
            let replacement = path.with_extension("new");
            fs::copy(path, &replacement).unwrap();
            let modified = fs::metadata(path).unwrap().modified().unwrap();
            let file = fs::File::options().write(true).open(&replacement).unwrap();
            file.set_modified(modified).unwrap();
            fs::rename(replacement, path).unwrap();
        },
        // 内容を変えずに更新日時だけを変える。
        |path| {
            let file = fs::File::options().write(true).open(path).unwrap();
            file.set_modified(std::time::SystemTime::UNIX_EPOCH)
                .unwrap();
        },
    ];
    for (index, disturb) in cases.into_iter().enumerate() {
        // 差し替えを識別する情報は、Unix以外では更新日時だけである。
        if index == 0 && !cfg!(unix) {
            continue;
        }
        for at in EVERY_TIME {
            let (dir, mut ws) = project(&[("a.txt", "a\n")], &[]);
            let a = dir.0.join("a.txt");

            apply_interrupted(&mut ws, vec![mark(&a)], at, |_| disturb(&a));

            let error = MultiFileEditError::ExternalChange(canonical(&a));
            assert_not_replaced(&ws, at, &canonical(&a), error);
            assert_eq!(read(&a), "a\n", "{index} {at:?}");
        }
    }
}

#[test]
fn the_caller_chooses_the_root_of_the_edit() {
    let (dir, mut ws) = project(&[("module/a.txt", "a\n"), ("b.txt", "b\n")], &[]);
    let (root, a, b) = (
        dir.0.join("module"),
        dir.0.join("module/a.txt"),
        dir.0.join("b.txt"),
    );

    assert!(ws.plan_multi_file_edit(&root, vec![mark(&a), mark(&b)]));
    run_effects(&mut ws);
    assert_eq!(
        *canceled(&ws),
        MultiFileEditError::OutsideProject(canonical(&b))
    );

    assert!(ws.plan_multi_file_edit(&root, vec![mark(&a)]));
    run_effects(&mut ws);
    assert_eq!(ws.multi_file_edit_preview().unwrap().files.len(), 1);
}

#[test]
fn switching_the_folder_discards_an_edit_that_has_not_been_applied() {
    for at in EVERY_TIME {
        let (dir, mut ws) = project(&[("open.txt", "one\n"), ("b.txt", "two\n")], &["open.txt"]);
        let (open, b) = (dir.0.join("open.txt"), dir.0.join("b.txt"));
        let other = TempDir::new();

        apply_interrupted(&mut ws, vec![mark(&open), mark(&b)], at, |ws| {
            let effects = ws.switch_working_directory(other.0.clone());
            deliver(ws, perform(effects));
        });

        assert_eq!(*canceled(&ws), MultiFileEditError::ProjectChanged, "{at:?}");
        assert!(ws.multi_file_edit_preview().is_none());
        assert!(!ws.apply_multi_file_edit());
        assert_eq!((text(&ws), read(&b)), ("one".into(), "two\n".into()));
        assert!(temporary_files(&dir.0).is_empty(), "{at:?}");
        assert!(ws.request_quit(), "{at:?}: {:?}", ws.status_message());
    }
}

#[test]
fn opening_a_folder_from_the_os_discards_a_plan_made_for_the_previous_root() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a\n");
    let other = TempDir::new();
    let mut ws = Workspace::new();
    assert!(ws.plan_multi_file_edit(&dir.0, vec![mark(&a)]));
    run_effects(&mut ws);

    ws.open_from_os(Some(&other.0), Vec::new());
    run_effects(&mut ws);

    assert_eq!(*canceled(&ws), MultiFileEditError::ProjectChanged);
    assert!(!ws.apply_multi_file_edit());
}

#[test]
fn an_edit_repeated_under_another_spelling_is_applied_once() {
    let insert = |path: &str, texts: &[&str]| {
        let changes: Vec<Change> = texts.iter().map(|&text| (0, 0, 0, 0, text)).collect();
        utf16(Path::new(path), &changes)
    };
    // (指定, 適用後の内容)。`a.txt` と `./a.txt` は別の表記である。
    let cases = [
        // 同じ表記の挿入は、回数と順序を保つ。
        (
            vec![insert("a.txt", &["x", "x"]), insert("a.txt", &["x", "y"])],
            "xxxy.\n",
        ),
        (
            vec![insert("a.txt", &["x", "y"]), insert("./a.txt", &["x", "y"])],
            "xy.\n",
        ),
        // 一部が一致する場合は、一致する置き換えだけを1回にする。
        (
            vec![
                insert("a.txt", &["x", "x", "y"]),
                insert("./a.txt", &["x", "y", "y"]),
            ],
            "xxyy.\n",
        ),
        // 表記を交互に指定しても、全体の指定順に並べる。
        (
            vec![
                insert("a.txt", &["A"]),
                insert("./a.txt", &["B"]),
                insert("a.txt", &["C"]),
            ],
            "ABC.\n",
        ),
        // 表記の間で順序が食い違う場合は、全体の指定順にする。
        (
            vec![insert("a.txt", &["x", "y"]), insert("./a.txt", &["y", "x"])],
            "xy.\n",
        ),
        // 順序が食い違う場合は、後から指定したほかの置き換えも指定順に並べる。
        (
            vec![
                insert("a.txt", &["x", "y"]),
                insert("./a.txt", &["y", "x"]),
                insert("././a.txt", &["z"]),
            ],
            "xyz.\n",
        ),
        // 別の表記にだけある置き換えは、指定した順序を保つ位置に入れる。
        (
            vec![insert("a.txt", &["b"]), insert("./a.txt", &["a", "b", "c"])],
            "abc.\n",
        ),
        (
            vec![
                utf16(Path::new("a.txt"), &[(0, 0, 0, 0, ">"), (0, 0, 0, 1, "!")]),
                bytes(Path::new("./a.txt"), &[(0, 1, "!")]),
            ],
            ">!\n",
        ),
    ];
    for (files, expected) in cases {
        let (dir, mut ws) = project(&[("a.txt", ".\n")], &[]);

        apply(&mut ws, files);

        assert_eq!(read(&dir.0.join("a.txt")), expected);
    }
}

#[test]
fn empty_files_are_edited_the_same_way_whether_or_not_they_are_open() {
    // (内容, 置き換え, 保存する内容。`None` は末尾の改行を保てないため中止する)
    let cases: [(&str, Change, Option<&str>); 13] = [
        ("", (0, 0, 0, 0, "x"), None),
        ("", (0, 0, 0, 0, "x\n"), Some("x\n")),
        ("", (0, 0, 0, 0, "\n"), None),
        ("\n", (0, 0, 0, 0, "x"), Some("x\n")),
        ("\n", (0, 0, 0, 0, "x\n"), Some("x\n\n")),
        ("\n", (0, 0, 0, 0, "\n"), Some("\n\n")),
        ("\n", (1, 0, 1, 0, "x"), None),
        ("\n", (1, 0, 1, 0, "x\n"), Some("\nx\n")),
        ("\n", (0, 0, 1, 0, ""), None),
        ("\r\n", (0, 0, 0, 0, "x"), Some("x\r\n")),
        ("\r\n", (1, 0, 1, 0, "x\n"), Some("\r\nx\r\n")),
        // 内容を消して改行だけが残るファイルは、開いている文書では保存できない。
        ("a\n", (0, 0, 0, 1, ""), None),
        ("a\n", (0, 0, 1, 0, ""), Some("")),
    ];
    for (content, change, saved) in cases {
        for opened in [false, true] {
            let opened: &[&str] = if opened { &["a.txt"] } else { &[] };
            let (dir, mut ws) = project(&[("a.txt", content)], opened);
            let a = dir.0.join("a.txt");
            let case = format!("{content:?} {change:?} {opened:?}");

            plan(&mut ws, vec![utf16(&a, &[change])]);

            let Some(saved) = saved else {
                assert_eq!(
                    *canceled(&ws),
                    MultiFileEditError::FinalNewline(canonical(&a)),
                    "{case}"
                );
                continue;
            };
            assert!(ws.apply_multi_file_edit(), "{case}");
            run_effects(&mut ws);
            if !opened.is_empty() {
                press(&mut ws, ":w\n");
            }
            assert_eq!(read(&a), saved, "{case}");
        }
    }
}

#[test]
fn plans_over_the_limits_are_rejected_as_a_whole() {
    let (dir, mut ws) = project(&[("a.txt", "a\n")], &[]);
    let a = dir.0.join("a.txt");

    plan(&mut ws, vec![mark(&a); MULTI_FILE_EDIT_FILE_LIMIT]);
    assert!(ws.multi_file_edit_preview().is_some());
    plan(&mut ws, vec![mark(&a); MULTI_FILE_EDIT_FILE_LIMIT + 1]);
    assert_eq!(*canceled(&ws), MultiFileEditError::TooManyFiles);

    let many = |count| vec![bytes(&a, &vec![(0, 0, "x"); count])];
    plan(&mut ws, many(MULTI_FILE_EDIT_COUNT_LIMIT));
    assert!(ws.multi_file_edit_preview().is_some());
    plan(&mut ws, many(MULTI_FILE_EDIT_COUNT_LIMIT + 1));
    assert_eq!(*canceled(&ws), MultiFileEditError::TooManyEdits);

    // 置き換え後の内容が大きすぎる。
    let huge = "x".repeat(MULTI_FILE_EDIT_FILE_SIZE_LIMIT);
    plan(&mut ws, vec![bytes(&a, &[(0, 0, &huge)])]);
    assert_eq!(
        *canceled(&ws),
        MultiFileEditError::FileTooLarge(canonical(&a))
    );

    // 読み込むファイルが大きすぎる。開いている文書にも適用する。
    let large = dir.file("large.txt", &format!("{huge}\n"));
    for opened in [false, true] {
        if opened {
            edit(&mut ws, &large);
        }
        plan(&mut ws, vec![bytes(&large, &[(0, 1, "y")])]);
        assert_eq!(
            *canceled(&ws),
            MultiFileEditError::FileTooLarge(canonical(&large)),
            "{opened}"
        );
    }

    // 1件は上限内でも、置き換え前後の合計が上限を超える。
    let content = "x".repeat(MULTI_FILE_EDIT_FILE_SIZE_LIMIT - 1);
    let files = (0..5)
        .map(|index| mark(&dir.file(&format!("{index}.txt"), &content)))
        .collect();
    plan(&mut ws, files);
    assert_eq!(*canceled(&ws), MultiFileEditError::PlanTooLarge);
    assert_eq!(read(&a), "a\n");
}

#[test]
fn discarded_temporary_files_are_removed_by_an_effect_that_quitting_waits_for() {
    for at in [At::Staged, At::Verified] {
        let (dir, mut ws) = project(&[("a.txt", "a\n")], &[]);
        let a = dir.0.join("a.txt");
        plan(&mut ws, vec![mark(&a)]);
        assert!(ws.apply_multi_file_edit());
        let held = if at == At::Staged {
            perform(ws.take_effects())
        } else {
            step(&mut ws);
            perform(ws.take_effects())
        };

        ws.cancel_multi_file_edit();
        deliver(&mut ws, held);

        // 削除は外部処理として実行するまで行わず、終了はその完了を待つ。
        assert_eq!(temporary_files(&dir.0).len(), 1, "{at:?}");
        assert!(!ws.request_quit(), "{at:?}");
        type_keys(&mut ws, ":qa!\n");
        assert!(!ws.should_quit(), "{at:?}");

        run_effects(&mut ws);
        assert!(temporary_files(&dir.0).is_empty(), "{at:?}");
        assert!(ws.should_quit(), "{at:?}");
        assert_eq!(read(&a), "a\n");
    }
}

#[cfg(unix)]
#[test]
fn a_temporary_file_that_cannot_be_removed_is_reported() {
    let (dir, mut ws) = project(&[("locked/a.txt", "a\n")], &[]);
    let (locked, a) = (dir.0.join("locked"), dir.0.join("locked/a.txt"));
    plan(&mut ws, vec![mark(&a)]);
    assert!(ws.apply_multi_file_edit());
    step(&mut ws);
    ws.cancel_multi_file_edit();
    set_directory_mode(&locked, 0o555);

    run_effects(&mut ws);
    set_directory_mode(&locked, 0o755);

    let left = temporary_files(&dir.0);
    assert_eq!(left.len(), 1);
    let name = left[0].file_name().unwrap().to_string_lossy().into_owned();
    assert!(
        status(&ws).starts_with("Temporary file left: ") && status(&ws).contains(&name),
        "{}",
        status(&ws)
    );
}

/// 書き出した一時ファイル `temp` を書き換える。`victim` は、置き換えの対象ではないファイル。
#[cfg(unix)]
type Tamper = fn(temp: &Path, victim: &Path);

#[cfg(unix)]
fn tamperings() -> [Tamper; 4] {
    [
        // 別のファイルに差し替える。
        |temp, victim| {
            let other = victim.with_extension("new");
            fs::write(&other, "foreign\n").unwrap();
            fs::rename(other, temp).unwrap();
        },
        // リンクに差し替える。
        |temp, victim| {
            fs::remove_file(temp).unwrap();
            std::os::unix::fs::symlink(victim, temp).unwrap();
        },
        // 内容を追加する。
        |temp, _| {
            let mut file = fs::File::options().append(true).open(temp).unwrap();
            std::io::Write::write_all(&mut file, b"foreign\n").unwrap();
        },
        // 更新日時を変える。
        |temp, _| {
            let file = fs::File::options().write(true).open(temp).unwrap();
            file.set_modified(std::time::SystemTime::UNIX_EPOCH)
                .unwrap();
        },
    ]
}

#[cfg(unix)]
#[test]
fn a_tampered_temporary_file_is_neither_installed_nor_removed() {
    for (index, tamper) in tamperings().into_iter().enumerate() {
        for at in [At::Staged, At::Verified] {
            let (dir, mut ws) = project(&[("a.txt", "a\n"), ("victim.txt", "victim\n")], &[]);
            let (a, victim) = (dir.0.join("a.txt"), dir.0.join("victim.txt"));
            let mut left = None;

            apply_interrupted(&mut ws, vec![mark(&a)], at, |_| {
                let temp = temporary_files(&dir.0).remove(0);
                tamper(&temp, &victim);
                left = Some((
                    canonical(&dir.0).join(temp.file_name().unwrap()),
                    read(&temp),
                ));
            });

            let (temp, content) = left.unwrap();
            let report = applied(&ws);
            let failed = report.failed.as_ref().unwrap();
            assert_eq!(failed.path, canonical(&a), "{index} {at:?}");
            assert!(
                failed.message.contains("temporary file"),
                "{index} {at:?}: {}",
                failed.message
            );
            assert_eq!(report.leftover.len(), 1);
            assert_eq!(report.leftover[0].path, temp);
            assert_eq!(read(&temp), content, "{index} {at:?}");
            assert_eq!(
                (read(&a), read(&victim)),
                ("a\n".into(), "victim\n".into()),
                "{index} {at:?}"
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn a_tampered_temporary_file_is_not_removed_when_the_edit_is_discarded() {
    for (index, tamper) in tamperings().into_iter().enumerate() {
        let (dir, mut ws) = project(&[("a.txt", "a\n"), ("victim.txt", "victim\n")], &[]);
        let (a, victim) = (dir.0.join("a.txt"), dir.0.join("victim.txt"));
        plan(&mut ws, vec![mark(&a)]);
        assert!(ws.apply_multi_file_edit());
        step(&mut ws);
        ws.cancel_multi_file_edit();
        let temp = temporary_files(&dir.0).remove(0);
        tamper(&temp, &victim);
        let content = read(&temp);

        run_effects(&mut ws);

        assert_eq!(read(&temp), content, "{index}");
        assert_eq!(read(&victim), "victim\n", "{index}");
        assert!(
            status(&ws).starts_with("Temporary file left: ")
                && status(&ws).ends_with("temporary file was replaced or changed"),
            "{index}: {}",
            status(&ws)
        );
    }
}

#[cfg(unix)]
#[test]
fn a_temporary_file_is_not_removed_after_its_directory_was_moved() {
    // 移したディレクトリを元の場所からリンクするか、同じ名前の別のディレクトリを作る。
    for linked in [true, false] {
        let (dir, mut ws) = project(&[("sub/a.txt", "a\n")], &[]);
        let (sub, moved) = (dir.0.join("sub"), dir.0.join("moved"));
        plan(&mut ws, vec![mark(&sub.join("a.txt"))]);
        assert!(ws.apply_multi_file_edit());
        step(&mut ws);
        ws.cancel_multi_file_edit();
        let temp = temporary_files(&dir.0).remove(0);
        let name = temp.file_name().unwrap();
        fs::rename(&sub, &moved).unwrap();
        if linked {
            std::os::unix::fs::symlink(&moved, &sub).unwrap();
        } else {
            fs::create_dir(&sub).unwrap();
            fs::write(sub.join(name), "foreign\n").unwrap();
        }

        run_effects(&mut ws);

        assert!(moved.join(name).exists(), "{linked}");
        assert!(linked || read(&sub.join(name)) == "foreign\n");
        assert!(
            status(&ws).ends_with("directory of the temporary file was moved or replaced"),
            "{linked}: {}",
            status(&ws)
        );
    }
}

#[test]
fn a_tab_waiting_for_its_save_is_not_closed_when_the_edit_is_canceled_first() {
    // 最後のタブの `:wq` の保存が終わる前に、編集の結果が届いて中止する。
    for edits_the_saving_file in [true, false] {
        let (dir, mut ws) = project(&[("a.txt", "a\n"), ("b.txt", "b\n")], &["a.txt"]);
        let (a, b) = (dir.0.join("a.txt"), dir.0.join("b.txt"));
        assert_eq!(ws.tabs().len(), 1);
        let files = if edits_the_saving_file {
            vec![mark(&a), mark(&b)]
        } else {
            vec![mark(&b)]
        };
        plan(&mut ws, files);
        assert!(ws.apply_multi_file_edit());
        let staged = perform(ws.take_effects());
        type_keys(&mut ws, ":wq\n");
        let save = ws.take_effects();
        if !edits_the_saving_file {
            fs::write(&b, "external\n").unwrap();
        }

        deliver(&mut ws, staged);
        step(&mut ws);
        canceled(&ws);
        deliver(&mut ws, perform(save));
        run_effects(&mut ws);

        assert!(!ws.should_quit(), "{edits_the_saving_file}");
        assert_eq!(text(&ws), "a", "{edits_the_saving_file}");
        assert!(ws.file().is_some());
    }
}

#[test]
fn a_tab_waiting_for_its_save_stays_open_when_other_buffers_are_edited_first() {
    let (dir, mut ws) = project(&[("b.txt", "b\n"), ("a.txt", "a\n")], &["b.txt", "a.txt"]);
    let b = dir.0.join("b.txt");
    assert_eq!(ws.tabs().len(), 2);
    plan(&mut ws, vec![mark(&b)]);
    assert!(ws.apply_multi_file_edit());
    let staged = perform(ws.take_effects());
    type_keys(&mut ws, ":wq\n");
    let save = ws.take_effects();

    deliver(&mut ws, staged);
    step(&mut ws);
    applied(&ws);
    deliver(&mut ws, perform(save));
    run_effects(&mut ws);

    assert_eq!(ws.tabs().len(), 2);
    assert_eq!(text(&ws), "a");
}

#[cfg(unix)]
fn inode(path: &Path) -> u64 {
    std::os::unix::fs::MetadataExt::ino(&fs::metadata(path).unwrap())
}

#[cfg(unix)]
#[test]
fn files_with_other_hard_links_cancel_the_whole_edit() {
    // (指定するファイル, 開くファイル)。`a.txt` と `b.txt` は同じファイルである。
    let cases: [(&[&str], &[&str]); 5] = [
        (&["a.txt", "b.txt"], &[]),
        (&["a.txt"], &[]),
        (&["a.txt", "b.txt"], &["b.txt"]),
        (&["a.txt"], &["b.txt"]),
        (&["a.txt"], &["a.txt"]),
    ];
    for (targets, opened) in cases {
        let (dir, mut ws) = project(&[("a.txt", "x\n"), ("ok.txt", "ok\n")], &[]);
        let (a, b, ok) = (
            dir.0.join("a.txt"),
            dir.0.join("b.txt"),
            dir.0.join("ok.txt"),
        );
        fs::hard_link(&a, &b).unwrap();
        for name in opened {
            edit(&mut ws, &dir.0.join(name));
        }
        let mut files = vec![mark(&ok)];
        files.extend(targets.iter().map(|name| mark(&dir.0.join(name))));

        plan(&mut ws, files);

        assert!(
            matches!(canceled(&ws), MultiFileEditError::HardLinked(_)),
            "{targets:?} {opened:?}: {:?}",
            ws.status_message()
        );
        assert_eq!((read(&a), read(&ok)), ("x\n".into(), "ok\n".into()));
        assert_eq!(inode(&a), inode(&b));
    }
}

// macOSのfirmlinkを通る別表記。Nixサンドボックスのビルドボリュームなど、
// `/System/Volumes/Data` 経由で到達できない環境では `None` を返す。
#[cfg(target_os = "macos")]
fn macos_data_volume_alias(path: &Path) -> Option<PathBuf> {
    let alias = Path::new("/System/Volumes/Data").join(path.strip_prefix("/").ok()?);
    alias.exists().then_some(alias)
}

#[cfg(target_os = "macos")]
#[test]
fn one_file_reached_through_two_resolved_paths_cancels_the_whole_edit() {
    for (opened, both) in [(false, true), (true, true), (true, false)] {
        let (dir, mut ws) = project(&[("a.txt", "x\n")], &[]);
        let a = canonical(&dir.0.join("a.txt"));
        let Some(alias) = macos_data_volume_alias(&a) else {
            return;
        };
        if opened {
            edit(&mut ws, &a);
        }
        let mut files = vec![mark(&alias)];
        if both {
            files.insert(0, mark(&a));
        }

        assert!(ws.plan_multi_file_edit(Path::new("/"), files));
        run_effects(&mut ws);

        assert_eq!(
            *canceled(&ws),
            MultiFileEditError::HardLinked(alias),
            "{opened} {both}"
        );
        assert_eq!(read(&a), "x\n");
        assert!(!ws.document().is_dirty());
    }
}

#[cfg(target_os = "macos")]
#[test]
fn a_target_opened_under_another_resolved_path_cancels_the_edit() {
    for at in EVERY_TIME {
        let (dir, mut ws) = project(&[("a.txt", "x\n"), ("b.txt", "y\n")], &["b.txt"]);
        let a = canonical(&dir.0.join("a.txt"));
        let b = canonical(&dir.0.join("b.txt"));
        let Some(alias) = macos_data_volume_alias(&a) else {
            return;
        };

        apply_interrupted(&mut ws, vec![mark(&b), mark(&a)], at, |ws| edit(ws, &alias));

        assert_eq!(
            *canceled(&ws),
            MultiFileEditError::OpenStateChanged(a.clone()),
            "{at:?}"
        );
        assert_eq!(read(&a), "x\n", "{at:?}");
        assert_eq!(text(&ws), "x", "{at:?}");
        assert_eq!(temporary_files(&dir.0), Vec::<PathBuf>::new(), "{at:?}");
        edit(&mut ws, &b);
        assert_eq!(text(&ws), "y", "{at:?}");
    }
}

#[cfg(target_os = "macos")]
#[test]
fn a_target_opened_under_another_resolved_path_while_replacing_shows_the_new_content() {
    // 置き換える前に読んだ結果が、置き換えの完了より先に届く場合と、後に届く場合。
    for loaded_first in [true, false] {
        let (dir, mut ws) = project(&[("a.txt", "x\n")], &[]);
        let a = canonical(&dir.0.join("a.txt"));
        let Some(alias) = macos_data_volume_alias(&a) else {
            return;
        };
        plan(&mut ws, vec![mark(&a)]);
        assert!(ws.apply_multi_file_edit());
        step(&mut ws);
        step(&mut ws);
        let replacement = ws.take_effects();

        ws.open_path(&alias, None, None);
        let loaded = perform(ws.take_effects());
        assert!(!loaded.is_empty(), "{loaded_first}");
        let replaced = perform(replacement);
        let order = if loaded_first {
            [loaded, replaced]
        } else {
            [replaced, loaded]
        };
        for events in order {
            deliver(&mut ws, events);
        }
        run_effects(&mut ws);

        assert_eq!(read(&a), "Xx\n", "{loaded_first}");
        assert_eq!(text(&ws), "Xx", "{loaded_first}");
        assert!(!ws.document().is_dirty(), "{loaded_first}");
    }
}

#[cfg(unix)]
#[test]
fn a_hard_link_created_after_planning_is_not_broken() {
    for at in EVERY_TIME {
        for opened in [false, true] {
            // 開いている文書は、対象を確かめ直した後はメモリ上で編集するだけになる。
            if opened && at == At::Verified {
                continue;
            }
            let (dir, mut ws) = project(&[("a.txt", "x\n")], &[]);
            let (a, b) = (dir.0.join("a.txt"), dir.0.join("b.txt"));
            if opened {
                edit(&mut ws, &a);
            }

            apply_interrupted(&mut ws, vec![mark(&a)], at, |_| {
                fs::hard_link(&a, &b).unwrap();
            });

            let error = MultiFileEditError::HardLinked(canonical(&a));
            assert_not_replaced(&ws, at, &canonical(&a), error);
            assert_eq!(read(&a), "x\n", "{at:?} {opened}");
            assert_eq!(inode(&a), inode(&b), "{at:?} {opened}");
            assert!(!ws.document().is_dirty());
        }
    }
}

#[test]
fn a_byte_range_that_splits_a_crlf_is_rejected_whether_or_not_the_file_is_open() {
    // どの内容も、2バイト目が `\r` と `\n` の間になる。
    for content in ["a\r\n", "a\r\nb\r\n", "a\r\nb", "a\r\nb\nc\n"] {
        for (start, end) in [(1, 2), (2, 3), (2, 2), (0, 2)] {
            for opened in [false, true] {
                let opened: &[&str] = if opened { &["a.txt"] } else { &[] };
                let (dir, mut ws) = project(&[("a.txt", content)], opened);
                let a = dir.0.join("a.txt");

                plan(&mut ws, vec![bytes(&a, &[(start, end, "")])]);

                assert_eq!(
                    *canceled(&ws),
                    MultiFileEditError::InvalidRange {
                        path: canonical(&a),
                        error: RangeError::SplitLineBreak
                    },
                    "{content:?} {start}..{end} {opened:?}"
                );
            }
        }
    }
}

#[cfg(unix)]
#[test]
fn a_large_unopened_file_is_rejected_by_its_size_without_being_read() {
    use std::os::unix::fs::PermissionsExt;
    let (dir, mut ws) = project(&[("a.txt", "")], &[]);
    let a = dir.0.join("a.txt");
    fs::write(&a, "x".repeat(MULTI_FILE_EDIT_FILE_SIZE_LIMIT + 1)).unwrap();
    // 読み込もうとすると、権限のエラーになる。
    fs::set_permissions(&a, fs::Permissions::from_mode(0o200)).unwrap();

    plan(&mut ws, vec![mark(&a)]);

    assert_eq!(
        *canceled(&ws),
        MultiFileEditError::FileTooLarge(canonical(&a))
    );
}

#[test]
fn an_open_file_replaced_with_a_large_one_is_rejected_by_its_size() {
    for at in [At::Planned, At::Staged] {
        let (dir, mut ws) = project(&[("a.txt", "a\n")], &["a.txt"]);
        let a = dir.0.join("a.txt");

        apply_interrupted(&mut ws, vec![mark(&a)], at, |_| {
            fs::write(&a, "x".repeat(MULTI_FILE_EDIT_FILE_SIZE_LIMIT + 1)).unwrap();
        });

        assert_eq!(
            *canceled(&ws),
            MultiFileEditError::FileTooLarge(canonical(&a)),
            "{at:?}"
        );
        assert_eq!(text(&ws), "a", "{at:?}");
    }
}
