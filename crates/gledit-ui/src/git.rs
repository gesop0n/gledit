//! `git` CLI の実行（ADR-0016）。出力の解釈は `gledit-core` が行う。
//!
//! どの関数も子プロセスの終了まで呼び出し元のスレッドを止めるため、UIスレッドの外で呼ぶ。
//! 失敗した場合は、画面に表示する1行の説明を返す。

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io::{self, ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use gledit_core::{
    DIFF_LINE_LIMIT, DiffLineKind, FileDiff, GitDiffKind, GitStatus, hunk_marks, new_file_diff,
    new_file_marks, parse_git_status, parse_unified_diff,
};

use crate::command_env::CommandEnv;

/// 1回の実行を打ち切るまでの時間。ロックの待ちや遅いファイルシステムで、終わらないプロセスが
/// 残ることを防ぐ。
const TIMEOUT: Duration = Duration::from_secs(10);
/// 読み込む出力と未追跡ファイルの大きさの上限。超える差分は、本文の印も含めて省略する。
const OUTPUT_LIMIT: u64 = 32 * 1024 * 1024;
const ERROR_LIMIT: u64 = 64 * 1024;

/// `root` を含むリポジトリのブランチと変更一覧を取得する。`root` がリポジトリになければ
/// `fallback` から探す。
pub(crate) fn load_status(
    env: &CommandEnv,
    root: &Path,
    fallback: Option<&Path>,
) -> Result<GitStatus, String> {
    Git::new(env, "git").status(root, fallback)
}

/// 変更一覧の1件の差分を取得する。`root` は作業ツリーのルート、`path` はその相対パス。
pub(crate) fn load_diff(
    env: &CommandEnv,
    root: &Path,
    path: &Path,
    kind: &GitDiffKind,
) -> Result<FileDiff, String> {
    Git::new(env, "git").diff(root, path, kind)
}

/// 保存済みのファイル `path` と `HEAD` の差分の印を取得する。`directory` は `path` の親で、
/// リポジトリになければ印はない。
pub(crate) fn load_line_marks(
    env: &CommandEnv,
    directory: &Path,
    path: &Path,
) -> Result<BTreeMap<usize, DiffLineKind>, String> {
    Git::new(env, "git").line_marks(directory, path)
}

/// 作業ツリー内の位置。
struct Location {
    root: PathBuf,
    /// 探し始めたディレクトリの、ルートからの相対パス。
    prefix: PathBuf,
}

struct Captured {
    status: ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    /// 出力が上限を超え、途中で切れている。
    truncated: bool,
}

struct Git<'a> {
    env: &'a CommandEnv,
    program: &'a str,
    /// 読み込む出力と未追跡ファイルの、大きさの上限。
    limit: u64,
}

impl<'a> Git<'a> {
    fn new(env: &'a CommandEnv, program: &'a str) -> Self {
        Self {
            env,
            program,
            limit: OUTPUT_LIMIT,
        }
    }

    fn command(&self, directory: &Path) -> Command {
        let mut command = Command::new(self.program);
        // 後の指定が優先されるため、下の `GIT_*` の設定より先に環境を設定する。
        self.env.apply(&mut command);
        command
            .arg("-C")
            .arg(directory)
            // 開いたリポジトリの設定が指定するプログラムを、表示のために実行しない。
            .args(["-c", "core.fsmonitor=false"])
            // 利用者が同時に実行する `git` と、インデックスのロックを取り合わない。
            .env("GIT_OPTIONAL_LOCKS", "0")
            // 失敗の理由を、出力の文言で見分ける。
            .env("LC_ALL", "C")
            // `git` のフックやエイリアスから起動した場合に引き継ぐ環境変数は、`-C` より優先される。
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE");
        command
    }

