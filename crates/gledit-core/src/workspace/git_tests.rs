//! Gitの変更一覧、差分ビュー、本文の行差分（ADR-0016）と、共有するリポジトリの状態
//! （ADR-0031）の振る舞い。

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

use super::editing_tests::{TempDir, press, run_effects, type_keys};
use super::lifecycle_tests::{active_title, edit, open_all, point, status, titles};
use super::{Focus, GitViewState, Overlay, PaneFocus, Workspace};
use crate::{
    DIFF_LINE_LIMIT, DiffLineKind, DocumentDiff, FileDiff, GitDiffKind, GitStatus, KeyCode,
    KeyEvent, KeyModifiers, Point, VimOutcome, WorkspaceEffect, WorkspaceEvent,
    parse_document_diff, parse_git_status, parse_unified_diff,
};

const EDITOR: Focus = Focus::Pane(PaneFocus::Editor);
const CHANGES: Focus = Focus::Pane(PaneFocus::GitChanges);
const DIFF: Focus = Focus::Pane(PaneFocus::DiffView);

const A_CONTENT: &str = "one\nTWO\nthree\nfour\nfive\nsix\nseven\neight\nnine\nten\neleven\n";
/// 行0は見出し、行2と3が置き換え、行6が2つ目の見出し、行10が追加。
const A_DIFF: &str = "@@ -1,4 +1,4 @@
 one
-two
+TWO
 three
 four
@@ -8,3 +8,4 @@
 eight
 nine
 ten
+eleven
";

/// `XY パス` をNULで区切った省略表記（名前の変更とコピーは元のパスが続く）から、`branch` に
/// いるリポジトリの `git status --porcelain=v2 --branch -z` の出力を作る。
pub(super) fn porcelain(branch: &str, short: &str) -> Vec<u8> {
    let mut output = format!("# branch.oid {}\0# branch.head {branch}\0", "0".repeat(40));
    let mut fields = short.split_terminator('\0');
    while let Some(field) = fields.next() {
        let (code, path) = (&field[..2], &field[3..]);
        let xy = code.replace(' ', ".");
        let record = if code == "??" {
            format!("? {path}\0")
        } else if code.contains(['R', 'C']) {
            let from = fields.next().expect("the source of a rename");
            format!("2 {xy} N... 100644 100644 100644 1111111 1111111 R100 {path}\0{from}\0")
        } else {
            format!("1 {xy} N... 100644 100644 100644 1111111 1111111 {path}\0")
        };
        output.push_str(&record);
    }
    output.into_bytes()
}

/// 本文の行差分。行1が置き換え、行10が追加。
const A_LINE_DIFF: &str = "@@ -2 +2 @@
-two
+TWO
@@ -10,0 +11 @@
+eleven
";

/// `git` の代わりに、要求へ決まった内容を返すリポジトリ。
struct Repo {
    dir: TempDir,
    branch: &'static str,
    status: String,
    diffs: HashMap<PathBuf, String>,
    /// 本文の行差分にする、`git diff -U0` の出力。
    line_diff: String,
}

impl Repo {
    fn new(status: &str) -> Self {
        let dir = TempDir::new();
        dir.file("a.txt", A_CONTENT);
        dir.file("b.txt", "b\n");
        Self {
            dir,
            branch: "main",
            status: status.to_string(),
            diffs: HashMap::from([(PathBuf::from("a.txt"), A_DIFF.to_string())]),
            line_diff: A_LINE_DIFF.to_string(),
        }
    }

    fn root(&self) -> PathBuf {
        fs::canonicalize(&self.dir.0).unwrap()
    }

    fn workspace(&self) -> Workspace {
        Workspace::new_in_directory(&self.dir.0)
    }

    fn answer(&self, effect: &WorkspaceEffect) -> WorkspaceEvent {
        match effect {
            WorkspaceEffect::LoadGitStatus { request, root, .. } => {
                WorkspaceEvent::GitStatusLoaded {
                    request: *request,
                    result: Ok(GitStatus {
                        contains_workspace_root: fs::canonicalize(root)
                            .is_ok_and(|root| root.starts_with(self.root())),
                        ..parse_git_status(self.root(), &porcelain(self.branch, &self.status))
                    }),
                }
            }
            WorkspaceEffect::LoadGitDiff { request, path, .. } => {
                let diff = self.diffs.get(path).map_or("", String::as_str);
                WorkspaceEvent::GitDiffLoaded {
                    request: *request,
                    result: Ok(parse_unified_diff(diff.as_bytes(), DIFF_LINE_LIMIT)),
                }
            }
            WorkspaceEffect::LoadDocumentDiff {
                request,
                document,
                path,
                ..
            } => WorkspaceEvent::DocumentDiffLoaded {
                request: *request,
                document: *document,
                path: path.clone(),
                result: Ok(parse_document_diff(
                    self.line_diff.as_bytes(),
                    DIFF_LINE_LIMIT,
                )),
                head: None,
            },
            effect => panic!("not a git request: {effect:?}"),
        }
    }

    /// 要求がなくなるまで、すべての外部処理の結果を反映する。
    fn settle(&self, ws: &mut Workspace) {
        loop {
            let requests = git_requests(ws);
            if requests.is_empty() {
                break;
            }
            for request in &requests {
                ws.handle_event(self.answer(request));
            }
        }
    }

    /// キーを送り、要求の結果をすべて反映する。
    fn keys(&self, ws: &mut Workspace, keys: &str) {
        for ch in keys.chars() {
            type_keys(ws, &ch.to_string());
            self.settle(ws);
        }
    }

    /// 変更一覧を開いた状態の作業環境。
    fn opened(&self) -> Workspace {
        let mut ws = self.workspace();
        self.keys(&mut ws, " g");
        ws
    }
}

/// 保留中の要求を取り出す。`git` を使わない要求はその場で実行して反映する。
fn git_requests(ws: &mut Workspace) -> Vec<WorkspaceEffect> {
    let mut requests = Vec::new();
    loop {
        let effects = ws.take_effects();
        if effects.is_empty() {
            return requests;
        }
        for effect in effects {
            match effect {
                WorkspaceEffect::LoadGitStatus { .. }
                | WorkspaceEffect::LoadGitDiff { .. }
                | WorkspaceEffect::LoadDocumentDiff { .. } => requests.push(effect),
                effect => {
                    if let Some(event) = effect.run() {
                        ws.handle_event(event);
                    }
                }
            }
        }
    }
}

fn view(ws: &Workspace) -> GitViewState<'_> {
    ws.git_view().expect("the git view is open")
}

