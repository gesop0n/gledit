use std::fs;
use std::path::Path;

use super::Workspace;
use super::config_tests::{CONFIG_PATH, reload};
use super::editing_tests::{TempDir, press, run_effects, type_keys};
use super::lifecycle_tests::{active_title, deliver, perform, read, status, text, titles};
use super::picker_tests::{labels, project, write};
use crate::vim::KeyEvent;
use crate::{
    ExclusionSource, FILE_TREE_DEFAULT_WIDTH, FILE_TREE_MIN_WIDTH, FileTreeRowKind, Focus, Overlay,
    PaneFocus, PaneTree, WorkspaceEvent,
};

const EDITOR: Focus = Focus::Pane(PaneFocus::Editor);
const TREE: Focus = Focus::Pane(PaneFocus::FileTree);

/// `dir` を作業ディレクトリにして、サイドバーを開く。
pub(super) fn tree_in(dir: &TempDir) -> Workspace {
    let mut ws = Workspace::new_in_directory(&dir.0);
    press(&mut ws, " e");
    ws
}

/// サイドバーの行。ディレクトリは展開の状態を `▾` / `▸` で示し、段ごとに2字下げる。
pub(super) fn rows(ws: &Workspace) -> Vec<String> {
    let view = ws.file_tree().expect("the sidebar is shown");
    view.rows
        .iter()
        .map(|row| {
            let indent = "  ".repeat(row.depth);
            match row.kind {
                crate::FileTreeRowKind::File => format!("{indent}{}", row.name),
                crate::FileTreeRowKind::Directory { expanded } => {
                    let marker = if expanded { '▾' } else { '▸' };
                    format!("{indent}{marker} {}", row.name)
                }
            }
        })
        .collect()
}

/// [`rows`] のうち、ignore規則の対象に `~` を付けた行。
pub(super) fn marked_rows(ws: &Workspace) -> Vec<String> {
    let view = ws.file_tree().expect("the sidebar is shown");
    rows(ws)
        .into_iter()
        .zip(view.rows)
        .map(|(line, row)| {
            if row.ignored {
                format!("{line} ~")
            } else {
                line
            }
        })
        .collect()
}

/// 各行の名前と、ステータスバーに添える除外の理由。
fn reasons(ws: &Workspace) -> Vec<(&str, Option<&'static str>)> {
    let view = ws.file_tree().expect("the sidebar is shown");
    view.rows
        .iter()
        .map(|row| {
            (
                row.name.as_str(),
                row.search_exclusion.map(ExclusionSource::note),
            )
        })
        .collect()
}

/// 折りたたんだディレクトリがなくなるまで展開する。
pub(super) fn expand_all(ws: &mut Workspace) {
    loop {
        let view = ws.file_tree().expect("the sidebar is shown");
        let collapsed = view
            .rows
            .iter()
            .position(|row| row.kind == FileTreeRowKind::Directory { expanded: false });
        let Some(index) = collapsed else {
            return;
        };
        press(ws, "gg");
        for _ in 0..index {
            press(ws, "j");
        }
        press(ws, "\n");
    }
}

/// ファイル検索に並ぶパス。
fn searched_files(ws: &mut Workspace) -> Vec<String> {
    press(ws, " f");
    let mut files = labels(ws);
    press(ws, "\x1b");
    files.sort();
    files
}

fn selected(ws: &Workspace) -> String {
    ws.file_tree()
        .expect("the sidebar is shown")
        .selected_path
        .unwrap_or_default()
}

fn header(ws: &Workspace) -> String {
    ws.file_tree().expect("the sidebar is shown").header
}

/// 削除の確認を待っている対象。
fn confirming(ws: &Workspace) -> Option<String> {
    ws.file_tree().expect("the sidebar is shown").confirm_delete
}

/// `label` の行を選ぶ。
fn select(ws: &mut Workspace, label: &str) {
    press(ws, "gg");
    let count = ws.file_tree().expect("the sidebar is shown").rows.len();
    for _ in 0..count {
        if selected(ws) == label {
            return;
        }
        press(ws, "j");
    }
    panic!("no row {label:?} in {:?}", rows(ws));
}

fn ctrl_w(ws: &mut Workspace, second: &str) {
    ws.handle_key(KeyEvent::ctrl_char('w'));
    press(ws, second);
}

fn pane_count(ws: &Workspace) -> usize {
    ws.pane_tree().panes().len()
}

#[test]
fn space_e_opens_focuses_and_closes_the_sidebar() {
    let dir = project(&["a.txt"]);
    let mut ws = Workspace::new_in_directory(&dir.0);
    assert!(ws.file_tree().is_none());

    press(&mut ws, " e");
    assert_eq!(ws.active_focus(), TREE);
    assert_eq!(rows(&ws), ["a.txt"]);
    assert!(!ws.accepts_text_input());

    press(&mut ws, "\x1b");
    assert_eq!(ws.active_focus(), EDITOR);
    assert!(!ws.file_tree().unwrap().focused);

    press(&mut ws, " e");
    assert_eq!(ws.active_focus(), TREE);
    press(&mut ws, " e");
    assert_eq!(ws.active_focus(), EDITOR);
    assert!(ws.file_tree().is_none());

    press(&mut ws, " eq");
    assert_eq!(ws.active_focus(), EDITOR);
    assert!(ws.file_tree().is_none());
}

#[test]
fn ctrl_w_moves_between_the_sidebar_and_the_leftmost_pane() {
    let dir = project(&["a.txt"]);
    let mut ws = tree_in(&dir);

    ctrl_w(&mut ws, "l");
    assert_eq!(ws.active_focus(), EDITOR);
    // 新しいペインは左に置かれる。
    press(&mut ws, ":vsplit\n");
    let left = ws.active_pane();
    ctrl_w(&mut ws, "l");

    ctrl_w(&mut ws, "h");
    assert_eq!((ws.active_focus(), ws.active_pane()), (EDITOR, left));
    ctrl_w(&mut ws, "h");
    assert_eq!(ws.active_focus(), TREE);

    // サイドバーからは、直前に使っていたペインへ戻る。
    ctrl_w(&mut ws, "l");
    assert_eq!((ws.active_focus(), ws.active_pane()), (EDITOR, left));
    assert!(matches!(ws.pane_tree(), PaneTree::Split { .. }));
}