    fn output<I, S>(&self, directory: &Path, args: I) -> Result<Captured, String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let program = self.program;
        let mut command = self.command(directory);
        command.args(args);
        capture(&mut command, TIMEOUT, self.limit).map_err(|err| match err.kind() {
            ErrorKind::NotFound => format!("{program} not found in PATH"),
            ErrorKind::TimedOut => format!("{program} did not finish in time"),
            _ => format!("Failed to run {program}: {err}"),
        })
    }

    /// 成功した場合の出力を返す。
    fn run<I, S>(&self, directory: &Path, args: I) -> Result<Captured, String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let captured = self.output(directory, args)?;
        if captured.status.success() {
            Ok(captured)
        } else {
            Err(self.failure(&captured))
        }
    }

    fn failure(&self, captured: &Captured) -> String {
        let program = self.program;
        let stderr = String::from_utf8_lossy(&captured.stderr);
        match stderr.lines().map(str::trim).find(|line| !line.is_empty()) {
            Some(line) => format!("{program}: {line}"),
            None => format!("{program} failed ({})", captured.status),
        }
    }

    /// `directory` を含む作業ツリー。リポジトリの外やbareリポジトリでは `None`。
    fn locate(&self, directory: &Path) -> Result<Option<Location>, String> {
        let captured = self.output(directory, ["rev-parse", "--show-toplevel", "--show-prefix"])?;
        if !captured.status.success() {
            let stderr = String::from_utf8_lossy(&captured.stderr);
            let outside = ["not a git repository", "must be run in a work tree"]
                .iter()
                .any(|reason| stderr.contains(reason));
            return if outside {
                Ok(None)
            } else {
                Err(self.failure(&captured))
            };
        }
        let mut lines = captured.stdout.split(|&byte| byte == b'\n');
        let mut next = || path_from_bytes(lines.next().unwrap_or_default());
        Ok(Some(Location {
            root: next(),
            prefix: next(),
        }))
    }

    /// 差分の比較元。コミットがないリポジトリでは、空のツリーと比べる。
    fn base(&self, root: &Path) -> Result<OsString, String> {
        let head = self.output(root, ["rev-parse", "--verify", "--quiet", "HEAD^{tree}"])?;
        if head.status.success() {
            return Ok("HEAD".into());
        }
        // 空のツリーの識別子は、リポジトリのハッシュ方式で変わるため計算させる。
        let empty = self.run(root, ["hash-object", "-t", "tree", "--stdin"])?;
        let hash = String::from_utf8_lossy(&empty.stdout);
        Ok(hash.trim().to_string().into())
    }

    fn status(&self, root: &Path, fallback: Option<&Path>) -> Result<GitStatus, String> {
        let (location, contains_workspace_root) = match (self.locate(root)?, fallback) {
            (Some(location), _) => (Some(location), true),
            (None, Some(fallback)) => (self.locate(fallback)?, false),
            (None, None) => (None, false),
        };
        let Some(Location { root, .. }) = location else {
            return Err(format!("Not a git repository: {}", root.display()));
        };
        let status = self.run(
            &root,
            ["status", "--porcelain=v2", "--branch", "-z", "-uall"],
        )?;
        if status.truncated {
            return Err("Too many changes to list".to_string());
        }
        Ok(GitStatus {
            contains_workspace_root,
            ..parse_git_status(root, &status.stdout)
        })
    }

    /// `base` と作業ツリーを比べる差分。`paths` はルートからの相対パス。
    fn tracked_diff(
        &self,
        root: &Path,
        context: &str,
        cached: bool,
        base: &OsStr,
        paths: &[&Path],
    ) -> Result<Captured, String> {
        let mut args: Vec<&OsStr> = [
            "--literal-pathspecs",
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--submodule=short",
            // ハンクの範囲に、設定による変更のない行が含まれないようにする。
            "--inter-hunk-context=0",
            "-M",
            context,
        ]
        .into_iter()
        .map(OsStr::new)
        .collect();
        if cached {
            args.push(OsStr::new("--cached"));
        }
        args.push(base);
        args.push(OsStr::new("--"));
        args.extend(paths.iter().map(|path| path.as_os_str()));
        self.run(root, args)
    }

    fn diff(&self, root: &Path, path: &Path, kind: &GitDiffKind) -> Result<FileDiff, String> {
        let orig_path = match kind {
            GitDiffKind::Untracked => {
                let content = self.read_new_file(&root.join(path))?;
                return Ok(content.map_or(FileDiff::TooLarge, |content| {
                    new_file_diff(&content, DIFF_LINE_LIMIT)
                }));
            }
            GitDiffKind::Tracked { orig_path } => orig_path,
        };
        let base = self.base(root)?;
        let paths: Vec<&Path> = orig_path.as_deref().into_iter().chain([path]).collect();
        let mut diff = self.tracked_diff(root, "-U3", false, &base, &paths)?;
        // インデックスに追加した後で作業ツリーから削除したファイルは、`HEAD` にも作業ツリーにもない。
        if diff.stdout.is_empty() && root.join(path).symlink_metadata().is_err() {
            diff = self.tracked_diff(root, "-U3", true, &base, &paths)?;
        }
        if diff.truncated {
            return Ok(FileDiff::TooLarge);
        }
        Ok(parse_unified_diff(&diff.stdout, DIFF_LINE_LIMIT))
    }

    /// 未追跡のファイルの内容。大きさが上限を超える場合は `None`。
    fn read_new_file(&self, path: &Path) -> Result<Option<Vec<u8>>, String> {
        let failed = |err: io::Error| format!("Failed to read {}: {err}", path.display());
        let metadata = std::fs::symlink_metadata(path).map_err(failed)?;
        if metadata.is_symlink() {
            // `git` がシンボリックリンクの内容として扱うのは、リンク先のパス。
            let target = std::fs::read_link(path).map_err(failed)?;
            return Ok(Some(target.into_os_string().into_encoded_bytes()));
        }
        // FIFOなどは、読み込むと書き手が現れるまで戻らない。
        if !metadata.is_file() {
            return Err(format!("Not a regular file: {}", path.display()));
        }
        let mut content = Vec::new();
        // 読み込み中に書き足されても、上限より多くは読まない。
        std::fs::File::open(path)
            .and_then(|file| file.take(self.limit + 1).read_to_end(&mut content))
            .map_err(failed)?;
        Ok((content.len() as u64 <= self.limit).then_some(content))
    }

    /// インデックスで名前を変更した場合の、変更前のパス。
    fn renamed_from(
        &self,
        root: &Path,
        base: &OsStr,
        path: &Path,
    ) -> Result<Option<PathBuf>, String> {
        let mut args: Vec<&OsStr> = ["diff", "--cached", "--name-status", "-z", "-M"]
            .into_iter()
            .map(OsStr::new)
            .collect();
        args.push(base);
        let names = self.run(root, args)?;
        let mut fields = names.stdout.split(|&byte| byte == 0);
        while let Some(status) = fields.next() {
            let Some(first) = fields.next() else {
                break;
            };
            if matches!(status.first(), Some(b'R' | b'C'))
                && let Some(second) = fields.next()
                && path_from_bytes(second) == path
            {
                return Ok(Some(path_from_bytes(first)));
            }
        }
        Ok(None)
    }

    fn line_marks(
        &self,
        directory: &Path,
        path: &Path,
    ) -> Result<BTreeMap<usize, DiffLineKind>, String> {
        let (Some(location), Some(name)) = (self.locate(directory)?, path.file_name()) else {
            return Ok(BTreeMap::new());
        };
        let root = location.root;
        let relative = location.prefix.join(name);
        let status = self.run(
            &root,
            [
                OsStr::new("--literal-pathspecs"),
                OsStr::new("status"),
                OsStr::new("--porcelain=v2"),
                OsStr::new("-z"),
                OsStr::new("-uall"),
                OsStr::new("--"),
                relative.as_os_str(),
            ],
        )?;
        // 変更がないファイルと無視しているファイルは、一覧に出ない。
        let entries = parse_git_status(root.clone(), &status.stdout).entries;
        let Some(entry) = entries.first() else {
            return Ok(BTreeMap::new());
        };
        if entry.is_untracked() {
            let content = self.read_new_file(path)?;
            return Ok(content.map_or_else(BTreeMap::new, |content| {
                new_file_marks(&content, DIFF_LINE_LIMIT)
            }));
        }
        let base = self.base(&root)?;
        // パスを絞った `status` は名前の変更を検出しないため、追加の場合は変更前を探す。
        let orig_path = if entry.index == 'A' {
            self.renamed_from(&root, &base, &relative)?
        } else {
            None
        };
        let paths: Vec<&Path> = orig_path
            .as_deref()
            .into_iter()
            .chain([relative.as_path()])
            .collect();
        let diff = self.tracked_diff(&root, "-U0", false, &base, &paths)?;
        // 途中で切れた出力からは、一部の印しか求められない。
        if diff.truncated {
            return Ok(BTreeMap::new());
        }
        Ok(hunk_marks(&diff.stdout, DIFF_LINE_LIMIT))
    }
}

