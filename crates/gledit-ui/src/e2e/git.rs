use std::time::Duration;

use gledit_core::{DiffLineKind, DiffRowKind, PaneFocus, ThemeColor, Workspace};
use gpui::{AppContext as _, Bounds, Modifiers, Pixels};

use super::harness::{E2eHarness, git_command, run_git, temp_dir};

pub(super) const SCENARIOS: &[(&str, fn())] = &[
    (
        "e2e_git_changes_diff_view_and_gutter",
        e2e_git_changes_diff_view_and_gutter,
    ),
    (
        "e2e_git_branch_in_the_status_bar",
        e2e_git_branch_in_the_status_bar,
    ),
];

pub(super) const HUNK_SCENARIOS: &[(&str, fn())] = &[("e2e_hunk_preview", e2e_hunk_preview)];

fn e2e_git_changes_diff_view_and_gutter() {
    let temp = temp_dir("git");
    let git = |args: &[&str]| {
        let status = git_command(&temp).args(args).status().expect("run git");
        assert!(status.success(), "git {args:?}");
    };
    let path = temp.join("values.txt");
    let original: Vec<String> = (1..=30).map(|n| format!("value{n:02} := {n}")).collect();
    std::fs::write(&path, format!("{}\n", original.join("\n"))).expect("write values.txt");
    git(&["init", "-q"]);
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "initial"]);

    // 3行目を変更し、12行目を削除して、22行目の後に追加する。
    let mut changed = original;
    changed.insert(22, "value22b := 22".to_string());
    changed.remove(11);
    changed[2] = "value03 := 300\t// 日本語のコメント".to_string();
    std::fs::write(&path, format!("{}\n", changed.join("\n"))).expect("change values.txt");
    std::fs::write(temp.join("notes.txt"), "untracked\n").expect("write notes.txt");

    // テストを実行するディレクトリもリポジトリのため、`gle <file>` と同じ起動方法で、
    // 作成したリポジトリを検索ルートにする。
    let mut workspace = Workspace::new();
    workspace.open_launch_file(&path, None, None);
    let mut harness = E2eHarness::open(workspace, 900.0, 520.0);

    let marks = harness.cx.read_entity(&harness.view, |view, _| {
        view.workspace
            .document()
            .line_diffs()
            .clone()
            .into_iter()
            .collect::<Vec<_>>()
    });
    assert_eq!(
        marks,
        [
            (2, DiffLineKind::Modified),
            (10, DiffLineKind::DeletedBelow),
            (21, DiffLineKind::Added),
        ]
    );

    harness.press_key("space", Some(" "), Modifiers::none());
    harness.press_key("g", Some("g"), Modifiers::none());
    // 差分の取得は、選択を続けて動かす場合に備えて遅らせる。
    harness.cx.advance_clock(Duration::from_millis(50));
    harness.settle();

    let git_view = |harness: &E2eHarness| {
        harness.cx.read_entity(&harness.view, |view, _| {
            let state = view.workspace.git_view().expect("git view");
            let entries: Vec<String> = state
                .entries
                .iter()
                .map(|entry| format!("{}{} {}", entry.index, entry.worktree, entry.path.display()))
                .collect();
            let headers: Vec<usize> = state
                .diff
                .and_then(Result::ok)
                .map_or(&[][..], |diff| diff.rows())
                .iter()
                .enumerate()
                .filter(|(_, row)| row.kind == DiffRowKind::HunkHeader)
                .map(|(index, _)| index)
                .collect();
            (state.focus, entries, headers, state.cursor)
        })
    };
    let (focus, entries, headers, _) = git_view(&harness);
    assert_eq!(focus, PaneFocus::GitChanges);
    assert_eq!(entries, [" M values.txt", "?? notes.txt"]);
    assert_eq!(headers, [0, 8, 16]);

    harness.press_key("tab", None, Modifiers::none());
    harness.press_key("]", Some("]"), Modifiers::none());
    harness.press_key("c", Some("c"), Modifiers::none());
    let (focus, _, _, cursor) = git_view(&harness);
    assert_eq!((focus, cursor), (PaneFocus::DiffView, 8));

    let image = harness.capture("11_git_diff_view");
    assert!(harness.has_diff_row_marker(&image, 3, DiffLineKind::DeletedBelow));
    assert!(harness.has_diff_row_marker(&image, 4, DiffLineKind::Added));

    harness.press_key("enter", None, Modifiers::none());
    let closed = harness
        .cx
        .read_entity(&harness.view, |view, _| view.workspace.git_view().is_none());
    assert!(closed);
    // 2番目のハンクは、変更後の9行目から始まる。
    assert_eq!(harness.cursor(), (8, 0));

    let image = harness.capture("12_editor_gutter_diff");
    for (line, kind) in marks {
        assert!(
            harness.has_diff_marker(&image, line, kind),
            "line {line}: {kind:?} is not marked"
        );
    }

    let _ = std::fs::remove_dir_all(&temp);
}