#[test]
fn directories_come_first_and_the_dot_key_hides_only_ignored_entries() {
    let dir = project(&[
        "b.txt",
        "A.txt",
        "zeta/x",
        "Alpha/y",
        "target/out",
        "debug.log",
    ]);
    write(&dir, ".gitignore", "target/\n*.log\n");
    write(&dir, ".env", "");
    let mut ws = tree_in(&dir);
    let all = [
        "▸ Alpha",
        "▸ target ~",
        "▸ zeta",
        ".env",
        ".gitignore",
        "A.txt",
        "b.txt",
        "debug.log ~",
    ];
    assert_eq!(marked_rows(&ws), all);

    press(&mut ws, ".");
    assert_eq!(
        rows(&ws),
        ["▸ Alpha", "▸ zeta", ".env", ".gitignore", "A.txt", "b.txt"]
    );

    press(&mut ws, ".");
    assert_eq!(marked_rows(&ws), all);
}

#[test]
fn hiding_ignored_entries_moves_the_selection_to_the_nearest_shown_parent() {
    let dir = project(&["src/out/deep/gen.rs", "src/out/deep/more.rs", "src/main.rs"]);
    write(&dir, ".gitignore", "out/\n");
    let mut ws = tree_in(&dir);
    let searched = searched_files(&mut ws);
    ws.handle_key(KeyEvent::ctrl_char('w'));
    press(&mut ws, "h");
    for label in ["src/", "src/out/", "src/out/deep/"] {
        select(&mut ws, label);
        press(&mut ws, "\n");
    }
    select(&mut ws, "src/out/deep/gen.rs");

    press(&mut ws, ".");

    assert_eq!(rows(&ws), ["▾ src", "  main.rs", ".gitignore"]);
    assert_eq!(selected(&ws), "src/");
    assert_eq!(searched_files(&mut ws), searched);
}

#[test]
fn compact_folders_stop_at_ignored_directories_and_never_expand_inside_them() {
    let dir = project(&[
        "logs/cache/day/a.log",
        "src/core/lib.rs",
        "target/debug/app",
    ]);
    write(&dir, ".gitignore", "logs/cache/\ntarget/\n");
    let mut ws = tree_in(&dir);

    for label in ["logs/", "src/", "target/"] {
        select(&mut ws, label);
        press(&mut ws, "\n");
    }

    assert_eq!(
        marked_rows(&ws),
        [
            "▾ logs",
            "  ▸ cache ~",
            "▾ src/core",
            "  lib.rs",
            "▾ target ~",
            "  ▸ debug ~",
            ".gitignore",
        ]
    );
}

#[test]
fn rows_tell_which_rule_keeps_them_out_of_the_search() {
    let dir = project(&[
        "docs/a.md",
        "build.log",
        "kept.txt",
        "notes.tmp",
        "secret.key",
    ]);
    write(&dir, ".gitignore", "*.log\n");
    write(&dir, ".ignore", "*.tmp\n");
    write(&dir, ".git/info/exclude", "*.key\n");
    let mut ws = Workspace::new_in_directory(&dir.0);
    ws.load_startup_config(Ok(Some("[search]\nexclude = ['docs']\n".to_string())));
    press(&mut ws, " e\n");

    assert_eq!(
        reasons(&ws),
        [
            ("docs", Some("[excluded: search]")),
            ("a.md", Some("[excluded: search]")),
            (".gitignore", None),
            (".ignore", None),
            ("build.log", Some("[ignored: .gitignore]")),
            ("kept.txt", None),
            ("notes.tmp", Some("[ignored: .ignore]")),
            ("secret.key", Some("[ignored: .git/info/exclude]")),
        ]
    );
    // `[search].exclude` はファイル検索の指定のため、薄く表示しない。
    assert_eq!(
        marked_rows(&ws)[..2],
        ["▾ docs".to_string(), "  a.md".to_string()]
    );
}

/// 作業ツリーの `.git` がファイルで、`info/exclude` が別の共通ディレクトリにある場合も、ネストした
/// リポジトリの境界も、走査と同じ判定になる。
#[test]
fn the_tree_marks_as_ignored_exactly_what_the_search_skips() {
    let outer = TempDir::new();
    let common = outer.0.join("repository.git");
    write(&outer, "repository.git/info/exclude", "excluded.txt\n");
    write(&outer, "repository.git/worktrees/wt/commondir", "../..\n");
    let pointer = format!("gitdir: {}\n", common.join("worktrees/wt").display());
    write(&outer, "work/.git", &pointer);
    write(&outer, "work/.gitignore", "*.bak\nnode_modules\n");
    write(&outer, "work/sub/.gitignore", "*.log\n!keep.log\n");
    for name in [
        "excluded.txt",
        "old.bak",
        "node_modules/pkg/index.js",
        "sub/drop.log",
        "sub/keep.log",
        "sub/deep/trace.log",
        "vendor/lib/.git/HEAD",
        "vendor/lib/old.bak",
    ] {
        write(&outer, &format!("work/{name}"), "");
    }
    let root = outer.0.join("work");
    let mut ws = Workspace::new_in_directory(&root);
    press(&mut ws, " e");
    expand_all(&mut ws);

    let view = ws.file_tree().unwrap();
    let mut shown: Vec<String> = view
        .rows
        .iter()
        .filter(|row| row.kind == FileTreeRowKind::File && !row.ignored)
        .map(|row| {
            let relative = row.path.strip_prefix(&root).unwrap();
            relative.to_string_lossy().into_owned()
        })
        .collect();
    shown.sort();
    assert_eq!(shown, searched_files(&mut ws));
    assert_eq!(
        shown,
        [
            ".gitignore",
            "sub/.gitignore",
            "sub/keep.log",
            "vendor/lib/old.bak"
        ]
    );
}

#[cfg(unix)]
#[test]
fn entries_under_an_ignored_link_are_ignored_too() {
    let dir = project(&["real/file"]);
    std::os::unix::fs::symlink("real", dir.0.join("link")).unwrap();
    write(&dir, ".gitignore", "link\n");
    let mut ws = tree_in(&dir);

    select(&mut ws, "link/");
    press(&mut ws, "\n");

    assert_eq!(
        marked_rows(&ws),
        ["▾ link ~", "  file ~", "▸ real", ".gitignore"]
    );
}

