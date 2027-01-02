//! プロジェクトごとに解決する、外部コマンドの環境とRustのLSPプロジェクトルート。
//!
//! `direnv` の環境（ADR-0063）と `cargo` のワークスペース（ADR-0062）はコマンドを実行して調べる
//! ため、UIスレッドの外で呼ぶ。

#[cfg(all(test, unix))]
mod tests;

use std::collections::HashMap;
use std::ffi::OsString;
use std::io::{self, ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use gledit_core::ProjectCache;
use serde_json::Value;

use crate::command_env::{CommandEnv, kill_group, signal_group};

/// ワークスペースの判定を待つ時間の上限。
const CARGO_TIMEOUT: Duration = Duration::from_secs(3);
/// `direnv` の評価を待つ時間の上限。
const DIRENV_TIMEOUT: Duration = Duration::from_secs(5);
/// コマンドが終了した後に、標準エラー出力を読み切るのを待つ時間。超える場合は、パイプを引き継いだ
/// プロセスを強制終了する。
const STDERR_GRACE: Duration = Duration::from_millis(200);
const EXIT_POLL: Duration = Duration::from_millis(5);
/// コマンドの出力を保持する上限。標準出力が超えた場合は失敗にし、標準エラー出力は末尾を残す。
const OUTPUT_LIMIT: usize = 4 * 1024 * 1024;

/// 同じキーの解決を1回にまとめるキャッシュ。
type Cache<T> = HashMap<PathBuf, Arc<OnceLock<T>>>;

pub(crate) struct ProjectResolver {
    caches: Mutex<Caches>,
    running: Mutex<Running>,
    cargo_timeout: Duration,
    direnv_timeout: Duration,
}

#[derive(Default)]
struct Caches {
    /// キャッシュを破棄した回数。
    generation: u64,
    /// `.envrc` があるディレクトリごとの環境。
    environments: Cache<CommandEnv>,
    /// 文書の親ディレクトリごとの、Cargoのワークスペースルート。
    workspace_roots: Cache<Option<PathBuf>>,
}

/// 1回の解決処理。開始した後にキャッシュが破棄された場合は、以後の結果をキャッシュに登録しない。
/// 破棄する前の環境で求めた値を、破棄した後の解決に使わせないためである。
pub(crate) struct Resolution<'a> {
    resolver: &'a ProjectResolver,
    generation: u64,
}

/// 実行中のコマンド。
#[derive(Default)]
struct Running {
    children: HashMap<u64, Child>,
    next: u64,
    /// 終了に向かうため、新しいコマンドを起動しない。
    closed: bool,
}

struct Output {
    status: ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

enum RunError {
    Spawn(io::Error),
    TimedOut,
    OutputTooLarge,
    Canceled,
}

impl Default for ProjectResolver {
    fn default() -> Self {
        Self::with_timeouts(CARGO_TIMEOUT, DIRENV_TIMEOUT)
    }
}

impl ProjectResolver {
    fn with_timeouts(cargo_timeout: Duration, direnv_timeout: Duration) -> Self {
        Self {
            caches: Mutex::default(),
            running: Mutex::default(),
            cargo_timeout,
            direnv_timeout,
        }
    }

    /// キャッシュを破棄して、次の解決でコマンドを実行し直す。
    pub(crate) fn invalidate(&self, cache: ProjectCache) {
        let mut caches = lock(&self.caches);
        caches.generation += 1;
        caches.workspace_roots.clear();
        if cache == ProjectCache::All {
            caches.environments.clear();
        }
    }

    /// 今のキャッシュを使う解決処理を始める。
    pub(crate) fn begin(&self) -> Resolution<'_> {
        Resolution {
            resolver: self,
            generation: lock(&self.caches).generation,
        }
    }

    /// 環境だけを解決する。[`Resolution::environment`] を参照する。
    pub(crate) fn environment(
        &self,
        base: &CommandEnv,
        directory: &Path,
        direnv: bool,
    ) -> CommandEnv {
        self.begin().environment(base, directory, direnv)
    }

    /// 実行中のコマンドを強制終了し、以後は起動しない。
    pub(crate) fn kill_all(&self) {
        let mut running = lock(&self.running);
        running.closed = true;
        for (_, child) in running.children.drain() {
            kill_group(child);
        }
    }

