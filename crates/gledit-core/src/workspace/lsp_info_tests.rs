//! `:lsp-info`（ADR-0061）と、LSPプロジェクトルートの解決し直し（ADR-0062、ADR-0063）の振る舞い。

use std::path::PathBuf;

use serde_json::{Value, json};

use super::config_tests::{CONFIG_PATH, finish, request_reload};
use super::definition_tests::Session;
use super::lifecycle_tests::{point, status, text};
use super::lsp_tests::{request_id, summary};
use super::{Overlay, PopupKind, Workspace};
use crate::effect::RequestId;
use crate::{EnvironmentSource, LspEvent, ProjectCache, ServerLaunch, VimMode, WorkspaceEvent};

const MAIN: &str = "package main\n\nfunc main() {}\n";

/// `:lsp-info` を実行し、ポップアップの本文を1つの文字列にする。
#[track_caller]
fn info(ws: &mut Workspace) -> Vec<String> {
    super::editing_tests::type_keys(ws, ":lsp-info\n");
    let popup = ws.popup().expect("a popup");
    assert_eq!(popup.kind, PopupKind::LspInfo);
    popup.lines.iter().map(|line| line.text.clone()).collect()
}

/// 折り返した行をつないで、`expected` を含むことを確かめる。
#[track_caller]
fn assert_wrapped(lines: &[String], expected: &str) {
    assert!(lines.concat().contains(expected), "{expected}\n{lines:#?}");
}

#[track_caller]
fn assert_line(lines: &[String], expected: &str) {
    assert!(
        lines.iter().any(|line| line == expected),
        "{expected}\n{lines:#?}"
    );
}

/// 折り返した `Root` の行をつないだもの。
fn root_field(lines: &[String]) -> String {
    lines
        .iter()
        .skip_while(|line| !line.starts_with("Root: "))
        .take_while(|line| !line.starts_with("Command: "))
        .map(String::as_str)
        .collect()
}

fn launch(
    session: &mut Session,
    executable: Option<&str>,
    environment: EnvironmentSource,
    environment_error: Option<&str>,
) {
    let server = session.server();
    session.event(LspEvent::Launching {
        server: server.server,
        generation: server.generation,
        launch: ServerLaunch {
            executable: executable.map(PathBuf::from),
            bundled: false,
            environment,
            environment_error: environment_error.map(str::to_string),
        },
    });
}

fn environment_ready(session: &mut Session, source: EnvironmentSource) {
    session
        .ws
        .handle_event(WorkspaceEvent::CommandEnvironmentReady { source });
    session.drive();
}

fn go_session(capabilities: Value) -> Session {
    let mut session = Session::open(&[("main.go", MAIN)]);
    launch(
        &mut session,
        Some("/tools/bin/gopls"),
        EnvironmentSource::Direnv,
        None,
    );
    session.make_ready(capabilities);
    session
}

#[test]
fn a_ready_server_shows_its_root_launch_and_features() {
    let mut session = go_session(json!({
        "textDocumentSync": 2,
        "definitionProvider": true,
        "hoverProvider": true,
    }));

    let lines = info(&mut session.ws);

    assert_line(&lines, "LSP info");
    assert_line(&lines, "State: Ready");
    assert_line(&lines, "Language: go");
    assert_wrapped(&lines, &format!("Root: {}", session.root.display()));
    assert_line(&lines, "Command: gopls");
    assert_line(&lines, "Executable: /tools/bin/gopls");
    assert_line(&lines, "Environment: direnv");
    assert_line(&lines, "Supported: definition, hover");
    assert_wrapped(
        &lines,
        "Unsupported: completion, references, type definition, implementation,  \
         document symbols, workspace symbols, rename, code action",
    );
    assert_line(&lines, "Diagnostics: none received yet");
}

