//! 起動時の設定の反映と `:reload-config`（ADR-0018、ADR-0009）の振る舞い。
//!
//! 設定ファイルは呼び出し側が読むため、内容を [`WorkspaceEvent`] として渡す。

use std::path::PathBuf;

use super::Workspace;
use super::editing_tests::{TempDir, open, press, run_effects, type_keys};
use super::git_tests::porcelain;
use super::lifecycle_tests::{edit, status, text};
use crate::effect::RequestId;
use crate::{TaskSlot, WorkspaceEffect, WorkspaceEvent, parse_git_status, parse_unified_diff};

pub(super) const CONFIG_PATH: &str = "/config/gledit/config.toml";

fn configured(config: &str) -> Workspace {
    let mut ws = Workspace::new();
    ws.set_config_path(Some(PathBuf::from(CONFIG_PATH)));
    ws.load_startup_config(Ok(Some(config.to_string())));
    ws
}

/// `:reload-config` を実行し、読み込みの要求の識別子を返す。
pub(super) fn request_reload(ws: &mut Workspace) -> RequestId {
    type_keys(ws, ":reload-config\n");
    let requests: Vec<RequestId> = ws
        .take_effects()
        .into_iter()
        .filter_map(|effect| match effect {
            WorkspaceEffect::LoadConfig { request, path } => {
                assert_eq!(path, PathBuf::from(CONFIG_PATH));
                Some(request)
            }
            effect => {
                if let Some(event) = effect.run() {
                    ws.handle_event(event);
                }
                None
            }
        })
        .collect();
    let [request] = requests[..] else {
        panic!("expected one request: {requests:?}");
    };
    request
}

pub(super) fn finish(ws: &mut Workspace, request: RequestId, result: Result<Option<&str>, &str>) {
    ws.handle_event(WorkspaceEvent::ConfigLoaded {
        request,
        result: result
            .map(|text| text.map(str::to_string))
            .map_err(str::to_string),
    });
}

pub(super) fn reload(ws: &mut Workspace, config: &str) {
    let request = request_reload(ws);
    finish(ws, request, Ok(Some(config)));
}

/// `:fmt` で要求されるフォーマッタのプログラム名と引数。要求されなければ `None`。
fn requested_formatter(ws: &mut Workspace) -> Option<(String, Vec<String>)> {
    type_keys(ws, ":fmt\n");
    ws.take_effects()
        .into_iter()
        .find_map(|effect| match effect {
            WorkspaceEffect::FormatDocument { formatter, .. } => {
                Some((formatter.program, formatter.args))
            }
            _ => None,
        })
}

#[test]
fn the_startup_config_sets_the_indent_of_unnamed_and_opened_documents() {
    let dir = TempDir::new();
    let go = dir.file("main.go", "");
    let mut ws = configured(
        r#"
        [editor]
        indent = { width = 2 }

        [languages.go]
        indent = { style = "spaces", width = 8 }
        "#,
    );
    assert_eq!(ws.status_message(), None);

    press(&mut ws, "i\tx\x1b");
    assert_eq!(text(&ws), "  x");
    assert_eq!(ws.tab_width(), 2);

    edit(&mut ws, &go);
    press(&mut ws, "i\tx\x1b");
    assert_eq!(text(&ws), "        x");
    assert_eq!(ws.tab_width(), 8);
}

#[test]
fn reload_config_is_read_by_the_caller_on_its_own_slot() {
    let mut ws = configured("");

    type_keys(&mut ws, ":reload-config\n");
    let mut effects = ws.take_effects();

    assert_eq!(effects.len(), 1, "{effects:?}");
    let effect = effects.remove(0);
    assert_eq!(effect.slot(), Some(TaskSlot::LoadConfig));
    assert!(effect.request().is_some());
    assert!(effect.run().is_none());
}