fn e2e_git_branch_in_the_status_bar() {
    let temp = temp_dir("git_branch");
    let (repository, plain) = (temp.join("repository"), temp.join("plain"));
    for directory in [&repository, &plain] {
        std::fs::create_dir_all(directory).expect("create temp directory");
    }
    let git = |args: &[&str]| {
        let output = git_command(&repository)
            .args(args)
            .output()
            .expect("run git");
        assert!(output.status.success(), "git {args:?}");
        String::from_utf8(output.stdout).expect("UTF-8 output")
    };
    git(&["init", "-q"]);
    git(&["symbolic-ref", "HEAD", "refs/heads/main"]);
    std::fs::write(repository.join("a.txt"), "a\n").expect("write a.txt");

    // コミットがなくても、最初のコミットを作るブランチの名前を表示する。起動直後のメッセージを
    // 表示している間は隠す。
    let workspace = Workspace::new_in_directory(&repository);
    let mut harness = E2eHarness::open(workspace, 720.0, 240.0);
    assert_eq!(harness.status_branch(), None);
    harness.press_key("j", Some("j"), Modifiers::none());
    assert_eq!(harness.status_branch().as_deref(), Some("main"));

    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "initial"]);
    git(&[
        "checkout",
        "-q",
        "-b",
        "feature/ステータスバーの長いブランチ名",
    ]);
    assert_eq!(harness.status_branch().as_deref(), Some("main"));
    harness.refocus();
    assert_eq!(
        harness.status_branch().as_deref(),
        Some("feature/ステータスバー…")
    );
    harness.capture("60_status_bar_branch");

    // 640px以上では24表示列まで表示し、狭いと短くする。
    harness.resize(640.0, 240.0);
    assert_eq!(
        harness.status_branch().as_deref(),
        Some("feature/ステータスバー…")
    );
    harness.resize(520.0, 240.0);
    assert_eq!(harness.status_branch().as_deref(), Some("feature/ステー…"));

    // 保存の失敗、入力欄、削除確認を表示する間は、ブランチ名の幅も使う。
    harness.press_key("s", None, Modifiers::command());
    assert_eq!(harness.status(), "No file name");
    assert_eq!(harness.status_branch(), None);
    harness.press_key(":", Some(":"), Modifiers::shift());
    assert_eq!(harness.status_branch(), None);
    harness.press_key("escape", None, Modifiers::none());
    assert!(harness.status_branch().is_some());
    harness.toggle_tree();
    harness.select_in_tree("a.txt");
    harness.press_key("d", Some("d"), Modifiers::none());
    assert_eq!(harness.status_branch(), None);
    harness.press_key("n", Some("n"), Modifiers::none());
    assert!(harness.status_branch().is_some());
    harness.toggle_tree();

    // 360pxでは通常もブランチ名を隠し、保存の失敗、入力欄、削除確認が欠けない。
    harness.resize(360.0, 240.0);
    assert_eq!(harness.status_branch(), None);
    harness.press_key("s", None, Modifiers::command());
    assert_eq!(harness.status(), "No file name");
    harness.capture("60_status_bar_narrow_save_error");
    harness.press_key(":", Some(":"), Modifiers::shift());
    harness.type_text("e a.txt");
    harness.capture("60_status_bar_narrow_command_line");
    let (typed, field) = harness.cx.read_entity(&harness.view, |view, _| {
        let line = view.layout.command_line.as_ref().expect("command line");
        (line.shaped.width(), line.bounds.size.width)
    });
    assert!(typed <= field, "{typed:?} is cut off in {field:?}");
    harness.press_key("escape", None, Modifiers::none());
    harness.toggle_tree();
    harness.select_in_tree("a.txt");
    harness.press_key("d", Some("d"), Modifiers::none());
    harness.capture("60_status_bar_narrow_delete_confirmation");
    assert_eq!(
        harness.status_path().as_deref(),
        Some("Delete a.txt? (y/N)")
    );
    harness.press_key("n", Some("n"), Modifiers::none());
    harness.toggle_tree();
    harness.resize(720.0, 240.0);

    git(&["checkout", "-q", "--detach"]);
    harness.refocus();
    let head = git(&["rev-parse", "HEAD"]);
    assert_eq!(
        harness.status_branch(),
        Some(format!("HEAD@{}", &head[..7]))
    );
    harness.capture("61_status_bar_detached_head");
    drop(harness);

    // Gitの管理外では表示せず、取得の失敗も知らせない。
    let workspace = Workspace::new_in_directory(&plain);
    let mut harness = E2eHarness::open(workspace, 720.0, 240.0);
    assert_eq!(harness.status(), format!("[Directory] {}", plain.display()));
    harness.press_key("j", Some("j"), Modifiers::none());
    assert_eq!(harness.status(), "");
    assert_eq!(harness.status_branch(), None);
    let _ = std::fs::remove_dir_all(&temp);
}

