//! `cargo` と偽の `direnv` を実行する、プロジェクトごとの解決の振る舞い。

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::{AtomicUsize, Ordering};

use gledit_core::{
    ByteOffset, EnvironmentSource, KeyCode, KeyEvent, LanguageId, LspCommand, LspEvent,
    LspServerId, RequestId, ServerGeneration, VimOutcome, Workspace, WorkspaceEffect,
    WorkspaceEvent,
};

use super::*;
use crate::effects::{Project, run_project_effect};
use crate::lsp::LspHost;

/// 負荷の高い環境でも、終了するコマンドが時間切れにならない長さ。
const PATIENT: Duration = Duration::from_secs(20);
/// 終了しないコマンドを打ち切るまでの時間。負荷が高くても、打ち切る前に起動を終える長さ。
const TIMEOUT: Duration = Duration::from_secs(3);
/// 呼び出された回数を記録して、`body` を実行する。
const COUNTING: &str = r#"echo "$PWD" >>"$(dirname "$0")/calls""#;

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "gledit-project-test-{}-{unique}",
            std::process::id()
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path.canonicalize().unwrap())
    }

    fn write(&self, name: &str, contents: &str) -> PathBuf {
        let path = self.0.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, contents).unwrap();
        path
    }

    /// `body` を実行するコマンドを `bin/name` に作る。
    fn program(&self, name: &str, body: &str) -> PathBuf {
        let path = self.write(
            &format!("bin/{name}"),
            &format!("#!/bin/sh\n[ -z \"$GLEDIT_WARMUP\" ] || exit 0\n{COUNTING}\n{body}\n"),
        );
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        // macOSは新しい実行ファイルの初回の起動を検査するため、短い時間切れを調べる前に済ませる。
        let warmed = Command::new(&path).env("GLEDIT_WARMUP", "1").status();
        assert!(warmed.expect("run the program").success());
        path
    }

    /// `bin` のコマンドを優先する環境。
    fn env(&self) -> CommandEnv {
        let path = format!(
            "{}:{}",
            self.0.join("bin").display(),
            std::env::var("PATH").expect("PATH is set")
        );
        CommandEnv::new(
            [
                ("PATH".into(), path.into()),
                ("GLEDIT_BASE".into(), "base".into()),
            ]
            .into(),
        )
    }

    /// `bin` のコマンドが呼び出されたディレクトリ。
    fn calls(&self) -> Vec<PathBuf> {
        fs::read_to_string(self.0.join("bin/calls"))
            .unwrap_or_default()
            .lines()
            .map(PathBuf::from)
            .collect()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn project(resolver: &Arc<ProjectResolver>, direnv: bool) -> Project {
    Project {
        resolver: resolver.clone(),
        direnv,
    }
}

/// `document` のLSPプロジェクトルート。
fn lsp_root(dir: &TempDir, document: &str, env: &CommandEnv, project: &Project) -> PathBuf {
    let effect = WorkspaceEffect::ResolveLspRoot {
        request: RequestId(1),
        document: Workspace::new().document().id(),
        language: LanguageId::new("rust"),
        path: dir.0.join(document),
        workspace_root: dir.0.clone(),
    };
    match run_project_effect(effect, env, project) {
        Some(WorkspaceEvent::LspRootResolved { root, .. }) => root,
        event => panic!("{event:?}"),
    }
}

fn package(name: &str) -> String {
    format!("[package]\nname = \"{name}\"\nversion = \"0.0.0\"\nedition = \"2021\"\n")
}

/// `app` を持つワークスペースと、ワークスペースに含めない `tools/lint`。
fn cargo_project() -> TempDir {
    let dir = TempDir::new();
    dir.write(
        "Cargo.toml",
        "[workspace]\nmembers = [\"app\"]\nresolver = \"2\"\n",
    );
    dir.write("app/Cargo.toml", &package("app"));
    dir.write("app/src/lib.rs", "");
    dir.write(
        "tools/lint/Cargo.toml",
        &format!("{}\n[workspace]\n", package("lint")),
    );
    dir.write("tools/lint/src/lib.rs", "");
    dir
}

#[test]
fn a_member_crate_uses_the_workspace_root_and_an_independent_workspace_stays_apart() {
    let dir = cargo_project();
    let project = project(&Arc::default(), false);
    let env = CommandEnv::inherit();

    assert_eq!(lsp_root(&dir, "app/src/lib.rs", &env, &project), dir.0);
    assert_eq!(
        lsp_root(&dir, "tools/lint/src/lib.rs", &env, &project),
        dir.0.join("tools/lint")
    );
}

#[test]
fn a_cargo_that_cannot_answer_falls_back_to_the_nearest_manifest() {
    let dir = cargo_project();
    let app = dir.0.join("app");
    let manifest = dir.0.join("Cargo.toml").display().to_string();
    let answers = [
        "exit 101".to_string(),
        "echo Cargo.toml".to_string(),
        format!("echo {manifest}.missing"),
        format!("echo {manifest}; exit 1"),
    ];
    for answer in answers {
        dir.program("cargo", &answer);
        let project = project(&Arc::default(), false);

        assert_eq!(
            lsp_root(&dir, "app/src/lib.rs", &dir.env(), &project),
            app,
            "{answer}"
        );
    }

    let empty = CommandEnv::new([("PATH".into(), dir.0.join("none").into())].into());
    let project = project(&Arc::default(), false);
    assert_eq!(lsp_root(&dir, "app/src/lib.rs", &empty, &project), app);
}

/// `pid_file` に記録されたプロセスが終了するのを確かめる。
fn assert_process_stops(pid_file: &Path) {
    let pid = fs::read_to_string(pid_file).expect("the command started a process");
    let is_running = || {
        Command::new("/bin/sh")
            .args(["-c", "kill -0 \"$1\" 2>/dev/null", "sh", pid.trim()])
            .status()
            .expect("run sh")
            .success()
    };
    let deadline = Instant::now() + PATIENT;
    while is_running() {
        assert!(Instant::now() < deadline, "process {pid} is still running");
        thread::sleep(Duration::from_millis(10));
    }
}

/// 子プロセスを起動して、終了せずに待つ。
const HANG: &str = r#"sleep 60 &
echo $! >"$(dirname "$0")/child.pid"
wait"#;

#[test]
fn a_cargo_that_does_not_finish_is_killed_with_its_children_after_the_timeout() {
    let dir = cargo_project();
    dir.program("cargo", HANG);
    let resolver = Arc::new(ProjectResolver::with_timeouts(TIMEOUT, PATIENT));

    let root = lsp_root(
        &dir,
        "app/src/lib.rs",
        &dir.env(),
        &project(&resolver, false),
    );

    assert_eq!(root, dir.0.join("app"));
    assert_process_stops(&dir.0.join("bin/child.pid"));
}

#[test]
fn workspace_roots_are_resolved_once_per_directory_until_invalidated() {
    let dir = cargo_project();
    dir.program(
        "cargo",
        &format!("echo {}", dir.0.join("Cargo.toml").display()),
    );
    let resolver = Arc::new(ProjectResolver::default());
    let project = project(&resolver, false);
    let resolve = || lsp_root(&dir, "app/src/lib.rs", &dir.env(), &project);

    assert_eq!(resolve(), dir.0);
    assert_eq!(resolve(), dir.0);
    assert_eq!(dir.calls(), [dir.0.join("app/src")]);

    resolver.invalidate(ProjectCache::WorkspaceRoots);
    assert_eq!(resolve(), dir.0);
    assert_eq!(dir.calls().len(), 2);
}

/// `env` を設定した `sh` で `script` を実行した出力。
fn shell_output(env: &CommandEnv, script: &str) -> String {
    let mut command = Command::new("sh");
    env.apply(&mut command);
    let output = command.args(["-c", script]).output().expect("run sh");
    String::from_utf8(output.stdout).expect("UTF-8")
}

/// `.envrc` を持つプロジェクトと、`body` を実行する偽の `direnv`。
fn direnv_project(body: &str) -> TempDir {
    let dir = TempDir::new();
    dir.write("project/.envrc", "use flake\n");
    dir.write("project/src/main.go", "package main\n");
    dir.program("direnv", body);
    dir
}

const CHANGES: &str = r#"[ "$*" = "export json" ] || exit 9
printf '%s' '{"GLEDIT_ADDED":"from direnv","GLEDIT_BASE":null}'"#;
const SHOW_CHANGES: &str = r#"echo "${GLEDIT_ADDED-unset}, ${GLEDIT_BASE-unset}""#;

#[test]
fn direnv_changes_are_applied_below_the_envrc_and_cached_until_everything_is_invalidated() {
    let dir = direnv_project(CHANGES);
    let resolver = ProjectResolver::default();
    let sources = dir.0.join("project/src");
    let base = dir.env();

    let env = resolver.environment(&base, &sources, true);

    assert_eq!(env.source(), EnvironmentSource::Direnv);
    assert_eq!(shell_output(&env, SHOW_CHANGES), "from direnv, unset\n");
    assert_eq!(shell_output(&base, SHOW_CHANGES), "unset, base\n");
    assert_eq!(dir.calls(), [dir.0.join("project")]);

    resolver.environment(&base, &dir.0.join("project"), true);
    resolver.invalidate(ProjectCache::WorkspaceRoots);
    resolver.environment(&base, &sources, true);
    assert_eq!(dir.calls().len(), 1);

    resolver.invalidate(ProjectCache::All);
    resolver.environment(&base, &sources, true);
    assert_eq!(dir.calls().len(), 2);
}

#[test]
fn direnv_runs_only_when_enabled_for_a_directory_below_an_envrc() {
    let dir = direnv_project(CHANGES);
    let resolver = ProjectResolver::default();
    let base = dir.env();

    assert_eq!(
        resolver.environment(&base, &dir.0.join("project"), false),
        base
    );
    assert_eq!(resolver.environment(&base, &dir.0, true), base);
    assert!(dir.calls().is_empty(), "{:?}", dir.calls());
}

#[test]
fn an_envrc_that_cannot_be_loaded_keeps_the_base_environment_with_the_reason() {
    let blocked = r#"printf '%s' '{"GLEDIT_ADDED":"ignored"}'
printf '\033[31mdirenv: error /p/.envrc is blocked. Run `direnv allow` to approve its content\033[0m\n' >&2
exit 1"#;
    let cases = [
        (
            blocked,
            "/p/.envrc is blocked. Run `direnv allow` to approve its content",
        ),
        ("printf 'not json'", "direnv printed invalid JSON"),
    ];
    for (body, reason) in cases {
        let dir = direnv_project(body);

        let env = ProjectResolver::default().environment(&dir.env(), &dir.0.join("project"), true);

        assert_eq!(env.source(), EnvironmentSource::DirenvFallback, "{body}");
        let launch = env.server_launch("sh", &dir.0);
        assert_eq!(launch.environment_error.as_deref(), Some(reason));
        assert_eq!(shell_output(&env, SHOW_CHANGES), "unset, base\n");
    }

    let dir = TempDir::new();
    dir.write(".envrc", "");
    let empty = CommandEnv::new([("PATH".into(), dir.0.join("none").into())].into());
    let env = ProjectResolver::default().environment(&empty, &dir.0, true);
    assert_eq!(
        env.server_launch("sh", &dir.0).environment_error.as_deref(),
        Some("direnv not found in PATH")
    );
}

#[test]
fn a_direnv_that_does_not_finish_is_killed_with_its_children_after_the_timeout() {
    let dir = direnv_project(HANG);
    let resolver = ProjectResolver::with_timeouts(PATIENT, TIMEOUT);

    let env = resolver.environment(&dir.env(), &dir.0.join("project"), true);

    assert_eq!(env.source(), EnvironmentSource::DirenvFallback);
    assert_eq!(
        env.server_launch("sh", &dir.0).environment_error.as_deref(),
        Some("direnv timed out after 3s")
    );
    assert_process_stops(&dir.0.join("bin/child.pid"));
}

#[test]
fn a_direnv_whose_child_keeps_stdout_open_is_discarded_and_the_child_is_killed() {
    let dir = direnv_project(
        r#"sleep 60 &
echo $! >"$(dirname "$0")/child.pid"
printf '{"GLEDIT_ADDED":"incomplete"}'"#,
    );
    let resolver = ProjectResolver::with_timeouts(PATIENT, TIMEOUT);

    let env = resolver.environment(&dir.env(), &dir.0.join("project"), true);

    assert_eq!(env.source(), EnvironmentSource::DirenvFallback);
    assert_eq!(shell_output(&env, SHOW_CHANGES), "unset, base\n");
    assert_process_stops(&dir.0.join("bin/child.pid"));
}

#[test]
fn a_child_that_keeps_only_stderr_open_is_killed_after_the_output_is_used() {
    let dir = direnv_project(
        r#"sleep 60 >/dev/null &
echo $! >"$(dirname "$0")/child.pid"
printf '{"GLEDIT_ADDED":"from direnv","GLEDIT_BASE":null}'"#,
    );
    let resolver = ProjectResolver::with_timeouts(PATIENT, PATIENT);

    let env = resolver.environment(&dir.env(), &dir.0.join("project"), true);

    assert_eq!(shell_output(&env, SHOW_CHANGES), "from direnv, unset\n");
    assert_process_stops(&dir.0.join("bin/child.pid"));
}

#[test]
fn an_output_over_the_size_limit_is_not_used() {
    // 上限より長い空白の後ろの差分は、末尾だけを残すとJSONとして読めてしまう。
    let dir = direnv_project(
        r#"printf '%5000000s' ''
printf '{"GLEDIT_ADDED":"from direnv"}'"#,
    );
    let resolver = ProjectResolver::with_timeouts(PATIENT, PATIENT);

    let env = resolver.environment(&dir.env(), &dir.0.join("project"), true);

    assert_eq!(env.source(), EnvironmentSource::DirenvFallback);
    assert_eq!(
        env.server_launch("sh", &dir.0).environment_error.as_deref(),
        Some("direnv output exceeds the size limit")
    );
    assert_eq!(shell_output(&env, SHOW_CHANGES), "unset, base\n");
}

/// 外部処理を実行してから、`keys` を入力する。`\n` はEnter、`\x1b` はEsc。
fn type_keys(ws: &mut Workspace, keys: &str) {
    for ch in keys.chars() {
        let key = match ch {
            '\n' => KeyEvent::enter(),
            '\x1b' => KeyEvent::escape(),
            _ => KeyEvent::new(KeyCode::Char(ch), Default::default()),
        };
        if ws.handle_key(key) == VimOutcome::ExpectTextInput {
            ws.commit_text_input(&ch.to_string());
        }
    }
}

#[test]
fn the_formatter_gets_the_direnv_environment_and_git_does_not() {
    let dir = direnv_project(CHANGES);
    let config = format!(
        "[env]\ndirenv = true\n[languages.go]\n\
         formatter = {{ program = 'sh', args = ['-c', '{SHOW_CHANGES}'] }}\n"
    );
    let env = dir.env();
    let project = project(&Arc::default(), true);
    let mut ws = Workspace::new();
    ws.load_startup_config(Ok(Some(config)));
    ws.open_path(&dir.0.join("project/src/main.go"), None, None);
    for effect in ws.take_effects() {
        if let Some(event) = run_project_effect(effect, &env, &project) {
            ws.handle_event(event);
        }
    }
    ws.take_effects();

    let status = WorkspaceEffect::LoadGitStatus {
        request: RequestId(1),
        root: dir.0.join("project"),
        fallback: None,
    };
    run_project_effect(status, &env, &project);
    assert!(dir.calls().is_empty(), "{:?}", dir.calls());

    type_keys(&mut ws, ":fmt\n");
    let format = ws
        .take_effects()
        .into_iter()
        .find(|effect| matches!(effect, WorkspaceEffect::FormatDocument { .. }))
        .expect("a format request");
    let Some(WorkspaceEvent::DocumentFormatted { result, .. }) =
        run_project_effect(format, &env, &project)
    else {
        panic!("the formatter did not answer");
    };
    assert_eq!(result, Ok("from direnv, unset\n".to_string()));
}

fn start(program: &str, root: &Path) -> LspCommand {
    LspCommand::StartServer {
        server: LspServerId(1),
        generation: ServerGeneration(1),
        program: program.to_string(),
        args: Vec::new(),
        root: root.to_path_buf(),
    }
}

#[test]
fn a_language_server_is_found_and_started_in_the_direnv_environment() {
    let dir = direnv_project(r#"printf '{"PATH":"%s:%s"}' "$PWD/tools" "$PATH""#);
    let server = dir.write(
        "project/tools/gledit-direnv-server",
        "#!/bin/sh\nsleep 60\n",
    );
    fs::set_permissions(&server, fs::Permissions::from_mode(0o755)).unwrap();
    let (sender, events) = mpsc::channel();
    let mut host = LspHost::new(move |event| {
        let _ = sender.send(event);
    });

    host.execute(
        start("gledit-direnv-server", &dir.0.join("project")),
        &dir.env(),
        Some(&Arc::default()),
    );

    let next = || events.recv_timeout(PATIENT).expect("a server event");
    let LspEvent::Launching { launch, .. } = next() else {
        panic!("the launch is reported first");
    };
    assert_eq!(launch.executable, Some(server));
    assert_eq!(launch.environment, EnvironmentSource::Direnv);
    assert!(matches!(next(), LspEvent::Started { .. }));
}

#[test]
fn a_server_stopped_while_direnv_is_evaluated_is_not_started() {
    let dir = direnv_project("sleep 1");
    let (sender, events) = mpsc::channel();
    let mut host = LspHost::new(move |event| {
        let _ = sender.send(event);
    });
    let env = dir.env();

    host.execute(
        start("sh", &dir.0.join("project")),
        &env,
        Some(&Arc::default()),
    );
    host.execute(
        LspCommand::StopServer {
            server: LspServerId(1),
            generation: ServerGeneration(1),
        },
        &env,
        None,
    );

    let event = events.recv_timeout(PATIENT).expect("a server event");
    assert!(
        matches!(event, LspEvent::Exited { code: None, .. }),
        "{event:?}"
    );
}

#[test]
fn a_resolution_started_before_invalidation_does_not_fill_the_new_cache() {
    let dir = cargo_project();
    dir.write(".envrc", "");
    dir.program(
        "direnv",
        r#"bin="$(dirname "$0")"
if [ -e "$bin/started" ]; then
  printf '{"GLEDIT_STAGE":"new"}'
else
  : >"$bin/started"
  while [ ! -e "$bin/release" ]; do sleep 0.01; done
  printf '{"GLEDIT_STAGE":"old"}'
fi"#,
    );
    dir.program(
        "cargo",
        &format!(
            r#"[ "$GLEDIT_STAGE" = old ] && echo {root}/Cargo.toml || echo {root}/app/Cargo.toml"#,
            root = dir.0.display()
        ),
    );
    let resolver = Arc::new(ProjectResolver::with_timeouts(PATIENT, PATIENT));
    let project = project(&resolver, true);
    let env = dir.env();
    let resolve = || lsp_root(&dir, "app/src/lib.rs", &env, &project);

    thread::scope(|scope| {
        let old = scope.spawn(resolve);
        let deadline = Instant::now() + PATIENT;
        while !dir.0.join("bin/started").exists() {
            assert!(Instant::now() < deadline, "direnv did not start");
            thread::sleep(Duration::from_millis(10));
        }
        resolver.invalidate(ProjectCache::All);
        dir.write("bin/release", "");
        assert_eq!(old.join().expect("the old resolution"), dir.0);
    });

    assert_eq!(resolve(), dir.0.join("app"));
}

/// 言語サーバーとプロジェクトの解決を、UIと同じように実行するWorkspace。
struct App {
    ws: Workspace,
    host: LspHost,
    events: mpsc::Receiver<LspEvent>,
    env: CommandEnv,
    project: Project,
}

impl App {
    /// `direnv` を有効にして、`server` をGoの言語サーバーにした設定で `main.go` を開く。
    fn open(dir: &TempDir, server: &str) -> Self {
        let config = format!("[env]\ndirenv = true\n[languages.go]\nlsp = {server}\n");
        let config_path = dir.write("config.toml", &config);
        let (sender, events) = mpsc::channel();
        let mut ws = Workspace::new_in_directory(&dir.0.join("project"));
        ws.set_config_path(Some(config_path));
        ws.load_startup_config(Ok(Some(config)));
        ws.open_path(&dir.0.join("project/main.go"), None, None);
        let resolver = Arc::new(ProjectResolver::with_timeouts(PATIENT, PATIENT));
        let mut app = Self {
            ws,
            host: LspHost::new(move |event| {
                let _ = sender.send(event);
            }),
            events,
            env: dir.env(),
            project: project(&resolver, true),
        };
        app.drive();
        app
    }

    fn drive(&mut self) {
        loop {
            let effects = self.ws.take_effects();
            if effects.is_empty() {
                break;
            }
            for effect in effects {
                match effect {
                    WorkspaceEffect::Lsp(command) => {
                        self.host
                            .execute(command, &self.env, Some(&self.project.resolver));
                    }
                    WorkspaceEffect::InvalidateProjectCache(cache) => {
                        self.project.resolver.invalidate(cache);
                    }
                    effect => {
                        if let Some(event) = run_project_effect(effect, &self.env, &self.project) {
                            self.ws.handle_event(event);
                        }
                    }
                }
            }
        }
    }

    fn reload_config(&mut self) {
        type_keys(&mut self.ws, ":reload-config\n");
        self.drive();
    }

    /// サーバーのイベントを反映して、次に起動する内容の環境を返す。
    fn next_launch(&mut self) -> EnvironmentSource {
        loop {
            let event = self.events.recv_timeout(PATIENT).expect("a server event");
            let environment = match &event {
                LspEvent::Launching { launch, .. } => Some(launch.environment),
                _ => None,
            };
            self.host.release_exited(&event);
            self.ws.handle_event(WorkspaceEvent::Lsp(event));
            self.drive();
            if let Some(environment) = environment {
                return environment;
            }
        }
    }

    /// サーバーの起動の成否が決まるまで、イベントを反映する。
    fn wait_for_start_result(&mut self) -> bool {
        loop {
            let event = self.events.recv_timeout(PATIENT).expect("a server event");
            let started = match event {
                LspEvent::Started { .. } => Some(true),
                LspEvent::StartFailed { .. } => Some(false),
                _ => None,
            };
            self.host.release_exited(&event);
            self.ws.handle_event(WorkspaceEvent::Lsp(event));
            self.drive();
            if let Some(started) = started {
                return started;
            }
        }
    }
}

/// `allowed` を作るまで `.envrc` の読み込みに失敗し、作った後は `tools` を `PATH` に追加する。
fn blocked_project() -> TempDir {
    let dir = direnv_project(
        r#"if [ -e allowed ]; then
  printf '{"PATH":"%s:%s"}' "$PWD/tools" "$PATH"
else
  echo 'direnv: error .envrc is blocked' >&2
  exit 1
fi"#,
    );
    dir.write("project/main.go", "package main\n");
    let server = dir.write(
        "project/tools/gledit-direnv-server",
        "#!/bin/sh\nexec sleep 60\n",
    );
    fs::set_permissions(&server, fs::Permissions::from_mode(0o755)).unwrap();
    dir
}

#[test]
fn reloading_the_config_after_direnv_allow_starts_a_server_that_was_not_found() {
    let dir = blocked_project();
    let mut app = App::open(&dir, "{ program = 'gledit-direnv-server' }");
    assert_eq!(app.next_launch(), EnvironmentSource::DirenvFallback);
    assert!(!app.wait_for_start_result());

    dir.write("project/allowed", "");
    app.reload_config();

    assert_eq!(app.next_launch(), EnvironmentSource::Direnv);
    assert!(app.wait_for_start_result());
}

#[test]
fn reloading_the_config_restarts_a_running_server_only_when_the_environment_changed() {
    let dir = blocked_project();
    let mut app = App::open(&dir, "{ program = 'sleep', args = ['60'] }");
    assert_eq!(app.next_launch(), EnvironmentSource::DirenvFallback);
    assert!(app.wait_for_start_result());

    app.reload_config();
    let deadline = Instant::now() + PATIENT;
    while dir.calls().len() < 2 {
        assert!(Instant::now() < deadline, "direnv was not evaluated again");
        thread::sleep(Duration::from_millis(10));
    }
    let event = app.events.recv_timeout(Duration::from_millis(500));
    assert!(event.is_err(), "{event:?}");

    dir.write("project/allowed", "");
    app.reload_config();

    assert_eq!(app.next_launch(), EnvironmentSource::Direnv);
}

/// 整形と保存の結果を含めて、外部処理がなくなるまで実行する。
fn run_all(ws: &mut Workspace, env: &CommandEnv, project: &Project) {
    loop {
        let effects = ws.take_effects();
        if effects.is_empty() {
            break;
        }
        for effect in effects {
            if let Some(event) = run_project_effect(effect, env, project) {
                ws.handle_event(event);
            }
        }
    }
}

#[test]
fn formatting_through_a_link_uses_the_environment_of_the_linked_project() {
    let dir = direnv_project(CHANGES);
    let sources = dir.0.join("project/src");
    let outside = dir.0.join("outside");
    fs::create_dir_all(&outside).unwrap();
    std::os::unix::fs::symlink(sources.join("main.go"), outside.join("main.go")).unwrap();
    std::os::unix::fs::symlink(&sources, outside.join("linked")).unwrap();
    let config = format!(
        "[env]\ndirenv = true\n[languages.go]\nformat_on_save = true\n\
         formatter = {{ program = 'sh', args = ['-c', '{SHOW_CHANGES}'] }}\n"
    );
    let env = dir.env();
    let project = project(&Arc::default(), true);
    let mut ws = Workspace::new();
    ws.load_startup_config(Ok(Some(config)));
    ws.open_path(&outside.join("main.go"), None, None);
    run_all(&mut ws, &env, &project);
    let formatted = "from direnv, unset\n";

    type_keys(&mut ws, ":fmt\n");
    run_all(&mut ws, &env, &project);
    let buffer = ws.document().buffer();
    let shown = buffer.slice_to_string(ByteOffset(0)..buffer.byte_len());
    assert_eq!(shown, formatted.trim_end());

    type_keys(&mut ws, "uiedited \x1b:w\n");
    run_all(&mut ws, &env, &project);
    assert_eq!(
        fs::read_to_string(sources.join("main.go")).unwrap(),
        formatted
    );

    // まだないファイルを、リンクしたディレクトリに保存する。
    type_keys(
        &mut ws,
        &format!(":w {}\n", outside.join("linked/copy.go").display()),
    );
    run_all(&mut ws, &env, &project);
    assert_eq!(
        fs::read_to_string(sources.join("copy.go")).unwrap(),
        formatted
    );
}

#[test]
fn saving_to_a_link_whose_target_does_not_exist_yet_uses_the_environment_of_the_target() {
    let dir = direnv_project(CHANGES);
    let sources = dir.0.join("project/src");
    let outside = dir.0.join("outside");
    fs::create_dir_all(&outside).unwrap();
    for name in ["opened.go", "saved.go"] {
        std::os::unix::fs::symlink(sources.join(name), outside.join(name)).unwrap();
    }
    let config = format!(
        "[env]\ndirenv = true\n[languages.go]\nformat_on_save = true\n\
         formatter = {{ program = 'sh', args = ['-c', '{SHOW_CHANGES}'] }}\n"
    );
    let env = dir.env();
    let project = project(&Arc::default(), true);
    let mut ws = Workspace::new();
    ws.load_startup_config(Ok(Some(config)));

    // リンクを開いて保存する場合と、別のバッファからリンクを指定して保存する場合。
    ws.open_path(&outside.join("opened.go"), None, None);
    run_all(&mut ws, &env, &project);
    type_keys(&mut ws, "ix\x1b:w\n");
    run_all(&mut ws, &env, &project);
    type_keys(
        &mut ws,
        &format!(":w {}\n", outside.join("saved.go").display()),
    );
    run_all(&mut ws, &env, &project);

    for name in ["opened.go", "saved.go"] {
        assert_eq!(
            fs::read_to_string(sources.join(name)).ok().as_deref(),
            Some("from direnv, unset\n"),
            "{name}: {:?}",
            ws.status_message()
        );
    }
}

#[test]
fn a_link_retargeted_after_opening_is_formatted_in_the_environment_of_the_new_target() {
    let dir = TempDir::new();
    for name in ["a", "b"] {
        dir.write(&format!("{name}/.envrc"), "");
    }
    dir.program(
        "direnv",
        r#"printf '{"GLEDIT_PROJECT":"%s"}' "$(basename "$PWD")""#,
    );
    let link = dir.0.join("outside/new.go");
    fs::create_dir_all(link.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(dir.0.join("a/new.go"), &link).unwrap();
    let config = "[env]\ndirenv = true\n[languages.go]\nformat_on_save = true\n\
         formatter = { program = 'sh', args = ['-c', 'echo \"$GLEDIT_PROJECT\"'] }\n";
    let env = dir.env();
    let project = project(&Arc::default(), true);
    let mut ws = Workspace::new();
    ws.load_startup_config(Ok(Some(config.to_string())));
    ws.open_path(&link, None, None);
    run_all(&mut ws, &env, &project);

    // 開いた後に、まだないリンク先を別のプロジェクトへ変える。
    fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(dir.0.join("b/new.go"), &link).unwrap();

    type_keys(&mut ws, ":fmt\n");
    run_all(&mut ws, &env, &project);
    let buffer = ws.document().buffer();
    let shown = buffer.slice_to_string(ByteOffset(0)..buffer.byte_len());
    assert_eq!(shown, "b");

    type_keys(&mut ws, "ix\x1b:w\n");
    run_all(&mut ws, &env, &project);
    assert_eq!(
        fs::read_to_string(dir.0.join("b/new.go")).ok().as_deref(),
        Some("b\n"),
        "{:?}",
        ws.status_message()
    );
    assert!(!dir.0.join("a/new.go").exists());
}