#[test]
fn reload_updates_the_indent_and_formatter_of_every_open_document() {
    let dir = TempDir::new();
    let go = dir.file("main.go", "");
    let rust = dir.file("lib.rs", "");
    let mut ws = configured("");
    edit(&mut ws, &go);
    edit(&mut ws, &rust);
    assert_eq!(requested_formatter(&mut ws), None);

    reload(
        &mut ws,
        r#"
        [languages.go]
        indent = { width = 8 }
        formatter = { program = "goimports", args = ["-local", "example.com"] }

        [languages.rust]
        indent = { width = 2 }
        formatter = { program = "rustfmt" }
        "#,
    );

    assert_eq!(status(&ws), "Config reloaded");
    assert_eq!(ws.tab_width(), 2);
    assert_eq!(
        requested_formatter(&mut ws),
        Some(("rustfmt".to_string(), Vec::new()))
    );
    edit(&mut ws, &go);
    assert_eq!(ws.tab_width(), 8);
    assert_eq!(
        requested_formatter(&mut ws),
        Some((
            "goimports".to_string(),
            vec!["-local".to_string(), "example.com".to_string()]
        ))
    );

    reload(&mut ws, "[languages.go]\nformatter = { enabled = false }");

    assert_eq!(ws.tab_width(), 4);
    assert_eq!(requested_formatter(&mut ws), None);
    assert_eq!(status(&ws), "No formatter configured for main.go");
}

#[test]
fn only_the_latest_reload_is_applied() {
    let mut ws = configured("");
    let revision = ws.config_revision();

    let first = request_reload(&mut ws);
    let second = request_reload(&mut ws);
    finish(&mut ws, first, Ok(Some("[editor]\nfont_size = 30")));

    assert_eq!(ws.config().editor.font_size, 14.0);
    assert_eq!(ws.config_revision(), revision);

    finish(&mut ws, second, Ok(Some("[editor]\nfont_size = 20")));
    finish(&mut ws, second, Ok(Some("[editor]\nfont_size = 30")));

    assert_eq!(ws.config().editor.font_size, 20.0);
    assert_eq!(ws.config_revision(), revision + 1);
}

#[test]
fn a_file_that_cannot_be_applied_keeps_the_previous_settings() {
    let mut ws = configured("[editor]\nfont_size = 20");
    let revision = ws.config_revision();

    reload(&mut ws, "[editor]\nfont_size = ");
    let message = status(&ws);
    assert!(message.starts_with("Config error: line 2: "), "{message}");
    assert!(
        message.ends_with("(keeping previous settings)"),
        "{message}"
    );

    let request = request_reload(&mut ws);
    finish(&mut ws, request, Err("config.toml: permission denied"));
    assert_eq!(
        status(&ws),
        "Config error: config.toml: permission denied (keeping previous settings)"
    );

    assert_eq!(ws.config().editor.font_size, 20.0);
    assert_eq!(ws.config_revision(), revision);
}

#[test]
fn a_broken_file_at_startup_uses_the_defaults_and_warns() {
    let ws = configured("editor = [");

    let message = status(&ws);
    assert!(message.starts_with("Config error: line 1: "), "{message}");
    assert!(message.ends_with("(using defaults)"), "{message}");
    assert_eq!(ws.config(), &crate::Config::default());
}

#[test]
fn invalid_values_are_warned_and_the_valid_ones_are_applied() {
    let mut ws = configured("");

    reload(
        &mut ws,
        "[editor]\nfont_size = 0\nfoo = 1\nline_height = 40",
    );

    assert_eq!(
        status(&ws),
        "Config: editor.font_size must be a number from 6 to 72; unknown key editor.foo"
    );
    assert_eq!(ws.config().editor.line_height, 40.0);

    ws.add_config_warning("font \"X\" is not installed");
    assert_eq!(
        status(&ws),
        "Config: editor.font_size must be a number from 6 to 72; unknown key editor.foo; \
         font \"X\" is not installed"
    );
}

#[test]
fn a_missing_file_uses_the_defaults_without_a_warning() {
    let mut ws = Workspace::new();
    ws.set_config_path(Some(PathBuf::from(CONFIG_PATH)));
    ws.load_startup_config(Ok(None));
    assert_eq!(ws.status_message(), None);

    reload(&mut ws, "[editor]\nindent = { width = 2 }");
    assert_eq!(ws.tab_width(), 2);
    let request = request_reload(&mut ws);
    finish(&mut ws, request, Ok(None));

    assert_eq!(ws.tab_width(), 4);
    assert_eq!(
        status(&ws),
        "Config reloaded (no config file; using defaults)"
    );
}

#[test]
fn reload_without_a_config_path_reports_it() {
    let mut ws = Workspace::new();

    type_keys(&mut ws, ":reload-config\n");

    assert!(ws.take_effects().is_empty());
    assert_eq!(
        status(&ws),
        "No config file path (set HOME or GLEDIT_CONFIG)"
    );
}

