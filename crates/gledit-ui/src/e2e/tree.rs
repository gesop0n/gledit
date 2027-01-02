use std::time::Duration;

use gledit_core::{
    FILE_TREE_ICON_SIZE, FILE_TREE_INDENT, FILE_TREE_MARKER_COLUMNS, FILE_TREE_PADDING, ThemeColor,
    Workspace,
};
use gpui::{AppContext as _, Modifiers, point, px, rgba};

use super::harness::{E2eHarness, committed_repository, file_tree_project, run_git, temp_dir};
use crate::config_file;
use crate::theme::tokens::TITLEBAR_HEIGHT_PX;

pub(super) const SCENARIOS: &[(&str, fn())] = &[
    (
        "e2e_file_tree_beside_split_panes",
        e2e_file_tree_beside_split_panes,
    ),
    (
        "e2e_file_tree_deep_folders_and_file_operations",
        e2e_file_tree_deep_folders_and_file_operations,
    ),
    ("e2e_file_tree_git_status", e2e_file_tree_git_status),
    ("e2e_file_tree_focus_refresh", e2e_file_tree_focus_refresh),
    (
        "e2e_sidebar_icons_guides_and_git_view",
        e2e_sidebar_icons_guides_and_git_view,
    ),
    (
        "e2e_sidebar_motion_keeps_popups",
        e2e_sidebar_motion_keeps_popups,
    ),
    (
        "e2e_file_tree_ignored_entries_and_dot_key",
        e2e_file_tree_ignored_entries_and_dot_key,
    ),
    (
        "e2e_file_tree_exclusion_note_in_a_narrow_window",
        e2e_file_tree_exclusion_note_in_a_narrow_window,
    ),
];

fn e2e_file_tree_beside_split_panes() {
    let temp = file_tree_project(
        "tree_split",
        &[
            "crates/gledit-core/src/effect.rs",
            "crates/gledit-core/src/lib.rs",
            "docs/adr/0026.md",
            "docs/adr/README.md",
            "docs/index.md",
            "README.md",
        ],
    );
    let mut harness = E2eHarness::open(Workspace::new_in_directory(&temp), 900.0, 520.0);
    assert_eq!(harness.tree_bounds(), None);

    harness.toggle_tree();
    assert_eq!(harness.tree_rows(), ["crates", "docs", "README.md"]);
    let tree = harness.tree_bounds().expect("painted file tree");
    assert_eq!(
        (f32::from(tree.left()), f32::from(tree.size.width)),
        (0.0, 240.0)
    );
    let [(_, pane, _)] = harness.panes()[..] else {
        panic!("{:?}", harness.panes());
    };
    assert_eq!(f32::from(pane.left()), 240.0);

    // 単一の子だけが続くディレクトリは、1行に連結する。
    harness.press_key("enter", None, Modifiers::none());
    assert_eq!(
        harness.tree_rows(),
        [
            "crates/gledit-core/src",
            "effect.rs",
            "lib.rs",
            "docs",
            "README.md"
        ]
    );
    let image = harness.capture("40_file_tree_compact_folders");
    let theme = harness.theme();
    let (x, y) = harness.selected_tree_row();
    assert!(harness.is_exactly(&image, x, y, theme.color(ThemeColor::SelectedRow)));

    harness.select_in_tree("crates/gledit-core/src/effect.rs");
    harness.press_key("enter", None, Modifiers::none());
    assert!(
        harness
            .text()
            .starts_with("// crates/gledit-core/src/effect.rs")
    );
    harness.toggle_tree();
    harness.select_in_tree("crates/gledit-core/src/lib.rs");
    harness.press_key("v", Some("v"), Modifiers::none());
    assert!(
        harness
            .text()
            .starts_with("// crates/gledit-core/src/lib.rs")
    );

    let [(left, left_bounds, _), (_, right_bounds, _)] = harness.panes()[..] else {
        panic!("{:?}", harness.panes());
    };
    assert_eq!(harness.active_pane(), left);
    assert_eq!(f32::from(left_bounds.left()), 240.0);
    assert_eq!(f32::from(right_bounds.right()), 900.0);
    let image = harness.capture("41_file_tree_beside_split_panes");
    // 本文にフォーカスがある間は、サイドバーの選択行を透過する非アクティブの色にする。
    let (x, y) = harness.selected_tree_row();
    assert_ne!(harness.pixel(&image, x, y), harness.pixel(&image, x, 480.0));
    assert!(!harness.is_exactly(&image, x, y, theme.color(ThemeColor::SelectedRow)));

    // ホイールは、サイドバーの分だけ右にあるペインを動かす。サイドバーがなければ、
    // 区切り線のすぐ左の位置は右のペインに入る。
    let right = harness.panes()[1].0;
    let line_height = harness.line_height();
    let beside_divider = point(left_bounds.right() - px(20.0), px(300.0));
    let scrolled =
        |harness: &E2eHarness| (harness.pane_scroll(left).0, harness.pane_scroll(right).0);
    harness.scroll_at(beside_divider, 0.0, -line_height);
    assert_eq!(scrolled(&harness), (1, 0));
    harness.scroll_at(beside_divider, 0.0, line_height);
    harness.scroll_at(point(px(100.0), px(300.0)), 0.0, -line_height);
    assert_eq!(scrolled(&harness), (0, 0));

    // IMEの候補ウィンドウは、サイドバーの分だけ右にある本文のカーソルに出す。
    harness.press_key("a", Some("A"), Modifiers::shift());
    harness.compose("にほんご");
    let candidate = harness.candidate_bounds();
    let (line, column) = harness.cursor();
    let (x, y) = harness.cell_in(left, line, column);
    assert_eq!(
        (f32::from(candidate.left()), f32::from(candidate.top())),
        (x, y)
    );
    assert!(x > 240.0, "{x}");
    harness.capture("42_file_tree_ime_candidates");
    harness.cancel_composition();
    harness.press_key("escape", None, Modifiers::none());

    // 左端のペインからさらに左へ移ると、サイドバーへ移る。
    harness.window_command("h");
    let focused = harness.cx.read_entity(&harness.view, |view, _| {
        view.workspace.file_tree().is_some_and(|tree| tree.focused)
    });
    assert!(focused);
    // サイドバーを広げると、ペインが右へ寄る。
    harness.press_key(".", Some(">"), Modifiers::shift());
    harness.press_key(".", Some(">"), Modifiers::shift());
    assert_eq!(f32::from(harness.panes()[0].1.left()), 288.0);
    harness.capture("43_file_tree_wider");

    // ウィンドウを狭めると、幅はウィンドウの半分に収まる。
    harness.resize(480.0, 520.0);
    assert_eq!(f32::from(harness.panes()[0].1.left()), 240.0);
    harness.resize(900.0, 520.0);

    // Gitビューは全画面で表示し、閉じるとサイドバーが戻る。
    harness.press_key("space", Some(" "), Modifiers::none());
    harness.press_key("g", Some("g"), Modifiers::none());
    assert_eq!(harness.tree_bounds(), None);
    harness.press_key("q", Some("q"), Modifiers::none());
    assert_eq!(f32::from(harness.panes()[0].1.left()), 288.0);

    harness.toggle_tree();
    harness.press_key("q", Some("q"), Modifiers::none());
    assert_eq!(harness.tree_bounds(), None);
    assert_eq!(f32::from(harness.panes()[0].1.left()), 0.0);

    let _ = std::fs::remove_dir_all(&temp);
}