#[test]
fn long_values_are_shortened_so_that_every_feature_is_listed() {
    let segments = "a-very-long-directory-name/".repeat(6);
    let mut session = Session::open_under(&[("main.go", MAIN)], Some(&segments));
    let long_launch = |session: &mut Session| {
        let server = session.server();
        session.event(LspEvent::Launching {
            server: server.server,
            generation: server.generation,
            launch: ServerLaunch {
                executable: Some(PathBuf::from(format!("/nix/store/{segments}bin/gopls"))),
                bundled: true,
                environment: EnvironmentSource::DirenvFallback,
                environment_error: Some(format!(
                    "/{segments}.envrc is blocked. Run `direnv allow` to approve its content"
                )),
            },
        });
    };
    let capabilities = json!({
        "textDocumentSync": 2,
        "completionProvider": {},
        "definitionProvider": true,
        "referencesProvider": true,
        "typeDefinitionProvider": true,
        "implementationProvider": true,
        "hoverProvider": true,
        "documentSymbolProvider": true,
        "workspaceSymbolProvider": true,
        "renameProvider": true,
        "codeActionProvider": true,
    });
    long_launch(&mut session);
    session.make_ready(capabilities.clone());
    // 再起動した後は、直前の失敗の行も表示する。
    session.exit();
    long_launch(&mut session);
    session.make_ready(capabilities);

    let lines = info(&mut session.ws);

    let popup = session.ws.popup().expect("a popup");
    assert_eq!(popup.truncated_lines, 0, "{lines:#?}");
    assert_wrapped(&lines, "code action");
    assert_line(&lines, "Environment: direnv fallback + Nix bundled server");
    assert_line(
        &lines,
        "Last failure: gopls exited with code 1 and was restarted",
    );
    assert_line(&lines, "Diagnostics: none received yet");
    assert!(root_field(&lines).ends_with("a-very-long-directory-name/"));
    assert_wrapped(&lines, "bin/gopls");
    assert_wrapped(&lines, "direnv error: /a-very-long");
    assert_wrapped(
        &lines,
        "is blocked. Run `direnv allow` to approve its content",
    );
    assert_wrapped(&lines, "Command: gopls");
}

#[test]
fn the_popup_keeps_the_focus_of_the_body_and_closes_on_movement_or_escape() {
    let mut session = go_session(json!({"textDocumentSync": 2}));

    info(&mut session.ws);
    assert!(!session.ws.accepts_text_input());
    session.keys("j");
    assert_eq!(session.ws.popup(), None);
    assert_eq!(point(&session.ws).line, 1);

    info(&mut session.ws);
    session.keys("\x1b");
    assert_eq!(session.ws.popup(), None);
    assert_eq!(text(&session.ws), MAIN.trim_end());
}

#[test]
fn a_server_that_is_not_installed_shows_the_reason_and_how_to_retry() {
    let mut session = Session::open(&[("main.go", MAIN)]);
    launch(
        &mut session,
        None,
        EnvironmentSource::DirenvFallback,
        Some("direnv: error .envrc is blocked"),
    );
    let server = session.server();
    session.event(LspEvent::StartFailed {
        server: server.server,
        generation: server.generation,
        error: "gopls not found in PATH".to_string(),
    });

    let lines = info(&mut session.ws);

    assert_line(&lines, "State: Stopped");
    assert_line(&lines, "Executable: not found in PATH");
    assert_line(&lines, "Environment: direnv fallback");
    assert_line(&lines, "direnv error: direnv: error .envrc is blocked");
    assert_line(&lines, "Last failure: gopls not found in PATH");
    assert_wrapped(
        &lines,
        "Install gopls on PATH (or use gle-with-lsp), then run :lsp-restart",
    );
    assert_wrapped(
        &lines,
        "Fix .envrc (direnv allow if blocked), then run :lsp-restart",
    );
}

#[test]
fn a_crash_is_remembered_while_restarting_and_after_giving_up() {
    let mut session = go_session(json!({"textDocumentSync": 2}));

    session.exit();
    let lines = info(&mut session.ws);
    assert_line(&lines, "State: Starting");
    assert_line(
        &lines,
        "Last failure: gopls exited with code 1 and was restarted",
    );

    for _ in 0..3 {
        session.exit();
    }
    let lines = info(&mut session.ws);
    assert_line(&lines, "State: Stopped");
    assert_line(
        &lines,
        "Last failure: gopls exited repeatedly, last with code 1",
    );
    assert_line(&lines, "Run :lsp-restart to retry");
}

