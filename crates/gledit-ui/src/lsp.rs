//! 言語サーバーのプロセスと標準入出力の管理（ADR-0020）。
//!
//! パイプの読み書きは相手が応じるまで戻らないため、GPUIのExecutorではなく、サーバーごとの
//! 専用のスレッドで実行する。結果の [`LspEvent`] は、作るときに渡した関数へ送る。
//!
//! [`LspHost`] はUIスレッドから使うため、どのメソッドもプロセスや入出力の完了を待たない。

#[cfg(all(test, unix))]
mod tests;

use std::collections::HashMap;
use std::io::{self, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use gledit_core::{
    FrameDecoder, JsonRpcMessage, LspCommand, LspEvent, LspServerId, ServerGeneration,
};

use crate::command_env::CommandEnv;
use crate::project_env::ProjectResolver;

/// 停止を指示してから、自分で終了するのを待つ時間。超えたプロセスは強制終了する。
const STOP_GRACE: Duration = Duration::from_secs(2);
/// パイプが使えなくなってから、自分で終了するのを待つ時間。終了する直前のプロセスは、先に
/// 出力を閉じる。
const BROKEN_PIPE_GRACE: Duration = Duration::from_millis(500);
/// プロセスの終了を確かめる間隔。
const POLL: Duration = Duration::from_millis(20);
/// プロセスの終了後に、残った出力を読み切るのを待つ時間。子プロセスがパイプを引き継いで
/// いると、出力の終わりが届かないことがある。
const DRAIN_TIMEOUT: Duration = Duration::from_millis(200);
/// 標準入力への書き込みを待つメッセージの上限。超えるサーバーは、読んでいないとみなす。
const INPUT_CAPACITY: usize = 256;

type EventSink = Arc<dyn Fn(LspEvent) + Send + Sync>;

/// 起動した言語サーバーのプロセス。破棄すると、残っているプロセスを強制終了する。
pub(crate) struct LspHost {
    sink: EventSink,
    servers: HashMap<(LspServerId, ServerGeneration), ServerProcess>,
    grace: Duration,
}

/// 監視のスレッドとの接続。
struct ServerProcess {
    root: PathBuf,
    /// 破棄すると、書き終えた後に標準入力を閉じる。
    input: Option<SyncSender<Vec<u8>>>,
    stop: Sender<()>,
    shared: Arc<Shared>,
}

/// UIスレッドと、サーバーごとのスレッドで共有する状態。
#[derive(Default)]
struct Shared {
    child: Mutex<Option<Child>>,
    /// 監視のスレッドが決めた、起動するプロセスの環境。
    env: OnceLock<CommandEnv>,
    /// パイプでやり取りできなくなった。
    disconnected: AtomicBool,
    /// 使う側がなくなったため、起動していれば強制終了する。
    abandoned: AtomicBool,
}

impl Shared {
    fn child(&self) -> MutexGuard<'_, Option<Child>> {
        self.child.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// 強制終了する。回収は監視のスレッドが行う。
    fn abandon(&self) {
        self.abandoned.store(true, Ordering::SeqCst);
        if let Some(child) = self.child().as_mut() {
            // すでに終了していた場合の失敗は無視する。
            let _ = child.kill();
        }
    }
}

/// 監視のスレッドが起動するプロセス。
struct Launch {
    env: CommandEnv,
    /// `direnv` の環境を使う場合は、監視のスレッドでルートの環境を評価する。
    direnv: Option<Arc<ProjectResolver>>,
    server: LspServerId,
    generation: ServerGeneration,
    program: String,
    args: Vec<String>,
    root: PathBuf,
}

impl LspHost {
    /// `sink` は任意のスレッドから呼ばれる。
    pub(crate) fn new(sink: impl Fn(LspEvent) + Send + Sync + 'static) -> Self {
        Self {
            sink: Arc::new(sink),
            servers: HashMap::new(),
            grace: STOP_GRACE,
        }
    }

    /// 指示を実行する。`env` は起動するプロセスの環境。`direnv` がある場合は、起動するルートの
    /// 環境を重ねる。
    pub(crate) fn execute(
        &mut self,
        command: LspCommand,
        env: &CommandEnv,
        direnv: Option<&Arc<ProjectResolver>>,
    ) {
        match command {
            LspCommand::StartServer {
                server,
                generation,
                program,
                args,
                root,
            } => {
                let launch = Launch {
                    env: env.clone(),
                    direnv: direnv.cloned(),
                    server,
                    generation,
                    program,
                    args,
                    root,
                };
                let process = start(launch, self.grace, self.sink.clone());
                self.servers.insert((server, generation), process);
            }
            LspCommand::SendMessage {
                server,
                generation,
                message,
            } => {
                let Some(process) = self.servers.get_mut(&(server, generation)) else {
                    return;
                };
                let Some(input) = &process.input else {
                    return;
                };
                // 書き込みの失敗は、書き込みのスレッドが知らせる。
                if let Err(TrySendError::Full(_)) = input.try_send(message.encode()) {
                    eprintln!("gle: the language server does not read its input; stopping it");
                    process.input = None;
                    process.shared.disconnected.store(true, Ordering::SeqCst);
                }
            }
            LspCommand::StopServer { server, generation } => {
                if let Some(process) = self.servers.get(&(server, generation)) {
                    let _ = process.stop.send(());
                }
            }
            LspCommand::CheckEnvironment { server, generation } => {
                let (Some(process), Some(resolver)) =
                    (self.servers.get(&(server, generation)), direnv)
                else {
                    return;
                };
                let (shared, root) = (process.shared.clone(), process.root.clone());
                let (resolver, env, sink) = (resolver.clone(), env.clone(), self.sink.clone());
                // `direnv` の評価と、起動するプロセスの環境が決まるのを待つ。
                thread::spawn(move || {
                    let current = resolver.environment(&env, &root, true);
                    if current.differs_from(shared.env.wait()) {
                        sink(LspEvent::EnvironmentChanged { server, generation });
                    }
                });
            }
        }
    }

    /// 反映するイベントを渡す。終了を知らせるイベントなら、そのプロセスとの接続を破棄して、
    /// 書き込みのスレッドを終わらせる。
    pub(crate) fn release_exited(&mut self, event: &LspEvent) {
        if let LspEvent::Exited {
            server, generation, ..
        }
        | LspEvent::StartFailed {
            server, generation, ..
        } = *event
        {
            self.servers.remove(&(server, generation));
        }
    }

    /// 残っているプロセスを、終了を待たずに強制終了する。
    pub(crate) fn kill_all(&mut self) {
        for (_, process) in self.servers.drain() {
            process.shared.abandon();
        }
    }
}

impl Drop for LspHost {
    fn drop(&mut self) {
        self.kill_all();
    }
}

fn start(launch: Launch, grace: Duration, sink: EventSink) -> ServerProcess {
    let (input, messages) = mpsc::sync_channel(INPUT_CAPACITY);
    let (stop, stops) = mpsc::channel();
    let shared = Arc::new(Shared::default());
    let supervised = shared.clone();
    let root = launch.root.clone();
    thread::spawn(move || supervise(launch, messages, &stops, &supervised, grace, sink));
    ServerProcess {
        root,
        input: Some(input),
        stop,
        shared,
    }
}

/// プロセスを起動し、終了するまで見守る。
fn supervise(
    launch: Launch,
    messages: Receiver<Vec<u8>>,
    stops: &Receiver<()>,
    shared: &Arc<Shared>,
    grace: Duration,
    sink: EventSink,
) {
    let Launch {
        env,
        direnv,
        server,
        generation,
        program,
        args,
        root,
    } = launch;
    let env = match direnv {
        Some(resolver) => resolver.environment(&env, &root, true),
        None => env,
    };
    // `CheckEnvironment` が待つため、起動しない場合も設定する。
    let env = shared.env.get_or_init(|| env);
    // 環境を評価する間に停止を指示された場合は、起動しない。
    if stops.try_recv().is_ok() || shared.abandoned.load(Ordering::SeqCst) {
        sink(LspEvent::Exited {
            server,
            generation,
            code: None,
            at: Instant::now(),
        });
        return;
    }
    let details = env.server_launch(&program, &root);
    // `PATH` から見つからないプログラムは、名前のまま起動して失敗の理由を得る。
    let mut command = Command::new(
        details
            .executable
            .as_deref()
            .unwrap_or_else(|| Path::new(&program)),
    );
    sink(LspEvent::Launching {
        server,
        generation,
        launch: details,
    });
    env.apply(&mut command);
    command
        .args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // まだないディレクトリを指定すると起動に失敗するため、その場合は引き継ぐ。
    if root.is_dir() {
        command.current_dir(&root);
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(err) => {
            let error = match err.kind() {
                ErrorKind::NotFound => format!("{program} not found in PATH"),
                _ => format!("Failed to run {program}: {err}"),
            };
            sink(LspEvent::StartFailed {
                server,
                generation,
                error,
            });
            return;
        }
    };
    let stdin = child.stdin.take().expect("stdin is piped");
    let stdout = child.stdout.take().expect("stdout is piped");
    let mut stderr = child.stderr.take().expect("stderr is piped");
    *shared.child() = Some(child);
    // 起動する間にホストが破棄された場合は、ここで強制終了する。
    if shared.abandoned.load(Ordering::SeqCst) {
        shared.abandon();
    }
    // 出力の読み取りより先に知らせ、サーバーからのメッセージが追い越さないようにする。
    sink(LspEvent::Started { server, generation });

    let writing = shared.clone();
    thread::spawn(move || {
        if write_messages(stdin, &messages).is_err() {
            writing.disconnected.store(true, Ordering::SeqCst);
        }
    });
    let (drained, drain) = mpsc::channel::<()>();
    let reader = sink.clone();
    let reading = shared.clone();
    thread::spawn(move || {
        let _drained = drained;
        read_messages(server, generation, stdout, &reader);
        reading.disconnected.store(true, Ordering::SeqCst);
    });
    // 読まないとパイプが詰まり、サーバーが止まる。
    thread::spawn(move || io::copy(&mut stderr, &mut io::sink()));

    let status = wait(shared, stops, grace);
    let _ = drain.recv_timeout(DRAIN_TIMEOUT);
    sink(LspEvent::Exited {
        server,
        generation,
        code: status.and_then(|status| status.code()),
        at: Instant::now(),
    });
}

/// プロセスの終了を待つ。停止を指示されて `grace` を過ぎた場合と、パイプが使えないのに終了
/// しない場合は、強制終了する。
fn wait(shared: &Shared, stops: &Receiver<()>, grace: Duration) -> Option<ExitStatus> {
    let mut deadline: Option<Instant> = None;
    loop {
        let status = shared.child().as_mut()?.try_wait();
        match status {
            Ok(None) => {}
            Ok(Some(status)) => return Some(status),
            Err(err) => {
                eprintln!("gle: failed to wait for the language server: {err}");
                shared.abandon();
                return None;
            }
        }
        // 停止を指示した後にパイプが使えなくなった場合も、短いほうの期限にする。
        if shared.disconnected.load(Ordering::SeqCst) {
            let broken = Instant::now() + BROKEN_PIPE_GRACE;
            deadline = Some(deadline.map_or(broken, |current| current.min(broken)));
        }
        if deadline.is_some_and(|deadline| Instant::now() >= deadline)
            && let Some(child) = shared.child().as_mut()
        {
            // すでに終了していた場合の失敗は無視する。回収は次の `try_wait` で行う。
            let _ = child.kill();
        }
        match stops.recv_timeout(POLL) {
            Ok(()) => {
                deadline.get_or_insert_with(|| Instant::now() + grace);
            }
            Err(RecvTimeoutError::Timeout) => {}
            // ホストが破棄された場合。切断後の受信は待たないため、間隔を空ける。
            Err(RecvTimeoutError::Disconnected) => {
                deadline.get_or_insert_with(|| Instant::now() + grace);
                thread::sleep(POLL);
            }
        }
    }
}

fn write_messages(mut stdin: ChildStdin, messages: &Receiver<Vec<u8>>) -> io::Result<()> {
    for frame in messages {
        stdin.write_all(&frame)?;
        stdin.flush()?;
    }
    Ok(())
}

fn read_messages(
    server: LspServerId,
    generation: ServerGeneration,
    mut stdout: ChildStdout,
    sink: &EventSink,
) {
    let mut decoder = FrameDecoder::default();
    let mut chunk = vec![0; 16 * 1024];
    loop {
        let length = match stdout.read(&mut chunk) {
            Ok(0) => return,
            Ok(length) => length,
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => {
                eprintln!("gle: failed to read from the language server: {err}");
                return;
            }
        };
        for body in decoder.push(&chunk[..length]) {
            match JsonRpcMessage::parse(&body) {
                Ok(message) => sink(LspEvent::Message {
                    server,
                    generation,
                    message,
                }),
                Err(error) => {
                    eprintln!("gle: invalid message from the language server: {error}");
                    sink(LspEvent::InvalidMessage {
                        server,
                        generation,
                        error,
                    });
                }
            }
        }
    }
}