fn e2e_file_tree_deep_folders_and_file_operations() {
    let long = "a_very_long_module_name_that_does_not_fit_in_the_sidebar.rs";
    let deep = format!("app/src/features/editor/panes/{long}");
    let mut files = vec![
        deep.clone(),
        "app/src/features/editor/mod.rs".to_string(),
        "app/src/main.rs".to_string(),
        "app/build.rs".to_string(),
    ];
    files.extend((0..30).map(|index| format!("item_{index:02}.txt")));
    let files: Vec<&str> = files.iter().map(String::as_str).collect();
    let temp = file_tree_project("tree_deep", &files);
    let mut harness = E2eHarness::open(Workspace::new_in_directory(&temp), 900.0, 420.0);
    harness.toggle_tree();
    // `features` は展開すると、子の `editor` と1行に連結する。
    for path in [
        "app/",
        "app/src/",
        "app/src/features/",
        "app/src/features/editor/panes/",
    ] {
        harness.select_in_tree(path);
        harness.press_key("enter", None, Modifiers::none());
    }
    harness.select_in_tree(&deep);
    harness.capture("44_file_tree_deep_folders");

    // 横のホイールと `zl` で、フォーカスや選択を変えずに名前の続きを表示する。
    let scroll_left = |harness: &E2eHarness| {
        harness.cx.read_entity(&harness.view, |view, _| {
            view.workspace.file_tree().expect("file tree").scroll_left
        })
    };
    let inside = point(px(100.0), px(200.0));
    let pane_scroll = harness.pane_scroll(harness.active_pane());
    harness.scroll_at(inside, -400.0, 0.0);
    assert!(scroll_left(&harness) > 0.0);
    assert_eq!(harness.tree_selected_path(), deep);
    let image = harness.capture("45_file_tree_horizontal_scroll");
    // 横へスクロールした名前は、本文の側にはみ出さない。
    let tree = harness.tree_bounds().expect("painted file tree");
    let theme = harness.theme();
    let right = f32::from(tree.right());
    assert!(!harness.region_paints(
        &image,
        (
            right + 1.0,
            4.0,
            right + 7.0,
            f32::from(tree.bottom()) - 4.0
        ),
        theme.color(ThemeColor::Text)
    ));
    harness.scroll_at(inside, 400.0, 0.0);
    assert_eq!(scroll_left(&harness), 0.0);
    harness.press_key("z", Some("z"), Modifiers::none());
    harness.press_key("l", Some("l"), Modifiers::none());
    assert_eq!(scroll_left(&harness), harness.metrics().3);
    harness.press_key("z", Some("z"), Modifiers::none());
    harness.press_key("h", Some("h"), Modifiers::none());

    // 縦のホイールは、選択を変えずに一覧を動かす。
    let scroll_top = |harness: &E2eHarness| {
        harness.cx.read_entity(&harness.view, |view, _| {
            view.workspace.file_tree().expect("file tree").scroll_top
        })
    };
    let top = scroll_top(&harness);
    let line_height = harness.line_height();
    harness.scroll_at(inside, 0.0, -line_height * 3.0);
    assert_eq!(scroll_top(&harness), top + 3);
    assert_eq!(harness.tree_selected_path(), deep);
    assert_eq!(harness.pane_scroll(harness.active_pane()), pane_scroll);
    // キーでの移動は、選択中の行まで戻る。
    harness.press_key("g", Some("G"), Modifiers::shift());
    assert_eq!(harness.tree_selected_path(), "item_29.txt");
    let image = harness.capture("46_file_tree_scrolled_to_the_bottom");
    let (x, y) = harness.selected_tree_row();
    assert!(harness.is_exactly(&image, x, y, theme.color(ThemeColor::SelectedRow)));

    // 一時ルートにすると、深いディレクトリを左端から表示する。
    harness.select_in_tree("app/src/features/editor/");
    harness.press_key("]", Some("]"), Modifiers::none());
    assert_eq!(harness.tree_rows(), ["panes", long, "mod.rs"]);
    harness.capture("47_file_tree_temporary_root");

    // 作成、リネーム、削除は非同期に実行され、一覧と画面に反映される。
    harness.press_key("a", Some("a"), Modifiers::none());
    harness.type_text("notes.txt");
    let image = harness.capture("48_file_tree_new_entry_input");
    assert!(!harness.is_exactly(&image, 100.0, 420.0 - 13.0, theme.color(ThemeColor::Text)));
    harness.press_key("enter", None, Modifiers::none());
    let editor = temp.join("app/src/features/editor");
    // 選択はディレクトリ `panes` にあるため、その中に作る。
    assert!(editor.join("panes/notes.txt").is_file());
    assert_eq!(
        harness.tree_selected_path(),
        "app/src/features/editor/panes/notes.txt"
    );

    harness.press_key("r", Some("R"), Modifiers::shift());
    for _ in 0..3 {
        harness.press_key("backspace", None, Modifiers::none());
    }
    harness.type_text("md");
    harness.capture("49_file_tree_rename_input");
    harness.press_key("enter", None, Modifiers::none());
    assert!(editor.join("panes/notes.md").is_file());
    assert!(!editor.join("panes/notes.txt").exists());
    assert_eq!(
        harness.tree_selected_path(),
        "app/src/features/editor/panes/notes.md"
    );

    harness.press_key("d", Some("d"), Modifiers::none());
    harness.capture("50_file_tree_delete_confirmation");
    harness.press_key("y", Some("y"), Modifiers::none());
    assert!(!editor.join("panes/notes.md").exists());
    assert_eq!(harness.tree_rows(), ["panes", long, "mod.rs"]);
    harness.capture("51_file_tree_after_delete");

    // 狭いウィンドウでは、ファイル名と `(y/N)` が残るようにパスの左側を省略する。
    harness.resize(360.0, 420.0);
    harness.select_in_tree(&deep);
    harness.capture("52_file_tree_narrow_path");
    let path = harness.status_path().expect("a fitted path");
    assert!(path.starts_with('…') && path.ends_with(".rs"), "{path}");
    harness.press_key("d", Some("d"), Modifiers::none());
    harness.capture("53_file_tree_narrow_delete_confirmation");
    let prompt = harness.status_path().expect("a fitted path");
    assert!(
        prompt.starts_with("Delete …") && prompt.ends_with(".rs? (y/N)"),
        "{prompt}"
    );
    harness.press_key("n", Some("n"), Modifiers::none());
    assert!(temp.join(&deep).is_file());

    // 入力欄より長い名前でも、変換中の文字と候補ウィンドウをウィンドウ内に出す。
    harness.press_key("r", Some("R"), Modifiers::shift());
    harness.compose("にほんご");
    let candidate = harness.candidate_bounds();
    harness.capture("54_file_tree_narrow_rename_input");
    let field = harness.command_line_bounds();
    assert!(field.right() <= px(360.0), "{field:?}");
    assert!(
        candidate.left() >= field.left() && candidate.right() <= field.right(),
        "{candidate:?} outside {field:?}"
    );
    harness.cancel_composition();
    harness.press_key("escape", None, Modifiers::none());

    let _ = std::fs::remove_dir_all(&temp);
}