#[test]
fn a_file_without_a_language_server_is_not_configured() {
    let mut session = Session::open(&[("run.sh", "echo\n")]);

    let lines = info(&mut session.ws);

    assert_line(&lines, "State: Not configured");
    assert_line(&lines, "Language: sh");
    assert_wrapped(&lines, "Set languages.sh.lsp in config.toml");

    let mut unnamed = Workspace::new();
    let lines = info(&mut unnamed);
    assert_line(&lines, "State: Not configured");
    assert_line(&lines, "Language: none");
}

#[test]
fn the_base_environment_is_shown_before_a_server_is_launched() {
    let mut session = Session::open(&[("main.go", MAIN)]);

    let lines = info(&mut session.ws);
    assert_line(&lines, "State: Starting");
    assert_line(&lines, "Executable: not started yet");
    assert_line(&lines, "Environment: resolving");

    environment_ready(&mut session, EnvironmentSource::LoginShell);
    let lines = info(&mut session.ws);
    assert_line(&lines, "Environment: login shell");
}

/// `direnv` の指定を `enabled` にした設定を、`:reload-config` で反映する。
fn reload_direnv(session: &mut Session, enabled: bool) {
    session.ws.set_config_path(Some(PathBuf::from(CONFIG_PATH)));
    let request = request_reload(&mut session.ws);
    let config = format!("[env]\ndirenv = {enabled}\n");
    finish(&mut session.ws, request, Ok(Some(&config)));
    session.drive();
}

#[test]
fn reloading_the_config_discards_project_caches_and_restarts_when_direnv_changes() {
    let mut session = go_session(json!({"textDocumentSync": 2}));
    session.invalidations.clear();

    reload_direnv(&mut session, false);
    assert_eq!(session.invalidations, [ProjectCache::All]);
    assert!(session.sent.is_empty(), "{:?}", session.sent);
    assert!(!session.ws.config().env.direnv);

    reload_direnv(&mut session, true);
    assert!(session.ws.config().env.direnv);
    assert_eq!(summary(&session.sent), ["shutdown", "stop"]);
}

/// `[env].direnv` を有効にしてから起動したサーバー。
fn direnv_session() -> Session {
    let mut session = Session::open(&[("main.go", MAIN)]);
    reload_direnv(&mut session, true);
    session.exit();
    session.sent.clear();
    session
}

#[test]
fn reloading_the_config_with_direnv_retries_a_server_that_could_not_start() {
    let mut session = direnv_session();
    let server = session.server();
    session.event(LspEvent::StartFailed {
        server: server.server,
        generation: server.generation,
        error: "gopls not found in PATH".to_string(),
    });
    session.sent.clear();

    reload_direnv(&mut session, true);

    assert_eq!(summary(&session.sent), ["start gopls"]);
}

#[test]
fn a_server_restarts_when_reloading_the_config_finds_a_changed_environment() {
    let mut session = direnv_session();
    session.make_ready(json!({"textDocumentSync": 2}));

    reload_direnv(&mut session, true);
    assert_eq!(summary(&session.sent), ["check environment"]);
    session.sent.clear();

    let server = session.server();
    session.event(LspEvent::EnvironmentChanged {
        server: server.server,
        generation: server.generation,
    });

    assert_eq!(summary(&session.sent), ["shutdown", "stop"]);
    assert_eq!(
        status(&session.ws),
        "LSP: restarting gopls in the new environment"
    );
    session.exit();
    assert_ne!(session.server(), server);
}