/// リンク先がワークスペースの中にある場合は、リンク先の上位の除外も配下に引き継ぐ。
#[cfg(unix)]
#[test]
fn entries_under_a_link_into_an_excluded_directory_take_over_its_exclusion() {
    let dir = project(&["docs/guide/a.md", "target/debug/deps/app"]);
    std::os::unix::fs::symlink("target", dir.0.join("output")).unwrap();
    std::os::unix::fs::symlink("target/debug", dir.0.join("profile")).unwrap();
    std::os::unix::fs::symlink("docs/guide", dir.0.join("manual")).unwrap();
    write(&dir, ".gitignore", "target/\n");
    let mut ws = Workspace::new_in_directory(&dir.0);
    ws.load_startup_config(Ok(Some("[search]\nexclude = ['docs']\n".to_string())));
    press(&mut ws, " e");

    for link in ["manual/", "output/", "profile/"] {
        select(&mut ws, link);
        press(&mut ws, "\n");
    }

    // ignore対象の配下は、子が1件のディレクトリでも連結せず、展開もしない。
    assert_eq!(
        marked_rows(&ws),
        [
            "▸ docs",
            "▾ manual",
            "  a.md",
            "▾ output",
            "  ▸ debug ~",
            "▾ profile",
            "  ▸ deps ~",
            "▸ target ~",
            ".gitignore",
        ]
    );
    assert_eq!(reasons(&ws)[2], ("a.md", Some("[excluded: search]")));
    assert_eq!(reasons(&ws)[4], ("debug", Some("[ignored: .gitignore]")));
}

#[test]
fn a_reloaded_config_changes_the_open_tree_and_replaces_the_dot_key_choice() {
    let dir = project(&[".cache/x", "assets/a.png", "build.log", "main.rs"]);
    write(&dir, ".gitignore", "*.log\n");
    let mut ws = tree_in(&dir);
    ws.set_config_path(Some(CONFIG_PATH.into()));
    press(&mut ws, "..\x1b");

    reload(
        &mut ws,
        "[file_tree]\nshow_dotfiles = false\nshow_ignored = false\nexclude = ['assets']\n",
    );
    run_effects(&mut ws);
    assert_eq!(rows(&ws), ["main.rs"]);

    press(&mut ws, " e.");
    assert_eq!(marked_rows(&ws), ["build.log ~", "main.rs"]);

    // 表示の指定を変えない再読み込みは、`.` キーでの切り替えを保つ。
    press(&mut ws, "\x1b");
    reload(
        &mut ws,
        "[file_tree]\nshow_dotfiles = false\nshow_ignored = false\n",
    );
    run_effects(&mut ws);
    assert_eq!(marked_rows(&ws), ["▸ assets", "build.log ~", "main.rs"]);
}

#[test]
fn ignore_files_of_every_directory_on_the_way_apply_when_expanding() {
    // gitリポジトリの外でも、`.gitignore` を適用する。
    for dir in [project(&[]), TempDir::new()] {
        write(&dir, ".gitignore", "*.log\n");
        write(&dir, "a/.gitignore", "/b/skip.txt\n");
        for name in ["a/b/skip.txt", "a/b/keep.txt", "a/b/trace.log", "a/other"] {
            write(&dir, name, "");
        }
        let mut ws = tree_in(&dir);

        select(&mut ws, "a/");
        press(&mut ws, "\n");
        select(&mut ws, "a/b/");
        press(&mut ws, "\n");

        assert_eq!(
            marked_rows(&ws),
            [
                "▾ a",
                "  ▾ b",
                "    keep.txt",
                "    skip.txt ~",
                "    trace.log ~",
                "  .gitignore",
                "  other",
                ".gitignore"
            ]
        );
    }
}

#[test]
fn single_directory_chains_are_joined_until_another_entry_appears() {
    let dir = project(&["crates/core/src/lib.rs", "readme"]);
    let mut ws = tree_in(&dir);
    assert_eq!(rows(&ws), ["▸ crates", "readme"]);

    press(&mut ws, "\n");
    assert_eq!(rows(&ws), ["▾ crates/core/src", "  lib.rs", "readme"]);
    assert_eq!(selected(&ws), "crates/core/src/");

    press(&mut ws, "h");
    assert_eq!(rows(&ws), ["▸ crates/core/src", "readme"]);
    press(&mut ws, "l");

    write(&dir, "crates/core/Cargo.toml", "");
    press(&mut ws, "r");
    assert_eq!(
        rows(&ws),
        [
            "▾ crates/core",
            "  ▾ src",
            "    lib.rs",
            "  Cargo.toml",
            "readme"
        ]
    );
    assert_eq!(selected(&ws), "crates/core/src/");
}

#[cfg(unix)]
#[test]
fn chains_stop_at_links_to_directories_so_that_loops_end() {
    let dir = project(&["outer/real/file"]);
    std::os::unix::fs::symlink(dir.0.join("outer"), dir.0.join("outer/real/loop")).unwrap();
    fs::remove_file(dir.0.join("outer/real/file")).unwrap();
    let mut ws = tree_in(&dir);

    press(&mut ws, "\n");

    assert_eq!(rows(&ws), ["▾ outer/real", "  ▸ loop"]);
    select(&mut ws, "outer/real/loop/");
    press(&mut ws, "\n");
    assert_eq!(rows(&ws), ["▾ outer/real", "  ▾ loop/real", "    ▸ loop"]);
}

#[test]
fn keys_move_the_selection_and_h_goes_to_the_parent() {
    let dir = project(&["d/one", "d/two", "z"]);
    let mut ws = tree_in(&dir);
    press(&mut ws, "\n");
    assert_eq!(rows(&ws), ["▾ d", "  one", "  two", "z"]);

    press(&mut ws, "j");
    assert_eq!(selected(&ws), "d/one");
    press(&mut ws, "G");
    assert_eq!(selected(&ws), "z");
    press(&mut ws, "kk");
    assert_eq!(selected(&ws), "d/one");
    press(&mut ws, "h");
    assert_eq!(selected(&ws), "d/");
    press(&mut ws, "h");
    assert_eq!(rows(&ws), ["▸ d", "z"]);
    press(&mut ws, "jggk");
    assert_eq!(selected(&ws), "d/");
}