fn selected_path(ws: &Workspace) -> String {
    let view = view(ws);
    view.changes[view.selected.expect("an entry is selected")]
        .entry
        .path
        .display()
        .to_string()
}

fn requested_diffs(requests: &[WorkspaceEffect]) -> Vec<(PathBuf, GitDiffKind)> {
    requests
        .iter()
        .filter_map(|request| match request {
            WorkspaceEffect::LoadGitDiff { path, kind, .. } => Some((path.clone(), kind.clone())),
            _ => None,
        })
        .collect()
}

fn key(ws: &mut Workspace, code: KeyCode, modifiers: KeyModifiers) -> VimOutcome {
    ws.handle_key(KeyEvent::new(code, modifiers))
}

#[test]
fn space_g_opens_the_changes_pane_without_text_input() {
    let repo = Repo::new(" M a.txt\0?? b.txt\0");
    let mut ws = repo.workspace();

    press_without_running(&mut ws, " g");
    assert_eq!(ws.active_focus(), CHANGES);
    assert!(view(&ws).loading);
    let requests = git_requests(&mut ws);
    let [WorkspaceEffect::LoadGitStatus { root, .. }] = &requests[..] else {
        panic!("expected a status request: {requests:?}");
    };
    assert_eq!(root, &repo.dir.0);

    ws.handle_event(repo.answer(&requests[0]));
    repo.settle(&mut ws);

    assert_eq!(view(&ws).repository, Some(repo.root().as_path()));
    assert_eq!(view(&ws).changes.len(), 2);
    assert_eq!(selected_path(&ws), "a.txt");
    assert_eq!(view(&ws).diff.unwrap().unwrap().rows().len(), 11);
    for keys in ["", "l"] {
        repo.keys(&mut ws, keys);
        assert!(!ws.accepts_text_input(), "{keys:?}");
    }
    ws.commit_text_input("x");
    assert_eq!(ws.document().buffer().byte_len().0, 0);
}

fn press_without_running(ws: &mut Workspace, keys: &str) {
    type_keys(ws, keys);
}

#[test]
fn moving_the_selection_requests_that_files_diff_and_ignores_older_results() {
    let repo = Repo::new(" M a.txt\0?? b.txt\0R  c.txt\0old.txt\0");
    let mut ws = repo.opened();

    press_without_running(&mut ws, "j");
    let first = git_requests(&mut ws);
    assert_eq!(
        requested_diffs(&first),
        [(PathBuf::from("b.txt"), GitDiffKind::Untracked)]
    );
    assert!(view(&ws).diff.is_none());
    press_without_running(&mut ws, "j");
    let second = git_requests(&mut ws);
    assert_eq!(
        requested_diffs(&second),
        [(
            PathBuf::from("c.txt"),
            GitDiffKind::Staged {
                orig_path: Some(PathBuf::from("old.txt"))
            }
        )]
    );

    ws.handle_event(repo.answer(&first[0]));
    assert!(view(&ws).diff.is_none(), "a stale diff was applied");
    ws.handle_event(repo.answer(&second[0]));
    assert_eq!(view(&ws).diff, Some(Ok(&FileDiff::Empty)));

    // 端では移動せず、要求もしない。
    press_without_running(&mut ws, "j");
    assert!(git_requests(&mut ws).is_empty());
    press_without_running(&mut ws, "gg");
    assert_eq!(selected_path(&ws), "a.txt");
    press_without_running(&mut ws, "G");
    assert_eq!(selected_path(&ws), "c.txt");
    assert_eq!(
        key(&mut ws, KeyCode::Up, KeyModifiers::NONE),
        VimOutcome::Consumed
    );
    assert_eq!(selected_path(&ws), "b.txt");
}

#[test]
fn focus_moves_between_the_panes_and_hunk_keys_jump_between_headers() {
    let repo = Repo::new(" M a.txt\0");
    let mut ws = repo.opened();

    let shift = KeyModifiers {
        shift: true,
        ..KeyModifiers::NONE
    };
    for (enter, leave) in [
        ((KeyCode::Char('l'), KeyModifiers::NONE), KeyCode::Char('h')),
        ((KeyCode::Right, KeyModifiers::NONE), KeyCode::Left),
        ((KeyCode::Tab, KeyModifiers::NONE), KeyCode::Tab),
    ] {
        key(&mut ws, enter.0, enter.1);
        assert_eq!(ws.active_focus(), DIFF, "{enter:?}");
        key(&mut ws, leave, KeyModifiers::NONE);
        assert_eq!(ws.active_focus(), CHANGES, "{leave:?}");
    }
    repo.keys(&mut ws, "\t");
    key(&mut ws, KeyCode::Tab, shift);
    assert_eq!(ws.active_focus(), CHANGES);

    repo.keys(&mut ws, "l");
    for (keys, cursor) in [
        ("j", 1),
        ("]c", 6),
        ("]c", 6),
        ("jj", 8),
        ("[c", 6),
        ("[c", 0),
        ("G", 10),
        ("k", 9),
        ("gg", 0),
        // `c` 以外が続いた場合は取り消す。
        ("]j", 0),
    ] {
        repo.keys(&mut ws, keys);
        assert_eq!(view(&ws).cursor, cursor, "{keys:?}");
    }
    assert_eq!(selected_path(&ws), "a.txt");
}

#[test]
fn enter_in_the_diff_opens_the_file_at_the_line_of_the_cursor_row() {
    // 追加行と文脈行はその行、削除行と見出しはハンクの先頭行へ移る。
    for (keys, line) in [("", 0), ("jj", 0), ("jjj", 1), ("]c", 7), ("G", 10)] {
        let repo = Repo::new(" M a.txt\0");
        let mut ws = repo.opened();
        repo.keys(&mut ws, "l");
        repo.keys(&mut ws, keys);

        repo.keys(&mut ws, "\n");

        assert_eq!(ws.active_focus(), EDITOR, "{keys:?}");
        assert_eq!(active_title(&ws), "a.txt", "{keys:?}");
        assert_eq!(point(&ws), Point::new(line, 0), "{keys:?}");
    }
}

#[test]
fn enter_switches_to_the_tab_of_an_open_file_and_moves_there() {
    let repo = Repo::new(" M a.txt\0 M b.txt\0");
    let (a, b) = (repo.dir.0.join("a.txt"), repo.dir.0.join("b.txt"));
    let mut ws = open_all(&[&a, &b]);
    repo.settle(&mut ws);

    repo.keys(&mut ws, " gl]c\n");

    assert_eq!(titles(&ws), ["a.txt", "b.txt"]);
    assert_eq!(active_title(&ws), "a.txt");
    assert_eq!(point(&ws), Point::new(7, 0));

    // 表示中のファイルを選んでも、カーソルだけを移す。
    repo.keys(&mut ws, " glgg\n");
    assert_eq!(titles(&ws), ["a.txt", "b.txt"]);
    assert_eq!(point(&ws), Point::new(0, 0));

    // 一覧の Enter は、開いていたカーソルの位置を保つ。
    repo.keys(&mut ws, "jjj gj\n");
    assert_eq!(active_title(&ws), "b.txt");
    repo.keys(&mut ws, " gk\n");
    assert_eq!(point(&ws), Point::new(3, 0));
}

