use std::path::Path;
use std::time::Duration;

use gledit_core::{
    DiffLineKind, DiffRowKind, PaneFocus, PopupLine, PopupLineKind, ThemeColor, Workspace,
};
use gpui::{AppContext as _, Bounds, Modifiers, Pixels};

use super::harness::{E2eHarness, git_command, run_git, temp_dir};
use crate::config_file;
use crate::contrast::{ROW_SURFACES, status_text};
use crate::popup::row_text_color;
use crate::theme::tokens::{self, TITLEBAR_HEIGHT_PX};

pub(super) const SCENARIOS: &[(&str, fn())] = &[
    (
        "e2e_git_changes_diff_view_and_gutter",
        e2e_git_changes_diff_view_and_gutter,
    ),
    (
        "e2e_git_branch_in_the_status_bar",
        e2e_git_branch_in_the_status_bar,
    ),
    ("e2e_git_staging", e2e_git_staging),
];

pub(super) const HUNK_SCENARIOS: &[(&str, fn())] = &[
    ("e2e_hunk_preview", e2e_hunk_preview),
    ("e2e_popup_semantic_styling", e2e_popup_semantic_styling),
];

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
    // 統合タイトルバー帯の分だけ高くして、追加した行まで本文に収める。
    let mut harness = E2eHarness::open(workspace, 900.0, 520.0 + TITLEBAR_HEIGHT_PX);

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
                .changes
                .iter()
                .map(|change| {
                    let entry = &change.entry;
                    format!("{}{} {}", entry.index, entry.worktree, entry.path.display())
                })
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

/// キーを送り、遅らせて取得する差分の結果まで反映する。
fn press_in_git_view(harness: &mut E2eHarness, key: &str) {
    let (key, ch) = if key == " " {
        ("space", " ")
    } else {
        (key, key)
    };
    harness.press_key(key, Some(ch), Modifiers::none());
    harness.cx.advance_clock(Duration::from_millis(50));
    harness.settle();
}

fn open_git_view(harness: &mut E2eHarness) {
    press_in_git_view(harness, " ");
    press_in_git_view(harness, "g");
}

fn git_stdout(repository: &Path, args: &[&str]) -> String {
    let output = git_command(repository)
        .args(args)
        .output()
        .expect("run git");
    assert!(output.status.success(), "git {args:?}");
    String::from_utf8(output.stdout).expect("utf-8 output")
}

/// 変更一覧の「区分 パス」と、選択している行。
fn listed_changes(harness: &E2eHarness) -> (Vec<String>, String) {
    harness.cx.read_entity(&harness.view, |view, _| {
        let state = view.workspace.git_view().expect("git view");
        let rows: Vec<String> = state
            .changes
            .iter()
            .map(|change| format!("{:?} {}", change.section, change.entry.path.display()))
            .collect();
        let selected = state.selected.map(|index| rows[index].clone());
        (rows, selected.unwrap_or_default())
    })
}

/// 表示している差分の、追加した行と削除した行。
fn changed_lines(harness: &E2eHarness) -> (Vec<String>, Vec<String>) {
    harness.cx.read_entity(&harness.view, |view, _| {
        let state = view.workspace.git_view().expect("git view");
        let diff = state.diff.expect("loaded diff").expect("diff");
        let lines = |kind| {
            diff.rows()
                .iter()
                .filter(|row| row.kind == kind)
                .map(|row| row.text.clone())
                .collect()
        };
        (lines(DiffRowKind::Added), lines(DiffRowKind::Removed))
    })
}

/// 確認の理由（部分ステージ、未保存）。確認していなければ `None`。
fn confirmation(harness: &E2eHarness) -> Option<(bool, bool)> {
    harness.cx.read_entity(&harness.view, |view, _| {
        let state = view.workspace.git_view().expect("git view");
        state
            .confirmation
            .map(|confirmation| (confirmation.partial, confirmation.unsaved))
    })
}

/// 確認の帯の上端に、警告の色の線があるか。`lines` は帯の文字の行数。
fn has_confirmation_band(harness: &E2eHarness, image: &(u32, u32, Vec<u8>), lines: usize) -> bool {
    let bounds = harness.cx.read_entity(&harness.view, |view, _| {
        view.layout.last_viewport_bounds.expect("painted git view")
    });
    let height = harness.line_height() * lines as f32 + tokens::SPACE_SM_PX * 2.0;
    harness.is_painted(
        image,
        f32::from(bounds.left() + bounds.size.width / 2.0),
        f32::from(bounds.bottom()) - height + 1.0,
        harness.theme().color(ThemeColor::StatusConflict),
    )
}

