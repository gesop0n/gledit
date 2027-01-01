//! 外部コマンドに渡す環境と、起動経路の判定（ADR-0027）。
//!
//! FinderやDockから起動したアプリには最小の `PATH` しか渡らないため、ログインシェルの環境で
//! 補う。CLIから起動した場合は、`nix develop` や `direnv` が設定した親の環境をそのまま使う。

#[cfg(all(test, unix))]
mod tests;

use std::collections::{BTreeMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::io::{self, ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc};
use std::thread;
use std::time::{Duration, Instant};

/// `bundle.rs` が、CLIの `gle` からバンドル内の実体を起動し直すときに設定する変数。
pub(crate) const CLI_LAUNCH_VAR: &str = "GLEDIT_CLI_LAUNCH";
/// ログインシェルの環境を待つ時間の上限。
const SHELL_TIMEOUT: Duration = Duration::from_secs(3);
/// 環境を出力したシェルが、自分で終了するのを待つ時間。
const EXIT_GRACE: Duration = Duration::from_millis(200);
const EXIT_POLL: Duration = Duration::from_millis(10);
/// シェルの出力を読み込む上限。起動時に出力し続ける設定で、メモリを使い切らないようにする。
const OUTPUT_LIMIT: usize = 4 * 1024 * 1024;
const DEFAULT_SHELL: &str = "/bin/zsh";
const BEGIN_MARKER: &str = "__GLEDIT_ENV_BEGIN__";
const END_MARKER: &str = "__GLEDIT_ENV_END__";
/// シェル、端末、開発環境のツールから起動した場合に設定されている変数。
const SHELL_LAUNCH_VARS: [&str; 5] = [
    "SHLVL",
    "TERM",
    "TERM_PROGRAM",
    "IN_NIX_SHELL",
    "DIRENV_DIR",
];
/// macOSがGUIアプリへ渡す `PATH` のディレクトリ。
const MINIMAL_PATH: [&str; 4] = ["/usr/bin", "/bin", "/usr/sbin", "/sbin"];
/// ログインシェルの環境を取得できない場合に `PATH` へ補うディレクトリ。`~/` はホームディレクトリ。
const FALLBACK_DIRS: [&str; 5] = [
    "/opt/homebrew/bin",
    "/usr/local/bin",
    "/run/current-system/sw/bin",
    "~/.nix-profile/bin",
    "/nix/var/nix/profiles/default/bin",
];
/// 環境の取得に使ったシェル自体の状態を表すため、取り込まない変数。
const SHELL_STATE_VARS: [&str; 4] = ["_", "OLDPWD", "PWD", "SHLVL"];

pub(crate) type Vars = BTreeMap<OsString, OsString>;

/// 外部コマンドに渡す環境。親プロセスの環境に上書きする変数だけを持つ。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct CommandEnv {
    overrides: Arc<Vars>,
}

impl CommandEnv {
    pub(crate) fn new(overrides: Vars) -> Self {
        Self {
            overrides: Arc::new(overrides),
        }
    }

    /// 親プロセスの環境をそのまま使う。
    pub(crate) fn inherit() -> Self {
        Self::default()
    }

    /// `command` に環境を設定する。`PATH` を設定した場合は、起動するプログラムもその `PATH`
    /// から探される。
    pub(crate) fn apply(&self, command: &mut Command) {
        command
            .env_remove(CLI_LAUNCH_VAR)
            .envs(self.overrides.iter());
    }
}

/// 起動した時点で分かる、外部コマンドの環境。
pub(crate) enum CommandEnvSource {
    Ready(CommandEnv),
    /// ログインシェルの環境を取得している。
    Resolving {
        /// 取得が終わると届く。
        env: async_channel::Receiver<CommandEnv>,
        shell: ShellGuard,
    },
}

/// 取得に使うログインシェル。取得するスレッドと [`ShellGuard`] で共有する。
#[derive(Debug, Default)]
struct ShellProcess {
    child: Option<Child>,
    /// 打ち切りを指示されたため、起動しない。
    cancelled: bool,
}

