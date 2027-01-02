//! ファイルツリー、ファイル検索、Grep、横断置換で共有する除外規則（ADR-0059）の振る舞い。

use super::Workspace;
use super::editing_tests::{TempDir, press, run_effects};
use super::file_tree_tests::{expand_all, marked_rows, rows};
use super::lifecycle_tests::{edit, status, text};
use super::picker_tests::{labels, project, write};
use crate::Overlay;

fn configured(dir: &TempDir, config: &str) -> Workspace {
    let mut ws = Workspace::new_in_directory(&dir.0);
    ws.load_startup_config(Ok(Some(config.to_string())));
    ws
}

fn tree(ws: &mut Workspace) -> Vec<String> {
    press(ws, " e");
    let rows = rows(ws);
    press(ws, " e");
    rows
}

fn file_picker(ws: &mut Workspace) -> Vec<String> {
    press(ws, " f");
    let mut found = labels(ws);
    press(ws, "\x1b");
    found.sort();
    found
}

/// `needle` を含むファイル。
fn grep(ws: &mut Workspace, needle: &str) -> Vec<String> {
    press(ws, " /");
    ws.commit_text_input(needle);
    run_effects(ws);
    let mut found: Vec<String> = labels(ws)
        .iter()
        .map(|label| label.split(':').next().unwrap().to_string())
        .collect();
    press(ws, "\x1b");
    found.sort();
    found.dedup();
    found
}

/// `needle` を置き換えるプレビューのファイル。プレビューは適用せずに閉じる。
fn replaced(ws: &mut Workspace, needle: &str) -> Vec<String> {
    press(ws, &format!(":replace/{needle}/x\n"));
    assert_eq!(
        ws.overlay(),
        Some(Overlay::ReplacePreview),
        "{}",
        status(ws)
    );
    let preview = ws.replace_preview().unwrap();
    let files = preview
        .files
        .iter()
        .map(|file| file.label.clone())
        .collect();
    press(ws, "\x1b");
    files
}

#[test]
fn managed_files_are_left_out_everywhere_but_can_still_be_opened() {
    let dir = project(&[]);
    let kept = [
        ".agents/skill.md",
        ".envrc",
        ".github/ci.yml",
        "src/main.rs",
    ];
    let managed = [
        ".DS_Store",
        ".git/config",
        ".hg/store",
        ".jj/repo",
        ".svn/entries",
        "src/.DS_Store",
        "src/Thumbs.db",
    ];
    for name in kept.into_iter().chain(managed) {
        write(&dir, name, "needle\n");
    }
    let mut ws = Workspace::new_in_directory(&dir.0);

    assert_eq!(tree(&mut ws), ["▸ .agents", "▸ .github", "▸ src", ".envrc"]);
    assert_eq!(file_picker(&mut ws), kept);
    assert_eq!(grep(&mut ws, "needle"), kept);
    assert_eq!(replaced(&mut ws, "needle"), kept);
    edit(&mut ws, &dir.0.join(".DS_Store"));
    assert_eq!(text(&ws), "needle");
}

#[test]
fn git_metadata_is_left_out_whatever_the_files_setting_says() {
    let dir = project(&[]);
    // 作業ツリーやサブモジュールの `.git` はファイル。
    for name in [".git/config", "kept.txt", "sub/.git", "sub/kept.txt"] {
        write(&dir, name, "needle\n");
    }
    for config in [
        "[files]\nexclude = []\n",
        "[files]\nexclude = ['build']\n",
        "[files]\nexclude = ['...', '!.git', '!**/.git', '!**/.git/**']\n",
        "[search]\nexclude = ['!**/.git', '!**/.git/**']\n",
    ] {
        let mut ws = configured(&dir, config);
        // まだない文書も対象にしない。
        edit(&mut ws, &dir.0.join(".git/new.txt"));
        press(&mut ws, "ineedle\x1b");

        press(&mut ws, " e");
        expand_all(&mut ws);
        assert_eq!(rows(&ws), ["▾ sub", "  kept.txt", "kept.txt"], "{config}");
        press(&mut ws, " e");
        let searched = ["kept.txt", "sub/kept.txt"];
        assert_eq!(file_picker(&mut ws), searched, "{config}");
        assert_eq!(grep(&mut ws, "needle"), searched, "{config}");
        assert_eq!(replaced(&mut ws, "needle"), searched, "{config}");
        edit(&mut ws, &dir.0.join(".git/config"));
        assert_eq!(text(&ws), "needle", "{config}");
    }
}

