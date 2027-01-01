use std::path::PathBuf;
use std::time::Duration;

use gledit_core::{LspServerState, Workspace};
use gpui::AppContext as _;

use super::harness::{E2eHarness, temp_dir, write_mock_server};
use crate::command_env::{CommandEnv, CommandEnvSource, ShellGuard, resolve_in_background};

pub(super) const SCENARIOS: &[(&str, fn())] = &[
    (
        "e2e_commands_wait_for_the_command_environment",
        e2e_commands_wait_for_the_command_environment,
    ),
    (
        "e2e_quitting_stops_the_login_shell",
        e2e_quitting_stops_the_login_shell,
    ),
];

/// 起動環境の取得中に出した外部コマンドは、取得した `PATH` で起動するまで保留する。置き換えた
/// ものと、閉じた文書のもの、終了した後のものは起動しない。
fn e2e_commands_wait_for_the_command_environment() {
    let temp = temp_dir("command_env");
    for directory in ["bin", "closed", "rs"] {
        std::fs::create_dir_all(temp.join(directory)).expect("create temp project");
    }
    let temp = temp.canonicalize().expect("canonical temp project");
    let [main, closed, lib] = [
        ("main.go", "package main\n\nfunc total() {}\n"),
        ("closed/closed.go", "package closed\n"),
        ("rs/lib.rs", "fn main() {}\n"),
    ]
    .map(|(name, content)| {
        std::fs::write(temp.join(name), content).expect("write a source file");
        temp.join(name)
    });
    let mock = write_mock_server(&temp);
    let [go_log, rs_log, format_log, git_log] =
        ["go.log", "rs.log", "format.log", "git.log"].map(|name| temp.join(name));
    let [go_starts, rs_starts] = ["go.log.starts", "rs.log.starts"].map(|name| temp.join(name));
    // 取得した `PATH` にだけあるコマンドは、起動したことをファイルに記録する。
    let git_script = format!(
        "echo \"$*\" >>'{}'\necho 'fatal: not a git repository' >&2\nexit 128",
        git_log.display()
    );
    for (name, body) in [
        ("git", git_script.as_str()),
        (
            "gledit-e2e-lsp",
            "echo start >>\"$2.starts\"\nexec /bin/sh \"$@\"",
        ),
        (
            "gledit-e2e-format",
            "input=$(cat)\nprintf '%s\\n' \"$input\" | head -n 1 >>\"$1\"\n\
             printf '%s\\n' \"$input\" | sed s/total/sum/",
        ),
    ] {
        let path = temp.join("bin").join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("write a command");
        let executable = std::os::unix::fs::PermissionsExt::from_mode(0o755);
        std::fs::set_permissions(&path, executable).expect("make the command executable");
    }
    let command_env = || {
        let parent = std::env::var_os("PATH").unwrap_or_default();
        let dirs = std::iter::once(temp.join("bin")).chain(std::env::split_paths(&parent));
        let path = std::env::join_paths(dirs).expect("join PATH");
        CommandEnv::new([("PATH".into(), path)].into())
    };
    let workspace = |first: &PathBuf| {
        let server = |log: &PathBuf| {
            format!(
                "lsp = {{ program = 'gledit-e2e-lsp', args = ['{}', '{}'] }}",
                mock.display(),
                log.display()
            )
        };
        let mut workspace = Workspace::new_in_directory(&temp);
        workspace.load_startup_config(Ok(Some(format!(
            "[languages.go]\n{}\n\
             formatter = {{ program = 'gledit-e2e-format', args = ['{}'] }}\n\
             [languages.rust]\n{}\n",
            server(&go_log),
            format_log.display(),
            server(&rs_log)
        ))));
        workspace.open_path(first, None, None);
        workspace
    };
    let read = |path: &PathBuf| std::fs::read_to_string(path).unwrap_or_default();
    let server_state = |harness: &E2eHarness| {
        harness.cx.read_entity(&harness.view, |view, _| {
            view.workspace
                .language_server_state(view.workspace.document().id())
        })
    };

    let (resolved, receiver) = async_channel::bounded(1);
    let mut harness = E2eHarness::launch_with_env(
        workspace(&lib),
        true,
        CommandEnvSource::Resolving {
            env: receiver,
            shell: ShellGuard::default(),
        },
        640.0,
        300.0,
        None,
    );
    harness.command(&format!("e {}", closed.display()));
    harness.command("fmt");
    harness.command("bd");
    harness.command(&format!("e {}", main.display()));
    harness.command("fmt");
    harness.command("fmt");
    harness.command(&format!("e {}", lib.display()));
    harness.command("bd");
    assert_eq!(harness.text(), "package main\n\nfunc total() {}");
    assert_eq!(server_state(&harness), Some(LspServerState::Starting));
    for log in [&go_starts, &rs_starts, &format_log, &git_log] {
        assert!(
            !log.exists(),
            "{} ran before the environment",
            log.display()
        );
    }

    harness.cx.allow_parking();
    resolved
        .try_send(command_env())
        .expect("send the environment");
    for _ in 0..1000 {
        harness.settle();
        if server_state(&harness) == Some(LspServerState::Ready)
            && read(&go_log).contains("textDocument/didOpen")
        {
            break;
        }
        // サーバーの出力は別のスレッドから届くため、実時間で待つ。
        std::thread::sleep(Duration::from_millis(10));
        harness.cx.advance_clock(crate::LSP_EVENT_YIELD);
    }
    assert_eq!(server_state(&harness), Some(LspServerState::Ready));
    assert_eq!(harness.text(), "package main\n\nfunc sum() {}");
    assert_eq!(read(&format_log), "package main\n");
    assert_eq!(read(&go_starts), "start\n");
    assert!(!rs_starts.exists(), "the closed document started a server");
    let git_calls = read(&git_log);
    let from_main = format!("-C {} -c ", temp.display());
    assert!(
        !git_calls.is_empty() && git_calls.lines().all(|call| call.starts_with(&from_main)),
        "{git_calls}"
    );
    drop(harness);

    for log in [&go_starts, &format_log, &git_log] {
        std::fs::remove_file(log).expect("clear a log");
    }
    let (resolved, receiver) = async_channel::bounded(1);
    let mut harness = E2eHarness::launch_with_env(
        workspace(&main),
        true,
        CommandEnvSource::Resolving {
            env: receiver,
            shell: ShellGuard::default(),
        },
        640.0,
        300.0,
        None,
    );
    harness.command("fmt");
    harness.command("q");
    // 起動していないサーバーの停止は待たない。
    harness.cx.read_entity(&harness.view, |view, _| {
        assert!(!view.closing);
        assert!(!view.workspace.has_running_language_servers());
    });
    resolved
        .try_send(command_env())
        .expect("send the environment");
    harness.settle();
    for log in [&go_starts, &format_log, &git_log] {
        assert!(!log.exists(), "{} ran after quitting", log.display());
    }

    let _ = std::fs::remove_dir_all(&temp);
}