#[test]
fn the_startup_warning_survives_opening_a_new_file_until_the_user_acts() {
    let dir = TempDir::new();
    let path = dir.0.join("new.txt");
    let mut ws = Workspace::new();
    ws.open_launch_file(&path, None, None);
    ws.load_startup_config(Ok(Some("foo = 1".to_string())));
    run_effects(&mut ws);

    assert_eq!(
        status(&ws),
        format!("Config: unknown key foo  |  [New File] {}", path.display())
    );

    let other = dir.0.join("other.txt");
    edit(&mut ws, &other);
    assert_eq!(status(&ws), format!("[New File] {}", other.display()));
}

#[test]
fn naming_an_unnamed_buffer_uses_the_configured_indent_of_the_new_name() {
    let dir = TempDir::new();
    let mut ws = configured("[languages.go]\nindent = { width = 8 }");

    press(&mut ws, &format!(":w {}\n", dir.0.join("new.go").display()));

    assert_eq!(ws.tab_width(), 8);
}

#[test]
fn a_document_opened_by_path_uses_the_configured_indent() {
    let dir = TempDir::new();
    let path = dir.file("flake.nix", "");
    let mut ws = open(&path, None, None);
    ws.set_config_path(Some(PathBuf::from(CONFIG_PATH)));
    assert_eq!(ws.tab_width(), 2);

    reload(&mut ws, "[languages.nix]\nindent = { width = 4 }");

    assert_eq!(ws.tab_width(), 4);
}

#[test]
fn the_diff_view_uses_the_configured_tab_width() {
    let dir = TempDir::new();
    let mut ws = Workspace::new_in_directory(&dir.0);
    ws.load_startup_config(Ok(Some(
        "[languages.go]\nindent = { width = 8 }".to_string(),
    )));

    type_keys(&mut ws, " g");
    for effect in ws.take_effects() {
        let WorkspaceEffect::LoadGitStatus { request, .. } = effect else {
            continue;
        };
        ws.handle_event(WorkspaceEvent::GitStatusLoaded {
            request,
            result: Ok(parse_git_status(
                dir.0.clone(),
                &porcelain("main", " M main.go\0"),
            )),
        });
    }
    for effect in ws.take_effects() {
        let WorkspaceEffect::LoadGitDiff { request, .. } = effect else {
            continue;
        };
        ws.handle_event(WorkspaceEvent::GitDiffLoaded {
            request,
            result: Ok(parse_unified_diff(
                b"@@ -1 +1 @@\n-\t\t\t\t\ta\n+\t\t\t\t\tb\n",
                100,
            )),
        });
    }

    assert_eq!(ws.git_view().expect("the git view").tab_width, 8);

    ws.set_config_path(Some(PathBuf::from(CONFIG_PATH)));
    press(&mut ws, "\t");
    ws.set_git_viewport(10, 20);
    ws.scroll_git_diff_by(0, 1000);
    let wide = ws.git_view().expect("the git view").scroll_left;

    // Gitビューはコマンドを受け付けないため、閉じてから再読み込みする。
    press(&mut ws, "q");
    reload(&mut ws, "[languages.go]\nindent = { width = 2 }");
    type_keys(&mut ws, " g");

    // タブ幅を狭めると行が短くなるため、本文が表示範囲の左に出ないように戻す。
    let view = ws.git_view().expect("the git view");
    assert_eq!(view.tab_width, 2);
    assert!(view.scroll_left < wide, "{} {wide}", view.scroll_left);
}

/// 2つのタブを開き、1つ目を表示する。
fn two_tabs(first: (&str, &str), second: (&str, &str)) -> (TempDir, Workspace) {
    let dir = TempDir::new();
    let first = dir.file(first.0, first.1);
    let second = dir.file(second.0, second.1);
    let mut ws = configured("");
    edit(&mut ws, &first);
    edit(&mut ws, &second);
    press(&mut ws, "gt");
    (dir, ws)
}

fn assert_cursor_is_within(ws: &Workspace, lines: usize) {
    let head = ws.view().selection().head;
    let line = ws.document().buffer().byte_to_point(head).line;
    let top = ws.view().scroll_top_line();
    assert!((top..top + lines).contains(&line), "line {line}, top {top}");
}

#[test]
fn after_a_resize_a_hidden_tab_that_showed_its_cursor_follows_it_on_return() {
    let long = "line\n".repeat(100);
    let (_dir, mut ws) = two_tabs(("a.txt", &long), ("b.txt", &long));
    press(&mut ws, "15j");
    ws.follow_cursor(20, 80);
    press(&mut ws, "gt");
    ws.follow_cursor(20, 80);
    // 2つ目のタブは、カーソルから離れた位置を読んでいる。
    ws.scroll_by_lines(40);

    reload(&mut ws, "[editor]\nfont_size = 28");
    ws.refit_views();
    ws.follow_cursor(10, 80);

    assert_eq!(ws.view().scroll_top_line(), 40);
    press(&mut ws, "gt");
    ws.follow_cursor(10, 80);
    assert_cursor_is_within(&ws, 10);
}