fn e2e_git_staging() {
    let temp = temp_dir("git_staging");
    let write = |name: &str, contents: &str| {
        std::fs::write(temp.join(name), contents).expect("write file");
    };
    let app = |value: u32| format!("fn main() {{\n    let value = {value};\n}}\n");
    write("app.rs", &app(1));
    write("gone.txt", "bye\n");
    assert!(run_git(&temp, &["init", "-q"]));
    assert!(run_git(&temp, &["add", "-A"]));
    assert!(run_git(&temp, &["commit", "-q", "-m", "initial"]));
    // `app.rs` は部分ステージにする。
    write("app.rs", &app(2));
    assert!(run_git(&temp, &["add", "app.rs"]));
    write("app.rs", &app(3));
    write("added.rs", "// added\n");
    assert!(run_git(&temp, &["add", "added.rs"]));
    std::fs::remove_file(temp.join("gone.txt")).expect("remove gone.txt");
    write("notes.txt", "untracked\n");
    let staged_app = || git_stdout(&temp, &["show", ":app.rs"]);

    let mut workspace = Workspace::new();
    workspace.open_launch_file(&temp.join("app.rs"), None, None);
    let mut harness = E2eHarness::open(workspace, 900.0, 420.0);
    open_git_view(&mut harness);

    let (rows, selected) = listed_changes(&harness);
    assert_eq!(
        rows,
        [
            "Unstaged app.rs",
            "Unstaged gone.txt",
            "Unstaged notes.txt",
            "Staged added.rs",
            "Staged app.rs",
        ]
    );
    assert_eq!(selected, "Unstaged app.rs");
    // 未ステージの差分は、インデックスと作業ツリーを比べる。
    assert_eq!(
        changed_lines(&harness),
        (
            vec!["    let value = 3;".to_string()],
            vec!["    let value = 2;".to_string()]
        )
    );
    let image = harness.capture("85_git_staging_sections");
    let heading = harness.cx.read_entity(&harness.view, |view, _| {
        let bounds = view.layout.last_viewport_bounds.expect("painted git view");
        let theme = &view.theme;
        let color = status_text(
            theme,
            &view.workspace.config().theme,
            ThemeColor::GutterForeground,
            theme.color(ThemeColor::GutterForeground),
            ROW_SURFACES,
        );
        (f32::from(bounds.left()), f32::from(bounds.top()), color)
    });
    let (left, top, color) = heading;
    let line_height = harness.line_height();
    // 一覧の1行目と5行目が、区分の見出しになる。
    for row in [0.0, 4.0] {
        let y = top + TITLEBAR_HEIGHT_PX + line_height * row;
        let area = (left + 8.0, y, left + 100.0, y + line_height);
        assert!(harness.region_paints(&image, area, color), "row {row}");
    }

    press_in_git_view(&mut harness, "s");
    assert_eq!(confirmation(&harness), Some((true, false)));
    let image = harness.capture("85_git_staging_confirmation");
    assert!(has_confirmation_band(&harness, &image, 2));
    press_in_git_view(&mut harness, "n");
    assert_eq!(confirmation(&harness), None);
    assert_eq!(staged_app(), app(2));

    press_in_git_view(&mut harness, "s");
    press_in_git_view(&mut harness, "y");
    assert_eq!(staged_app(), app(3));
    assert_eq!(harness.status(), "Staged app.rs");
    assert_eq!(listed_changes(&harness).1, "Staged app.rs");
    // ステージ済みの差分は、`HEAD` とインデックスを比べる。
    assert_eq!(
        changed_lines(&harness),
        (
            vec!["    let value = 3;".to_string()],
            vec!["    let value = 1;".to_string()]
        )
    );
    let image = harness.capture("85_git_staging_staged");
    assert!(!has_confirmation_band(&harness, &image, 2));

    press_in_git_view(&mut harness, "u");
    assert_eq!(staged_app(), app(1));
    assert_eq!(harness.status(), "Unstaged app.rs");
    assert_eq!(listed_changes(&harness).1, "Unstaged app.rs");

    press_in_git_view(&mut harness, "j");
    press_in_git_view(&mut harness, "s");
    let status = || git_stdout(&temp, &["status", "--porcelain", "--", "gone.txt"]);
    assert_eq!(status(), "D  gone.txt\n");
    assert_eq!(listed_changes(&harness).1, "Staged gone.txt");
    press_in_git_view(&mut harness, "u");
    assert_eq!(status(), " D gone.txt\n");

    // Latteの幅が狭いウィンドウで、部分ステージと未保存の両方の理由を示す。
    assert!(run_git(&temp, &["add", "app.rs"]));
    write("app.rs", &app(4));
    let config = temp.join(".git").join("gle-config.toml");
    std::fs::write(&config, "[theme]\npreset = \"catppuccin-latte\"\n")
        .expect("write the config file");
    let mut workspace = Workspace::new();
    config_file::load_at_startup(&mut workspace, Some(config));
    workspace.open_launch_file(&temp.join("app.rs"), None, None);
    let mut harness = E2eHarness::open(workspace, 420.0, 300.0);
    harness.press_key("x", Some("x"), Modifiers::none());
    open_git_view(&mut harness);
    press_in_git_view(&mut harness, "s");
    assert_eq!(confirmation(&harness), Some((true, true)));
    let image = harness.capture("85_git_staging_narrow_latte");
    assert!(has_confirmation_band(&harness, &image, 3));
    press_in_git_view(&mut harness, "y");
    // ステージするのは、保存してある内容。
    assert_eq!(staged_app(), app(4));

    let unborn = temp_dir("git_staging_unborn");
    std::fs::write(unborn.join("first.txt"), "first\n").expect("write first.txt");
    assert!(run_git(&unborn, &["init", "-q"]));
    let mut workspace = Workspace::new();
    workspace.open_launch_file(&unborn.join("first.txt"), None, None);
    let mut harness = E2eHarness::open(workspace, 900.0, 420.0);
    open_git_view(&mut harness);
    let status = || git_stdout(&unborn, &["status", "--porcelain"]);

    press_in_git_view(&mut harness, "s");
    assert_eq!(status(), "A  first.txt\n");
    assert_eq!(listed_changes(&harness).0, ["Staged first.txt"]);
    assert_eq!(
        changed_lines(&harness),
        (vec!["first".to_string()], Vec::new())
    );
    harness.capture("85_git_staging_unborn");

    press_in_git_view(&mut harness, "u");
    assert_eq!(status(), "?? first.txt\n");
    assert!(unborn.join("first.txt").exists());

    let _ = std::fs::remove_dir_all(&temp);
    let _ = std::fs::remove_dir_all(&unborn);
}