#[test]
fn deleted_files_directories_and_missing_files_are_not_opened_or_created() {
    let repo = Repo::new(" D gone.txt\0?? nested/\0 M vanished.txt\0");
    let mut ws = repo.opened();

    for (keys, message) in [
        ("\n", "Deleted file cannot be opened: gone.txt"),
        ("l\n", "Deleted file cannot be opened: gone.txt"),
        ("hj\n", "Directory cannot be opened: nested/"),
    ] {
        repo.keys(&mut ws, keys);
        assert!(ws.git_view().is_some(), "{keys:?}");
        assert_eq!(status(&ws), message, "{keys:?}");
    }

    // 一覧を取得した後に消えたファイルは、新しいファイルとして開かない。
    repo.keys(&mut ws, "j\n");
    assert_eq!(ws.active_focus(), EDITOR);
    assert_eq!(titles(&ws), ["[No Name]"]);
    assert!(
        status(&ws).starts_with("File not found: "),
        "{}",
        status(&ws)
    );
}

#[test]
fn escape_cancels_a_pending_key_first_and_window_focus_loss_keeps_the_view() {
    let repo = Repo::new(" M a.txt\0 M b.txt\0");
    let mut ws = repo.opened();

    for prefix in ["g", " "] {
        repo.keys(&mut ws, prefix);
        repo.keys(&mut ws, "\x1b");
        assert_eq!(ws.active_focus(), CHANGES, "{prefix:?}");
    }
    repo.keys(&mut ws, "l]\x1b");
    assert_eq!(ws.active_focus(), DIFF);
    repo.keys(&mut ws, "c");
    assert_eq!(view(&ws).cursor, 0);

    repo.keys(&mut ws, " ");
    ws.on_focus_lost();
    // リーダー待ちが残っていれば、`f` がファイル検索を開く。
    repo.keys(&mut ws, "f");
    assert_eq!(ws.active_focus(), DIFF);

    repo.keys(&mut ws, "\x1b");
    assert_eq!(ws.active_focus(), EDITOR);
    assert!(ws.git_view().is_none());
    repo.keys(&mut ws, " gq");
    assert_eq!(ws.active_focus(), EDITOR);
}

#[test]
fn pickers_open_over_the_git_view_and_return_to_it_or_to_the_chosen_file() {
    let repo = Repo::new(" M a.txt\0");
    let mut ws = repo.opened();
    repo.keys(&mut ws, "l");

    for (keys, overlay) in [(" f", Overlay::FilePicker), (" b", Overlay::BufferPicker)] {
        repo.keys(&mut ws, keys);
        assert_eq!(ws.active_focus(), Focus::Overlay(overlay), "{keys:?}");
        assert!(ws.accepts_text_input(), "{keys:?}");
        repo.keys(&mut ws, "\x1b");
        assert_eq!(ws.active_focus(), DIFF, "{keys:?}");
    }

    ws.open_file_picker();
    run_effects(&mut ws);
    press(&mut ws, "b.t");
    press(&mut ws, "\n");
    repo.settle(&mut ws);
    assert_eq!(ws.active_focus(), EDITOR);
    assert_eq!(active_title(&ws), "b.txt");
}

#[test]
fn tab_keys_leave_the_git_view_only_when_the_tab_changes() {
    let repo = Repo::new(" M a.txt\0");
    let (a, b) = (repo.dir.0.join("a.txt"), repo.dir.0.join("b.txt"));
    let mut ws = open_all(&[&a, &b]);
    repo.settle(&mut ws);

    for (keys, title) in [("gt", "a.txt"), ("gT", "b.txt"), ("  ", "a.txt")] {
        repo.keys(&mut ws, " g");
        repo.keys(&mut ws, keys);
        assert_eq!(ws.active_focus(), EDITOR, "{keys:?}");
        assert_eq!(active_title(&ws), title, "{keys:?}");
    }

    let mut ws = repo.opened();
    repo.keys(&mut ws, "gt");
    assert_eq!(ws.active_focus(), CHANGES);
}

#[test]
fn refreshing_keeps_the_selected_path_and_only_the_latest_status_is_applied() {
    let mut repo = Repo::new(" M a.txt\0 M b.txt\0");
    let mut ws = repo.opened();
    repo.keys(&mut ws, "j");

    press_without_running(&mut ws, "r");
    let older = git_requests(&mut ws);
    let stale = repo.answer(&older[0]);
    repo.status = "?? 0.txt\0 M a.txt\0 M b.txt\0".to_string();
    press_without_running(&mut ws, "r");
    let newer = git_requests(&mut ws);

    for request in &newer {
        ws.handle_event(repo.answer(request));
    }
    repo.settle(&mut ws);
    ws.handle_event(stale);

    assert_eq!(view(&ws).changes.len(), 3);
    assert_eq!(selected_path(&ws), "b.txt");

    // 選択中のファイルがなくなれば、同じ位置の行を選ぶ。
    repo.status = "?? 0.txt\0 M a.txt\0".to_string();
    repo.keys(&mut ws, "r");
    assert_eq!(selected_path(&ws), "a.txt");

    // 閉じて開き直しても選択を保つ。
    repo.keys(&mut ws, "q g");
    assert_eq!(selected_path(&ws), "a.txt");
}

#[test]
fn saving_and_focusing_the_window_refresh_the_status_with_the_view_open_or_closed() {
    let repo = Repo::new(" M a.txt\0");
    let a = repo.dir.0.join("a.txt");
    let mut ws = open_all(&[&a]);
    repo.settle(&mut ws);
    repo.keys(&mut ws, " g");

    let status_requests = |requests: &[WorkspaceEffect]| {
        requests
            .iter()
            .filter(|request| matches!(request, WorkspaceEffect::LoadGitStatus { .. }))
            .count()
    };
    ws.check_external_changes();
    assert_eq!(status_requests(&git_requests(&mut ws)), 1);
    ws.save(false);
    let requests = git_requests(&mut ws);
    assert_eq!(status_requests(&requests), 1);
    assert!(
        requests
            .iter()
            .any(|request| matches!(request, WorkspaceEffect::LoadDocumentDiff { .. }))
    );

    repo.keys(&mut ws, "q");
    ws.check_external_changes();
    assert_eq!(status_requests(&git_requests(&mut ws)), 1);
    ws.save(false);
    assert_eq!(status_requests(&git_requests(&mut ws)), 1);
}

