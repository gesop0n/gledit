//! 外部フォーマッタの実行（ADR-0014、ADR-0049）。

use std::io::{self, ErrorKind, Read, Write};
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use gledit_core::FormatterSpec;

use crate::command_env::{CommandEnv, kill_group};

/// 整形を待つ時間の上限。保存は整形の完了を待つため、超えた場合は強制終了する。
const TIMEOUT: Duration = Duration::from_secs(5);
/// 整形した本文として受け取る標準出力の上限。
const OUTPUT_LIMIT: u64 = 16 * 1024 * 1024;
/// 失敗の説明に使う標準エラー出力の上限。
const ERROR_LIMIT: u64 = 64 * 1024;
const EXIT_POLL: Duration = Duration::from_millis(1);

/// 実行中のフォーマッタ。打ち切りを指示する側と、実行するスレッドで共有する。
#[derive(Debug, Default)]
pub(crate) struct FormatterProcess(Mutex<ProcessState>);

#[derive(Debug, Default)]
struct ProcessState {
    child: Option<Child>,
    /// 打ち切りを指示されたため、起動しない。
    cancelled: bool,
}

impl FormatterProcess {
    fn state(&self) -> MutexGuard<'_, ProcessState> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// フォーマッタと、フォーマッタが起動したプロセスを強制終了して回収する。まだ起動して
    /// いなければ、起動しない。
    fn cancel(&self) {
        self.state().cancelled = true;
        self.kill();
    }

    fn kill(&self) {
        if let Some(child) = self.state().child.take() {
            kill_group(child);
        }
    }

    /// `deadline` まで終了を待つ。回収するとプロセスグループを強制終了できなくなるため、出力を
    /// すべて受け取ってから呼ぶ。
    fn wait(&self, deadline: Instant) -> Result<ExitStatus, Abort> {
        loop {
            {
                let mut state = self.state();
                let Some(child) = &mut state.child else {
                    return Err(Abort::Canceled);
                };
                if let Some(status) = child.try_wait().map_err(Abort::Io)? {
                    // 回収した後のPIDは再利用されるため、打ち切る対象から外す。
                    state.child = None;
                    return Ok(status);
                }
            }
            if Instant::now() >= deadline {
                return Err(Abort::TimedOut);
            }
            thread::sleep(EXIT_POLL);
        }
    }
}

/// フォーマッタを打ち切るハンドル。破棄した場合も打ち切る。
#[derive(Debug, Default)]
pub(crate) struct FormatterGuard(Arc<FormatterProcess>);

impl FormatterGuard {
    /// 実行するスレッドへ渡す。
    pub(crate) fn process(&self) -> Arc<FormatterProcess> {
        Arc::clone(&self.0)
    }
}