/// ポップアップの枠と余白の分だけ、内側から内容が始まる。
const POPUP_INSET: (f32, f32) = (9.0, 5.0);

fn next_hunk(harness: &mut E2eHarness) {
    harness.press_key("]", Some("]"), Modifiers::none());
    harness.press_key("c", Some("c"), Modifiers::none());
}

/// `<Space>hp` を押し、描画したポップアップの範囲と行を返す。
fn preview_hunk(harness: &mut E2eHarness) -> (Bounds<Pixels>, Vec<PopupLine>) {
    harness.press_key("space", Some(" "), Modifiers::none());
    harness.press_key("h", Some("h"), Modifiers::none());
    harness.press_key("p", Some("p"), Modifiers::none());
    let bounds = harness.popup_bounds().expect("a hunk preview");
    let lines = harness.cx.read_entity(&harness.view, |view, _| {
        view.workspace.popup().expect("a popup").lines.clone()
    });
    (bounds, lines)
}

fn described(lines: &[PopupLine]) -> Vec<(PopupLineKind, &str, Option<&str>)> {
    lines
        .iter()
        .map(|line| (line.kind, line.text.as_str(), line.warning))
        .collect()
}

/// ポップアップの `row` 行目の内容を描く領域。
fn popup_row(harness: &E2eHarness, popup: Bounds<Pixels>, row: usize) -> (f32, f32, f32, f32) {
    let line_height = harness.line_height();
    let top = f32::from(popup.top()) + POPUP_INSET.1 + line_height * row as f32;
    (
        f32::from(popup.left()) + POPUP_INSET.0,
        top,
        f32::from(popup.right()) - POPUP_INSET.0,
        top + line_height,
    )
}