fn e2e_file_tree_git_status() {
    let long = "z_a_very_long_file_name_that_does_not_fit_in_the_sidebar.rs";
    let temp = committed_repository(
        "tree_git",
        &[
            "docs/a.md",
            "src/core/gone.rs",
            "src/core/lib.rs",
            "clean.txt",
            "conflict.txt",
            "modified.txt",
            "removed.txt",
            long,
        ],
    );
    let write = |name: &str, content: &str| {
        let path = temp.join(name);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("create directory");
        std::fs::write(path, content).expect("write file");
    };
    assert!(run_git(&temp, &["checkout", "-q", "-b", "other"]));
    write("conflict.txt", "theirs\n");
    assert!(run_git(&temp, &["commit", "-q", "-am", "theirs"]));
    assert!(run_git(&temp, &["checkout", "-q", "main"]));
    write("conflict.txt", "ours\n");
    assert!(run_git(&temp, &["commit", "-q", "-am", "ours"]));
    assert!(!run_git(&temp, &["merge", "-q", "other"]));

    write("modified.txt", "changed\n");
    write(long, "changed\n");
    write("added.txt", "added\n");
    assert!(run_git(&temp, &["add", "added.txt"]));
    assert!(run_git(&temp, &["rm", "-q", "--cached", "removed.txt"]));
    write("notes/new.md", "new\n");
    write("untracked.txt", "untracked\n");
    std::fs::remove_file(temp.join("src/core/gone.rs")).expect("delete gone.rs");

    let mut harness = E2eHarness::open(Workspace::new_in_directory(&temp), 900.0, 520.0);
    harness.toggle_tree();
    let long_label = format!("{long} M");
    assert_eq!(
        harness.tree_labels(),
        [
            "docs",
            "notes ?",
            "src M",
            "added.txt A",
            "clean.txt",
            "conflict.txt U",
            "modified.txt M",
            "removed.txt D",
            "untracked.txt ?",
            long_label.as_str(),
        ]
    );
    let image = harness.capture("67_file_tree_git_status");
    let theme = harness.theme();
    for (label, color) in [
        ("notes ?", ThemeColor::DiffAdded),
        ("src M", ThemeColor::DiffModified),
        ("added.txt A", ThemeColor::DiffAdded),
        ("conflict.txt U", ThemeColor::DiagnosticError),
        ("modified.txt M", ThemeColor::DiffModified),
        ("removed.txt D", ThemeColor::DiffDeleted),
        ("untracked.txt ?", ThemeColor::DiffAdded),
        ("clean.txt", ThemeColor::Text),
    ] {
        assert!(
            harness.region_paints(&image, harness.tree_row_area(label), theme.color(color)),
            "{label} is not painted with {color:?}"
        );
    }
    let clean = harness.tree_row_area("clean.txt");
    for color in [
        ThemeColor::DiffAdded,
        ThemeColor::DiffModified,
        ThemeColor::DiffDeleted,
    ] {
        assert!(!harness.region_paints(&image, clean, theme.color(color)));
    }

    // 展開して連結した行にも、削除したファイルの分の印が付く。
    harness.select_in_tree("src/");
    harness.press_key("enter", None, Modifiers::none());
    assert_eq!(harness.tree_labels()[2..4], ["src/core M", "lib.rs"]);

    // 右端まで横へスクロールすると、長い名前の末尾の印が見える。
    harness.scroll_at(point(px(100.0), px(200.0)), -2000.0, 0.0);
    let image = harness.capture("67_file_tree_git_status_scrolled");
    let (_, top, right, bottom) = harness.tree_row_area(&long_label);
    let cell = harness.metrics().3;
    let mark_left = right - gledit_core::FILE_TREE_PADDING - cell;
    assert!(harness.region_paints(
        &image,
        (mark_left, top, right, bottom),
        theme.color(ThemeColor::DiffModified)
    ));

    let _ = std::fs::remove_dir_all(&temp);
}