    fn locate_workspace(&self, env: &CommandEnv, directory: &Path) -> Option<PathBuf> {
        let mut command = Command::new("cargo");
        env.apply(&mut command);
        command
            .args(["locate-project", "--workspace", "--message-format", "plain"])
            .current_dir(directory);
        let output = self.run(command, self.cargo_timeout).ok()?;
        if !output.status.success() {
            return None;
        }
        let manifest = PathBuf::from(String::from_utf8(output.stdout).ok()?.trim_end());
        let valid = manifest.is_absolute()
            && manifest
                .file_name()
                .is_some_and(|name| name == "Cargo.toml")
            && manifest.is_file();
        if !valid {
            return None;
        }
        manifest.parent()?.canonicalize().ok()
    }

    /// `directory` で `direnv export json` を実行する。`direnv allow` は実行しないため、許可して
    /// いない `.envrc` は失敗になる。
    fn export(&self, base: &CommandEnv, directory: &Path) -> CommandEnv {
        let mut command = Command::new("direnv");
        base.apply(&mut command);
        command.args(["export", "json"]).current_dir(directory);
        let reason = match self.run(command, self.direnv_timeout) {
            Ok(output) if output.status.success() => match parse_export(&output.stdout) {
                Some(changes) => return base.with_direnv(changes),
                None => "direnv printed invalid JSON".to_string(),
            },
            Ok(output) => error_line(&output.stderr)
                .unwrap_or_else(|| format!("direnv failed ({})", output.status)),
            Err(RunError::Spawn(err)) if err.kind() == ErrorKind::NotFound => {
                "direnv not found in PATH".to_string()
            }
            Err(RunError::Spawn(err)) => format!("Failed to run direnv: {err}"),
            Err(RunError::TimedOut) => {
                format!("direnv timed out after {:?}", self.direnv_timeout)
            }
            Err(RunError::OutputTooLarge) => "direnv output exceeds the size limit".to_string(),
            Err(RunError::Canceled) => "direnv was canceled".to_string(),
        };
        base.with_direnv_failure(&reason)
    }

    /// `command` を専用のプロセスグループで実行する。`timeout` までに終了して標準出力を閉じない
    /// 場合と、標準出力が上限を超える場合は、グループごと強制終了して回収し、出力を使わない。
    fn run(&self, mut command: Command, timeout: Duration) -> Result<Output, RunError> {
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut command, 0);

        let (id, stdout, stderr) = {
            // 起動してから記録するまでの間に終了へ向かわないように、ロックしたまま起動する。
            let mut running = lock(&self.running);
            if running.closed {
                return Err(RunError::Canceled);
            }
            let mut child = command.spawn().map_err(RunError::Spawn)?;
            let stdout = collect(child.stdout.take().expect("stdout is piped"));
            let stderr = collect(child.stderr.take().expect("stderr is piped"));
            running.next += 1;
            let id = running.next;
            running.children.insert(id, child);
            (id, stdout, stderr)
        };
        let deadline = Instant::now() + timeout;
        let mut exited: Option<(ExitStatus, Instant)> = None;
        let status = loop {
            {
                let mut running = lock(&self.running);
                let Some(child) = running.children.get_mut(&id) else {
                    return Err(RunError::Canceled);
                };
                // 上限を超えたかは、読み終えたかを調べた後に確かめると取りこぼさない。
                let finished = stdout.is_finished();
                let mut abort = stdout.overflowed().then_some(RunError::OutputTooLarge);
                // 子孫プロセスが標準出力を持つ間はグループを終了できるように、回収しない。
                if abort.is_none() && finished && exited.is_none() {
                    match child.try_wait() {
                        Ok(status) => {
                            exited = status.map(|status| (status, Instant::now() + STDERR_GRACE));
                        }
                        Err(_) => abort = Some(RunError::TimedOut),
                    }
                }
                if let Some((status, grace)) = exited {
                    let drained = stderr.is_finished();
                    if drained || Instant::now() >= grace.min(deadline) {
                        if !drained {
                            signal_group(child);
                        }
                        running.children.remove(&id);
                        break status;
                    }
                } else if abort.is_none() && Instant::now() >= deadline {
                    abort = Some(RunError::TimedOut);
                }
                if let Some(error) = abort {
                    if let Some(child) = running.children.remove(&id) {
                        kill_group(child);
                    }
                    return Err(error);
                }
            }
            thread::sleep(EXIT_POLL);
        };
        Ok(Output {
            status,
            stdout: stdout.take(),
            stderr: stderr.take(),
        })
    }
}