/// 検索ルートが `.git` の中にある場合は、どの一覧にも何も出さない。明示的に開くことはできる。
#[cfg(unix)]
#[test]
fn nothing_is_listed_or_searched_from_inside_a_git_directory() {
    let dir = project(&[]);
    for name in [
        ".git/COMMIT_EDITMSG",
        ".git/config",
        ".git/hooks/pre-commit",
    ] {
        write(&dir, name, "needle\n");
    }
    std::os::unix::fs::symlink(".git", dir.0.join("metadata")).unwrap();
    // 起動引数のファイルの親が検索ルートになる。リンクで指した場合も含む。
    for file in [
        ".git/COMMIT_EDITMSG",
        ".git/hooks/pre-commit",
        "metadata/config",
    ] {
        let file = dir.0.join(file);
        let mut ws = Workspace::new();
        ws.open_launch_file(&file, None, None);
        run_effects(&mut ws);
        assert_eq!(text(&ws), "needle", "{file:?}");
        // 開いている文書と、まだない文書の未保存の本文も対象にしない。
        press(&mut ws, "ineedle \x1b");
        edit(&mut ws, &file.with_file_name("new.txt"));
        press(&mut ws, "ineedle\x1b");

        assert_eq!(tree(&mut ws), Vec::<String>::new(), "{file:?}");
        assert_eq!(file_picker(&mut ws), Vec::<String>::new(), "{file:?}");
        assert_eq!(grep(&mut ws, "needle"), Vec::<String>::new(), "{file:?}");
        press(&mut ws, ":replace/needle/x\n");
        assert_eq!(ws.overlay(), None, "{file:?}");
        assert_eq!(status(&ws), "No matches for needle", "{file:?}");
    }
}

/// シンボリックリンクは、解決先も共通除外と `.git` の保護で判定する。
#[cfg(unix)]
#[test]
fn links_are_left_out_when_their_targets_are_excluded() {
    use std::os::unix::fs::symlink;

    let dir = project(&[]);
    let outside = project(&[]);
    let other = write(&outside, ".git/config", "needle\n");
    write(&dir, ".git/config", "needle\n");
    write(&dir, "data/open.txt", "\n");
    write(&dir, "data/secret/key.txt", "needle\n");
    write(&dir, "private/key.txt", "needle\n");
    write(&dir, "kept.txt", "needle\n");
    for (target, link) in [
        (".git/config", "config-link"),
        (".git", "metadata"),
        (".git/missing", "broken"),
        ("private/key.txt", "key-link"),
        ("private", "vault"),
        ("data", "out"),
        ("kept.txt", "kept-link"),
    ] {
        symlink(target, dir.0.join(link)).unwrap();
    }
    symlink(other, dir.0.join("other-config")).unwrap();
    let mut ws = configured(
        &dir,
        "[files]\nexclude = ['...', 'private', 'data/secret']\n",
    );
    // まだない文書は、リンクの解決先で判定する。
    for name in ["metadata/new.txt", "vault/new.txt", "new.txt"] {
        edit(&mut ws, &dir.0.join(name));
        press(&mut ws, "ineedle\x1b");
    }

    press(&mut ws, " e");
    expand_all(&mut ws);
    assert_eq!(
        rows(&ws),
        [
            "▾ data",
            "  open.txt",
            "▾ out",
            "  open.txt",
            "kept-link",
            "kept.txt",
        ]
    );
    press(&mut ws, " e");
    assert_eq!(
        file_picker(&mut ws),
        ["data/open.txt", "kept-link", "kept.txt"]
    );
    assert_eq!(
        grep(&mut ws, "needle"),
        ["kept-link", "kept.txt", "new.txt"]
    );
    assert_eq!(replaced(&mut ws, "needle"), ["kept.txt", "new.txt"]);
    edit(&mut ws, &dir.0.join("config-link"));
    assert_eq!(text(&ws), "needle");
}