fn e2e_file_tree_focus_refresh() {
    let temp = committed_repository("tree_refresh", &["docs/a.md", "docs/b.md", "z.txt"]);
    let mut harness = E2eHarness::open(Workspace::new_in_directory(&temp), 900.0, 420.0);
    harness.toggle_tree();
    harness.press_key("enter", None, Modifiers::none());
    harness.select_in_tree("docs/b.md");
    assert_eq!(harness.tree_labels(), ["docs", "a.md", "b.md", "z.txt"]);

    // 別のアプリが変更した後にウィンドウへ戻ると、`r` を押さなくても一覧と印が変わる。
    std::fs::write(temp.join("docs/a.md"), "changed\n").expect("change a.md");
    std::fs::write(temp.join("docs/added.md"), "added\n").expect("write added.md");
    std::fs::remove_file(temp.join("z.txt")).expect("delete z.txt");
    assert_eq!(harness.tree_labels(), ["docs", "a.md", "b.md", "z.txt"]);
    harness.refocus();

    assert_eq!(
        harness.tree_labels(),
        ["docs M", "a.md M", "added.md ?", "b.md"]
    );
    assert_eq!(harness.tree_selected_path(), "docs/b.md");
    harness.capture("68_file_tree_focus_refresh");

    let _ = std::fs::remove_dir_all(&temp);
}

/// `(左, 上, 右, 下)`。
type Area = (f32, f32, f32, f32);
type Image = (u32, u32, Vec<u8>);

/// サイドバーの `label` の行で、アイコンを描く領域。
fn tree_icon_area(harness: &E2eHarness, label: &str) -> Area {
    let (left, top, _, bottom) = harness.tree_row_area(label);
    let (depth, scroll_left) = harness.cx.read_entity(&harness.view, |view, _| {
        let tree = view.workspace.file_tree().expect("file tree");
        let row = tree.rows.iter().find(|row| row.label() == label);
        (row.expect("row").depth, tree.scroll_left)
    });
    let x = left + FILE_TREE_PADDING - scroll_left
        + depth as f32 * FILE_TREE_INDENT
        + FILE_TREE_MARKER_COLUMNS as f32 * harness.metrics().3;
    let y = top + (bottom - top - FILE_TREE_ICON_SIZE) / 2.0;
    (x, y, x + FILE_TREE_ICON_SIZE, y + FILE_TREE_ICON_SIZE)
}

fn area_pixels(
    harness: &E2eHarness,
    image: &Image,
    (left, top, right, bottom): Area,
) -> Vec<[u8; 3]> {
    let mut pixels = Vec::new();
    let mut y = top;
    while y < bottom {
        let mut x = left;
        while x < right {
            pixels.push(harness.pixel(image, x, y));
            x += 0.5;
        }
        y += 0.5;
    }
    pixels
}

/// `label` の行の、左端から展開の記号の手前までにある縦線の本数。
fn indent_guide_count(harness: &E2eHarness, image: &Image, label: &str) -> usize {
    let (left, top, _, bottom) = harness.tree_row_area(label);
    let depth = harness.cx.read_entity(&harness.view, |view, _| {
        let tree = view.workspace.file_tree().expect("file tree");
        let row = tree.rows.iter().find(|row| row.label() == label);
        row.expect("row").depth
    });
    let marker = left + FILE_TREE_PADDING + depth as f32 * FILE_TREE_INDENT;
    let color = harness.theme().color(ThemeColor::IndentGuide);
    // 左端の2pxは、選択行のアクセントの線が重なる。
    (left as usize + 2..marker as usize)
        .filter(|&x| harness.is_exactly(image, x as f32 + 0.25, (top + bottom) / 2.0, color))
        .count()
}

/// ペインの線の色。アクティブなウィンドウの、フォーカスのあるペインだけを強調する。
fn accent(emphasized: bool) -> ThemeColor {
    if emphasized {
        ThemeColor::PaneAccent
    } else {
        ThemeColor::PaneAccentInactive
    }
}

fn assert_exactly(harness: &E2eHarness, image: &Image, x: f32, y: f32, color: ThemeColor) {
    assert!(
        harness.is_exactly(image, x, y, harness.theme().color(color)),
        "({x}, {y}) is not {color:?}: {:?}",
        harness.pixel(image, x, y)
    );
}

/// `area` の画素と、`background` の位置の画素との明暗差の比（WCAG 2.x）のうち、最大の値。
/// 文字の線の中心は文字色そのもので描くため、文字色と背景の比になる。
fn text_contrast(harness: &E2eHarness, image: &Image, area: Area, background: (f32, f32)) -> f32 {
    let luminance = |pixel: [u8; 3]| {
        let [r, g, b] = pixel.map(|channel| {
            let channel = f32::from(channel) / 255.0;
            if channel <= 0.04045 {
                channel / 12.92
            } else {
                ((channel + 0.055) / 1.055).powf(2.4)
            }
        });
        0.2126 * r + 0.7152 * g + 0.0722 * b
    };
    let background = luminance(harness.pixel(image, background.0, background.1));
    area_pixels(harness, image, area)
        .into_iter()
        .map(|pixel| {
            let text = luminance(pixel);
            (text.max(background) + 0.05) / (text.min(background) + 0.05)
        })
        .fold(1.0, f32::max)
}

/// サイドバーの `label` の行の名前が、その行の背景に対して読める明暗差で描かれる。
fn assert_row_is_readable(harness: &E2eHarness, image: &Image, label: &str) {
    let (_, top, right, bottom) = harness.tree_row_area(label);
    let left = tree_icon_area(harness, label).2 + 1.0;
    let ratio = text_contrast(
        harness,
        image,
        (left, top, right - 2.0, bottom),
        (right - 3.0, top + 1.0),
    );
    assert!(ratio >= 4.5, "{label}: {ratio}");
}