/// 環境の取得を打ち切るハンドル。破棄した場合も打ち切る。
#[derive(Debug, Default)]
pub(crate) struct ShellGuard(Arc<Mutex<ShellProcess>>);

impl ShellGuard {
    /// ログインシェルと、シェルが起動したプロセスを強制終了して、シェルを回収する。まだ起動して
    /// いなければ、起動しない。
    pub(crate) fn cancel(&self) {
        let mut process = lock(&self.0);
        process.cancelled = true;
        if let Some(child) = process.child.take() {
            kill_group(child);
        }
    }
}

impl Drop for ShellGuard {
    fn drop(&mut self) {
        self.cancel();
    }
}

fn lock(process: &Mutex<ShellProcess>) -> MutexGuard<'_, ShellProcess> {
    process.lock().unwrap_or_else(PoisonError::into_inner)
}

/// 起動の経路に応じて環境を用意する。macOSでGUIから起動した場合は、ウィンドウの表示を待たせない
/// ように、別のスレッドでログインシェルの環境を取得する。
pub(crate) fn prepare() -> CommandEnvSource {
    let parent: Vars = std::env::vars_os().collect();
    if !cfg!(target_os = "macos") || launched_from_cli(&parent) {
        return CommandEnvSource::Ready(CommandEnv::inherit());
    }
    resolve_in_background(parent, SHELL_TIMEOUT)
}

/// `parent` の環境で起動するログインシェルの環境を、別のスレッドで取得する。
pub(crate) fn resolve_in_background(parent: Vars, timeout: Duration) -> CommandEnvSource {
    let (sender, receiver) = async_channel::bounded(1);
    let shell = ShellGuard::default();
    let process = shell.0.clone();
    thread::spawn(move || {
        // 受け取る側がないのは終了するときだけのため、エラーは無視する。
        let _ = sender.send_blocking(resolve(&parent, timeout, &process));
    });
    CommandEnvSource::Resolving {
        env: receiver,
        shell,
    }
}

/// `parent` の環境を持つプロセスが、CLIから起動されたか。
fn launched_from_cli(parent: &Vars) -> bool {
    let has = |name: &str| parent.contains_key(OsStr::new(name));
    has(CLI_LAUNCH_VAR)
        || SHELL_LAUNCH_VARS.iter().any(|name| has(name)) && !has_minimal_path(parent)
}

fn has_minimal_path(parent: &Vars) -> bool {
    path_dirs(parent).all(|dir| MINIMAL_PATH.iter().any(|minimal| dir == Path::new(minimal)))
}

/// `vars` の `PATH` のディレクトリ。空の要素はカレントディレクトリを指すため、除く。
fn path_dirs(vars: &Vars) -> impl Iterator<Item = PathBuf> {
    vars.get(OsStr::new("PATH"))
        .into_iter()
        .flat_map(std::env::split_paths)
        .filter(|dir| !dir.as_os_str().is_empty())
}

/// ログインシェルの環境を取得して、`parent` と合わせる。`timeout` 以内に取得できない場合は、
/// 標準のディレクトリを `PATH` に補う。
fn resolve(parent: &Vars, timeout: Duration, process: &Mutex<ShellProcess>) -> CommandEnv {
    let shell = login_shell(parent);
    let read = LoginShell::spawn(&shell, parent, process).and_then(|login| login.wait(timeout));
    match read {
        Ok(vars) => merge(parent, vars),
        Err(reason) => {
            // 打ち切った場合は、取得の失敗として扱わない。
            if !lock(process).cancelled {
                eprintln!("gle: failed to read the login shell environment: {reason}");
            }
            fallback(parent)
        }
    }
}

fn login_shell(parent: &Vars) -> PathBuf {
    parent
        .get(OsStr::new("SHELL"))
        .map(PathBuf::from)
        .filter(|shell| shell.is_absolute() && is_executable(shell))
        .unwrap_or_else(|| PathBuf::from(DEFAULT_SHELL))
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    path.is_file()
}

/// 環境を出力させるために起動したログインシェル。
struct LoginShell<'a> {
    program: &'a Path,
    process: &'a Mutex<ShellProcess>,
    /// 読んだ環境。読み取りのスレッドが終わると切断される。
    output: mpsc::Receiver<Option<Vars>>,
}