/// ワークスペースの外を指すリンクは、解決先を、どの階層でも一致する `[files].exclude` で照合する。
/// ワークスペースを基準にした指定と、ワークスペースと共通の上位ディレクトリは照合しない。
#[cfg(unix)]
#[test]
fn links_leaving_the_workspace_are_left_out_by_globs_that_match_at_any_depth() {
    use std::os::unix::fs::symlink;

    let outer = project(&[]);
    for name in ["client.pem", ".DS_Store", "private/key.txt"] {
        write(&outer, &format!("build/shared/{name}"), "needle\n");
    }
    write(&outer, "build/shared/notes.txt", "shared\n");
    write(&outer, "build/work/kept.txt", "needle\n");
    let root = outer.0.join("build/work");
    for (target, link) in [
        ("../shared/client.pem", "credentials"),
        ("../shared/.DS_Store", "finder"),
        ("../shared/private", "vault"),
        ("../shared/notes.txt", "notes"),
    ] {
        symlink(target, root.join(link)).unwrap();
    }
    let mut ws = Workspace::new_in_directory(&root);
    ws.load_startup_config(Ok(Some(
        "[files]\nexclude = ['...', '**/*.pem', 'private/', 'build', '/shared', 'shared/*']\n"
            .to_string(),
    )));

    press(&mut ws, " e");
    assert_eq!(rows(&ws), ["kept.txt", "notes"]);
    press(&mut ws, " e");
    assert_eq!(file_picker(&mut ws), ["kept.txt", "notes"]);
    assert_eq!(grep(&mut ws, "needle"), ["kept.txt"]);
    // ワークスペースの外を指すリンクに一致があると、置換は拒否されてプレビューにならない。
    assert_eq!(replaced(&mut ws, "needle"), ["kept.txt"]);
}

/// ワークスペースの外を指すディレクトリのリンクは、展開した配下も解決先を照合する。
#[cfg(unix)]
#[test]
fn entries_under_a_link_leaving_the_workspace_are_matched_where_they_resolve() {
    let outer = project(&[]);
    for name in [
        "client.pem",
        "notes.txt",
        "private/key.txt",
        "sub/readme.md",
        "sub/server.pem",
    ] {
        write(&outer, &format!("shared/{name}"), "");
    }
    write(&outer, "work/kept.txt", "");
    let root = outer.0.join("work");
    std::os::unix::fs::symlink("../shared", root.join("alias")).unwrap();
    let mut ws = Workspace::new_in_directory(&root);
    ws.load_startup_config(Ok(Some(
        "[files]\nexclude = ['...', '**/shared/*.pem', '**/shared/private', '**/shared/sub/*.pem']\n"
            .to_string(),
    )));

    press(&mut ws, " e");
    expand_all(&mut ws);

    assert_eq!(
        rows(&ws),
        [
            "▾ alias",
            "  ▾ sub",
            "    readme.md",
            "  notes.txt",
            "kept.txt"
        ]
    );
}

/// `.git` がファイルの場合も `info/exclude` を適用する。作業ツリーは `commondir` が指すディレクトリ、
/// サブモジュールのように `commondir` がなければ `gitdir` のものを使う。相対パスの `gitdir:` は、
/// プロセスのカレントディレクトリに関係なく解決する。
#[test]
fn info_exclude_behind_a_relative_gitdir_applies_everywhere() {
    for (gitdir, commondir) in [
        ("../repository.git/worktrees/wt", Some("../..\n")),
        ("../repository.git", None),
    ] {
        let outer = project(&[]);
        write(&outer, "repository.git/info/exclude", "excluded*\n");
        if let Some(commondir) = commondir {
            write(&outer, "repository.git/worktrees/wt/commondir", commondir);
        }
        write(&outer, "work/.git", &format!("gitdir: {gitdir}\n"));
        for name in ["excluded.txt", "kept.txt", "sub/excluded.txt"] {
            write(&outer, &format!("work/{name}"), "needle\n");
        }
        let root = outer.0.join("work");
        let mut ws = Workspace::new_in_directory(&root);
        for name in ["excluded-new.txt", "new.txt"] {
            edit(&mut ws, &root.join(name));
            press(&mut ws, "ineedle\x1b");
        }

        press(&mut ws, " e");
        expand_all(&mut ws);
        assert_eq!(
            marked_rows(&ws),
            ["▾ sub", "  excluded.txt ~", "excluded.txt ~", "kept.txt"],
            "{gitdir}"
        );
        press(&mut ws, " e");
        assert_eq!(file_picker(&mut ws), ["kept.txt"], "{gitdir}");
        assert_eq!(grep(&mut ws, "needle"), ["kept.txt", "new.txt"], "{gitdir}");
        assert_eq!(
            replaced(&mut ws, "needle"),
            ["kept.txt", "new.txt"],
            "{gitdir}"
        );
    }
}