/// `]c` でハンクへ移り、`<Space>hp` の変更前の内容がカーソル位置のポップアップに描かれる。
fn e2e_hunk_preview() {
    let temp = temp_dir("hunk_preview");
    let path = temp.join("values.txt");
    let mut lines: Vec<String> = (1..=30).map(|n| format!("value{n:02} := {n}")).collect();
    lines[4] = "\tvalue05 := 5 // 変更前の日本語コメント".to_string();
    std::fs::write(&path, format!("{}\n", lines.join("\n"))).expect("write values.txt");
    assert!(run_git(&temp, &["init", "-q"]));
    assert!(run_git(&temp, &["add", "-A"]));
    assert!(run_git(&temp, &["commit", "-q", "-m", "initial"]));
    lines[4] = "\tvalue05 := 500".to_string();
    lines.remove(19);
    std::fs::write(&path, format!("{}\n", lines.join("\n"))).expect("change values.txt");

    // テストを実行するディレクトリもリポジトリのため、作成したリポジトリを検索ルートにする。
    let mut workspace = Workspace::new();
    workspace.open_launch_file(&path, None, None);
    let mut harness = E2eHarness::open(workspace, 760.0, 520.0);

    let next_hunk = |harness: &mut E2eHarness| {
        harness.press_key("]", Some("]"), Modifiers::none());
        harness.press_key("c", Some("c"), Modifiers::none());
    };
    let preview = |harness: &mut E2eHarness| {
        harness.press_key("space", Some(" "), Modifiers::none());
        harness.press_key("h", Some("h"), Modifiers::none());
        harness.press_key("p", Some("p"), Modifiers::none());
        let bounds = harness.popup_bounds().expect("a hunk preview");
        let lines = harness.cx.read_entity(&harness.view, |view, _| {
            view.workspace.popup().expect("a popup").lines.clone()
        });
        (bounds, lines)
    };
    const INSET: (f32, f32) = (9.0, 5.0);
    let line_height = harness.line_height();
    let row = |popup: Bounds<Pixels>, row: usize| {
        let top = f32::from(popup.top()) + INSET.1 + line_height * row as f32;
        (
            f32::from(popup.left()) + INSET.0,
            top,
            f32::from(popup.right()) - INSET.0,
            top + line_height,
        )
    };
    let theme = harness.theme();
    let text = theme.color(ThemeColor::Text);
    let panel = theme.color(ThemeColor::PanelBackground);

    next_hunk(&mut harness);
    assert_eq!(harness.cursor(), (4, 1));
    assert_eq!(harness.status(), "Hunk 1/2");

    let (popup, shown) = preview(&mut harness);
    assert_eq!(
        shown,
        [
            "Hunk 1/2 (Modified -1 +1) [saved]",
            "-     value05 := 5 // 変更前の日本語コメント",
        ]
    );
    // タブの後ろのカーソルは、4表示列目にある。
    let (x, y) = harness.cell_in(harness.active_pane(), 4, 4);
    assert!((f32::from(popup.left()) - x).abs() < 0.01);
    assert!((f32::from(popup.top()) - (y + line_height)).abs() < 0.01);
    let image = harness.capture("73_hunk_preview_popup");
    let inside = (
        f32::from(popup.right()) - 12.0,
        f32::from(popup.top()) + 3.0,
    );
    assert!(harness.is_exactly(&image, inside.0, inside.1, panel));
    assert!(harness.region_paints(&image, row(popup, 0), text));
    assert!(harness.region_paints(&image, row(popup, 1), text));

    harness.press_key("escape", None, Modifiers::none());
    assert_eq!(harness.popup_bounds(), None);

    // 削除のみのハンクは、削除した位置の直前の行に停止する。
    next_hunk(&mut harness);
    assert_eq!(harness.cursor(), (18, 0));
    assert_eq!(harness.status(), "Hunk 2/2");
    harness.press_key("a", Some("A"), Modifiers::shift());
    harness.type_text(" // edited");
    harness.press_key("escape", None, Modifiers::none());
    let (popup, shown) = preview(&mut harness);
    assert_eq!(
        shown,
        [
            "Hunk 2/2 (Deleted -1 +0) [saved; unsaved edits]",
            "- value20 := 20",
        ]
    );
    let image = harness.capture("74_hunk_preview_unsaved");
    assert!(harness.region_paints(&image, row(popup, 0), text));
    assert!(harness.region_paints(&image, row(popup, 1), text));

    let _ = std::fs::remove_dir_all(&temp);
}