impl<'a> LoginShell<'a> {
    /// `parent` の環境で、専用のプロセスグループに `program` を起動する。
    fn spawn(
        program: &'a Path,
        parent: &Vars,
        process: &'a Mutex<ShellProcess>,
    ) -> Result<Self, String> {
        let script =
            format!("printf '%s' {BEGIN_MARKER}; command env -0; printf '%s' {END_MARKER}");
        let mut command = Command::new(program);
        // 対話モードのzshは、端末があると別のプロセスグループから端末を取ろうとして停止する。
        // ジョブ制御を切ると停止せず、シェルが起動するプロセスも同じプロセスグループに残る。
        if program.file_name() == Some(OsStr::new("zsh")) {
            command.arg("+m");
        }
        command
            // `mise` などを対話シェルの設定で有効にする利用者がいるため、`-i` も指定する。
            .args(["-i", "-l", "-c", &script])
            .env_clear()
            .envs(parent)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        // シェルが起動したプロセスも、まとめて強制終了できるようにする。
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut command, 0);

        // 起動してから記録するまでの間に打ち切られないように、ロックしたまま起動する。
        let mut state = lock(process);
        if state.cancelled {
            return Err("cancelled".to_string());
        }
        let mut child = command
            .spawn()
            .map_err(|err| format!("{}: {err}", program.display()))?;
        let stdout = child.stdout.take().expect("stdout is piped");
        state.child = Some(child);
        drop(state);

        let (sender, output) = mpsc::channel();
        // シェルが起動した別のプロセスがパイプを持ち続けることがあるため、終了を待たない。
        thread::spawn(move || read_output(stdout, &sender));
        Ok(Self {
            program,
            process,
            output,
        })
    }

    /// シェルが環境を出力するのを `timeout` まで待つ。取得できない場合は、プロセスグループごと
    /// 強制終了する。
    fn wait(&self, timeout: Duration) -> Result<Vars, String> {
        let deadline = Instant::now() + timeout;
        let program = self.program.display();
        match self.output.recv_timeout(timeout) {
            Ok(Some(vars)) => {
                reap(self.process, deadline.min(Instant::now() + EXIT_GRACE));
                Ok(vars)
            }
            Ok(None) => {
                kill(self.process);
                Err(format!("{program} printed no environment"))
            }
            Err(_) => {
                kill(self.process);
                Err(format!("{program} did not finish in time"))
            }
        }
    }
}

/// `deadline` まで終了を待ち、終わらなければプロセスグループごと強制終了する。自分で終了した
/// シェルが残したプロセスは、利用者の設定が常駐させたものとして残す。
fn reap(process: &Mutex<ShellProcess>, deadline: Instant) {
    loop {
        {
            let mut state = lock(process);
            // 打ち切られた場合は、回収も済んでいる。
            let Some(child) = &mut state.child else {
                return;
            };
            match child.try_wait() {
                Ok(Some(_)) => {
                    state.child = None;
                    return;
                }
                Ok(None) if Instant::now() < deadline => {}
                _ => break,
            }
        }
        thread::sleep(EXIT_POLL);
    }
    kill(process);
}

/// 残っているシェルを、プロセスグループごと強制終了する。
fn kill(process: &Mutex<ShellProcess>) {
    if let Some(child) = lock(process).child.take() {
        kill_group(child);
    }
}