/// サイドバーの見出しと選択行の線の色。
fn assert_tree_accent(harness: &E2eHarness, image: &Image, emphasized: bool) {
    let (x, y) = harness.selected_tree_row();
    assert_exactly(harness, image, 3.0, 0.5, accent(emphasized));
    assert_exactly(harness, image, x - 1.5, y, accent(emphasized));
}

/// Gitビューの見出し帯と選択行が、フォーカスとウィンドウの状態に応じた色で描かれる。
fn assert_git_view_chrome(
    harness: &E2eHarness,
    image: &Image,
    list_focused: bool,
    window_active: bool,
) {
    let (bounds, divider_x, line_height) = harness.cx.read_entity(&harness.view, |view, _| {
        (
            view.layout.last_viewport_bounds.expect("painted git view"),
            f32::from(view.git_layout.divider_x),
            view.layout.line_height_px,
        )
    });
    let (left, top) = (f32::from(bounds.left()), f32::from(bounds.top()));
    let is = |x: f32, y: f32, color: ThemeColor| assert_exactly(harness, image, x, y, color);
    for (pane_left, focused) in [(left, list_focused), (divider_x + 1.0, !list_focused)] {
        is(
            pane_left + 3.0,
            top + 5.0,
            ThemeColor::PopupHeaderBackground,
        );
        is(pane_left + 3.0, top + 0.5, accent(focused && window_active));
        is(
            pane_left + 3.0,
            top + TITLEBAR_HEIGHT_PX - 0.5,
            ThemeColor::PanelBorder,
        );
    }
    // 先頭のファイルを選択した状態で確かめる。一覧の1行目は、区分の見出し。
    let selected_row = top + TITLEBAR_HEIGHT_PX + line_height * 1.5;
    let bar = accent(list_focused && window_active);
    is(left + 0.5, selected_row, bar);
    is(left + 1.5, selected_row, bar);
    if list_focused {
        is(left + 5.0, selected_row, ThemeColor::SelectedRow);
    }
}