#[test]
fn a_directory_can_become_the_temporary_root_and_back_again() {
    let dir = project(&["a/b/c.txt", "a/d.txt", "e"]);
    let root_name = dir.0.file_name().unwrap().to_string_lossy().into_owned();
    let mut ws = tree_in(&dir);
    assert_eq!(header(&ws), root_name);
    press(&mut ws, "\n");
    select(&mut ws, "a/b/");

    press(&mut ws, "]");
    assert_eq!(header(&ws), "a/b");
    assert_eq!(rows(&ws), ["c.txt"]);
    assert_eq!(selected(&ws), "a/b/c.txt");

    press(&mut ws, "-");
    assert_eq!(header(&ws), "a");
    assert_eq!(selected(&ws), "a/b/");
    press(&mut ws, "-");
    assert_eq!(header(&ws), root_name);
    press(&mut ws, "-");
    assert_eq!(header(&ws), root_name);
    assert_eq!(rows(&ws), ["▾ a", "  ▾ b", "    c.txt", "  d.txt", "e"]);

    // ファイルの上では、親ディレクトリを起点にする。
    select(&mut ws, "a/d.txt");
    press(&mut ws, "]");
    assert_eq!(header(&ws), "a");
    assert_eq!(selected(&ws), "a/d.txt");
}

#[test]
fn enter_opens_a_file_in_the_last_pane_and_returns_to_it() {
    let dir = project(&[]);
    write(&dir, "a.txt", "alpha");
    let mut ws = tree_in(&dir);

    press(&mut ws, "\n");

    assert_eq!(ws.active_focus(), EDITOR);
    assert_eq!(text(&ws), "alpha");
    assert!(!ws.file_tree().unwrap().focused);
}

#[test]
fn s_and_v_open_a_file_in_a_new_split() {
    let dir = project(&[]);
    write(&dir, "a.txt", "alpha");
    write(&dir, "b.txt", "beta");
    let mut ws = tree_in(&dir);
    press(&mut ws, "\n e");
    select(&mut ws, "b.txt");

    press(&mut ws, "v");
    assert_eq!(pane_count(&ws), 2);
    assert_eq!((ws.active_focus(), text(&ws).as_str()), (EDITOR, "beta"));

    press(&mut ws, " e");
    select(&mut ws, "a.txt");
    press(&mut ws, "s");
    assert_eq!(pane_count(&ws), 3);
    assert_eq!(text(&ws), "alpha");
}

#[test]
fn a_file_deleted_since_the_listing_is_not_opened_as_a_new_file() {
    let dir = project(&["a.txt"]);
    let mut ws = tree_in(&dir);
    fs::remove_file(dir.0.join("a.txt")).unwrap();

    press(&mut ws, "\n");

    assert!(ws.file().is_none());
    assert!(status(&ws).starts_with("File not found"), "{}", status(&ws));
}

#[test]
fn a_creates_files_and_directories_next_to_the_selection() {
    let dir = project(&["src/lib.rs", "top"]);
    let mut ws = tree_in(&dir);

    // ディレクトリの上では、その中に作る。
    press(&mut ws, "amain.rs\n");
    assert_eq!(read(&dir.0.join("src/main.rs")), "");
    assert_eq!(ws.active_focus(), TREE);
    assert_eq!(rows(&ws), ["▾ src", "  lib.rs", "  main.rs", "top"]);
    assert_eq!(selected(&ws), "src/main.rs");

    // ファイルの上では、同じディレクトリに作る。末尾の `/` はディレクトリ。
    press(&mut ws, "anested/deep/\n");
    assert!(dir.0.join("src/nested/deep").is_dir());
    assert_eq!(selected(&ws), "src/nested/deep/");
    assert_eq!(
        rows(&ws),
        ["▾ src", "  ▾ nested/deep", "  lib.rs", "  main.rs", "top"]
    );

    select(&mut ws, "top");
    press(&mut ws, "anew/file.txt\n");
    assert!(dir.0.join("new/file.txt").is_file());
    assert_eq!(selected(&ws), "new/file.txt");
}

#[test]
fn creating_an_existing_or_outside_path_changes_nothing() {
    let dir = project(&[]);
    write(&dir, "a.txt", "keep");
    let mut ws = tree_in(&dir);

    press(&mut ws, "aa.txt\n");
    assert_eq!(read(&dir.0.join("a.txt")), "keep");
    assert_eq!(status(&ws), "Failed to create a.txt: already exists");

    press(&mut ws, "a../escaped\n");
    assert!(!dir.0.parent().unwrap().join("escaped").exists());
    assert!(status(&ws).starts_with("Enter a path"), "{}", status(&ws));

    press(&mut ws, "a\x1b");
    assert_eq!(ws.active_focus(), TREE);
}

#[test]
fn renaming_keeps_the_open_tab_on_the_file() {
    let dir = project(&[]);
    write(&dir, "d/a.txt", "alpha");
    let mut ws = tree_in(&dir);
    press(&mut ws, "\n");
    select(&mut ws, "d/a.txt");
    press(&mut ws, "\n e");

    select(&mut ws, "d/a.txt");
    press(&mut ws, "R");
    assert_eq!(ws.command_line_text(), "a.txt");
    press(&mut ws, "\x08\x08\x08md\n");

    assert_eq!(read(&dir.0.join("d/a.md")), "alpha");
    assert!(!dir.0.join("d/a.txt").exists());
    assert_eq!(selected(&ws), "d/a.md");
    assert_eq!(titles(&ws), ["a.md"]);
    assert!(!ws.has_external_conflict());

    // 親ディレクトリのリネームでも、タブは中のファイルを指し続ける。
    select(&mut ws, "d/");
    press(&mut ws, "R\x08e\n");
    ctrl_w(&mut ws, "l");
    press(&mut ws, "A!\x1b:w\n");
    assert_eq!(read(&dir.0.join("e/a.md")), "alpha!");
    assert!(!dir.0.join("d").exists());
}