/// 撮影した画像の `row` 行目の帯が種別の色で塗られ、その種別の文字色の画素があるか。
fn assert_popup_row(
    harness: &E2eHarness,
    image: &(u32, u32, Vec<u8>),
    popup: Bounds<Pixels>,
    row: usize,
    kind: PopupLineKind,
) {
    let theme = harness.theme();
    let background = theme.color(ThemeColor::PopupBackground);
    let band = match kind {
        PopupLineKind::Header => theme.color(ThemeColor::PopupHeaderBackground),
        PopupLineKind::Removed => background.blend(theme.color(ThemeColor::DiffRemovedRow)),
        PopupLineKind::Note | PopupLineKind::Body | PopupLineKind::Omission => background,
    };
    let text = row_text_color(&theme, kind);
    let area = popup_row(harness, popup, row);
    // 右の余白には文字がない。
    let (x, y) = (f32::from(popup.right()) - 4.0, (area.1 + area.3) / 2.0);
    assert!(
        harness.is_exactly(image, x, y, band),
        "row {row} ({kind:?}): {:?} is not {band:?}",
        harness.pixel(image, x, y)
    );
    assert!(
        harness.region_paints(image, area, text),
        "row {row} ({kind:?}) has no text"
    );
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

    let line_height = harness.line_height();
    let theme = harness.theme();
    let header = theme.color(ThemeColor::PopupHeaderBackground);
    let conflict = theme.color(ThemeColor::StatusConflict);

    next_hunk(&mut harness);
    assert_eq!(harness.cursor(), (4, 1));
    assert_eq!(harness.status(), "Hunk 1/2");

    let (popup, shown) = preview_hunk(&mut harness);
    assert_eq!(
        described(&shown),
        [
            (
                PopupLineKind::Header,
                "Hunk 1/2 (Modified -1 +1) [saved]",
                None
            ),
            (
                PopupLineKind::Removed,
                "-     value05 := 5 // 変更前の日本語コメント",
                None
            ),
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
    assert!(harness.is_exactly(&image, inside.0, inside.1, header));
    assert_popup_row(&harness, &image, popup, 0, PopupLineKind::Header);
    assert_popup_row(&harness, &image, popup, 1, PopupLineKind::Removed);
    assert!(!harness.region_paints(&image, popup_row(&harness, popup, 0), conflict));

    harness.press_key("escape", None, Modifiers::none());
    assert_eq!(harness.popup_bounds(), None);

    // 削除のみのハンクは、削除した位置の直前の行に停止する。
    next_hunk(&mut harness);
    assert_eq!(harness.cursor(), (18, 0));
    assert_eq!(harness.status(), "Hunk 2/2");
    harness.press_key("a", Some("A"), Modifiers::shift());
    harness.type_text(" // edited");
    harness.press_key("escape", None, Modifiers::none());
    let (popup, shown) = preview_hunk(&mut harness);
    assert_eq!(
        described(&shown),
        [
            (
                PopupLineKind::Header,
                "Hunk 2/2 (Deleted -1 +0)",
                Some("saved; unsaved edits")
            ),
            (PopupLineKind::Removed, "- value20 := 20", None),
        ]
    );
    let image = harness.capture("74_hunk_preview_unsaved");
    assert_popup_row(&harness, &image, popup, 0, PopupLineKind::Header);
    assert_popup_row(&harness, &image, popup, 1, PopupLineKind::Removed);
    assert!(harness.region_paints(&image, popup_row(&harness, popup, 0), conflict));

    let _ = std::fs::remove_dir_all(&temp);
}

/// ハンクの区切り、未保存の注意書き、折り返した削除行の色が、Mocha、Latte、狭いウィンドウで
/// 保たれる。大きな文字でも、注意書きはポップアップの幅に収まる。
fn e2e_popup_semantic_styling() {
    use PopupLineKind::{Header, Removed};

    let temp = temp_dir("popup_styling");
    let path = temp.join("values.txt");
    let mut lines: Vec<String> = (1..=10).map(|n| format!("value{n:02} := {n}")).collect();
    // 72列で3行になる長さ。
    lines[2] = format!(
        "summary := \"{}\"",
        "変更前の長い説明と legacy value ".repeat(5)
    );
    std::fs::write(&path, format!("{}\n", lines.join("\n"))).expect("write values.txt");
    assert!(run_git(&temp, &["init", "-q"]));
    assert!(run_git(&temp, &["add", "-A"]));
    assert!(run_git(&temp, &["commit", "-q", "-m", "initial"]));
    lines[2] = "summary := \"短い説明\"".to_string();
    lines.remove(6);
    std::fs::write(&path, format!("{}\n", lines.join("\n"))).expect("change values.txt");
    let config = temp.join("config.toml");
    std::fs::write(&config, "").expect("write the config file");

    let mut workspace = Workspace::new();
    workspace.open_launch_file(&path, None, None);
    config_file::load_at_startup(&mut workspace, Some(config.clone()));
    let mut harness = E2eHarness::open(workspace, 760.0, 520.0);

    // 4行目から末尾を削除すると、後ろのハンクが先のハンクと同じ停止行に並ぶ。
    harness.press_key("4", Some("4"), Modifiers::none());
    harness.press_key("g", Some("G"), Modifiers::shift());
    harness.press_key("d", Some("d"), Modifiers::none());
    harness.press_key("g", Some("G"), Modifiers::shift());
    assert_eq!(harness.cursor(), (2, 0));

    let conflict_in_headers =
        |harness: &E2eHarness, image: &(u32, u32, Vec<u8>), popup, rows: &[usize]| {
            let conflict = harness.theme().color(ThemeColor::StatusConflict);
            rows.iter()
                .all(|&row| harness.region_paints(image, popup_row(harness, popup, row), conflict))
        };
    let kinds = [Header, Removed, Removed, Removed, Header, Removed];
    for (name, config_content) in [
        ("78_popup_semantic_styling", ""),
        (
            "78_popup_semantic_styling_latte",
            "[theme]\npreset = \"catppuccin-latte\"\n",
        ),
    ] {
        std::fs::write(&config, config_content).expect("write the config file");
        harness.command("reload-config");

        let (popup, shown) = preview_hunk(&mut harness);

        let shown_kinds: Vec<_> = shown.iter().map(|line| line.kind).collect();
        assert_eq!(shown_kinds, kinds, "{name}: {shown:?}");
        let image = harness.capture(name);
        for (row, kind) in kinds.into_iter().enumerate() {
            assert_popup_row(&harness, &image, popup, row, kind);
        }
        assert!(
            conflict_in_headers(&harness, &image, popup, &[0, 4]),
            "{name}"
        );
    }

    // 狭いウィンドウでは、注意書きを次の行に分け、削除行を折り返し直す。
    std::fs::write(&config, "").expect("write the config file");
    harness.command("reload-config");
    harness.resize(380.0, 520.0);
    let (popup, _) = preview_hunk(&mut harness);
    let rows = [
        Header, Header, Removed, Removed, Removed, Removed, Removed, Header, Header, Removed,
    ];
    let height = harness.line_height() * rows.len() as f32 + POPUP_INSET.1 * 2.0;
    assert!(
        (f32::from(popup.size.height) - height).abs() < 0.01,
        "{popup:?}"
    );
    let image = harness.capture("78_popup_semantic_styling_narrow");
    for (row, kind) in rows.into_iter().enumerate() {
        // 注意書きだけの行には、見出しの文字がない。
        if kind == Removed || row == 0 || row == 7 {
            assert_popup_row(&harness, &image, popup, row, kind);
        }
    }
    assert!(conflict_in_headers(&harness, &image, popup, &[1, 8]));

    // 大きな文字では、注意書きだけの行にも元の長さが収まらない。
    std::fs::write(&config, "[editor]\nfont_size = 40\n").expect("write the config file");
    harness.command("reload-config");
    let (popup, _) = preview_hunk(&mut harness);
    let image = harness.capture("78_popup_semantic_styling_large_font");
    assert!(f32::from(popup.right()) <= 380.0 - 8.0, "{popup:?}");
    // 見出しは2行に折り返り、3行目が注意書きになる。バッジは右の余白まで伸びない。
    assert!(conflict_in_headers(&harness, &image, popup, &[2]));
    let badge_row = popup_row(&harness, popup, 2);
    let (x, y) = (
        f32::from(popup.right()) - 4.0,
        (badge_row.1 + badge_row.3) / 2.0,
    );
    let header = harness.theme().color(ThemeColor::PopupHeaderBackground);
    assert!(
        harness.is_exactly(&image, x, y, header),
        "the badge reaches the edge: {:?}",
        harness.pixel(&image, x, y)
    );

    let _ = std::fs::remove_dir_all(&temp);
}