impl Drop for FormatterGuard {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

/// `input` を標準入力へ渡して `spec` を実行し、標準出力をそのまま返す。失敗した場合と、時間か
/// 出力の上限を超えた場合、`process` で打ち切られた場合は、ステータスバーに表示する1行の説明を
/// 返す。終了まで呼び出し元のスレッドを止めるため、UIスレッドの外で呼ぶ。
pub(crate) fn run(
    env: &CommandEnv,
    spec: &FormatterSpec,
    input: &str,
    process: &FormatterProcess,
) -> Result<String, String> {
    run_within(env, spec, input, process, TIMEOUT, OUTPUT_LIMIT)
}

fn run_within(
    env: &CommandEnv,
    spec: &FormatterSpec,
    input: &str,
    process: &FormatterProcess,
    timeout: Duration,
    output_limit: u64,
) -> Result<String, String> {
    let program = &spec.program;
    let mut command = Command::new(program);
    env.apply(&mut command);
    command
        .args(&spec.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // 打ち切るときに、フォーマッタが起動したプロセスもまとめて強制終了できるようにする。
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    // 起動してから記録するまでの間に打ち切られないように、ロックしたまま起動する。
    let mut state = process.state();
    if state.cancelled {
        return Err(format!("{program} was canceled"));
    }
    let mut child = command.spawn().map_err(|err| match err.kind() {
        ErrorKind::NotFound => format!("{program} not found in PATH"),
        _ => format!("Failed to run {program}: {err}"),
    })?;
    let pipes = (
        child.stdin.take().expect("stdin is piped"),
        child.stdout.take().expect("stdout is piped"),
        child.stderr.take().expect("stderr is piped"),
    );
    state.child = Some(child);
    drop(state);

    let deadline = Instant::now() + timeout;
    let finished = communicate(pipes, input, deadline, output_limit)
        .and_then(|received| Ok((process.wait(deadline)?, received)));
    let (status, output) = match finished {
        Ok(finished) => finished,
        Err(abort) => {
            process.kill();
            return Err(match abort {
                Abort::TimedOut => format!("{program} timed out after {timeout:?}"),
                Abort::OutputTooLarge => format!("{program} output exceeds the size limit"),
                Abort::Canceled => format!("{program} was canceled"),
                Abort::Io(err) => format!("Failed to run {program}: {err}"),
            });
        }
    };

    if !status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(
            match stderr.lines().map(str::trim).find(|line| !line.is_empty()) {
                Some(line) => format!("{program}: {line}"),
                None => format!("{program} failed ({status})"),
            },
        );
    }
    // 途中までしか送れていない本文の整形結果を反映すると、残りが消える。
    if !output.sent {
        return Err(format!("Failed to send the buffer to {program}"));
    }
    String::from_utf8(output.stdout).map_err(|_| format!("{program} returned invalid UTF-8"))
}

/// フォーマッタから受け取った出力。
struct Received {
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    /// 入力をすべて送れたか。
    sent: bool,
}

/// フォーマッタの終了を待たずに打ち切る理由。
enum Abort {
    TimedOut,
    OutputTooLarge,
    Canceled,
    Io(io::Error),
}

/// フォーマッタへ `input` を送り、`deadline` までに出力を受け取る。エラーを返す場合は、呼び出し側が
/// 強制終了する。
fn communicate(
    (mut stdin, stdout, stderr): (ChildStdin, ChildStdout, ChildStderr),
    input: &str,
    deadline: Instant,
    output_limit: u64,
) -> Result<Received, Abort> {
    let input = input.as_bytes().to_vec();
    // 入力を読み切る前に出力するフォーマッタでは、書き込みと読み出しを同時に進めないとパイプが
    // 詰まって互いに待ち続けるため、別スレッドで送る。
    let sent = in_background(move || stdin.write_all(&input));
    // 上限を超えたことが分かるように、1バイト多く読む。
    let stdout = read_up_to(stdout, output_limit + 1);
    let stderr = read_head(stderr, ERROR_LIMIT);

    let remaining = || deadline.saturating_duration_since(Instant::now());
    let stdout = stdout
        .recv_timeout(remaining())
        .map_err(|_| Abort::TimedOut)?
        .map_err(Abort::Io)?;
    if stdout.len() as u64 > output_limit {
        return Err(Abort::OutputTooLarge);
    }
    let stderr = stderr
        .recv_timeout(remaining())
        .map_err(|_| Abort::TimedOut)?
        .map_err(Abort::Io)?;
    let sent = sent
        .recv_timeout(remaining())
        .map_err(|_| Abort::TimedOut)?
        .is_ok();
    Ok(Received {
        stdout,
        stderr,
        sent,
    })
}

/// `work` を別スレッドで実行して、結果を送る。子プロセスが起動した別のプロセスがパイプを持ち
/// 続けることがあるため、スレッドの終了は待たない。
fn in_background<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Receiver<T> {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        // 打ち切った後は受け取る側がないため、エラーは無視する。
        let _ = sender.send(work());
    });
    receiver
}

/// `pipe` をEOFまで別スレッドで読み、先頭の `limit` バイトまでを送る。残りは読み捨てる。EOFより前に
/// 送ると、パイプを持つ子孫プロセスを残したまま成功するため、残る場合は呼び出し側の期限で打ち切る。
fn read_head(mut pipe: impl Read + Send + 'static, limit: u64) -> Receiver<io::Result<Vec<u8>>> {
    in_background(move || {
        let mut head = Vec::new();
        pipe.by_ref().take(limit).read_to_end(&mut head)?;
        io::copy(&mut pipe, &mut io::sink())?;
        Ok(head)
    })
}

/// `pipe` の先頭の `limit` バイトまでを別スレッドで読んで送る。EOFより先に `limit` に達した場合は、
/// その時点で送る。残りは読み捨てて、パイプが詰まって子プロセスが止まることを防ぐ。
fn read_up_to(mut pipe: impl Read + Send + 'static, limit: u64) -> Receiver<io::Result<Vec<u8>>> {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let mut data = Vec::new();
        let result = pipe
            .by_ref()
            .take(limit)
            .read_to_end(&mut data)
            .map(|_| data);
        // 打ち切った後は受け取る側がないため、エラーは無視する。
        let _ = sender.send(result);
        let _ = io::copy(&mut pipe, &mut io::sink());
    });
    receiver
}

#[cfg(all(test, unix))]
mod tests {
    use std::path::{Path, PathBuf};

    use super::*;

    fn spec(program: &str, args: &[&str]) -> FormatterSpec {
        FormatterSpec {
            program: program.to_string(),
            args: args.iter().map(ToString::to_string).collect(),
        }
    }

