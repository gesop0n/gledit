use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::{AtomicUsize, Ordering};

use gledit_core::{FormatterSpec, LspCommand, LspEvent, LspServerId, ServerGeneration};

use super::*;
use crate::lsp::LspHost;

/// 負荷の高い環境でも、終了するシェルが時間切れにならない長さ。
const PATIENT: Duration = Duration::from_secs(20);
const GUI_PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";
/// シェルと子プロセスのPIDを記録してから、終了せずに待つ。最後の `:` があると、シェルは
/// 子プロセスに置き換わらない。
const HANG: &str = r#"echo $$ >"$GLEDIT_SHELL_PID"
sh -c 'echo $$ >"$GLEDIT_CHILD_PID"; exec sleep 60'
:"#;

/// テストを実行する環境の `PATH`。Nixのサンドボックスは `env` や `sleep` を標準のディレクトリに
/// 置かないため、偽のシェルへ引き継ぐ。
fn system_path() -> String {
    std::env::var("PATH").expect("PATH is set")
}

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("gledit-env-test-{}-{unique}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn write(&self, name: &str, contents: &str) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, contents).unwrap();
        path
    }

    /// `body` を実行するシェルスクリプトを作る。
    fn script(&self, name: &str, body: &str) -> PathBuf {
        let path = self.write(name, &format!("#!/bin/sh\n{body}\n"));
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    fn path(&self) -> &str {
        self.0.to_str().unwrap()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn vars(entries: &[(&str, &str)]) -> Vars {
    entries
        .iter()
        .map(|&(name, value)| (name.into(), value.into()))
        .collect()
}

/// `env` がコマンドに設定する、`name` の値。
fn set_value(env: &CommandEnv, name: &str) -> Option<String> {
    let mut command = Command::new("true");
    env.apply(&mut command);
    command
        .get_envs()
        .find(|(key, _)| *key == name)
        .and_then(|(_, value)| value)
        .map(|value| value.to_str().unwrap().to_string())
}

fn path_entries(env: &CommandEnv) -> Vec<String> {
    let path = set_value(env, "PATH").expect("PATH is set");
    path.split(':').map(str::to_string).collect()
}

/// `shell` を起動し、PIDを `dir` に記録させる親の環境。
fn parent_recording_pids(dir: &TempDir, shell: &Path) -> Vars {
    vars(&[
        ("SHELL", shell.to_str().unwrap()),
        ("HOME", dir.path()),
        ("ZDOTDIR", dir.path()),
        ("GLEDIT_SHELL_PID", &format!("{}/shell.pid", dir.path())),
        ("GLEDIT_CHILD_PID", &format!("{}/child.pid", dir.path())),
        ("PATH", &system_path()),
    ])
}

/// シェルと子プロセスがPIDを記録するまで待つ。
fn recorded_pids(dir: &TempDir) -> [String; 2] {
    let deadline = Instant::now() + PATIENT;
    ["shell.pid", "child.pid"].map(|name| {
        loop {
            let pid = fs::read_to_string(dir.0.join(name)).unwrap_or_default();
            if pid.ends_with('\n') {
                return pid.trim().to_string();
            }
            assert!(Instant::now() < deadline, "{name} was not written");
            thread::sleep(Duration::from_millis(10));
        }
    })
}

fn signal(signal: &str, pid: &str) -> bool {
    Command::new("/bin/sh")
        .args(["-c", "kill \"$1\" \"$2\"", "sh", signal, pid])
        .stderr(Stdio::null())
        .status()
        .unwrap()
        .success()
}

/// 強制終了したプロセスはすぐには回収されないことがあるため、いなくなるまで待つ。
fn assert_stopped(pids: &[String]) {
    let deadline = Instant::now() + Duration::from_secs(5);
    for pid in pids {
        while signal("-0", pid) {
            assert!(Instant::now() < deadline, "process {pid} is still running");
            thread::sleep(Duration::from_millis(10));
        }
    }
}

#[test]
fn launches_from_a_shell_or_the_cli_link_keep_the_parent_environment() {
    let nix_path = "/nix/store/abc-rustc/bin:/usr/bin:/bin";
    let cli = [
        // `nix develop`
        vars(&[("IN_NIX_SHELL", "impure"), ("PATH", nix_path)]),
        // direnv を有効にした端末
        vars(&[
            ("TERM_PROGRAM", "ghostty"),
            ("DIRENV_DIR", "-/project"),
            ("PATH", "/project/.direnv/bin:/usr/bin:/bin"),
        ]),
        vars(&[("SHLVL", "1"), ("PATH", "/opt/homebrew/bin:/usr/bin")]),
        // `bundle.rs` がCLIのリンクから起動し直した場合は、`PATH` が最小でもCLIとみなす。
        vars(&[(CLI_LAUNCH_VAR, "1"), ("PATH", GUI_PATH)]),
    ];
    let gui = [
        // Finder、Spotlight、Dock
        vars(&[
            ("PATH", GUI_PATH),
            ("HOME", "/Users/u"),
            ("SHELL", "/bin/zsh"),
        ]),
        vars(&[("TERM", "dumb"), ("PATH", GUI_PATH)]),
        vars(&[("SHLVL", "1")]),
        // `launchctl setenv PATH` で広げたGUIのセッション
        vars(&[("PATH", "/opt/homebrew/bin:/usr/bin:/bin")]),
    ];

    for env in cli {
        assert!(launched_from_cli(&env), "{env:?}");
    }
    for env in gui {
        assert!(!launched_from_cli(&env), "{env:?}");
    }
}

#[test]
fn only_the_output_between_the_markers_is_read() {
    let output = format!(
        "Welcome!\nPATH=/noise\n{BEGIN_MARKER}PATH=/a:/b\0MULTI=one\ntwo\0EQUALS=a=b=\0\
         EMPTY=\0QUOTED={END_MARKER}\0{END_MARKER}PATH=/more-noise\0"
    );

    assert_eq!(
        parse_env(output.as_bytes()),
        Some(vars(&[
            ("PATH", "/a:/b"),
            ("MULTI", "one\ntwo"),
            ("EQUALS", "a=b="),
            ("EMPTY", ""),
            ("QUOTED", END_MARKER),
        ]))
    );
    let unfinished = format!("{BEGIN_MARKER}PATH=/a\0");
    assert_eq!(parse_env(unfinished.as_bytes()), None);
}

#[test]
fn the_login_shell_path_comes_first_and_parent_values_are_kept() {
    let dir = TempDir::new();
    let shell = dir.script(
        "shell",
        r#"echo 'Welcome!'
PATH=/shell/bin:/shared:$GLEDIT_SYSTEM_PATH
export PATH
export GLEDIT_FROM_SHELL='first
second=2'
export GLEDIT_IN_BOTH=from-shell
for script; do :; done
eval "$script"
echo 'bye'"#,
    );
    let system = system_path();
    let parent = vars(&[
        ("SHELL", shell.to_str().unwrap()),
        ("PATH", &format!("/parent/bin:/shared:{system}")),
        ("GLEDIT_SYSTEM_PATH", &system),
        ("GLEDIT_IN_BOTH", "from-parent"),
    ]);

    let env = resolve(&parent, PATIENT, &Mutex::default());

    let path = path_entries(&env);
    assert_eq!(path[..2], ["/shell/bin", "/shared"]);
    assert_eq!(path.last().map(String::as_str), Some("/parent/bin"));
    let unique: HashSet<_> = path.iter().collect();
    assert_eq!(unique.len(), path.len(), "{path:?}");
    assert_eq!(
        set_value(&env, "GLEDIT_FROM_SHELL").as_deref(),
        Some("first\nsecond=2")
    );
    for kept in ["GLEDIT_IN_BOTH", "SHELL", "PWD", "SHLVL"] {
        assert_eq!(set_value(&env, kept), None, "{kept}");
    }
}

#[cfg(target_os = "macos")]
#[test]
fn an_unusable_shell_variable_falls_back_to_an_interactive_login_zsh() {
    // Nixのサンドボックスには `zsh` がない。
    if !Path::new(DEFAULT_SHELL).exists() {
        return;
    }
    let dir = TempDir::new();
    dir.write(".zprofile", "export PATH=/from-zprofile:$PATH\n");
    dir.write(".zshrc", "echo noise\nexport GLEDIT_FROM_ZSHRC=1\n");

    for shell in ["zsh", "/gledit/no/such/shell"] {
        let parent = vars(&[
            ("SHELL", shell),
            ("HOME", dir.path()),
            ("ZDOTDIR", dir.path()),
            ("PATH", GUI_PATH),
        ]);

        let env = resolve(&parent, PATIENT, &Mutex::default());

        assert!(
            path_entries(&env).contains(&"/from-zprofile".to_string()),
            "{shell}: {:?}",
            path_entries(&env)
        );
        assert_eq!(set_value(&env, "GLEDIT_FROM_ZSHRC").as_deref(), Some("1"));
    }
}

#[test]
fn a_failing_shell_adds_the_existing_standard_directories_once() {
    let dir = TempDir::new();
    let profile = dir.0.join(".nix-profile/bin");
    fs::create_dir_all(&profile).unwrap();
    let shell = dir.script("shell", "exit 1");
    let parent = vars(&[
        ("SHELL", shell.to_str().unwrap()),
        ("HOME", dir.path()),
        ("PATH", "/parent/bin:/usr/bin:/parent/bin"),
    ]);

    let env = resolve(&parent, PATIENT, &Mutex::default());

    let path = path_entries(&env);
    assert_eq!(path[..2], ["/parent/bin", "/usr/bin"]);
    let added = &path[2..];
    assert!(added.contains(&profile.display().to_string()), "{path:?}");
    // 補うディレクトリは実行する環境で変わるため、存在するものだけで、重複がないことを調べる。
    assert!(added.iter().all(|dir| Path::new(dir).is_dir()), "{path:?}");
    let unique: HashSet<_> = path.iter().collect();
    assert_eq!(unique.len(), path.len(), "{path:?}");
}

#[test]
fn a_shell_that_does_not_finish_is_killed_with_its_children_after_the_timeout() {
    let fake = TempDir::new();
    let fake_shell = fake.script("shell", HANG);
    let mut shells = vec![(fake, fake_shell)];
    // 対話zshは専用のプロセスグループで停止することがあるため、実物でも調べる。
    if Path::new(DEFAULT_SHELL).exists() {
        let zsh = TempDir::new();
        zsh.write(".zshrc", HANG);
        shells.push((zsh, PathBuf::from(DEFAULT_SHELL)));
    }

    for (dir, shell) in shells {
        let parent = parent_recording_pids(&dir, &shell);
        let process = Mutex::default();
        let login = LoginShell::spawn(&shell, &parent, &process).unwrap();
        let pids = recorded_pids(&dir);

        let started = Instant::now();
        assert!(login.wait(Duration::from_millis(100)).is_err());

        assert!(started.elapsed() < Duration::from_secs(10));
        assert_stopped(&pids);
        // 読み取りのスレッドは、パイプを持つプロセスがいなくなると終了して、切断する。
        let end = loop {
            if let Err(end) = login.output.recv_timeout(Duration::from_secs(5)) {
                break end;
            }
        };
        assert_eq!(end, mpsc::RecvTimeoutError::Disconnected, "{shell:?}");
    }
}

#[test]
fn cancelling_stops_the_shell_and_its_children_at_once() {
    let dir = TempDir::new();
    let shell = dir.script("shell", HANG);
    let parent = parent_recording_pids(&dir, &shell);
    let guard = ShellGuard::default();
    let process = guard.0.clone();
    let (sender, resolved) = mpsc::channel();
    thread::spawn(move || sender.send(resolve(&parent, PATIENT * 3, &process)));
    let pids = recorded_pids(&dir);

    guard.cancel();

    assert_stopped(&pids);
    resolved
        .recv_timeout(Duration::from_secs(5))
        .expect("the resolution finished");
}

#[test]
fn a_cancelled_resolution_does_not_start_the_shell() {
    let dir = TempDir::new();
    let shell = dir.script("shell", HANG);
    let parent = parent_recording_pids(&dir, &shell);
    let guard = ShellGuard::default();

    guard.cancel();
    resolve(&parent, Duration::from_millis(500), &guard.0);

    assert!(!dir.0.join("shell.pid").exists());
}

#[test]
fn a_shell_that_stays_after_printing_is_killed_with_its_children() {
    let dir = TempDir::new();
    let shell = dir.script(
        "shell",
        r#"sleep 60 &
echo $! >"$GLEDIT_CHILD_PID"
echo $$ >"$GLEDIT_SHELL_PID"
for script; do :; done
eval "$script"
wait"#,
    );
    let parent = parent_recording_pids(&dir, &shell);

    resolve(&parent, PATIENT, &Mutex::default());

    assert_stopped(&recorded_pids(&dir));
}

#[test]
fn processes_left_by_a_shell_that_exits_keep_running() {
    let dir = TempDir::new();
    // `ssh-agent` のように、設定ファイルが常駐させるプロセス。
    let shell = dir.script(
        "shell",
        r#"sleep 60 >/dev/null &
echo $! >"$GLEDIT_CHILD_PID"
echo $$ >"$GLEDIT_SHELL_PID"
for script; do :; done
eval "$script""#,
    );
    let parent = parent_recording_pids(&dir, &shell);

    resolve(&parent, PATIENT, &Mutex::default());

    let [_, child] = recorded_pids(&dir);
    assert!(signal("-9", &child), "process {child} was stopped");
}

#[test]
fn formatter_git_and_language_server_are_found_on_the_command_path() {
    let dir = TempDir::new();
    // 入力を読まずに終了すると、書き込みが `BrokenPipe` で失敗することがある。
    dir.script("gledit-test-formatter", "cat >/dev/null\necho formatted");
    dir.script("git", "echo 'fatal: gledit test git' >&2\nexit 1");
    dir.script("gledit-test-server", "exec sleep 60");
    let path = format!("{}:{}", dir.path(), system_path());
    let env = CommandEnv::new(vars(&[("PATH", &path)]));

    let formatter = FormatterSpec {
        program: "gledit-test-formatter".to_string(),
        args: Vec::new(),
    };
    assert_eq!(
        crate::formatter::run(&env, &formatter, "input", &Default::default()),
        Ok("formatted\n".to_string())
    );
    assert_eq!(
        crate::git::load_status(&env, &dir.0, None),
        Err("git: fatal: gledit test git".to_string())
    );

    let (sender, events) = mpsc::channel();
    let mut host = LspHost::new(move |event| {
        let _ = sender.send(event);
    });
    let start = LspCommand::StartServer {
        server: LspServerId(1),
        generation: ServerGeneration(1),
        program: "gledit-test-server".to_string(),
        args: Vec::new(),
        root: dir.0.clone(),
    };
    host.execute(start, &env);
    let event = events
        .recv_timeout(PATIENT)
        .expect("a language server event");
    assert!(matches!(event, LspEvent::Started { .. }), "{event:?}");
}