#[test]
fn a_status_that_cannot_be_loaded_is_explained() {
    let repo = Repo::new("");
    let mut ws = repo.workspace();
    press_without_running(&mut ws, " g");
    let requests = git_requests(&mut ws);

    let WorkspaceEffect::LoadGitStatus { request, .. } = requests[0] else {
        panic!("expected a status request: {requests:?}");
    };
    ws.handle_event(WorkspaceEvent::GitStatusLoaded {
        request,
        result: Err("git not found in PATH".to_string()),
    });

    assert_eq!(view(&ws).error, Some("git not found in PATH"));
    assert_eq!(status(&ws), "git not found in PATH");
    assert!(!view(&ws).loading);
    repo.keys(&mut ws, "jl\nq");
    assert_eq!(ws.active_focus(), EDITOR);
}

fn marks(ws: &Workspace) -> Vec<(usize, DiffLineKind)> {
    ws.visible_lines(0..100)
        .into_iter()
        .filter_map(|line| Some((line.line_index, line.line_diff?)))
        .collect()
}

fn marked_lines(ws: &Workspace) -> Vec<usize> {
    marks(ws).into_iter().map(|(line, _)| line).collect()
}

#[test]
fn loading_switching_tabs_and_saving_request_the_line_diff_of_the_document() {
    let repo = Repo::new("");
    let (a, b) = (repo.dir.0.join("a.txt"), repo.dir.0.join("b.txt"));
    let mut ws = Workspace::new();

    let requested = |ws: &mut Workspace| {
        git_requests(ws)
            .into_iter()
            .filter_map(|request| match request {
                WorkspaceEffect::LoadDocumentDiff { root, path, .. } => {
                    assert_eq!(Some(root.as_path()), path.parent());
                    Some(path.file_name().unwrap().to_string_lossy().into_owned())
                }
                WorkspaceEffect::LoadGitStatus { .. } => None,
                request => panic!("unexpected request: {request:?}"),
            })
            .collect::<Vec<_>>()
    };

    ws.open_path(&a, None, None);
    assert_eq!(requested(&mut ws), ["a.txt"]);
    ws.open_path(&b, None, None);
    assert_eq!(requested(&mut ws), ["b.txt"]);
    ws.activate_view(ws.tabs()[0]);
    assert_eq!(requested(&mut ws), ["a.txt"]);
    ws.save(false);
    assert_eq!(requested(&mut ws), ["a.txt"]);
    fs::write(&a, "changed outside\n").unwrap();
    ws.check_external_changes();
    // 古い本文とは比べず、再読み込みした後に取得する。
    assert_eq!(requested(&mut ws), ["a.txt"]);
}

#[test]
fn only_the_latest_line_diff_of_the_current_file_is_applied() {
    let repo = Repo::new("");
    let a = repo.dir.0.join("a.txt");
    let mut ws = Workspace::new();
    ws.open_path(&a, None, None);
    let first = git_requests(&mut ws);
    ws.save(false);
    let second = git_requests(&mut ws);

    ws.handle_event(repo.answer(&first[0]));
    assert_eq!(marks(&ws), []);
    ws.handle_event(repo.answer(&second[0]));
    assert_eq!(
        marks(&ws),
        [(1, DiffLineKind::Modified), (10, DiffLineKind::Added)]
    );

    ws.check_external_changes();
    let requests = git_requests(&mut ws);
    let (request, document) = requests
        .iter()
        .find_map(|request| match request {
            WorkspaceEffect::LoadDocumentDiff {
                request, document, ..
            } => Some((*request, *document)),
            _ => None,
        })
        .expect("the line diff was requested");
    ws.handle_event(WorkspaceEvent::DocumentDiffLoaded {
        request,
        document,
        path: repo.dir.0.join("renamed.txt"),
        result: Ok(DocumentDiff::default()),
        head: None,
    });
    assert_eq!(marks(&ws).len(), 2);
}

#[test]
fn line_marks_move_with_unsaved_edits_and_return_after_undo() {
    let repo = Repo::new("");
    let a = repo.dir.0.join("a.txt");
    let original = vec![(1, DiffLineKind::Modified), (10, DiffLineKind::Added)];

    for (keys, expected) in [
        ("ggOx\x1b", vec![2, 11]),
        ("ggox\x1b", vec![2, 11]),
        ("jOx\x1b", vec![2, 11]),
        ("jox\x1b", vec![1, 11]),
        ("ggdd", vec![0, 9]),
        // 置き換えた行を削除すると、直前の行に削除の印が付く。
        ("jdd", vec![0, 9]),
        // 行の結合では、前の行の印が残る。
        ("jA\x1b", vec![1, 10]),
    ] {
        let mut ws = Workspace::new();
        ws.open_path(&a, None, None);
        repo.settle(&mut ws);
        assert_eq!(marks(&ws), original);

        repo.keys(&mut ws, keys);

        let lines: Vec<_> = marks(&ws).into_iter().map(|(line, _)| line).collect();
        assert_eq!(lines, expected, "{keys:?}");
        repo.keys(&mut ws, "u");
        assert_eq!(marks(&ws), original, "{keys:?} then undo");
        // 印のない末尾へ行を追加しても、Undoで戻った印は残る。
        repo.keys(&mut ws, "Gox\x1b");
        assert_eq!(marks(&ws), original, "{keys:?} then another edit");
        repo.keys(&mut ws, "u");
        ws.handle_key(KeyEvent::ctrl_char('r'));
        assert_eq!(marks(&ws), original, "{keys:?} then redo");
    }
}

#[test]
fn a_line_diff_that_arrives_over_unsaved_edits_moves_with_them() {
    let repo = Repo::new("");
    let a = repo.dir.0.join("a.txt");
    let mut ws = Workspace::new();
    ws.open_path(&a, None, None);
    let requests = git_requests(&mut ws);
    press_without_running(&mut ws, "ggOx\x1b");

    ws.handle_event(repo.answer(&requests[0]));

    assert_eq!(marked_lines(&ws), [2, 11]);
    repo.keys(&mut ws, "u");
    assert_eq!(marked_lines(&ws), [1, 10]);
}