#[test]
fn a_server_that_fails_to_start_while_its_environment_is_checked_is_retried() {
    let mut session = direnv_session();
    let server = session.server();
    reload_direnv(&mut session, true);
    assert_eq!(summary(&session.sent), ["check environment"]);
    session.event(LspEvent::StartFailed {
        server: server.server,
        generation: server.generation,
        error: "gopls not found in PATH".to_string(),
    });
    session.sent.clear();

    session.event(LspEvent::EnvironmentChanged {
        server: server.server,
        generation: server.generation,
    });

    assert_eq!(summary(&session.sent), ["start gopls"]);
    assert_ne!(session.server(), server);
}

#[test]
fn a_server_that_fails_to_initialize_while_its_environment_is_checked_is_retried() {
    let mut session = direnv_session();
    let server = session.server();
    session.event(LspEvent::Started {
        server: server.server,
        generation: server.generation,
    });
    let initialize = request_id(&session.sent, "initialize");
    reload_direnv(&mut session, true);
    session.respond_error(initialize, "no go.mod");
    session.sent.clear();

    session.event(LspEvent::EnvironmentChanged {
        server: server.server,
        generation: server.generation,
    });
    session.exit();

    assert_eq!(summary(&session.sent), ["start gopls"]);
    session.make_ready(json!({"textDocumentSync": 2}));
    assert_line(&info(&mut session.ws), "State: Ready");
}

const LIB_FILES: [(&str, &str); 3] = [
    ("app/src/main.rs", "fn main() { helper() }\n"),
    ("lib/src/lib.rs", "pub fn helper() {}\n"),
    ("Cargo.toml", "[workspace]\n"),
];

fn rename_capabilities() -> Value {
    json!({
        "textDocumentSync": 2,
        "renameProvider": {"prepareProvider": true},
    })
}

/// `helper` を `assist` にする要求を送り、2つのクレートを置き換える応答を返す。
fn rename_across_crates(session: &mut Session) {
    session.keys("gg0fh");
    let prepare = session.request(" rn", "textDocument/prepareRename");
    let range = |start: usize, end: usize| {
        json!({
            "start": {"line": 0, "character": start},
            "end": {"line": 0, "character": end},
        })
    };
    session.respond(
        prepare,
        json!({"range": range(12, 18), "placeholder": "helper"}),
    );
    let rename = session.request("\x08\x08\x08\x08\x08\x08assist\n", "textDocument/rename");
    let changes = json!({"changes": {
        session.uri("app/src/main.rs"): [{"range": range(12, 18), "newText": "assist"}],
        session.uri("lib/src/lib.rs"): [{"range": range(7, 13), "newText": "assist"}],
    }});
    session.respond(rename, changes);
}

#[test]
fn a_rename_may_edit_any_crate_inside_the_resolved_workspace_root() {
    let mut session = Session::open_under(&LIB_FILES, Some(""));
    session.make_ready(rename_capabilities());

    rename_across_crates(&mut session);

    let review = session.ws.edit_review().expect("the preview");
    assert_eq!(review.preview.files.len(), 2);

    let mut session = Session::open_under(&LIB_FILES, Some("app"));
    session.make_ready(rename_capabilities());

    rename_across_crates(&mut session);

    assert!(session.ws.edit_review().is_none());
    assert!(
        status(&session.ws).contains("outside the project"),
        "{}",
        status(&session.ws)
    );
}

#[test]
fn saving_cargo_toml_resolves_the_root_again_and_moves_the_document() {
    let mut session = Session::open_under(&LIB_FILES, Some("app"));
    session.make_ready(rename_capabilities());
    let first = session.server();

    session.lsp_root = Some(session.root.clone());
    session.open_file("Cargo.toml");
    session.keys("A # workspace\x1b:w\n");

    assert_eq!(session.invalidations, [ProjectCache::WorkspaceRoots]);
    assert!(
        summary(&session.sent).contains(&"textDocument/didClose".to_string()),
        "{:?}",
        summary(&session.sent)
    );
    assert_ne!(session.server(), first);
    session.open_file("app/src/main.rs");
    let lines = info(&mut session.ws);
    assert_eq!(
        root_field(&lines),
        format!("Root: {}", session.root.display())
    );
}