#[test]
fn renaming_never_replaces_an_existing_file() {
    let dir = project(&[]);
    write(&dir, "a", "first");
    write(&dir, "b", "second");
    let mut ws = tree_in(&dir);

    press(&mut ws, "R\x08b\n");

    assert_eq!(read(&dir.0.join("a")), "first");
    assert_eq!(read(&dir.0.join("b")), "second");
    assert_eq!(status(&ws), "Failed to rename a: already exists");
}

#[test]
fn renaming_can_change_only_the_case_of_a_name() {
    let dir = project(&[]);
    write(&dir, "readme", "x");
    let mut ws = tree_in(&dir);

    press(&mut ws, "R\x08\x08\x08\x08\x08\x08README\n");

    assert_eq!(rows(&ws), ["README"]);
}

#[test]
fn delete_waits_for_y() {
    let dir = project(&["d/inner", "z"]);
    let mut ws = tree_in(&dir);
    press(&mut ws, "d");
    assert_eq!(confirming(&ws).as_deref(), Some("d/"));

    press(&mut ws, "n");
    assert_eq!(confirming(&ws), None);
    assert!(dir.0.join("d/inner").exists());

    press(&mut ws, "d\x1b");
    assert!(dir.0.join("d").exists());
    assert_eq!(ws.active_focus(), TREE);

    press(&mut ws, "dy");
    assert!(!dir.0.join("d").exists());
    assert_eq!(rows(&ws), ["z"]);
    assert_eq!(selected(&ws), "z");
}

#[test]
fn a_deleted_file_stays_in_its_tab_as_deleted() {
    let dir = project(&[]);
    write(&dir, "a", "alpha");
    let mut ws = tree_in(&dir);
    press(&mut ws, "\n e");

    press(&mut ws, "dy");

    assert!(ws.is_deleted_on_disk());
    assert_eq!(text(&ws), "alpha");
}

#[test]
fn unsaved_edits_block_deleting_and_renaming() {
    let dir = project(&[]);
    write(&dir, "d/a", "alpha");
    let mut ws = tree_in(&dir);
    press(&mut ws, "\nj\nA!\x1b e");

    for label in ["d/a", "d/"] {
        select(&mut ws, label);
        press(&mut ws, "d");
        assert_eq!(confirming(&ws), None);
        assert_eq!(status(&ws), "Not deleted: unsaved changes in a");
        press(&mut ws, "R\x08x\n");
        assert_eq!(status(&ws), "Not renamed: unsaved changes in a");
    }
    assert_eq!(read(&dir.0.join("d/a")), "alpha");
}

#[test]
fn a_save_in_progress_blocks_deleting() {
    let dir = project(&[]);
    write(&dir, "a", "alpha");
    let mut ws = tree_in(&dir);
    press(&mut ws, "\nA!\x1b");
    ws.save(false);
    let save = ws.take_effects();
    press(&mut ws, " e");
    // タブを閉じた後も、保存は書き込みを続ける。
    ws.close_tab(true);
    type_keys(&mut ws, "d");

    assert_eq!(confirming(&ws), None);
    assert_eq!(status(&ws), "Not deleted: save in progress");
    deliver(&mut ws, perform(save));
}

#[test]
fn renaming_onto_an_unsaved_new_buffer_is_refused() {
    let dir = project(&["a"]);
    let mut ws = tree_in(&dir);
    press(&mut ws, "\x1b:e b\n e");

    press(&mut ws, "R\x08b\n");

    assert_eq!(status(&ws), "Not renamed: b is open");
    assert!(dir.0.join("a").exists());
}

#[test]
fn saving_a_new_file_adds_it_to_the_listing() {
    let dir = project(&["a"]);
    let mut ws = tree_in(&dir);

    press(&mut ws, "\x1b:e b\n:w\n");

    assert_eq!(rows(&ws), ["a", "b"]);
    assert_eq!(active_title(&ws), "b");
}

#[test]
fn only_the_latest_listing_of_a_directory_is_applied() {
    let dir = project(&["a"]);
    let mut ws = tree_in(&dir);

    type_keys(&mut ws, "r");
    let older = perform(ws.take_effects());
    write(&dir, "b", "");
    type_keys(&mut ws, "r");
    let newer = perform(ws.take_effects());
    deliver(&mut ws, newer);
    deliver(&mut ws, older);

    assert_eq!(rows(&ws), ["a", "b"]);
}

#[test]
fn a_directory_that_cannot_be_read_can_be_expanded_again() {
    let dir = project(&["d/x", "z"]);
    let mut ws = tree_in(&dir);
    fs::rename(dir.0.join("d"), dir.0.join("moved")).unwrap();

    press(&mut ws, "\n");
    assert!(
        status(&ws).starts_with("Failed to read d/"),
        "{}",
        status(&ws)
    );
    assert_eq!(rows(&ws), ["▸ d", "z"]);

    fs::rename(dir.0.join("moved"), dir.0.join("d")).unwrap();
    press(&mut ws, "\n");
    assert_eq!(rows(&ws), ["▾ d", "  x", "z"]);
}

#[test]
fn width_keys_stay_between_the_minimum_and_half_the_window() {
    let dir = project(&["a"]);
    let mut ws = tree_in(&dir);
    ws.set_file_tree_max_width(300.0);
    let width = |ws: &Workspace| ws.file_tree().unwrap().width;
    assert_eq!(width(&ws), FILE_TREE_DEFAULT_WIDTH);

    press(&mut ws, ">");
    assert_eq!(width(&ws), FILE_TREE_DEFAULT_WIDTH + 24.0);
    press(&mut ws, ">>>>");
    assert_eq!(width(&ws), 300.0);
    press(&mut ws, "<<<<<<<<<<");
    assert_eq!(width(&ws), FILE_TREE_MIN_WIDTH);

    // ウィンドウを狭めても、指定した幅は広げると戻る。
    press(&mut ws, ">>");
    ws.set_file_tree_max_width(170.0);
    assert_eq!(width(&ws), 170.0);
    ws.set_file_tree_max_width(600.0);
    assert_eq!(width(&ws), FILE_TREE_MIN_WIDTH + 48.0);
}