fn e2e_sidebar_icons_guides_and_git_view() {
    let long = "z_a_very_long_generated_handler_name_for_the_deepest_level.go";
    let deep = format!("src/nested/deeper/deepest/{long}");
    let temp = committed_repository(
        "sidebar_icons",
        &[
            deep.as_str(),
            "src/nested/deeper/deepest/c.sh",
            "src/nested/deeper/b.ts",
            "src/nested/a.py",
            "src/main.rs",
            "docs/guide.md",
            ".gitignore",
            "app.js",
            "Cargo.lock",
            "Cargo.toml",
            "config.yaml",
            "Dockerfile",
            "flake.nix",
            "go.mod",
            "index.html",
            "logo.png",
            "main.cpp",
            "Makefile",
            "notes.txt",
            "package.json",
            "README.md",
            "style.css",
        ],
    );
    for path in [deep.as_str(), "src/main.rs"] {
        std::fs::write(temp.join(path), "changed\n").expect("change file");
    }
    std::fs::create_dir_all(temp.join("scratch")).expect("create scratch");
    std::fs::write(temp.join("scratch/todo.txt"), "todo\n").expect("write todo.txt");
    let config_dir = temp_dir("sidebar_icons_config");
    let config = config_dir.join("config.toml");
    std::fs::write(&config, "").expect("write the config file");

    let mut workspace = Workspace::new_in_directory(&temp);
    config_file::load_at_startup(&mut workspace, Some(config.clone()));
    let mut harness = E2eHarness::open(workspace, 900.0, 720.0);
    harness.activate();
    harness.toggle_tree();
    for path in [
        "src/",
        "src/nested/",
        "src/nested/deeper/",
        "src/nested/deeper/deepest/",
    ] {
        harness.select_in_tree(path);
        harness.press_key("enter", None, Modifiers::none());
    }
    // 調べる行の背景をそろえるため、調べない行を選ぶ。
    harness.select_in_tree("scratch/");
    let long_label = format!("{long} M");
    let image = harness.capture("80_sidebar_icons_guides_and_git_view");

    // 内蔵する22種類のアイコンが、種別の色で、互いに違う絵柄で描かれる。
    let icons = [
        ("docs", ThemeColor::Comment),
        ("src M", ThemeColor::Comment),
        ("c.sh", ThemeColor::String),
        ("go.mod", ThemeColor::Operator),
        ("b.ts", ThemeColor::Function),
        ("a.py", ThemeColor::Type),
        ("main.rs M", ThemeColor::Number),
        (".gitignore", ThemeColor::Number),
        ("app.js", ThemeColor::Type),
        ("Cargo.lock", ThemeColor::Type),
        ("Cargo.toml", ThemeColor::Punctuation),
        ("config.yaml", ThemeColor::Keyword),
        ("Dockerfile", ThemeColor::Function),
        ("flake.nix", ThemeColor::Function),
        ("index.html", ThemeColor::Number),
        ("logo.png", ThemeColor::String),
        ("main.cpp", ThemeColor::Function),
        ("Makefile", ThemeColor::Number),
        ("notes.txt", ThemeColor::Comment),
        ("package.json", ThemeColor::Type),
        ("README.md", ThemeColor::Operator),
        ("style.css", ThemeColor::Keyword),
    ];
    let theme = harness.theme();
    let mut shapes: Vec<(&str, Vec<[u8; 3]>)> = Vec::new();
    for (label, color) in icons {
        let area = tree_icon_area(&harness, label);
        assert!(
            harness.region_paints(&image, area, theme.color(color)),
            "the icon of {label} is not painted with {color:?}"
        );
        assert!(
            harness.region_paints(&image, area, theme.color(ThemeColor::PanelBackground)),
            "the icon of {label} is a solid block"
        );
        let shape = area_pixels(&harness, &image, area);
        for (other, other_shape) in &shapes {
            assert_ne!(&shape, other_shape, "{label} and {other}");
        }
        shapes.push((label, shape));
    }
    // 名前と印はGitの状態の色にして、アイコンは種別の色のままにする（ADR-0033）。
    let modified = theme.color(ThemeColor::DiffModified);
    assert!(harness.region_paints(&image, harness.tree_row_area("main.rs M"), modified));
    assert!(!harness.region_paints(&image, tree_icon_area(&harness, "main.rs M"), modified));

    // 縦線は、祖先の階層の数だけ引く。
    for (label, depth) in [
        ("src M", 0),
        ("nested M", 1),
        ("deeper M", 2),
        ("deepest M", 3),
        ("c.sh", 4),
        (long_label.as_str(), 4),
        ("main.rs M", 1),
        ("README.md", 0),
    ] {
        assert_eq!(
            indent_guide_count(&harness, &image, label),
            depth,
            "{label}"
        );
    }

    // `zl` で右端まで送ると、名前の末尾と印が、右の余白の手前に出る。
    let scroll_left = |harness: &E2eHarness| {
        harness.cx.read_entity(&harness.view, |view, _| {
            view.workspace.file_tree().expect("file tree").scroll_left
        })
    };
    let scroll = |harness: &mut E2eHarness, key: &str| {
        harness.press_key("z", Some("z"), Modifiers::none());
        harness.press_key(key, Some(key), Modifiers::none());
    };
    for _ in 0..100 {
        let before = scroll_left(&harness);
        scroll(&mut harness, "l");
        if scroll_left(&harness) == before {
            break;
        }
    }
    let end = scroll_left(&harness);
    assert!(end > 0.0);
    let image = harness.capture("80_sidebar_deep_horizontal_scroll");
    let cell = harness.metrics().3;
    let tree = harness.tree_bounds().expect("painted file tree");
    let row_end = f32::from(tree.right()) - FILE_TREE_PADDING;
    let (_, top, _, bottom) = harness.tree_row_area(&long_label);
    assert!(harness.region_paints(&image, (row_end - cell, top, row_end, bottom), modified));
    // 末尾まで送れていなければ、印の手前の空白と右の余白に、名前の文字が出る。
    for area in [
        (
            row_end - cell * 2.0 + 1.0,
            top,
            row_end - cell - 1.0,
            bottom,
        ),
        (row_end + 1.0, top, f32::from(tree.right()) - 2.0, bottom),
    ] {
        assert!(!harness.region_paints(&image, area, modified), "{area:?}");
    }
    scroll(&mut harness, "h");
    assert_eq!(scroll_left(&harness), end - cell);
    harness.scroll_at(point(px(100.0), px(200.0)), 2000.0, 0.0);
    assert_eq!(scroll_left(&harness), 0.0);

    // ウィンドウが非アクティブの間は、フォーカスのあるサイドバーも線を強調しない。
    let image = harness.capture("80_sidebar_active_window");
    assert_tree_accent(&harness, &image, true);
    harness.deactivate();
    let image = harness.capture("80_sidebar_inactive_window");
    assert_tree_accent(&harness, &image, false);
    harness.activate();

    let open_git_view = |harness: &mut E2eHarness| {
        harness.press_key("space", Some(" "), Modifiers::none());
        harness.press_key("g", Some("g"), Modifiers::none());
        // 差分の取得は、選択を続けて動かす場合に備えて遅らせる。
        harness.cx.advance_clock(Duration::from_millis(50));
        harness.settle();
    };
    open_git_view(&mut harness);
    let image = harness.capture("80_git_view_styled");
    assert_git_view_chrome(&harness, &image, true, true);

    // 変更一覧の行も、ファイルツリーと同じアイコンにする。
    let (entries, bounds, line_height) = harness.cx.read_entity(&harness.view, |view, _| {
        let state = view.workspace.git_view().expect("git view");
        let entries: Vec<String> = state
            .changes
            .iter()
            .map(|change| change.entry.path.display().to_string())
            .collect();
        let bounds = view.layout.last_viewport_bounds.expect("painted git view");
        (entries, bounds, view.layout.line_height_px)
    });
    assert_eq!(entries, ["src/main.rs", deep.as_str(), "scratch/todo.txt"]);
    // 状態の2文字と空白の3列の後に、アイコンを置く。
    let x = f32::from(bounds.left()) + 8.0 + cell * 3.0;
    for (row, color) in [
        ThemeColor::Number,
        ThemeColor::Operator,
        ThemeColor::Comment,
    ]
    .into_iter()
    .enumerate()
    {
        // 一覧の1行目は、区分の見出し。
        let y = f32::from(bounds.top())
            + TITLEBAR_HEIGHT_PX
            + line_height * (row + 1) as f32
            + (line_height - FILE_TREE_ICON_SIZE) / 2.0;
        let area = (x, y, x + FILE_TREE_ICON_SIZE, y + FILE_TREE_ICON_SIZE);
        assert!(
            harness.region_paints(&image, area, theme.color(color)),
            "row {row} has no {color:?} icon"
        );
    }

    harness.press_key("tab", None, Modifiers::none());
    let image = harness.capture("80_git_view_diff_focused");
    assert_git_view_chrome(&harness, &image, false, true);
    harness.deactivate();
    let image = harness.capture("80_git_view_inactive_window");
    assert_git_view_chrome(&harness, &image, false, false);
    harness.activate();

    // Latteでも同じ配置で描き、見出しとGitの状態の文字を読める明暗差にする。
    harness.press_key("q", Some("q"), Modifiers::none());
    // `:` を本文で受けるため、サイドバーへ移ってから閉じる。
    harness.toggle_tree();
    harness.press_key("q", Some("q"), Modifiers::none());
    assert_eq!(harness.tree_bounds(), None);
    let latte_config = "[theme]\npreset = \"catppuccin-latte\"\n";
    std::fs::write(&config, latte_config).expect("write the config file");
    harness.command("reload-config");
    harness.toggle_tree();
    harness.select_in_tree("scratch/");
    let latte = harness.theme();
    assert_ne!(
        latte.color(ThemeColor::Number),
        theme.color(ThemeColor::Number)
    );
    let header_is_readable = |harness: &E2eHarness, image: &Image| {
        let right = f32::from(harness.tree_bounds().expect("painted file tree").right());
        let title = (
            FILE_TREE_PADDING,
            4.0,
            right - 4.0,
            TITLEBAR_HEIGHT_PX - 2.0,
        );
        let ratio = text_contrast(harness, image, title, (right - 3.0, 4.0));
        assert!(ratio >= 4.5, "header: {ratio}");
    };
    let image = harness.capture("80_sidebar_latte");
    assert!(harness.region_paints(
        &image,
        tree_icon_area(&harness, "main.rs M"),
        latte.color(ThemeColor::Number)
    ));
    assert_eq!(indent_guide_count(&harness, &image, "c.sh"), 4);
    header_is_readable(&harness, &image);
    // `scratch` は選択行、`main.rs` は通常の行。
    for label in ["scratch ?", "main.rs M"] {
        assert_row_is_readable(&harness, &image, label);
    }

    harness.press_key("w", Some("w"), Modifiers::control());
    harness.press_key("l", Some("l"), Modifiers::none());
    let image = harness.capture("80_sidebar_latte_unfocused");
    header_is_readable(&harness, &image);
    assert_row_is_readable(&harness, &image, "scratch ?");
    assert_tree_accent(&harness, &image, false);

    // 利用者が指定した色は、読みにくくてもそのまま使う。
    std::fs::write(
        &config,
        format!("{latte_config}[theme.colors]\ndiff_modified = \"#88aaff\"\n"),
    )
    .expect("write the config file");
    harness.command("reload-config");
    let image = harness.capture("80_sidebar_latte_user_color");
    assert!(harness.region_paints(&image, harness.tree_row_area("main.rs M"), rgba(0x88aaffff)));
    std::fs::write(&config, latte_config).expect("write the config file");
    harness.command("reload-config");

    open_git_view(&mut harness);
    let image = harness.capture("80_git_view_latte");
    assert_git_view_chrome(&harness, &image, true, true);
    let (bounds, divider_x) = harness.cx.read_entity(&harness.view, |view, _| {
        (
            view.layout.last_viewport_bounds.expect("painted git view"),
            f32::from(view.git_layout.divider_x),
        )
    });
    let (left, top) = (f32::from(bounds.left()), f32::from(bounds.top()));
    // 左は一覧の見出し、右はフォーカスのない差分の見出し。
    for (from, to) in [
        (left, divider_x - 8.0),
        (divider_x + 1.0, divider_x + 200.0),
    ] {
        let title = (from + 8.0, top + 4.0, to, top + TITLEBAR_HEIGHT_PX - 2.0);
        let ratio = text_contrast(&harness, &image, title, (from + 3.0, top + 5.0));
        assert!(ratio >= 4.5, "header at {from}: {ratio}");
    }
    // 状態の2文字。0行目は選択行の `M`、2行目は通常の行の `??`。
    for row in [0.0, 2.0] {
        let y = top + TITLEBAR_HEIGHT_PX + line_height * row;
        let badge = (left + 8.0, y, left + 8.0 + cell * 2.0, y + line_height);
        let ratio = text_contrast(&harness, &image, badge, (left + 5.0, y + 1.0));
        assert!(ratio >= 4.5, "row {row}: {ratio}");
    }

    let _ = std::fs::remove_dir_all(&temp);
    let _ = std::fs::remove_dir_all(&config_dir);
}