/// 起動環境の取得中に終了すると、ログインシェルが起動したプロセスも強制終了する。
fn e2e_quitting_stops_the_login_shell() {
    let temp = temp_dir("login_shell");
    let shell = temp.join("shell");
    let script = "#!/bin/sh\nsh -c 'echo $$ >\"$GLEDIT_CHILD_PID\"; exec sleep 60'\n:\n";
    std::fs::write(&shell, script).expect("write the shell");
    let executable = std::os::unix::fs::PermissionsExt::from_mode(0o755);
    std::fs::set_permissions(&shell, executable).expect("make the shell executable");
    let is_running = |pid: &str| {
        std::process::Command::new("/bin/sh")
            .args(["-c", "kill -0 \"$1\" 2>/dev/null", "sh", pid])
            .status()
            .expect("run sh")
            .success()
    };

    let by_command: fn(&mut E2eHarness) = |harness| harness.command("q");
    // Dockの終了やログアウトは、終了の確認を通らずにアプリを終了する。
    let by_system: fn(&mut E2eHarness) = |harness| harness.cx.update(|app| app.shutdown());
    for (name, quit) in [("command", by_command), ("system", by_system)] {
        let pid_file = temp.join(name);
        let parent = [
            ("SHELL", shell.clone().into_os_string()),
            ("GLEDIT_CHILD_PID", pid_file.clone().into_os_string()),
            ("PATH", std::env::var_os("PATH").unwrap_or_default()),
        ]
        .map(|(name, value)| (name.into(), value))
        .into();
        // 時間切れで終了した場合と区別できるように、取得の時間切れを長くする。
        let command_env = resolve_in_background(parent, Duration::from_secs(60));
        let mut harness =
            E2eHarness::launch_with_env(Workspace::new(), false, command_env, 640.0, 300.0, None);
        let mut pid = String::new();
        for _ in 0..1000 {
            pid = std::fs::read_to_string(&pid_file).unwrap_or_default();
            if pid.ends_with('\n') {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let pid = pid.trim();
        assert!(!pid.is_empty() && is_running(pid), "{name}: {pid:?}");

        quit(&mut harness);

        for _ in 0..500 {
            if !is_running(pid) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!is_running(pid), "{name}: process {pid} is still running");
    }

    let _ = std::fs::remove_dir_all(&temp);
}