#[test]
fn z_keys_and_the_wheel_scroll_without_moving_the_selection() {
    let long = "a-file-name-that-does-not-fit-in-the-sidebar.txt";
    let names: Vec<String> = (0..10).map(|index| format!("f{index}")).collect();
    let mut files: Vec<&str> = names.iter().map(String::as_str).collect();
    files.push(long);
    let dir = project(&files);
    let mut ws = tree_in(&dir);
    ws.set_file_tree_viewport(4, 8.0);
    let scroll = |ws: &Workspace| {
        let view = ws.file_tree().unwrap();
        (view.scroll_top, view.scroll_left)
    };

    press(&mut ws, "zlzl");
    assert_eq!(scroll(&ws), (0, 16.0));
    press(&mut ws, "zh");
    assert_eq!(scroll(&ws), (0, 8.0));

    ws.scroll_file_tree_by(3, 10_000.0);
    let (top, left) = scroll(&ws);
    assert_eq!(top, 3);
    // 右へは、最も長い名前の末尾までしか進まない。
    assert!(left > 8.0 && left < 10_000.0, "{left}");
    assert_eq!(selected(&ws), long);
    ws.scroll_file_tree_by(-100, -10_000.0);
    assert_eq!(scroll(&ws), (0, 0.0));

    // キーでの移動は、選択中の行が見えるように追従する。
    press(&mut ws, "G");
    assert_eq!(scroll(&ws).0, names.len() + 1 - 4);
}

#[test]
fn the_git_view_hides_the_sidebar_and_pickers_return_to_it() {
    let dir = project(&["a"]);
    let mut ws = tree_in(&dir);

    press(&mut ws, " f");
    assert_eq!(ws.active_focus(), Focus::Overlay(Overlay::FilePicker));
    press(&mut ws, "\x1b");
    assert_eq!(ws.active_focus(), TREE);

    press(&mut ws, " g");
    assert!(ws.file_tree().is_none());
    press(&mut ws, "q");
    assert_eq!(ws.active_focus(), EDITOR);
    assert!(ws.file_tree().is_some());
}

#[test]
fn a_directory_opened_from_the_os_replaces_the_listing() {
    let first = project(&["a"]);
    let second = project(&["b"]);
    let mut ws = Workspace::new();
    ws.set_initial_directory(first.0.clone());
    press(&mut ws, " e\x1b");
    assert_eq!(rows(&ws), ["a"]);

    ws.open_from_os(Some(Path::new(&second.0)), Vec::new());
    run_effects(&mut ws);

    assert_eq!(rows(&ws), ["b"]);
}

#[test]
fn a_confirmed_file_that_became_a_directory_is_not_deleted() {
    let dir = project(&["data"]);
    let mut ws = tree_in(&dir);
    press(&mut ws, "d");
    fs::remove_file(dir.0.join("data")).unwrap();
    write(&dir, "data/keep", "precious");

    press(&mut ws, "y");

    assert_eq!(read(&dir.0.join("data/keep")), "precious");
    assert_eq!(
        status(&ws),
        "Failed to delete data: the entry changed since it was listed"
    );
}

#[cfg(unix)]
#[test]
fn deleting_a_link_keeps_its_target() {
    let dir = project(&["real/inner", "target"]);
    std::os::unix::fs::symlink("real", dir.0.join("dir-link")).unwrap();
    std::os::unix::fs::symlink("target", dir.0.join("file-link")).unwrap();
    let mut ws = tree_in(&dir);

    for label in ["dir-link/", "file-link"] {
        select(&mut ws, label);
        press(&mut ws, "dy");
    }

    assert_eq!(rows(&ws), ["▸ real", "target"]);
    assert!(dir.0.join("real/inner").exists());
    assert!(dir.0.join("target").exists());
}

#[cfg(unix)]
#[test]
fn links_leading_outside_the_workspace_cannot_be_written_through() {
    let outside = project(&["victim"]);
    let dir = project(&["inside"]);
    std::os::unix::fs::symlink(&outside.0, dir.0.join("link")).unwrap();
    let mut ws = tree_in(&dir);
    press(&mut ws, "\n");

    select(&mut ws, "link/victim");
    press(&mut ws, "dy");
    assert!(outside.0.join("victim").exists());
    assert_eq!(
        status(&ws),
        "Failed to delete link/victim: outside the workspace"
    );

    select(&mut ws, "link/victim");
    press(&mut ws, "asub/new\n");
    assert!(!outside.0.join("sub").exists());

    select(&mut ws, "link/victim");
    press(&mut ws, "R\x08\x08\x08\x08\x08\x08moved\n");
    assert!(outside.0.join("victim").exists());
    assert!(!outside.0.join("moved").exists());

    // ワークスペースの中のファイルも、外へは移せない。
    select(&mut ws, "inside");
    press(&mut ws, "R\x08\x08\x08\x08\x08\x08link/moved\n");
    assert!(dir.0.join("inside").exists());
    assert!(!outside.0.join("moved").exists());

    // リンク自体は、ワークスペースの中にあるため削除できる。
    select(&mut ws, "link/");
    press(&mut ws, "dy");
    assert!(!dir.0.join("link").is_symlink());
    assert!(outside.0.join("victim").exists());
}

#[cfg(unix)]
#[test]
fn renaming_onto_an_open_file_through_a_link_is_refused() {
    let dir = project(&["a", "real/keep"]);
    std::os::unix::fs::symlink("real", dir.0.join("link")).unwrap();
    let mut ws = tree_in(&dir);
    // 保存していない新しいファイル。
    press(&mut ws, "\x1b:e real/b\niunsaved\x1b e");

    select(&mut ws, "a");
    press(&mut ws, "R\x08link/b\n");

    assert!(dir.0.join("a").exists());
    assert!(!dir.0.join("real/b").exists());
    assert_eq!(
        status(&ws),
        "Failed to rename a: file is open in another document"
    );
}

#[cfg(unix)]
#[test]
fn renaming_a_link_renames_the_link_itself() {
    let dir = project(&["target"]);
    std::os::unix::fs::symlink("target", dir.0.join("link")).unwrap();
    let mut ws = tree_in(&dir);
    select(&mut ws, "link");

    press(&mut ws, "R\x08\x08\x08\x08moved\n");

    assert!(dir.0.join("moved").is_symlink());
    assert!(!dir.0.join("link").is_symlink());
    assert!(dir.0.join("target").is_file());
}