#[test]
fn a_resize_keeps_the_horizontal_position_of_a_view_scrolled_away_from_its_cursor() {
    let mut ws = configured("");
    press(&mut ws, &format!("i{}\x1b0", "a".repeat(200)));
    ws.follow_cursor(10, 40);
    ws.scroll_horizontally_by(60, 10, 40);
    let left = ws.view().scroll_left_column();

    reload(&mut ws, "[editor]\nfont_size = 28");
    ws.refit_views();
    ws.follow_cursor(5, 20);

    assert_eq!(ws.view().scroll_left_column(), left);
}

#[test]
fn a_tab_width_change_follows_only_the_cursors_that_were_shown() {
    let indented = "\t\t\tx\n".repeat(100);
    for (scrolled, expected_top) in [(0, 0), (40, 40)] {
        let (_dir, mut ws) = two_tabs(("a.go", &indented), ("b.txt", ""));
        press(&mut ws, "$");
        ws.follow_cursor(20, 20);
        ws.scroll_by_lines(scrolled);
        press(&mut ws, "gt");

        reload(&mut ws, "[languages.go]\nindent = { width = 8 }");
        press(&mut ws, "gt");
        ws.follow_cursor(20, 20);

        assert_eq!(ws.view().scroll_top_line(), expected_top, "{scrolled}");
        // 表示していたカーソルは表示列24へ移るため、横へも追従する。
        assert_eq!(
            ws.view().scroll_left_column().0 > 0,
            scrolled == 0,
            "{scrolled}"
        );
    }
}

#[test]
fn a_narrower_tab_width_keeps_the_horizontal_position_within_the_line() {
    let line = format!("{}x\n", "\t".repeat(20));
    let (_dir, mut ws) = two_tabs(("a.go", &line), ("b.go", &line));
    reload(&mut ws, "[languages.go]\nindent = { width = 8 }");
    for _ in 0..2 {
        ws.follow_cursor(10, 40);
        ws.scroll_horizontally_by(1000, 10, 40);
        assert!(ws.view().scroll_left_column().0 > 81);
        press(&mut ws, "gt");
    }

    reload(&mut ws, "[languages.go]\nindent = { width = 4 }");

    // 表示中のタブと、表示していなかったタブの両方で確かめる。行は81列になる。
    for tab in 0..2 {
        ws.follow_cursor(10, 40);
        let left = ws.view().scroll_left_column();
        assert!(left.0 > 0 && left.0 < 81, "tab {tab}: {left:?}");
        ws.scroll_horizontally_by(1000, 10, 40);
        assert_eq!(ws.view().scroll_left_column(), left, "tab {tab}");
        press(&mut ws, "gt");
    }
}

#[test]
fn a_wider_viewport_after_a_resize_keeps_the_horizontal_position_within_the_line() {
    let mut ws = configured("");
    press(&mut ws, &format!("i{}\x1b0", "a".repeat(100)));
    ws.follow_cursor(10, 40);
    ws.scroll_horizontally_by(1000, 10, 40);

    reload(&mut ws, "[editor]\nfont_size = 8");
    ws.refit_views();
    ws.follow_cursor(10, 80);

    let left = ws.view().scroll_left_column();
    ws.scroll_horizontally_by(1000, 10, 80);
    assert_eq!(ws.view().scroll_left_column(), left);
    assert!(left.0 > 0 && left.0 < 40, "{left:?}");
}

#[test]
fn reload_changes_the_comment_prefix_used_by_gc() {
    let dir = TempDir::new();
    let rust = dir.file("lib.rs", "x");
    let mut ws = configured("");
    edit(&mut ws, &rust);

    reload(&mut ws, "[languages.rust]\ncomment_prefix = \"#\"\n");
    press(&mut ws, "gcc");
    assert_eq!(text(&ws), "# x");
    press(&mut ws, "gcc");

    reload(&mut ws, "[languages.rust]\ncomment_prefix = \"\"\n");
    press(&mut ws, "gcc");
    assert_eq!(text(&ws), "x");

    reload(&mut ws, "");
    press(&mut ws, "gcc");
    assert_eq!(text(&ws), "// x");
}