#[test]
fn undoing_a_deletion_restores_its_mark_while_earlier_edits_are_unsaved() {
    let repo = Repo::new("");
    let a = repo.dir.0.join("a.txt");

    // 2つ目は、保存した内容より前まで戻してから編集する。
    for before in ["ggA!\x1b", "ggA!\x1b:w\nuggA?\x1b"] {
        fs::write(&a, A_CONTENT).unwrap();
        let mut ws = Workspace::new();
        ws.open_path(&a, None, None);
        repo.settle(&mut ws);

        repo.keys(&mut ws, before);
        repo.keys(&mut ws, "ggjddu");
        assert_eq!(marked_lines(&ws), [1, 10], "{before:?}");
        repo.keys(&mut ws, "ggOx\x1b");
        assert_eq!(marked_lines(&ws), [2, 11], "{before:?} then another edit");
        repo.keys(&mut ws, "u");
        ws.handle_key(KeyEvent::ctrl_char('r'));
        assert_eq!(marked_lines(&ws), [2, 11], "{before:?} then redo");
    }
}

#[test]
fn a_line_diff_without_marks_clears_the_marks_over_unsaved_edits() {
    let mut repo = Repo::new("");
    let a = repo.dir.0.join("a.txt");

    // 2つ目は、保存した内容より前まで戻してから編集するため、行を対応づけられない。
    for keys in ["ggA!\x1b", "ggA!\x1b:w\nuggA?\x1b"] {
        fs::write(&a, A_CONTENT).unwrap();
        repo.line_diff = A_LINE_DIFF.to_string();
        let mut ws = Workspace::new();
        ws.open_path(&a, None, None);
        repo.settle(&mut ws);
        repo.keys(&mut ws, keys);
        assert_eq!(marked_lines(&ws), [1, 10], "{keys:?}");

        // 別の端末でコミットすると、保存済みの内容と `HEAD` の差分がなくなる。
        repo.line_diff.clear();
        repo.keys(&mut ws, " grq");

        assert_eq!(marked_lines(&ws), [0_usize; 0], "{keys:?}");
    }
}

#[test]
fn line_marks_around_an_empty_line_stay_with_their_lines() {
    use DiffLineKind::{Added, Modified};

    let mut repo = Repo::new("");
    let a = repo.dir.0.join("a.txt");

    for (content, line_diff, marked, keys, expected) in [
        // 空行を削除すると、後ろの行が上がる。
        (
            "a\n\nnew\n",
            "@@ -2 +2,2 @@\n-x\n+\n+new\n",
            vec![(1, Modified), (2, Added)],
            "2Gdd",
            vec![(1, Added)],
        ),
        // 末尾の行を削除しても、手前の空行は残る。
        (
            "a\n\nnew\n",
            "@@ -2 +2,2 @@\n-x\n+\n+new\n",
            vec![(1, Modified), (2, Added)],
            "Gdd",
            vec![(1, Modified)],
        ),
        // 末尾の空行を削除する。
        (
            "a\n\n",
            "@@ -1 +1,2 @@\n-x\n+a\n+\n",
            vec![(0, Modified), (1, Added)],
            "Gdd",
            vec![(0, Modified)],
        ),
        // 空行への行の貼り付けは、空行の下へ行を追加する。
        (
            "a\n\nnew\n",
            "@@ -2 +2,2 @@\n-x\n+\n+new\n",
            vec![(1, Modified), (2, Added)],
            "yyjp",
            vec![(1, Modified), (3, Added)],
        ),
        // 字下げした行の行頭で改行すると、印は行の内容とともに下がる。
        (
            "a\n    b\n",
            "@@ -2 +2 @@\n-b\n+    b\n",
            vec![(1, Modified)],
            "j0i\n\x1b",
            vec![(2, Modified)],
        ),
    ] {
        fs::write(&a, content).unwrap();
        repo.line_diff = line_diff.to_string();
        let mut ws = Workspace::new();
        ws.open_path(&a, None, None);
        repo.settle(&mut ws);

        repo.keys(&mut ws, keys);
        assert_eq!(marks(&ws), expected, "{content:?} {keys:?}");
        repo.keys(&mut ws, "u");
        assert_eq!(marks(&ws), marked, "{content:?} {keys:?} then undo");
    }
}

#[test]
fn refreshing_the_git_state_reloads_a_changed_file_before_marking_it() {
    let mut repo = Repo::new("");
    let c = repo.dir.file("c.txt", "");

    // 変更一覧で `r` を押す場合と、本文から `<Space>g` で開く場合。
    for (before, after) in [(" g", "rq"), ("", " gq")] {
        fs::write(&c, "a\nb\nc\n").unwrap();
        repo.line_diff = String::new();
        let mut ws = Workspace::new();
        ws.open_path(&c, None, None);
        repo.settle(&mut ws);
        repo.keys(&mut ws, before);

        fs::write(&c, "a\nX\nb\nc\n").unwrap();
        repo.line_diff = "@@ -1,0 +2 @@\n+X\n".to_string();
        repo.keys(&mut ws, after);

        let buffer = ws.document().buffer();
        assert_eq!(buffer.line_text(1).as_deref(), Some("X"), "{after:?}");
        assert_eq!(marks(&ws), [(1, DiffLineKind::Added)], "{after:?}");
    }
}

#[test]
fn a_line_diff_of_a_conflicting_file_only_clears_marks() {
    let mut repo = Repo::new("");
    let a = repo.dir.0.join("a.txt");
    let mut ws = Workspace::new();
    ws.open_path(&a, None, None);
    repo.settle(&mut ws);
    repo.keys(&mut ws, "ggOx\x1b");

    fs::write(&a, "changed outside\n").unwrap();
    repo.line_diff = "@@ -0,0 +1 @@\n+changed outside\n".to_string();
    repo.keys(&mut ws, " grq");
    assert_eq!(marked_lines(&ws), [2, 11]);

    repo.line_diff.clear();
    repo.keys(&mut ws, " grq");
    assert_eq!(marked_lines(&ws), [0_usize; 0]);
}

#[test]
fn an_omitted_line_diff_clears_marks_only_while_the_file_matches_the_disk() {
    let mut repo = Repo::new("");
    let a = repo.dir.0.join("a.txt");
    let over_limit = format!("@@ -0,0 +1,{} @@\n", DIFF_LINE_LIMIT + 1);

    for (conflicting, expected) in [(false, vec![]), (true, vec![2, 11])] {
        fs::write(&a, A_CONTENT).unwrap();
        repo.line_diff = A_LINE_DIFF.to_string();
        let mut ws = Workspace::new();
        ws.open_path(&a, None, None);
        repo.settle(&mut ws);
        repo.keys(&mut ws, "ggOx\x1b");
        if conflicting {
            fs::write(&a, "changed outside\n").unwrap();
        }

        repo.line_diff = over_limit.clone();
        repo.keys(&mut ws, " grq");

        assert_eq!(marked_lines(&ws), expected, "conflicting: {conflicting}");
        assert_eq!(ws.document().hunks().len(), expected.len());
    }
}