/// `label` のファイルを開く要求を出し、読み込みの結果を反映せずに返す。
fn read_before_it_changes(ws: &mut Workspace, label: &str) -> Vec<WorkspaceEvent> {
    select(ws, label);
    type_keys(ws, "\n");
    perform(ws.take_effects())
}

#[test]
fn a_read_pending_at_deletion_does_not_open_the_deleted_file() {
    let dir = project(&["a", "d/b"]);
    let mut ws = tree_in(&dir);
    press(&mut ws, "\n");
    for label in ["a", "d/b"] {
        let loaded = read_before_it_changes(&mut ws, label);
        press(&mut ws, " e");
        // ディレクトリの削除は、中のファイルを開く要求も取り消す。
        select(&mut ws, if label == "a" { "a" } else { "d/" });
        press(&mut ws, "dy");

        deliver(&mut ws, loaded);
        run_effects(&mut ws);

        assert_eq!(titles(&ws), ["[No Name]"], "{label}");
    }
}

#[test]
fn a_read_pending_at_renaming_opens_the_new_name() {
    let dir = project(&[]);
    write(&dir, "a", "alpha");
    let mut ws = tree_in(&dir);
    let loaded = read_before_it_changes(&mut ws, "a");
    press(&mut ws, " e");
    press(&mut ws, "R\x08b\n");

    deliver(&mut ws, loaded);
    run_effects(&mut ws);

    assert_eq!(titles(&ws), ["[No Name]", "b"]);
}

#[test]
fn deleting_a_file_opened_from_the_os_moves_on_to_the_next_one() {
    let dir = project(&["a", "b"]);
    let mut ws = tree_in(&dir);
    press(&mut ws, "\x1b");
    ws.open_from_os(None, vec![dir.0.join("a"), dir.0.join("b")]);
    let loaded = perform(ws.take_effects());
    press(&mut ws, " e");
    select(&mut ws, "a");
    press(&mut ws, "dy");

    deliver(&mut ws, loaded);
    run_effects(&mut ws);

    assert!(!titles(&ws).contains(&"a".to_string()), "{:?}", titles(&ws));
    assert!(titles(&ws).contains(&"b".to_string()), "{:?}", titles(&ws));
}

#[test]
fn the_new_entry_prompt_starts_with_the_selected_directory() {
    let dir = project(&["a/b/c/file"]);
    let mut ws = tree_in(&dir);
    press(&mut ws, "\n");
    assert_eq!(rows(&ws), ["▾ a/b/c", "  file"]);

    // 連結した行では、末尾のディレクトリになる。
    press(&mut ws, "a");
    assert_eq!(ws.command_line_text(), "a/b/c/");
    // そのまま確定すると、何も作らない。
    press(&mut ws, "\n");
    assert_eq!(status(&ws), "");

    press(&mut ws, "anew\n");
    assert!(dir.0.join("a/b/c/new").is_file());

    // ファイルの上では、同じディレクトリになる。途中の階層には、後ろを消して作れる。
    select(&mut ws, "a/b/c/file");
    press(&mut ws, "a\x08\x08Cargo.toml\n");
    assert!(dir.0.join("a/b/Cargo.toml").is_file());
}

#[test]
fn erasing_the_prefilled_directory_creates_at_the_root() {
    let dir = project(&["src/lib.rs"]);
    let mut ws = tree_in(&dir);

    press(&mut ws, "a\x08\x08\x08\x08README.md\n");

    assert!(dir.0.join("README.md").is_file());
    assert_eq!(rows(&ws), ["▸ src", "README.md"]);
    // ルート直下のファイルの上では、空で始まる。
    press(&mut ws, "a");
    assert_eq!(ws.command_line_text(), "");
    press(&mut ws, "\x1b");

    select(&mut ws, "src/");
    press(&mut ws, "amain.rs\n");
    assert!(dir.0.join("src/main.rs").is_file());
}

#[test]
fn tab_keys_switch_the_tab_of_the_last_pane_from_the_sidebar() {
    let dir = project(&["a", "b"]);
    let mut ws = tree_in(&dir);
    press(&mut ws, "\n e");
    select(&mut ws, "b");
    press(&mut ws, "\n e");

    for (keys, title) in [("gt", "a"), ("gT", "b")] {
        press(&mut ws, keys);
        assert_eq!(
            (ws.active_focus(), active_title(&ws).as_str()),
            (EDITOR, title),
            "{keys}"
        );
        press(&mut ws, " e");
    }

    ws.handle_key(KeyEvent::ctrl_char('6'));
    run_effects(&mut ws);
    assert_eq!(
        (ws.active_focus(), active_title(&ws).as_str()),
        (EDITOR, "a")
    );
}

#[test]
fn collapsing_the_widest_row_shrinks_the_horizontal_scroll() {
    let dir = project(&["d/a-file-name-that-does-not-fit-in-the-sidebar.txt"]);
    let mut ws = tree_in(&dir);
    press(&mut ws, "\n");
    ws.scroll_file_tree_by(0, 10_000.0);
    assert!(ws.file_tree().unwrap().scroll_left > 0.0);

    press(&mut ws, "h");

    assert_eq!(ws.file_tree().unwrap().scroll_left, 0.0);
}

#[cfg(unix)]
#[test]
fn unsaved_edits_survive_a_link_that_starts_pointing_at_them() {
    use std::os::unix::fs::symlink;

    let dir = project(&[]);
    write(&dir, "a/data", "a");
    write(&dir, "b/data", "b");
    symlink("a", dir.0.join("link")).unwrap();
    let mut ws = tree_in(&dir);
    press(&mut ws, "\x1b:e b/data\nAunsaved\x1b e");
    select(&mut ws, "link/");
    press(&mut ws, "\n");
    select(&mut ws, "link/data");
    // 一覧を読んだ後に、外部でリンク先が未保存のファイルのあるディレクトリに変わる。
    fs::remove_file(dir.0.join("link")).unwrap();
    symlink("b", dir.0.join("link")).unwrap();

    press(&mut ws, "dy");
    assert_eq!(read(&dir.0.join("b/data")), "b");
    assert_eq!(
        status(&ws),
        "Failed to delete link/data: an open document has unsaved changes"
    );

    select(&mut ws, "link/data");
    press(&mut ws, "R\x08\x08\x08\x08moved\n");
    assert!(dir.0.join("b/data").exists());
    assert!(!dir.0.join("b/moved").exists());
}