fn e2e_sidebar_motion_keeps_popups() {
    let temp = temp_dir("sidebar_motion");
    let path = temp.join("values.txt");
    std::fs::write(&path, "value := 1\n").expect("write values.txt");
    assert!(run_git(&temp, &["init", "-q"]));
    assert!(run_git(&temp, &["add", "-A"]));
    assert!(run_git(&temp, &["commit", "-q", "-m", "initial"]));
    std::fs::write(&path, "value := 2\n").expect("change values.txt");
    let mut workspace = Workspace::new();
    workspace.open_launch_file(&path, None, None);
    let mut harness = E2eHarness::open(workspace, 760.0, 420.0);

    let preview = |harness: &mut E2eHarness| {
        harness.press_key("space", Some(" "), Modifiers::none());
        harness.press_key("h", Some("h"), Modifiers::none());
        harness.press_key("p", Some("p"), Modifiers::none());
        assert!(harness.popup_bounds().is_some(), "no hunk preview");
    };
    let advance = |harness: &mut E2eHarness, milliseconds| {
        harness
            .cx
            .advance_clock(Duration::from_millis(milliseconds));
        harness.settle();
    };
    let pane_left = |harness: &E2eHarness| f32::from(harness.panes()[0].1.left());

    harness.toggle_tree();
    // E2Eはモーションを使わないため、ここから有効にする。
    harness.cx.update(|cx| cx.set_reduce_motion(false));

    // 閉じるモーションで本文の幅が変わっても、開いたポップアップは残る。
    harness.toggle_tree();
    preview(&mut harness);
    advance(&mut harness, 40);
    assert!((1.0..240.0).contains(&pane_left(&harness)));
    assert!(harness.popup_bounds().is_some(), "closed while moving");
    harness.capture("81_sidebar_closing_with_hunk_preview");
    // 動き終えるフレームでも残る。
    advance(&mut harness, 300);
    assert_eq!(pane_left(&harness), 0.0);
    assert!(harness.popup_bounds().is_some(), "closed at the end");
    harness.press_key("escape", None, Modifiers::none());

    // モーション中でも、利用者がウィンドウの大きさを変えた場合は閉じる。
    harness.toggle_tree();
    harness.press_key("w", Some("w"), Modifiers::control());
    harness.press_key("l", Some("l"), Modifiers::none());
    advance(&mut harness, 40);
    preview(&mut harness);
    harness.resize(700.0, 420.0);
    assert!((1.0..240.0).contains(&pane_left(&harness)));
    assert_eq!(harness.popup_bounds(), None);

    let _ = std::fs::remove_dir_all(&temp);
}