#[test]
fn reloading_cargo_toml_changed_on_disk_resolves_the_root_again() {
    let reloads: [fn(&mut Session); 2] = [
        |session| {
            session.ws.check_external_changes();
            session.drive();
        },
        |session| session.keys(":e!\n"),
    ];
    for reload in reloads {
        let mut session = Session::open_under(&LIB_FILES, Some("app"));
        session.make_ready(rename_capabilities());
        session.open_file("Cargo.toml");
        session.lsp_root = Some(session.root.clone());
        write_manifest(&session);
        session.invalidations.clear();

        reload(&mut session);

        assert_eq!(session.invalidations, [ProjectCache::WorkspaceRoots]);
        session.open_file("app/src/main.rs");
        assert_eq!(
            root_field(&info(&mut session.ws)),
            format!("Root: {}", session.root.display())
        );
    }
}

#[cfg(unix)]
#[test]
fn changing_cargo_toml_through_a_link_resolves_the_root_again() {
    let changes: [fn(&mut Session); 3] = [
        |session| session.keys("A # workspace\x1b:w\n"),
        |session| {
            write_manifest(session);
            session.ws.check_external_changes();
            session.drive();
        },
        |session| {
            write_manifest(session);
            session.keys(":e!\n");
        },
    ];
    for change in changes {
        let mut session = Session::open_under(&LIB_FILES, Some("app"));
        session.make_ready(rename_capabilities());
        std::os::unix::fs::symlink("Cargo.toml", session.root.join("manifest.toml"))
            .expect("link the manifest");
        session.open_file("manifest.toml");
        session.lsp_root = Some(session.root.clone());
        session.invalidations.clear();

        change(&mut session);

        assert_eq!(session.invalidations, [ProjectCache::WorkspaceRoots]);
        session.open_file("app/src/main.rs");
        assert_eq!(
            root_field(&info(&mut session.ws)),
            format!("Root: {}", session.root.display())
        );
    }
}

/// `Cargo.toml` を、エディタを介さずに書き換える。
fn write_manifest(session: &Session) {
    std::fs::write(
        session.root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"app\"]\n",
    )
    .expect("write the manifest");
}

#[test]
fn lsp_restart_discards_project_caches_and_keeps_an_unchanged_root_open() {
    let mut session = Session::open_under(&LIB_FILES, Some("app"));
    session.make_ready(rename_capabilities());
    session.sent.clear();

    session.keys(":lsp-restart\n");

    assert_eq!(session.invalidations, [ProjectCache::All]);
    assert_eq!(status(&session.ws), "LSP: restarting rust-analyzer");
    assert_eq!(summary(&session.sent), ["shutdown", "stop"]);
}

#[test]
fn a_saved_source_file_keeps_the_resolved_roots() {
    let mut session = Session::open_under(&LIB_FILES, Some("app"));
    session.make_ready(rename_capabilities());

    session.keys("A // x\x1b:w\n");

    assert!(
        session.invalidations.is_empty(),
        "{:?}",
        session.invalidations
    );
}

/// クレートA（`app`）とB（`lib`）を、同じワークスペースルートのサーバーで開く。
fn shared_crates() -> Session {
    let mut session = Session::open_under(&LIB_FILES, Some(""));
    session.make_ready(json!({
        "textDocumentSync": 2,
        "renameProvider": {"prepareProvider": true},
        "codeActionProvider": true,
    }));
    session.open_file("lib/src/lib.rs");
    session.open_file("app/src/main.rs");
    session.ws.set_config_path(Some(PathBuf::from(CONFIG_PATH)));
    session
}

/// 設定の再読み込みを、終える前で止める。利用者が操作を続けた後に [`separate_app`] で終えると、
/// 操作を挟まずにLSPプロジェクトルートを解決し直せる。
fn begin_reload(session: &mut Session) -> RequestId {
    request_reload(&mut session.ws)
}