#[cfg(target_os = "macos")]
#[test]
fn renaming_onto_a_new_buffer_that_differs_only_in_case_is_refused() {
    let dir = project(&["a.txt"]);
    let mut ws = tree_in(&dir);
    press(&mut ws, "\x1b:e Draft.txt\n e");
    select(&mut ws, "a.txt");

    press(&mut ws, "R\x08\x08\x08\x08\x08draft.txt\n");

    assert!(dir.0.join("a.txt").exists());
    assert_eq!(
        status(&ws),
        "Failed to rename a.txt: file is open in another document"
    );
}

#[cfg(unix)]
#[test]
fn a_tab_follows_a_relative_link_that_moves_to_another_directory() {
    // リンク自体を移す場合と、リンクを含むディレクトリを移す場合。
    for (link, label, keys, moved, target) in [
        (
            "link",
            "link",
            "R\x08\x08\x08\x08sub/link\n",
            "sub/link",
            "sub/target",
        ),
        ("d/link", "d/", "R\x08sub/d\n", "sub/d/link", "sub/target"),
    ] {
        let dir = project(&[]);
        // 内容が同じため、再読み込みでは違いが分からない。
        write(&dir, "target", "same");
        write(&dir, "sub/target", "same");
        fs::create_dir_all(dir.0.join(link).parent().unwrap()).unwrap();
        let relative = if link == "link" {
            "target"
        } else {
            "../target"
        };
        std::os::unix::fs::symlink(relative, dir.0.join(link)).unwrap();
        let mut ws = tree_in(&dir);
        press(&mut ws, &format!("\x1b:e {link}\n e"));
        select(&mut ws, label);

        press(&mut ws, keys);

        let root = dir.0.canonicalize().unwrap();
        assert_eq!(
            ws.file().unwrap().canonical_path,
            root.join(target),
            "{moved}"
        );
        press(&mut ws, &format!("\x1b:e {target}\n"));
        assert_eq!(titles(&ws), ["link"], "{moved}");
    }
}

#[test]
fn quitting_waits_for_a_running_file_operation() {
    let dir = project(&["d/f"]);
    let mut ws = tree_in(&dir);
    type_keys(&mut ws, "dy");
    let running = ws.take_effects();

    assert!(!ws.request_quit());
    assert_eq!(
        status(&ws),
        "File operation in progress; quit after it finishes"
    );
    type_keys(&mut ws, "\x1b:qa!\n");
    assert!(!ws.should_quit());

    deliver(&mut ws, perform(running));
    assert!(ws.should_quit());
    assert!(ws.request_quit());
}

#[test]
fn a_failed_file_operation_cancels_the_waiting_quit() {
    let dir = project(&["a"]);
    let mut ws = tree_in(&dir);
    type_keys(&mut ws, "dy");
    let running = ws.take_effects();
    type_keys(&mut ws, "\x1b:qa!\n");
    // 実行する前に、対象がなくなる。
    fs::remove_file(dir.0.join("a")).unwrap();

    deliver(&mut ws, perform(running));

    assert!(!ws.should_quit());
    assert!(
        status(&ws).starts_with("Failed to delete a"),
        "{}",
        status(&ws)
    );
}

#[cfg(target_os = "macos")]
#[test]
fn a_file_opened_in_another_case_can_be_renamed_to_that_case() {
    // ファイルと、その中のファイルを開いているディレクトリ。
    for (file, opened, label, keys, renamed) in [
        (
            "README.md",
            "readme.md",
            "README.md",
            "R\x08\x08\x08\x08\x08\x08\x08\x08\x08readme.md\n",
            "readme.md",
        ),
        (
            "Docs/a.md",
            "docs/a.md",
            "Docs/",
            "R\x08\x08\x08\x08docs\n",
            "docs/a.md",
        ),
    ] {
        let dir = project(&[file]);
        let mut ws = tree_in(&dir);
        press(&mut ws, &format!("\x1b:e {opened}\n e"));
        select(&mut ws, label);

        press(&mut ws, keys);

        assert!(status(&ws).starts_with("Renamed "), "{}", status(&ws));
        let root = dir.0.canonicalize().unwrap();
        assert_eq!(ws.file().unwrap().canonical_path, root.join(renamed));
    }
}

#[cfg(target_os = "macos")]
#[test]
fn a_case_only_rename_is_refused_while_another_buffer_has_the_new_name() {
    let dir = project(&[]);
    let mut ws = tree_in(&dir);
    // まだないファイル名の無編集バッファを開いた後に、大文字小文字だけが違うファイルができる。
    press(&mut ws, "\x1b:e readme.md\n e");
    write(&dir, "README.md", "");
    press(&mut ws, "r");
    select(&mut ws, "README.md");

    press(&mut ws, "R\x08\x08\x08\x08\x08\x08\x08\x08\x08readme.md\n");

    assert_eq!(status(&ws), "Not renamed: readme.md is open");
}

#[test]
fn the_selection_stays_in_view_when_entries_appear_above_it() {
    // ignore対象の表示を切り替える場合と、外部で増えたファイルを読み直す場合。
    for (added, hidden_first, key) in [(&[][..], ".", "."), (&["a", "b"][..], "", "r")] {
        let dir = project(&["a0/x", "b0/x", "c", "d", "e"]);
        write(&dir, ".gitignore", "a0/\nb0/\n");
        let mut ws = tree_in(&dir);
        press(&mut ws, hidden_first);
        ws.set_file_tree_viewport(3, 8.0);
        select(&mut ws, "e");
        for name in added {
            write(&dir, name, "");
        }

        press(&mut ws, key);

        let view = ws.file_tree().unwrap();
        let index = view.selected.unwrap();
        assert_eq!(view.rows[index].name, "e", "{key}");
        assert!(index >= 3, "{key}: {:?}", rows(&ws));
        assert!(
            (view.scroll_top..view.scroll_top + 3).contains(&index),
            "{key}: row {index} with the list scrolled to {}",
            view.scroll_top
        );
    }
}