/// ADR-0059とADR-0060: ドットファイルは通常の色で、ignore対象は薄く表示し、`.` キーで隠す。
fn e2e_file_tree_ignored_entries_and_dot_key() {
    let temp = file_tree_project(
        "tree_ignored",
        &[
            ".DS_Store",
            ".agents/skills/write-tests/SKILL.md",
            ".env",
            ".github/workflows/ci.yml",
            "README.md",
            "docs/draft.md",
            "src/generated/schema.rs",
            "src/main.rs",
            "target/debug/gle",
        ],
    );
    std::fs::write(temp.join(".gitignore"), "target/\n.env\nsrc/generated/\n")
        .expect("write .gitignore");

    for (preset, name) in [("catppuccin-mocha", "mocha"), ("catppuccin-latte", "latte")] {
        let mut workspace = Workspace::new_in_directory(&temp);
        workspace.load_startup_config(Ok(Some(format!(
            "[theme]\npreset = '{preset}'\n[search]\nexclude = ['docs']\n"
        ))));
        let mut harness = E2eHarness::open(workspace, 760.0, 420.0);
        harness.toggle_tree();
        harness.select_in_tree(".agents/");
        harness.press_key("enter", None, Modifiers::none());
        harness.select_in_tree("src/");
        harness.press_key("enter", None, Modifiers::none());
        harness.select_in_tree("README.md");
        let all = [
            ".agents/skills/write-tests",
            "SKILL.md",
            ".github",
            "docs",
            "src",
            "generated",
            "main.rs",
            "target",
            ".env",
            ".gitignore",
            "README.md",
        ];
        assert_eq!(harness.tree_rows(), all);
        assert_eq!(harness.status_path().as_deref(), Some("README.md"));

        // 通常の行は本文の色、ignore対象の行は薄い色で、どちらも読める。
        let image = harness.capture(&format!("90_file_tree_ignored_{name}"));
        let ratio = |harness: &E2eHarness, label: &str| {
            let (_, top, right, bottom) = harness.tree_row_area(label);
            let left = tree_icon_area(harness, label).2 + 1.0;
            let area = (left, top, right - 2.0, bottom);
            text_contrast(harness, &image, area, (right - 3.0, top + 1.0))
        };
        let normal = [
            ".agents/skills/write-tests",
            ".github",
            "docs",
            ".gitignore",
        ]
        .map(|label| ratio(&harness, label));
        for label in ["generated", "target", ".env"] {
            let dimmed = ratio(&harness, label);
            assert!(dimmed >= 4.5, "{name} {label}: {dimmed}");
            for normal in normal {
                assert!(dimmed < normal * 0.85, "{name} {label}: {dimmed} {normal}");
            }
        }

        // 選択行でも読め、ステータスバーは検索の対象から外れる理由を添える。
        for (path, shown) in [
            (".env", ".env [ignored: .gitignore]"),
            ("src/generated/", "src/generated/ [ignored: .gitignore]"),
            ("docs/", "docs/ [excluded: search]"),
        ] {
            harness.select_in_tree(path);
            assert_eq!(harness.status_path().as_deref(), Some(shown));
        }
        harness.select_in_tree(".env");
        let image = harness.capture(&format!("90_file_tree_ignored_selected_{name}"));
        assert_row_is_readable(&harness, &image, ".env");

        // 本文へ移った後の非アクティブな選択行でも読める。
        harness.window_command("l");
        let image = harness.capture(&format!("90_file_tree_ignored_unfocused_{name}"));
        assert_row_is_readable(&harness, &image, ".env");
        harness.window_command("h");

        // 狭いウィンドウでも、理由はステータスバーの幅に収まる。
        harness.resize(420.0, 420.0);
        harness.select_in_tree("src/generated/");
        let status = harness.status_path().expect("a status path");
        assert!(status.ends_with(" [ignored: .gitignore]"), "{status}");
        assert!(harness.status_path_fits(), "{status}");
        harness.capture(&format!("90_file_tree_ignored_narrow_{name}"));
        harness.resize(760.0, 420.0);

        // `.` キーはignore対象を隠し、選択を表示している親へ移す。
        harness.press_key(".", Some("."), Modifiers::none());
        assert_eq!(
            harness.tree_rows(),
            [
                ".agents/skills/write-tests",
                "SKILL.md",
                ".github",
                "docs",
                "src",
                "main.rs",
                ".gitignore",
                "README.md",
            ]
        );
        assert_eq!(harness.tree_selected_path(), "src/");
        assert_eq!(harness.status_path().as_deref(), Some("src/"));
        harness.capture(&format!("90_file_tree_ignored_hidden_{name}"));
        harness.press_key(".", Some("."), Modifiers::none());
        assert_eq!(harness.tree_rows(), all);
    }

    let _ = std::fs::remove_dir_all(&temp);
}

/// ADR-0060: 狭いウィンドウでは、除外の理由を短い表記にして、全体が読めるようにする。
fn e2e_file_tree_exclusion_note_in_a_narrow_window() {
    let temp = file_tree_project("tree_narrow_note", &["local/settings/secret.key"]);
    assert!(run_git(&temp, &["init", "-q"]));
    std::fs::write(temp.join(".git/info/exclude"), "*.key\n").expect("write info/exclude");

    let mut harness = E2eHarness::open(Workspace::new_in_directory(&temp), 760.0, 420.0);
    harness.toggle_tree();
    // 子が1件のディレクトリは連結して展開される。
    harness.select_in_tree("local/");
    harness.press_key("enter", None, Modifiers::none());
    harness.select_in_tree("local/settings/secret.key");
    assert_eq!(
        harness.status_path().as_deref(),
        Some("local/settings/secret.key [ignored: .git/info/exclude]")
    );

    for width in [360.0, 320.0] {
        harness.resize(width, 420.0);
        let status = harness.status_path().expect("a status path");
        // 幅が足りなければ短い表記にするが、ファイル名と除外の規則は読める。
        assert!(status.contains("secret.key ["), "{width}: {status}");
        assert!(
            status.ends_with(".git/info/exclude]") || status.ends_with("[git exclude]"),
            "{width}: {status}"
        );
        assert!(harness.status_path_fits(), "{width}: {status}");
        harness.capture(&format!("91_file_tree_narrow_note_{width}"));
    }

    let _ = std::fs::remove_dir_all(&temp);
}