#[cfg(unix)]
fn path_from_bytes(bytes: &[u8]) -> PathBuf {
    use std::os::unix::ffi::OsStrExt;
    PathBuf::from(OsStr::from_bytes(bytes))
}

#[cfg(not(unix))]
fn path_from_bytes(bytes: &[u8]) -> PathBuf {
    PathBuf::from(String::from_utf8_lossy(bytes).into_owned())
}

/// `command` を実行して、標準出力を `limit` バイトまで集める。`timeout` 以内に終わらなければ
/// 終了させて、[`ErrorKind::TimedOut`] を返す。
fn capture(command: &mut Command, timeout: Duration, limit: u64) -> io::Result<Captured> {
    let deadline = Instant::now() + timeout;
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stdout = drain(child.stdout.take().expect("stdout is piped"), limit);
    let stderr = drain(child.stderr.take().expect("stderr is piped"), ERROR_LIMIT);

    let finished = (|| {
        let remaining = || deadline.saturating_duration_since(Instant::now());
        let timed_out = |_| io::Error::from(ErrorKind::TimedOut);
        let (stdout, truncated) = stdout.recv_timeout(remaining()).map_err(timed_out)??;
        let (stderr, _) = stderr.recv_timeout(remaining()).map_err(timed_out)??;
        loop {
            if let Some(status) = child.try_wait()? {
                return Ok(Captured {
                    status,
                    stdout,
                    stderr,
                    truncated,
                });
            }
            if remaining().is_zero() {
                return Err(ErrorKind::TimedOut.into());
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    })();
    if finished.is_err() {
        // 回収しないと、ゾンビプロセスが残る。
        let _ = child.kill();
        let _ = child.wait();
    }
    finished
}

type Drained = mpsc::Receiver<io::Result<(Vec<u8>, bool)>>;

/// `pipe` を別スレッドで読み、先頭の `limit` バイトと、超過したかを送る。超過した分も読み捨てて、
/// パイプが詰まって子プロセスが止まることを防ぐ。
fn drain(mut pipe: impl Read + Send + 'static, limit: u64) -> Drained {
    let (sender, receiver) = mpsc::channel();
    // 子プロセスが起動した別のプロセスがパイプを持ち続けることがあるため、終了を待たない。
    std::thread::spawn(move || {
        let mut data = Vec::new();
        let result = pipe
            .by_ref()
            .take(limit)
            .read_to_end(&mut data)
            .and_then(|_| io::copy(&mut pipe, &mut io::sink()))
            .map(|rest| (data, rest > 0));
        // 打ち切った後は受け取る側がないため、エラーは無視する。
        let _ = sender.send(result);
    });
    receiver
}

#[cfg(all(test, unix))]
mod tests;