impl Resolution<'_> {
    /// `directory` で使う環境。`direnv` が有効で、`directory` か祖先に `.envrc` があれば、`base` に
    /// `direnv` の差分を重ねる。評価できない場合は、理由を持つ `base` を返す。
    pub(crate) fn environment(
        &self,
        base: &CommandEnv,
        directory: &Path,
        direnv: bool,
    ) -> CommandEnv {
        if !direnv {
            return base.clone();
        }
        let Some(envrc) = directory
            .ancestors()
            .find(|ancestor| ancestor.join(".envrc").is_file())
        else {
            return base.clone();
        };
        self.cached(
            |caches| &mut caches.environments,
            envrc,
            || self.resolver.export(base, envrc),
        )
    }

    /// `directory` のクレートが属するCargoワークスペースのルート（ADR-0062）。判定できない場合は
    /// `None`。
    pub(crate) fn workspace_root(&self, env: &CommandEnv, directory: &Path) -> Option<PathBuf> {
        self.cached(
            |caches| &mut caches.workspace_roots,
            directory,
            || self.resolver.locate_workspace(env, directory),
        )
    }

    /// `key` の値。なければ `resolve` で求める。同じキーを解決中の呼び出しがあれば、その結果を
    /// 待つ。開始した後にキャッシュが破棄された場合は、キャッシュを使わない。
    fn cached<T: Clone>(
        &self,
        select: impl FnOnce(&mut Caches) -> &mut Cache<T>,
        key: &Path,
        resolve: impl FnOnce() -> T,
    ) -> T {
        let cell = {
            let mut caches = lock(&self.resolver.caches);
            (caches.generation == self.generation).then(|| {
                select(&mut caches)
                    .entry(key.to_path_buf())
                    .or_default()
                    .clone()
            })
        };
        match cell {
            Some(cell) => cell.get_or_init(resolve).clone(),
            None => resolve(),
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// 別のスレッドで読んでいる出力。
struct Collected {
    data: Arc<Mutex<Captured>>,
    /// 読み終えると切断される。
    end: mpsc::Receiver<()>,
}

#[derive(Default)]
struct Captured {
    /// 末尾の [`OUTPUT_LIMIT`] バイト。
    data: Vec<u8>,
    overflowed: bool,
}

impl Collected {
    fn is_finished(&self) -> bool {
        self.end.try_recv() == Err(mpsc::TryRecvError::Disconnected)
    }

    fn overflowed(&self) -> bool {
        lock(&self.data).overflowed
    }

    /// ここまでに読んだ出力。
    fn take(self) -> Vec<u8> {
        std::mem::take(&mut lock(&self.data).data)
    }
}

fn collect(mut pipe: impl Read + Send + 'static) -> Collected {
    let data = Arc::new(Mutex::new(Captured::default()));
    let (done, end) = mpsc::channel::<()>();
    let output = data.clone();
    thread::spawn(move || {
        let _done = done;
        let mut chunk = [0; 16 * 1024];
        loop {
            let length = match pipe.read(&mut chunk) {
                Ok(0) => return,
                Ok(length) => length,
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(_) => return,
            };
            let mut output = lock(&output);
            output.data.extend_from_slice(&chunk[..length]);
            let excess = output.data.len().saturating_sub(OUTPUT_LIMIT);
            output.overflowed |= excess > 0;
            output.data.drain(..excess);
        }
    });
    Collected { data, end }
}

/// `direnv export json` が出力した差分。変更がない場合は、何も出力されない。
fn parse_export(stdout: &[u8]) -> Option<Vec<(OsString, Option<OsString>)>> {
    if stdout.trim_ascii().is_empty() {
        return Some(Vec::new());
    }
    let changes: serde_json::Map<String, Value> = serde_json::from_slice(stdout).ok()?;
    changes
        .into_iter()
        .map(|(name, value)| match value {
            Value::String(value) => Some((name.into(), Some(value.into()))),
            Value::Null => Some((name.into(), None)),
            _ => None,
        })
        .collect()
}

/// `direnv` の標準エラー出力から、失敗の理由の行を取り出す。
fn error_line(stderr: &[u8]) -> Option<String> {
    let text = without_escapes(&String::from_utf8_lossy(stderr));
    let lines = || text.lines().map(str::trim).filter(|line| !line.is_empty());
    lines()
        .filter_map(|line| line.strip_prefix("direnv: error "))
        .next_back()
        .or_else(|| lines().next_back())
        .map(str::to_string)
}

/// 端末の色を指定するエスケープシーケンスを取り除く。
fn without_escapes(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch != '\x1b' {
            plain.push(ch);
        } else if chars.next() == Some('[') {
            // CSIは `@` から `~` までの1文字で終わる。
            chars.find(|ch| ('@'..='~').contains(ch));
        }
    }
    plain
}