#[test]
fn the_diff_view_scrolls_to_the_cursor_and_by_half_pages_and_columns() {
    let mut repo = Repo::new(" M a.txt\0");
    let lines: String = (0..30)
        .map(|n| format!("+{n:02}{}\n", "x".repeat(40)))
        .collect();
    repo.diffs
        .insert(PathBuf::from("a.txt"), format!("@@ -0,0 +1,30 @@\n{lines}"));
    let mut ws = repo.opened();
    ws.set_git_viewport(10, 20);
    repo.keys(&mut ws, "l");

    let position = |ws: &Workspace| (view(ws).cursor, view(ws).scroll_top);
    ws.handle_key(KeyEvent::ctrl_char('d'));
    assert_eq!(position(&ws), (5, 5));
    ws.handle_key(KeyEvent::ctrl_char('u'));
    assert_eq!(position(&ws), (0, 0));
    repo.keys(&mut ws, "G");
    assert_eq!(position(&ws), (30, 21));
    repo.keys(&mut ws, "gg");
    assert_eq!(position(&ws), (0, 0));

    ws.scroll_git_diff_by(3, 0);
    assert_eq!(position(&ws), (0, 3), "scrolling must not move the cursor");
    repo.keys(&mut ws, "j");
    assert_eq!(position(&ws), (1, 1));

    for (keys, column) in [
        ("zl", 1),
        ("zL", 11),
        ("zH", 1),
        ("zh", 0),
        ("$", 22),
        ("0", 0),
    ] {
        repo.keys(&mut ws, keys);
        assert_eq!(view(&ws).scroll_left, column, "{keys:?}");
    }
    ws.scroll_git_diff_by(0, 100);
    assert_eq!(view(&ws).scroll_left, 22);
}

/// 1から `last` までの数字を1行ずつ並べた本文。
fn numbered(last: usize) -> String {
    (1..=last).map(|n| format!("{n}\n")).collect()
}

/// 10行の `a.txt` を開き、差分では11行目から30行目を追加したリポジトリ。
fn appended_repo() -> (Repo, Workspace) {
    let mut repo = Repo::new(" M a.txt\0");
    let a = repo.dir.file("a.txt", &numbered(10));
    let added: String = (11..=30).map(|n| format!("+{n}\n")).collect();
    let diff = format!("@@ -8,3 +8,23 @@\n 8\n 9\n 10\n{added}");
    repo.diffs.insert(PathBuf::from("a.txt"), diff);
    let mut ws = open_all(&[&a]);
    repo.settle(&mut ws);
    (repo, ws)
}

#[test]
fn enter_on_a_line_added_outside_the_editor_lands_there_after_the_reload() {
    // 再読み込みの前に利用者が操作した場合は、その位置を保つ。
    for (before_the_reload, line) in [("", 29), ("k", 8), ("ggjj", 2), ("i\x1b", 9)] {
        let (repo, mut ws) = appended_repo();
        repo.keys(&mut ws, " g");
        fs::write(repo.dir.0.join("a.txt"), numbered(30)).unwrap();
        repo.keys(&mut ws, "lG");

        press_without_running(&mut ws, "\n");
        assert_eq!(point(&ws).line, 9, "the buffer is not reloaded yet");
        press_without_running(&mut ws, before_the_reload);
        repo.settle(&mut ws);

        assert_eq!(ws.document().buffer().line_count(), 30);
        assert_eq!(point(&ws).line, line, "{before_the_reload:?}");
    }
}

#[test]
fn opening_a_line_from_the_diff_view_can_be_left_with_ctrl_o() {
    let (repo, mut ws) = appended_repo();
    repo.keys(&mut ws, "jj g");
    repo.keys(&mut ws, "lG\n");
    assert_eq!(point(&ws), Point::new(9, 0));
    assert_eq!(ws.project_scope().git_root, Some(repo.root()));

    ws.handle_key(KeyEvent::ctrl_char('o'));

    assert_eq!(point(&ws), Point::new(2, 0));
}

#[test]
fn a_line_reached_only_after_the_reload_can_be_left_with_ctrl_o() {
    let (repo, mut ws) = appended_repo();
    repo.keys(&mut ws, "G g");
    fs::write(repo.dir.0.join("a.txt"), numbered(30)).unwrap();
    repo.keys(&mut ws, "lG");
    press_without_running(&mut ws, "\n");
    repo.settle(&mut ws);
    assert_eq!(point(&ws).line, 29);

    ws.handle_key(KeyEvent::ctrl_char('o'));

    assert_eq!(point(&ws).line, 9);
}

#[test]
fn a_line_that_the_external_check_does_not_bring_is_forgotten() {
    let (repo, mut ws) = appended_repo();
    repo.keys(&mut ws, " glG\n");
    assert_eq!(point(&ws), Point::new(9, 0));

    // 後から追加された行へは、移り直さない。
    fs::write(repo.dir.0.join("a.txt"), numbered(30)).unwrap();
    ws.check_external_changes();
    repo.settle(&mut ws);

    assert_eq!(ws.document().buffer().line_count(), 30);
    assert_eq!(point(&ws), Point::new(9, 0));
}

#[test]
fn a_status_that_arrives_after_closing_drops_the_diff_of_an_unselected_file() {
    let mut repo = Repo::new(" M a.txt\0 M b.txt\0");
    let mut ws = repo.opened();
    repo.keys(&mut ws, "lGh");

    repo.status = " M b.txt\0".to_string();
    press_without_running(&mut ws, "rq");
    repo.settle(&mut ws);
    press_without_running(&mut ws, " g");

    assert_eq!(selected_path(&ws), "b.txt");
    assert_eq!(view(&ws).diff, None);
    assert_eq!(view(&ws).cursor, 0);
}

#[test]
fn a_refreshed_diff_with_shorter_lines_stays_visible() {
    let mut repo = Repo::new(" M a.txt\0");
    let diff = |width: usize| format!("@@ -0,0 +1 @@\n+{}\n", "x".repeat(width));
    repo.diffs.insert(PathBuf::from("a.txt"), diff(60));
    let mut ws = repo.opened();
    ws.set_git_viewport(10, 20);
    repo.keys(&mut ws, "l$");
    assert_eq!(view(&ws).scroll_left, 40);

    for (width, column) in [(25, 5), (10, 0)] {
        repo.diffs.insert(PathBuf::from("a.txt"), diff(width));
        repo.keys(&mut ws, "r");
        assert_eq!(view(&ws).scroll_left, column, "{width}");
    }
}