#[test]
fn search_and_tree_settings_leave_out_only_their_own_targets() {
    let dir = project(&[]);
    for name in ["assets/logo.txt", "docs/guide.md", "main.rs"] {
        write(&dir, name, "needle\n");
    }
    let mut ws = configured(
        &dir,
        "[file_tree]\nexclude = ['assets']\n[search]\nexclude = ['docs/**']\n",
    );

    assert_eq!(tree(&mut ws), ["▸ docs", "main.rs"]);
    let searched = ["assets/logo.txt", "main.rs"];
    assert_eq!(file_picker(&mut ws), searched);
    assert_eq!(grep(&mut ws, "needle"), searched);
    assert_eq!(replaced(&mut ws, "needle"), searched);
}

#[test]
fn unsaved_documents_follow_the_same_rules_as_the_files_on_disk() {
    let dir = project(&[]);
    write(&dir, ".gitignore", "*.log\n");
    write(&dir, "vendor/edited.txt", "\n");
    let mut ws = configured(
        &dir,
        "[files]\nexclude = ['...', 'private']\n[search]\nexclude = ['vendor']\n",
    );
    // 保存していない本文だけが `needle` を含む、既存のファイルとまだないファイル。
    for name in [
        "vendor/edited.txt",
        "vendor/new.txt",
        "private/new.txt",
        "new.log",
        "new.txt",
    ] {
        edit(&mut ws, &dir.0.join(name));
        press(&mut ws, "ineedle\x1b");
    }

    assert_eq!(grep(&mut ws, "needle"), ["new.txt"]);
    assert_eq!(replaced(&mut ws, "needle"), ["new.txt"]);
}

/// セクションがテーブルではない場合は、検索は既定値で続け、横断置換だけを拒否する。
#[test]
fn a_replace_is_refused_while_an_exclude_section_is_not_a_table() {
    let dir = project(&[]);
    write(&dir, "docs/b.txt", "needle\n");
    for config in [
        "[[search]]\nexclude = ['docs']\n",
        "[[files]]\nexclude = ['docs']\n",
        "search = 'docs'\n",
        "files = 'docs'\n",
    ] {
        let mut ws = configured(&dir, config);

        press(&mut ws, ":replace/needle/x\n");

        assert_eq!(ws.overlay(), None, "{config}");
        assert!(
            status(&ws).starts_with(
                "Replace canceled, nothing changed: invalid exclude setting in config:"
            ),
            "{config}: {}",
            status(&ws)
        );
        assert_eq!(grep(&mut ws, "needle"), ["docs/b.txt"], "{config}");
        assert_eq!(tree(&mut ws), ["▸ docs"], "{config}");
    }
}

#[test]
fn a_replace_is_refused_while_an_exclude_setting_cannot_be_read() {
    let dir = project(&[]);
    for name in ["a.txt", "docs/b.txt", "out/c.txt"] {
        write(&dir, name, "needle\n");
    }
    for config in [
        "[search]\nexclude = ['docs', '{out']\n",
        "[files]\nexclude = ['...', 'docs', '[']\n",
        "[search]\nexclude = ['docs']\n[files]\nexclude = 'out'\n",
    ] {
        let mut ws = configured(&dir, config);

        press(&mut ws, ":replace/needle/x\n");

        assert_eq!(ws.overlay(), None, "{config}");
        assert!(
            status(&ws).starts_with(
                "Replace canceled, nothing changed: invalid exclude setting in config:"
            ),
            "{config}: {}",
            status(&ws)
        );
        // 解析できた指定は、検索に反映する。
        assert!(
            !grep(&mut ws, "needle").contains(&"docs/b.txt".to_string()),
            "{config}"
        );
    }
}