/// 専用のプロセスグループで起動した `child` を、同じグループのプロセスごと強制終了して回収する。
pub(crate) fn kill_group(mut child: Child) {
    // 標準ライブラリにはプロセスグループへシグナルを送る手段がないため、`sh` の `kill` を使う。
    // 回収する前の子プロセスのPIDは再利用されないため、別のグループには届かない。
    let _ = Command::new("/bin/sh")
        .args(["-c", "kill -9 \"-$1\"", "sh"])
        .arg(child.id().to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    // 上の実行に失敗しても、子プロセスは終了させる。
    let _ = child.kill();
    let _ = child.wait();
}

/// 環境の出力がそろった時点で `sender` へ送る。そろわずに終わる場合は `None` を送る。
fn read_output(mut pipe: impl Read, sender: &mpsc::Sender<Option<Vars>>) {
    let mut output = Vec::new();
    let mut chunk = [0; 16 * 1024];
    let vars = loop {
        let length = match pipe.read(&mut chunk) {
            Ok(0) => break None,
            Ok(length) => length,
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(_) => break None,
        };
        output.extend_from_slice(&chunk[..length]);
        if let Some(vars) = parse_env(&output) {
            break Some(vars);
        }
        if output.len() > OUTPUT_LIMIT {
            break None;
        }
    };
    // 時間切れの後は受け取る側がないため、エラーは無視する。
    let _ = sender.send(vars);
    // 残りを読み捨てて、終了する前のシェルがパイプの詰まりで止まらないようにする。
    let _ = io::copy(&mut pipe, &mut io::sink());
}

/// 開始と終了の目印に挟まれた `env -0` の出力を読む。目印がそろわない場合は `None`。目印の外の
/// 出力は、シェルの設定が出力したものとして無視する。
fn parse_env(output: &[u8]) -> Option<Vars> {
    let start = find(output, BEGIN_MARKER.as_bytes())? + BEGIN_MARKER.len();
    let body = &output[start..];
    // 各変数はNULで終わるため、値に終了の目印を含んでいても区別できる。
    let terminator = [b"\0", END_MARKER.as_bytes()].concat();
    let end = find(body, &terminator)?;
    let vars = body[..end]
        .split(|&byte| byte == 0)
        .filter_map(|entry| {
            let equals = entry.iter().position(|&byte| byte == b'=')?;
            let (name, value) = (&entry[..equals], &entry[equals + 1..]);
            (!name.is_empty()).then(|| (os_string(name), os_string(value)))
        })
        .collect();
    Some(vars)
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

#[cfg(unix)]
fn os_string(bytes: &[u8]) -> OsString {
    use std::os::unix::ffi::OsStringExt;
    OsString::from_vec(bytes.to_vec())
}

#[cfg(not(unix))]
fn os_string(bytes: &[u8]) -> OsString {
    String::from_utf8_lossy(bytes).into_owned().into()
}

/// ログインシェルの `PATH` を親の `PATH` より前に並べる。ほかの変数は、起動した時点の値を
/// 上書きしないように、親にないものだけを取り込む。
fn merge(parent: &Vars, shell: Vars) -> CommandEnv {
    let path = join_unique(path_dirs(&shell).chain(path_dirs(parent)));
    let mut overrides: Vars = shell
        .into_iter()
        .filter(|(name, _)| {
            !parent.contains_key(name)
                && name != CLI_LAUNCH_VAR
                && !SHELL_STATE_VARS.iter().any(|state| name == state)
        })
        .collect();
    if let Some(path) = path {
        overrides.insert("PATH".into(), path);
    }
    CommandEnv::new(overrides)
}

/// 親の `PATH` の後に、存在する標準のディレクトリを補う。
fn fallback(parent: &Vars) -> CommandEnv {
    let home = parent.get(OsStr::new("HOME")).map(PathBuf::from);
    let standard = FALLBACK_DIRS
        .iter()
        .filter_map(|dir| match dir.strip_prefix("~/") {
            Some(relative) => home.as_ref().map(|home| home.join(relative)),
            None => Some(PathBuf::from(dir)),
        })
        .filter(|dir| dir.is_dir());
    let path = join_unique(path_dirs(parent).chain(standard));
    CommandEnv::new(
        path.into_iter()
            .map(|path| (OsString::from("PATH"), path))
            .collect(),
    )
}

/// 重複を除いて `PATH` の形式にする。ディレクトリがないか、区切り文字を含むものがあれば `None`。
fn join_unique(dirs: impl Iterator<Item = PathBuf>) -> Option<OsString> {
    let mut seen = HashSet::new();
    let unique: Vec<PathBuf> = dirs.filter(|dir| seen.insert(dir.clone())).collect();
    if unique.is_empty() {
        return None;
    }
    std::env::join_paths(unique).ok()
}