#[test]
fn a_refresh_that_brings_the_same_diff_keeps_the_horizontal_scroll() {
    let mut repo = Repo::new(" M a.txt\0");
    let diff = format!(
        "@@ -0,0 +1,31 @@\n+{}\n{}",
        "x".repeat(60),
        "+y\n".repeat(30)
    );
    repo.diffs.insert(PathBuf::from("a.txt"), diff);
    let mut ws = repo.opened();
    ws.set_git_viewport(10, 20);
    repo.keys(&mut ws, "l$");
    // 長い行が画面の外へ出るまで、下へスクロールする。
    ws.scroll_git_diff_by(15, 0);

    repo.keys(&mut ws, "r");

    assert_eq!(view(&ws).scroll_left, 40);
}

#[test]
fn the_source_of_a_copy_is_not_compared_with_the_copy() {
    let repo = Repo::new("C  c.txt\0a.txt\0");
    let mut ws = repo.workspace();
    press_without_running(&mut ws, " g");
    let status = git_requests(&mut ws);

    ws.handle_event(repo.answer(&status[0]));

    // コピーの元は残るため、渡すと元の変更が混ざる。
    assert_eq!(
        requested_diffs(&git_requests(&mut ws)),
        [(
            PathBuf::from("c.txt"),
            GitDiffKind::Staged { orig_path: None }
        )]
    );
}

#[test]
fn the_git_view_covers_all_panes_and_opens_files_in_the_active_one() {
    let repo = Repo::new(" M a.txt\0");
    let mut ws = repo.workspace();
    repo.keys(&mut ws, ":vsp\n");
    let panes = ws.pane_tree().panes();
    let active = ws.active_pane();

    repo.keys(&mut ws, " gq");
    assert_eq!(ws.active_focus(), EDITOR);
    assert_eq!(ws.active_pane(), active);
    assert_eq!(ws.pane_tree().panes(), panes);

    repo.keys(&mut ws, " g\n");

    assert_eq!(ws.active_focus(), EDITOR);
    assert_eq!(ws.active_pane(), active);
    assert_eq!(active_title(&ws), "a.txt");
    assert_eq!(
        ws.pane_tab_summaries(panes[1]).unwrap()[0].title,
        "[No Name]"
    );
}

/// 変更一覧の要求の、探し始めるディレクトリ。
fn status_roots(requests: &[WorkspaceEffect]) -> Vec<PathBuf> {
    requests
        .iter()
        .filter_map(|request| match request {
            WorkspaceEffect::LoadGitStatus { root, .. } => Some(root.clone()),
            _ => None,
        })
        .collect()
}

/// 変更一覧の要求にだけ失敗を返して、ほかの要求を反映する。
fn fail_status(repo: &Repo, ws: &mut Workspace, requests: &[WorkspaceEffect]) {
    for request in requests {
        ws.handle_event(match request {
            WorkspaceEffect::LoadGitStatus { request, .. } => WorkspaceEvent::GitStatusLoaded {
                request: *request,
                result: Err("Not a git repository".to_string()),
            },
            request => repo.answer(request),
        });
    }
}

#[test]
fn startup_requests_the_status_of_the_directory_the_editor_was_launched_for() {
    let repo = Repo::new("");
    let a = repo.dir.0.join("a.txt");
    let roots = |mut ws: Workspace| {
        ws.load_startup_git_status();
        status_roots(&git_requests(&mut ws))
    };

    assert_eq!(roots(repo.workspace()), std::slice::from_ref(&repo.dir.0));

    let mut with_file = Workspace::new();
    with_file.open_launch_file(&a, None, None);
    assert_eq!(roots(with_file), std::slice::from_ref(&repo.dir.0));

    let mut without_arguments = Workspace::new();
    without_arguments.set_initial_directory(repo.dir.0.clone());
    assert_eq!(roots(without_arguments), std::slice::from_ref(&repo.dir.0));

    assert!(roots(Workspace::new()).is_empty());
}

#[test]
fn the_branch_and_changes_are_kept_while_the_git_view_is_closed() {
    let mut repo = Repo::new(" M a.txt\0");
    repo.branch = "feature/日本語";
    let mut ws = repo.workspace();
    assert_eq!(ws.git_branch_label(), None);

    ws.load_startup_git_status();
    let requests = git_requests(&mut ws);
    ws.handle_event(repo.answer(&requests[0]));

    assert!(git_requests(&mut ws).is_empty(), "no diff while closed");
    assert!(ws.git_view().is_none());
    assert_eq!(ws.git_branch_label().as_deref(), Some("feature/日本語"));
    let shared = ws.git_status().expect("the repository state is shared");
    assert_eq!(shared.root, repo.root());
    assert_eq!(shared.entries.len(), 1);

    repo.keys(&mut ws, " gq");
    assert_eq!(ws.git_branch_label().as_deref(), Some("feature/日本語"));
}

#[test]
fn saving_focusing_and_opening_or_refreshing_the_view_each_update_the_branch() {
    let mut repo = Repo::new("");
    let a = repo.dir.0.join("a.txt");
    let mut ws = open_all(&[&a]);
    repo.settle(&mut ws);

    type Trigger = fn(&mut Workspace);
    let triggers: [(&str, Trigger); 4] = [
        ("saved", |ws| ws.save(false)),
        ("focused", Workspace::check_external_changes),
        ("opened", |ws| type_keys(ws, " g")),
        ("refreshed", |ws| type_keys(ws, "r")),
    ];
    for (branch, trigger) in triggers {
        repo.branch = branch;
        trigger(&mut ws);

        let mut status_requests = 0;
        loop {
            let requests = git_requests(&mut ws);
            if requests.is_empty() {
                break;
            }
            status_requests += status_roots(&requests).len();
            for request in &requests {
                ws.handle_event(repo.answer(request));
            }
        }
        assert_eq!(status_requests, 1, "{branch}");
        assert_eq!(ws.git_branch_label().as_deref(), Some(branch));
    }
}

/// リポジトリの外にある作業ディレクトリと、その配下のリポジトリ `a` と `b`。ブランチ名は
/// ディレクトリ名と同じで、`<名前>.txt` が変更されている。
struct Nested {
    parent: TempDir,
    files: [PathBuf; 2],
}

impl Nested {
    fn new() -> Self {
        let parent = TempDir::new();
        let files = ["a", "b"].map(|name| {
            fs::create_dir(parent.0.join(name)).unwrap();
            parent.file(&format!("{name}/{name}.txt"), "text\n")
        });
        Self { parent, files }
    }

