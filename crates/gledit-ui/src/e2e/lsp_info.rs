//! `:lsp-info`（ADR-0061）の表示。言語サーバーは、偽の `direnv` が用意する環境（ADR-0063）で
//! 探す。

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::Duration;

use gledit_core::{LspServerState, PopupKind, Workspace};
use gpui::{AppContext as _, Modifiers};

use super::harness::{E2eHarness, temp_dir, write_mock_server};
use crate::command_env::{CommandEnv, CommandEnvSource};

pub(super) const SCENARIOS: &[(&str, fn())] = &[("e2e_lsp_info", e2e_lsp_info)];

fn write_script(path: &Path, body: &str) {
    std::fs::create_dir_all(path.parent().expect("a parent directory"))
        .expect("create a directory");
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).expect("write a command");
    let executable = std::fs::Permissions::from_mode(0o755);
    std::fs::set_permissions(path, executable).expect("make the command executable");
}

/// `direnv` を有効にして、`project` の `main.go` を `server` で開く。`direnv` は `direnv_body` を
/// 実行する。
fn open(temp: &Path, server: &str, direnv_body: &str) -> E2eHarness {
    let project = temp.join("project");
    write_script(&temp.join("bin/direnv"), direnv_body);
    std::fs::create_dir_all(&project).expect("create the project");
    std::fs::write(project.join(".envrc"), "use flake\n").expect("write .envrc");
    std::fs::write(project.join("go.mod"), "module example\n").expect("write go.mod");
    let source = project.join("main.go");
    std::fs::write(&source, "package main\n\nfunc main() {}\n").expect("write main.go");

    let parent = std::env::var_os("PATH").unwrap_or_default();
    let dirs = std::iter::once(temp.join("bin")).chain(std::env::split_paths(&parent));
    let path = std::env::join_paths(dirs).expect("join PATH");
    let env = CommandEnv::new([("PATH".into(), path)].into());

    let mut workspace = Workspace::new_in_directory(&project);
    workspace.load_startup_config(Ok(Some(format!(
        "[env]\ndirenv = true\n[languages.go]\nlsp = {{ program = '{server}' }}\n"
    ))));
    workspace.open_path(&source, None, None);
    let harness = E2eHarness::launch_with_env(
        workspace,
        true,
        CommandEnvSource::Ready(env),
        900.0,
        600.0,
        None,
    );
    // `direnv` と言語サーバーは別のスレッドで実行するため、実時間で待つ。
    harness.cx.allow_parking();
    harness
}

fn wait_for_state(harness: &mut E2eHarness, state: LspServerState) {
    let current = |harness: &E2eHarness| {
        harness.cx.read_entity(&harness.view, |view, _| {
            view.workspace
                .language_server_state(view.workspace.document().id())
        })
    };
    for _ in 0..1000 {
        harness.settle();
        if current(harness) == Some(state) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
        harness.cx.advance_clock(crate::LSP_EVENT_YIELD);
    }
    assert_eq!(current(harness), Some(state));
}

/// `:lsp-info` のポップアップの本文。折り返した行はつなぐ。
fn lsp_info(harness: &mut E2eHarness) -> String {
    harness.command("lsp-info");
    assert!(harness.popup_bounds().is_some(), "the popup is drawn");
    harness.cx.read_entity(&harness.view, |view, _| {
        let popup = view.workspace.popup().expect("a popup");
        assert_eq!(popup.kind, PopupKind::LspInfo);
        popup.lines.iter().map(|line| line.text.as_str()).collect()
    })
}

#[track_caller]
fn assert_contains(text: &str, expected: &[&str]) {
    for part in expected {
        assert!(text.contains(part), "{part}\n{text}");
    }
}

fn e2e_lsp_info() {
    let temp = temp_dir("lsp_info")
        .canonicalize()
        .expect("canonical temp directory");
    let mock = write_mock_server(&temp);
    let log = temp.join("received.log");
    // 言語サーバーは、`direnv` が `PATH` に追加するディレクトリにだけある。
    write_script(
        &temp.join("project/tools/gledit-e2e-ls"),
        &format!("exec /bin/sh '{}' '{}'", mock.display(), log.display()),
    );
    let mut harness = open(
        &temp,
        "gledit-e2e-ls",
        r#"printf '{"PATH":"%s:%s"}' "$PWD/tools" "$PATH""#,
    );
    wait_for_state(&mut harness, LspServerState::Ready);

    let info = lsp_info(&mut harness);

    assert_contains(
        &info,
        &[
            "State: Ready",
            "Language: go",
            "Command: gledit-e2e-ls",
            "/project/tools/gledit-e2e-ls",
            "Environment: direnv",
            "Supported: definition, references",
        ],
    );
    assert!(!info.contains("direnv error"), "{info}");
    harness.capture("91_lsp_info_ready");
    harness.press_key("escape", None, Modifiers::none());
    assert!(harness.popup_bounds().is_none());
    drop(harness);

    let mut harness = open(
        &temp,
        "gledit-e2e-missing-ls",
        "echo 'direnv: error .envrc is blocked. Run `direnv allow` to approve its content' >&2\n\
         exit 1",
    );
    wait_for_state(&mut harness, LspServerState::Failed);

    let info = lsp_info(&mut harness);

    assert_contains(
        &info,
        &[
            "State: Stopped",
            "Executable: not found in PATH",
            "Environment: direnv fallback",
            "direnv error: .envrc is blocked. Run `direnv allow` to approve its content",
            "then run :lsp-restart",
        ],
    );
    harness.capture("92_lsp_info_not_found");
    drop(harness);

    let _ = std::fs::remove_dir_all(&temp);
}