/// `app` だけが独立したルートになる状態で、設定の再読み込みを終える。
fn separate_app(session: &mut Session, reload: RequestId) {
    let app = session.root.join("app");
    session.lsp_root_overrides = vec![(app.clone(), app)];
    finish(&mut session.ws, reload, Ok(None));
    session.drive();
}

/// `helper` の名前の入力欄を開く。
fn open_rename_input(session: &mut Session) {
    session.keys("gg0fh");
    let prepare = session.request(" rn", "textDocument/prepareRename");
    session.respond(
        prepare,
        json!({"range": span(12, 18), "placeholder": "helper"}),
    );
    assert_eq!(session.ws.vim().mode(), VimMode::Command);
}

/// 入力欄で `assist` を確定して、送った要求の識別子を返す。
fn confirm_new_name(session: &mut Session) -> i64 {
    session.request("\x08\x08\x08\x08\x08\x08assist\n", "textDocument/rename")
}

fn span(start: usize, end: usize) -> Value {
    json!({
        "start": {"line": 0, "character": start},
        "end": {"line": 0, "character": end},
    })
}

/// 2つのクレートを置き換える `WorkspaceEdit`。
fn changes_in_both_crates(session: &Session) -> Value {
    json!({"changes": {
        session.uri("app/src/main.rs"): [{"range": span(12, 18), "newText": "assist"}],
        session.uri("lib/src/lib.rs"): [{"range": span(7, 13), "newText": "assist"}],
    }})
}

#[track_caller]
fn assert_nothing_changed(session: &mut Session) {
    assert!(session.ws.edit_review().is_none());
    assert_eq!(text(&session.ws), LIB_FILES[0].1.trim_end());
    session.open_file("lib/src/lib.rs");
    assert_eq!(text(&session.ws), LIB_FILES[1].1.trim_end());
}

#[test]
fn a_rename_response_from_the_server_of_the_old_root_is_refused() {
    let mut session = shared_crates();
    let reload = begin_reload(&mut session);
    open_rename_input(&mut session);
    let rename = confirm_new_name(&mut session);
    let response = session.response_event(rename, changes_in_both_crates(&session));
    let old = session.server();

    separate_app(&mut session, reload);
    assert_ne!(session.server(), old);
    session.event(response);

    assert_nothing_changed(&mut session);
}

#[test]
fn nothing_is_applied_while_the_root_is_being_resolved_again() {
    let mut session = shared_crates();
    let reload = begin_reload(&mut session);
    open_rename_input(&mut session);
    let rename = confirm_new_name(&mut session);

    session.hold_root = true;
    separate_app(&mut session, reload);
    session.respond(rename, changes_in_both_crates(&session));

    assert_eq!(
        status(&session.ws),
        "Rename helper to assist canceled, nothing changed: \
         the language server of this file changed"
    );
    assert_nothing_changed(&mut session);
}

#[test]
fn moving_to_another_root_closes_the_rename_input_code_actions_and_preview() {
    let mut session = shared_crates();
    let reload = begin_reload(&mut session);
    open_rename_input(&mut session);

    separate_app(&mut session, reload);

    assert_eq!(session.ws.vim().mode(), VimMode::Normal);
    assert!(session.requests_of("textDocument/rename").is_empty());

    let mut session = shared_crates();
    let reload = begin_reload(&mut session);
    let actions = session.request(" ca", "textDocument/codeAction");
    let action = json!([{"title": "Fix", "edit": changes_in_both_crates(&session)}]);
    session.respond(actions, action);
    assert_eq!(session.ws.overlay(), Some(Overlay::CodeActionPicker));

    separate_app(&mut session, reload);

    assert_eq!(session.ws.overlay(), None);
    assert_nothing_changed(&mut session);

    let mut session = shared_crates();
    let reload = begin_reload(&mut session);
    open_rename_input(&mut session);
    let rename = confirm_new_name(&mut session);
    session.respond(rename, changes_in_both_crates(&session));
    assert!(session.ws.edit_review().is_some());

    separate_app(&mut session, reload);

    assert!(session.ws.edit_review().is_none());
    session.keys("y");
    assert_nothing_changed(&mut session);
}