    /// 変更一覧の要求に、`git` と同じく `root`、`fallback` の順に探して答える。
    fn answer(&self, ws: &mut Workspace) {
        for effect in git_requests(ws) {
            let WorkspaceEffect::LoadGitStatus {
                request,
                root,
                fallback,
            } = effect
            else {
                continue;
            };
            let found = [Some(root), fallback]
                .into_iter()
                .flatten()
                .find_map(|directory| {
                    let directory = fs::canonicalize(directory).unwrap();
                    ["a", "b"].into_iter().zip(&self.files).find(|(_, file)| {
                        fs::canonicalize(file.parent().unwrap()).unwrap() == directory
                    })
                });
            let result = found
                .map(|(name, file)| {
                    let root = fs::canonicalize(file.parent().unwrap()).unwrap();
                    let output = porcelain(name, &format!(" M {name}.txt\0"));
                    parse_git_status(root, &output)
                })
                .ok_or_else(|| "Not a git repository".to_string());
            ws.handle_event(WorkspaceEvent::GitStatusLoaded { request, result });
        }
    }
}

#[test]
fn saving_or_focusing_follows_the_repository_of_the_active_document() {
    let nested = Nested::new();
    let [a, b] = &nested.files;
    let shown = |ws: &Workspace| {
        let status = ws.git_status().expect("a repository");
        (ws.git_branch_label(), status.entries[0].path.clone())
    };
    let expected = |name: &str| (Some(name.to_string()), PathBuf::from(format!("{name}.txt")));

    let mut ws = Workspace::new_in_directory(&nested.parent.0);
    edit(&mut ws, b);
    edit(&mut ws, a);
    ws.check_external_changes();
    nested.answer(&mut ws);
    assert_eq!(shown(&ws), expected("a"));

    edit(&mut ws, b);
    ws.save(false);
    nested.answer(&mut ws);
    assert_eq!(shown(&ws), expected("b"));

    edit(&mut ws, a);
    ws.check_external_changes();
    nested.answer(&mut ws);
    assert_eq!(shown(&ws), expected("a"));
}

#[test]
fn the_branch_of_another_repository_is_not_shown_before_the_next_status() {
    let nested = Nested::new();
    let [a, b] = &nested.files;
    let mut ws = Workspace::new_in_directory(&nested.parent.0);
    edit(&mut ws, a);
    ws.check_external_changes();
    nested.answer(&mut ws);
    assert_eq!(ws.git_branch_label().as_deref(), Some("a"));

    edit(&mut ws, b);
    assert_eq!(ws.git_branch_label(), None);
    edit(&mut ws, a);
    assert_eq!(ws.git_branch_label().as_deref(), Some("a"));

    // すべてのタブを閉じると、無名バッファになる。
    press(&mut ws, ":bd\n:bd\n");
    assert_eq!(titles(&ws), ["[No Name]"]);
    assert_eq!(ws.git_branch_label(), None);
    edit(&mut ws, a);
    assert_eq!(ws.git_branch_label().as_deref(), Some("a"));
}

#[test]
fn the_branch_of_the_working_directory_is_shown_for_any_document() {
    let repo = Repo::new("");
    let outside = TempDir::new();
    let mut ws = repo.workspace();
    ws.load_startup_git_status();
    repo.settle(&mut ws);
    assert_eq!(active_title(&ws), "[No Name]");
    assert_eq!(ws.git_branch_label().as_deref(), Some("main"));

    edit(&mut ws, &outside.file("c.txt", "c\n"));
    assert_eq!(ws.git_branch_label().as_deref(), Some("main"));
}

#[test]
fn an_older_status_does_not_replace_a_newer_one() {
    let mut repo = Repo::new("");
    let mut ws = repo.workspace();
    ws.check_external_changes();
    let older = git_requests(&mut ws);
    ws.check_external_changes();
    let newer = git_requests(&mut ws);

    repo.branch = "newer";
    ws.handle_event(repo.answer(&newer[0]));
    repo.branch = "older";
    ws.handle_event(repo.answer(&older[0]));

    assert_eq!(ws.git_branch_label().as_deref(), Some("newer"));
}

#[test]
fn a_status_that_fails_while_the_view_is_closed_only_hides_the_branch() {
    let repo = Repo::new(" M a.txt\0");
    let a = repo.dir.0.join("a.txt");
    let mut ws = open_all(&[&a]);
    repo.settle(&mut ws);
    ws.check_external_changes();
    repo.settle(&mut ws);
    assert_eq!(ws.git_branch_label().as_deref(), Some("main"));

    ws.save(false);
    let requests = git_requests(&mut ws);
    let written = status(&ws).to_string();
    fail_status(&repo, &mut ws, &requests);

    assert_eq!(status(&ws), written);
    assert_eq!(ws.git_branch_label(), None);
    assert_eq!(ws.git_status(), None);

    // 保存に失敗した表示も上書きしない。失敗した保存では、変更一覧を取得し直さない。
    fs::remove_file(&a).unwrap();
    fs::create_dir(&a).unwrap();
    ws.save(true);
    assert!(status_roots(&git_requests(&mut ws)).is_empty());
    let error = status(&ws).to_string();
    assert!(error.starts_with("Save failed: "), "{error}");
    ws.check_external_changes();
    let requests = git_requests(&mut ws);
    fail_status(&repo, &mut ws, &requests);
    assert_eq!(status(&ws), error);

    // 閉じている間の失敗は、開いたGitビューの結果を待つ間にも表示しない。
    press_without_running(&mut ws, " g");
    assert!(view(&ws).loading);
    assert_eq!(view(&ws).error, None);
}

#[test]
fn a_directory_or_a_first_file_from_the_os_fetches_the_status_of_the_new_root() {
    let repo = Repo::new("");
    let a = repo.dir.0.join("a.txt");

    // Finderから起動すると、カレントディレクトリは `/` になる。
    let mut ws = Workspace::new();
    ws.set_initial_directory(PathBuf::from("/"));
    ws.load_startup_git_status();
    let startup = git_requests(&mut ws);
    ws.open_from_os(None, vec![a]);
    let requests = git_requests(&mut ws);
    assert_eq!(status_roots(&requests), std::slice::from_ref(&repo.dir.0));
    for request in &requests {
        ws.handle_event(repo.answer(request));
    }
    fail_status(&repo, &mut ws, &startup);
    assert_eq!(ws.git_branch_label().as_deref(), Some("main"));

    let mut ws = Workspace::new();
    ws.open_from_os(Some(&repo.dir.0), Vec::new());
    assert_eq!(
        status_roots(&git_requests(&mut ws)),
        std::slice::from_ref(&repo.dir.0)
    );
}