    #[test]
    fn input_larger_than_the_pipe_buffer_is_returned_without_deadlocking() {
        let input = format!("{}\n", "x".repeat(99)).repeat(20_000);

        assert_eq!(
            run(
                &CommandEnv::inherit(),
                &spec("cat", &[]),
                &input,
                &FormatterProcess::default()
            ),
            Ok(input.clone())
        );
    }

    #[test]
    fn a_formatter_that_cannot_run_or_fails_reports_one_line() {
        let missing = spec("gledit-missing-formatter", &[]);
        let failing = spec("sh", &["-c", "echo boom >&2; echo more >&2; exit 2"]);

        let env = CommandEnv::inherit();
        let run = |spec: &FormatterSpec| run(&env, spec, "x", &FormatterProcess::default());
        assert_eq!(
            run(&missing),
            Err("gledit-missing-formatter not found in PATH".to_string())
        );
        assert_eq!(run(&failing), Err("sh: boom".to_string()));
    }

    /// 子プロセスを起動して、そのPIDを `pid_file` へ書き、終了を待つフォーマッタ。
    fn hanging_spec(pid_file: &Path) -> FormatterSpec {
        let script = format!("sleep 60 & echo $! >'{}'; wait", pid_file.display());
        spec("sh", &["-c", &script])
    }

    fn pid_file(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "gledit-formatter-{name}-{}.pid",
            std::process::id()
        ))
    }

    fn assert_process_stops(pid_file: &Path) {
        let pid = std::fs::read_to_string(pid_file).expect("the formatter started a process");
        let _ = std::fs::remove_file(pid_file);
        let is_running = || {
            Command::new("/bin/sh")
                .args(["-c", "kill -0 \"$1\" 2>/dev/null", "sh", pid.trim()])
                .status()
                .expect("run sh")
                .success()
        };
        // 強制終了したプロセスは、親に回収されるまで残る。
        for _ in 0..500 {
            if !is_running() {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(!is_running(), "process {pid} is still running");
    }

    #[test]
    fn a_formatter_that_does_not_finish_is_killed_with_the_processes_it_started() {
        let pid_file = pid_file("timeout");

        let result = run_within(
            &CommandEnv::inherit(),
            &hanging_spec(&pid_file),
            "x",
            &FormatterProcess::default(),
            Duration::from_secs(1),
            OUTPUT_LIMIT,
        );

        assert_eq!(result, Err("sh timed out after 1s".to_string()));
        assert_process_stops(&pid_file);
    }

    #[test]
    fn dropping_the_guard_kills_the_running_formatter_and_the_processes_it_started() {
        let pid_file = pid_file("cancel");
        let guard = FormatterGuard::default();
        let process = guard.process();
        let spec = hanging_spec(&pid_file);
        let running = thread::spawn(move || {
            run_within(
                &CommandEnv::inherit(),
                &spec,
                "x",
                &process,
                Duration::from_secs(60),
                OUTPUT_LIMIT,
            )
        });
        for _ in 0..1000 {
            if std::fs::read_to_string(&pid_file).is_ok_and(|pid| pid.ends_with('\n')) {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }

        drop(guard);

        assert_eq!(
            running.join().expect("the runner does not panic"),
            Err("sh was canceled".to_string())
        );
        assert_process_stops(&pid_file);
    }

    #[test]
    fn a_process_still_holding_stderr_over_the_limit_is_killed_at_the_timeout() {
        let pid_file = pid_file("stderr");
        let over_limit = format!("head -c {} /dev/zero >&2", ERROR_LIMIT * 2);
        let run = |script: &str| {
            run_within(
                &CommandEnv::inherit(),
                &spec("sh", &["-c", script]),
                "x",
                &FormatterProcess::default(),
                Duration::from_secs(1),
                OUTPUT_LIMIT,
            )
        };

        assert_eq!(run(&format!("{over_limit}; cat")), Ok("x".to_string()));
        // 標準エラー出力だけを持つプロセスを残して、フォーマッタは正常に終了する。
        let left_behind = format!(
            "cat; {over_limit}; sleep 60 >/dev/null & echo $! >'{}'",
            pid_file.display()
        );
        assert_eq!(run(&left_behind), Err("sh timed out after 1s".to_string()));
        assert_process_stops(&pid_file);
    }

    #[test]
    fn output_over_the_limit_is_rejected_without_waiting_for_the_formatter_to_finish() {
        let env = CommandEnv::inherit();
        let within = |spec: &FormatterSpec, input: &str| {
            let process = FormatterProcess::default();
            run_within(&env, spec, input, &process, Duration::from_secs(30), 1024)
        };
        let full = "x".repeat(1024);

        assert_eq!(within(&spec("cat", &[]), &full), Ok(full.clone()));
        assert_eq!(
            within(&spec("yes", &[]), "x"),
            Err("yes output exceeds the size limit".to_string())
        );
    }
}
