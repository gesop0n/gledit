//! `git` CLI の実行（ADR-0016、ADR-0048）。出力の解釈は `gledit-core` が行う。
//!
//! どの関数も子プロセスの終了まで呼び出し元のスレッドを止めるため、UIスレッドの外で呼ぶ。
//! 失敗した場合は、画面に表示する1行の説明を返す。

use std::ffi::{OsStr, OsString};
use std::io::{self, ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use gledit_core::{
    DIFF_LINE_LIMIT, DocumentDiff, DocumentHunk, FileDiff, GitDiffKind, GitIndexAction,
    GitIndexWrite, GitStatus, HunkRestoration, HunkRevertError, filter_diff_sections,
    new_file_diff, new_file_document_diff, parse_document_diff, parse_git_status,
    parse_unified_diff,
};

use crate::command_env::CommandEnv;

/// 1回の実行を打ち切るまでの時間。ロックの待ちや遅いファイルシステムで、終わらないプロセスが
/// 残ることを防ぐ。
const TIMEOUT: Duration = Duration::from_secs(10);
/// インデックスを書き換える実行を打ち切るまでの時間。打ち切ると `.git/index.lock` が残り、以後の
/// 操作がすべて失敗するため、大きなファイルやフィルタの処理を待てる長さにする。
const WRITE_TIMEOUT: Duration = Duration::from_secs(300);
/// 読み込む出力と未追跡ファイルの大きさの上限。超える差分は、本文のハンクと印も含めて省略する。
const OUTPUT_LIMIT: u64 = 32 * 1024 * 1024;
const ERROR_LIMIT: u64 = 64 * 1024;
/// `--config-env` で設定を置き換える値を渡す環境変数。
const EMPTY_VALUE: &str = "GLEDIT_GIT_EMPTY";
const FALSE_VALUE: &str = "GLEDIT_GIT_FALSE";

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

/// `write` のとおりに、作業ツリーのルート `root` のインデックスを書き換える（ADR-0048）。
pub(crate) fn write_index(
    env: &CommandEnv,
    root: &Path,
    write: &GitIndexWrite,
) -> Result<(), String> {
    Git::new(env, "git").write_index(root, write)
}

/// 保存済みのファイル `path` と `HEAD` の差分を取得する。`directory` は `path` の親で、
/// リポジトリになければ差分はない。
pub(crate) fn load_document_diff(
    env: &CommandEnv,
    directory: &Path,
    path: &Path,
) -> Result<DocumentDiff, String> {
    Git::new(env, "git").document_diff(directory, path)
}

/// `directory` を含むリポジトリの `HEAD` のコミット。リポジトリの外やコミットがない場合は
/// `None`。
pub(crate) fn head_commit(env: &CommandEnv, directory: &Path) -> Option<String> {
    Git::new(env, "git").head_commit(directory)
}

/// 保存済みのファイル `path` の `hunk` の差し戻し（ADR-0047）を組み立てる。`directory` は
/// `path` の親。
pub(crate) fn load_hunk_revert(
    env: &CommandEnv,
    directory: &Path,
    path: &Path,
    hunk: Option<&DocumentHunk>,
) -> Result<HunkRestoration, HunkRevertError> {
    Git::new(env, "git").hunk_revert(directory, path, hunk)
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
    /// 設定を置き換える引数。
    overrides: Vec<String>,
}

impl<'a> Git<'a> {
    fn new(env: &'a CommandEnv, program: &'a str) -> Self {
        Self {
            env,
            program,
            limit: OUTPUT_LIMIT,
            overrides: Vec::new(),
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
            .env_remove("GIT_INDEX_FILE")
            .env(EMPTY_VALUE, "")
            .env(FALSE_VALUE, "false")
            .args(&self.overrides);
        command
    }

    fn output<I, S>(&self, directory: &Path, args: I) -> Result<Captured, String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.output_within(directory, args, TIMEOUT)
    }

    fn output_within<I, S>(
        &self,
        directory: &Path,
        args: I,
        timeout: Duration,
    ) -> Result<Captured, String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let program = self.program;
        let mut command = self.command(directory);
        command.args(args);
        capture(&mut command, timeout, self.limit).map_err(|err| match err.kind() {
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
        Ok(GitStatus {
            contains_workspace_root,
            ..self.list_changes(&root)?
        })
    }

    /// 作業ツリーのルート `root` のブランチと変更の一覧。出力が上限を超えた場合は失敗する。
    fn list_changes(&self, root: &Path) -> Result<GitStatus, String> {
        let status = self.run(
            root,
            ["status", "--porcelain=v2", "--branch", "-z", "-uall"],
        )?;
        if status.truncated {
            return Err("Too many changes to list".to_string());
        }
        Ok(parse_git_status(root.to_path_buf(), &status.stdout))
    }

    /// `paths` の差分。`cached` はインデックス、そうでなければ作業ツリーを、`base` と比べる。
    /// `base` がなければインデックスと作業ツリーを比べる。`paths` はルートからの相対パス。
    fn tracked_diff(
        &self,
        root: &Path,
        context: &str,
        cached: bool,
        base: Option<&OsStr>,
        paths: &[&Path],
    ) -> Result<Captured, String> {
        // 移動元を指定していない差分で名前の変更を検出すると、同名のディレクトリの配下と組になり、
        // 一覧では削除と追加に分かれる差分が1つにまとまる。
        let renames = if paths.len() > 1 {
            "-M"
        } else {
            "--no-renames"
        };
        let mut args: Vec<&OsStr> = [
            "-c",
            "core.quotePath=false",
            "--literal-pathspecs",
            "diff",
            // 差分をファイル見出しで選べるように、接頭辞の設定を上書きする。
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--submodule=short",
            // ハンクの範囲に、設定による変更のない行が含まれないようにする。
            "--inter-hunk-context=0",
            renames,
            context,
        ]
        .into_iter()
        .map(OsStr::new)
        .collect();
        if cached {
            args.push(OsStr::new("--cached"));
        }
        args.extend(base);
        args.push(OsStr::new("--"));
        args.extend(paths.iter().map(|path| path.as_os_str()));
        let mut captured = self.run(root, args)?;
        captured.stdout = filter_diff_sections(&captured.stdout, paths);
        Ok(captured)
    }

    fn diff(&self, root: &Path, path: &Path, kind: &GitDiffKind) -> Result<FileDiff, String> {
        let (cached, base, orig_path) = match kind {
            GitDiffKind::Untracked => {
                let content = self.read_new_file(&root.join(path))?;
                return Ok(content.map_or(FileDiff::TooLarge, |content| {
                    new_file_diff(&content, DIFF_LINE_LIMIT)
                }));
            }
            GitDiffKind::Staged { orig_path } => {
                (true, Some(self.base(root)?), orig_path.as_deref())
            }
            GitDiffKind::Unstaged { orig_path } => (false, None, orig_path.as_deref()),
            GitDiffKind::Unmerged => (false, Some(self.base(root)?), None),
        };
        let paths: Vec<&Path> = orig_path.into_iter().chain([path]).collect();
        let diff = self.tracked_diff(root, "-U3", cached, base.as_deref(), &paths)?;
        if diff.truncated {
            return Ok(FileDiff::TooLarge);
        }
        let mut parsed = parse_unified_diff(&diff.stdout, DIFF_LINE_LIMIT);
        if matches!(kind, GitDiffKind::Staged { .. }) {
            // 本文を開くと作業ツリーの内容を表示するため、移動先を作業ツリーの行にする。
            let unstaged = self.tracked_diff(root, "-U0", false, None, &[path])?;
            parsed.follow_worktree((!unstaged.truncated).then_some(&unstaged.stdout[..]));
        }
        Ok(parsed)
    }

    fn write_index(&self, root: &Path, write: &GitIndexWrite) -> Result<(), String> {
        let paths = || write.paths.iter().map(|path| path.as_os_str());
        // 一覧を取得した後に、外部で状態が変わっていないか確かめる。名前の変更を同じ条件で
        // 判定するため、一覧の取得と同じく、パスを指定せずに取得する。
        let current = self.list_changes(root)?;
        write.verify(&current.entries)?;
        let command: &[&str] = match write.action {
            GitIndexAction::Stage => &["add"],
            GitIndexAction::Unstage if self.is_unborn(root)? => {
                // コミットがなければ戻し先がないため、インデックスから取り除く。部分ステージは、
                // `--force` を指定しないと取り除けない。
                if write.discards_partial {
                    &["rm", "--cached", "--quiet", "--force"]
                } else {
                    &["rm", "--cached", "--quiet"]
                }
            }
            GitIndexAction::Unstage => &["restore", "--staged"],
        };
        let args = std::iter::once("--literal-pathspecs")
            .chain(command.iter().copied())
            .chain(["--"])
            .map(OsStr::new)
            .chain(paths());
        let written = self.output_within(root, args, WRITE_TIMEOUT)?;
        if written.status.success() {
            Ok(())
        } else {
            Err(self.failure(&written))
        }
    }

    /// `HEAD` が指すコミットがまだないか。
    fn is_unborn(&self, root: &Path) -> Result<bool, String> {
        // 壊れた `HEAD` はコミットがない状態とみなさないように、オブジェクトの型は調べない。
        let head = self.output(root, ["rev-parse", "--verify", "--quiet", "HEAD"])?;
        Ok(head.status.code() == Some(1))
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

    fn document_diff(&self, directory: &Path, path: &Path) -> Result<DocumentDiff, String> {
        let (Some(location), Some(name)) = (self.locate(directory)?, path.file_name()) else {
            return Ok(DocumentDiff::default());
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
        let listed = entries.iter().map(|entry| (entry.path.as_path(), entry));
        let Some((relative, entry)) = listed_file(&relative, listed) else {
            return Ok(DocumentDiff::default());
        };
        if entry.is_untracked() {
            let content = self.read_new_file(path)?;
            return Ok(content.map_or(DocumentDiff::Omitted, |content| {
                new_file_document_diff(&content, DIFF_LINE_LIMIT)
            }));
        }
        let base = self.base(&root)?;
        // パスを絞った `status` が名前の変更を検出するのは、変更前のパスもパスの指定に一致する
        // 場合（`config/local.txt` から `config` への移動など）に限る。それ以外は追加と出る。
        let orig_path = match entry.index {
            'R' => entry.orig_path.clone(),
            'A' => self.renamed_from(&root, &base, relative)?,
            _ => None,
        };
        let paths: Vec<&Path> = orig_path.as_deref().into_iter().chain([relative]).collect();
        let diff = self.tracked_diff(&root, "-U0", false, Some(&base), &paths)?;
        // 途中で切れた出力からは、一部のハンクしか求められない。
        if diff.truncated {
            return Ok(DocumentDiff::Omitted);
        }
        Ok(parse_document_diff(&diff.stdout, DIFF_LINE_LIMIT))
    }

    fn head_commit(&self, directory: &Path) -> Option<String> {
        let args = ["rev-parse", "--verify", "--quiet", "HEAD^{commit}"];
        let head = self
            .output(directory, args)
            .ok()
            .filter(|head| head.status.success())?;
        Some(String::from_utf8_lossy(&head.stdout).trim().to_string())
    }

    /// `object` がファイルの内容を指すか。ディレクトリを指すパスは `false`。
    fn is_blob(&self, root: &Path, object: &OsStr) -> Result<bool, String> {
        let args = ["cat-file", "-t"].map(OsStr::new);
        let found = self.output(root, args.into_iter().chain([object]))?;
        Ok(found.status.success() && found.stdout.trim_ascii() == b"blob")
    }

    /// 設定されたフィルタのコマンドを実行しない `git`。属性を確認した後に属性が変わっても、
    /// 外部のコマンドを実行しない。
    fn without_filters(&self, root: &Path) -> Result<Git<'a>, String> {
        let pattern = r"^filter\.";
        let listed = self.output(
            root,
            ["config", "--null", "--name-only", "--get-regexp", pattern],
        )?;
        // 一致する設定がない場合は、終了コード1を返す。
        if !listed.status.success() && listed.status.code() != Some(1) {
            return Err(self.failure(&listed));
        }
        let overrides = listed
            .stdout
            .split(|&byte| byte == 0)
            .filter_map(|key| {
                let key = std::str::from_utf8(key).ok()?;
                let variable = match key.rsplit_once('.')?.1 {
                    "clean" | "smudge" | "process" => EMPTY_VALUE,
                    "required" => FALSE_VALUE,
                    _ => return None,
                };
                Some(format!("--config-env={key}={variable}"))
            })
            .collect();
        Ok(Git {
            env: self.env,
            program: self.program,
            limit: self.limit,
            overrides,
        })
    }

    /// `path` に `filter` 属性があるか。
    fn has_filter(&self, root: &Path, path: &Path) -> Result<bool, String> {
        let args = ["check-attr", "-z", "filter", "--"].map(OsStr::new);
        let attribute = self.run(root, args.into_iter().chain([path.as_os_str()]))?;
        // 出力は、パス、属性名、値の順に並ぶ。
        let value = attribute.stdout.split(|&byte| byte == 0).nth(2);
        Ok(!matches!(value, Some(b"unspecified" | b"unset")))
    }

    fn hunk_revert(
        &self,
        directory: &Path,
        path: &Path,
        hunk: Option<&DocumentHunk>,
    ) -> Result<HunkRestoration, HunkRevertError> {
        let contents = self
            .revert_contents(directory, path)
            .map_err(HunkRevertError::Refused)?;
        let restoration = HunkRestoration::new(
            contents.head.clone(),
            &contents.saved,
            &contents.original,
            &contents.hunks,
            hunk,
        );
        // 組み立ては全文を走査するため、その間の変更も見つけられるように、結果を返す直前に
        // 確かめる。組み立てに失敗した理由も、内容が変わった場合は古いため返さない。
        let changed = |reason: &str| HunkRevertError::Changed(reason.to_string());
        let saved = self.read_new_file(path).map_err(HunkRevertError::Refused)?;
        if saved.as_deref() != Some(contents.saved.as_bytes()) {
            return Err(changed("the file changed while reading"));
        }
        if self.head_commit(&contents.root).as_ref() != Some(&contents.head) {
            return Err(changed("HEAD changed while reading"));
        }
        restoration
    }

    fn revert_contents(&self, directory: &Path, path: &Path) -> Result<RevertContents, String> {
        let (Some(location), Some(name)) = (self.locate(directory)?, path.file_name()) else {
            return Err("not in a git repository".to_string());
        };
        let root = location.root;
        let relative = location.prefix.join(name);
        // 無視しているファイルも含めて、追跡していないファイルはインデックスにない。
        let indexed = self.run(
            &root,
            [
                OsStr::new("--literal-pathspecs"),
                OsStr::new("ls-files"),
                OsStr::new("-z"),
                OsStr::new("--"),
                relative.as_os_str(),
            ],
        )?;
        let listed = indexed
            .stdout
            .split(|&byte| byte == 0)
            .filter(|name| !name.is_empty())
            .map(path_from_bytes)
            .map(|name| (name.clone(), name));
        let Some((_, relative)) = listed_file(&relative, listed) else {
            return Err("untracked file".to_string());
        };
        // フィルタは外部のコマンドやネットワーク通信を実行するため、差し戻しの対象にしない。
        let filtered = || "the file uses a git filter".to_string();
        if self.has_filter(&root, &relative)? {
            return Err(filtered());
        }
        let git = self.without_filters(&root)?;
        let head = git.head_commit(&root).ok_or("no commit yet")?;
        let mut blob = OsString::from(format!("{head}:"));
        blob.push(&relative);
        let mut renamed = None;
        if !git.is_blob(&root, &blob)? {
            // インデックスで名前を変更したファイルは、`HEAD` に変更前のパスがある。
            let orig_path = git
                .renamed_from(&root, OsStr::new(&head), &relative)?
                .ok_or("file is not in HEAD")?;
            if git.has_filter(&root, &orig_path)? {
                return Err(filtered());
            }
            blob = OsString::from(format!("{head}:"));
            blob.push(&orig_path);
            renamed = Some(orig_path);
        }
        // 改行コードの変換などを含めて、チェックアウトした場合と同じ内容にする。
        let original = git.run(
            &root,
            [OsStr::new("cat-file"), OsStr::new("--filters"), &blob],
        )?;

        let too_large = || "file is too large".to_string();
        let saved = git.read_new_file(path)?.ok_or_else(too_large)?;
        let paths: Vec<&Path> = renamed
            .as_deref()
            .into_iter()
            .chain([relative.as_path()])
            .collect();
        let diff = git.tracked_diff(&root, "-U0", false, Some(OsStr::new(&head)), &paths)?;
        if original.truncated || diff.truncated {
            return Err(too_large());
        }
        let saved = text_content(saved)?;
        let original = text_content(original.stdout)?;
        let DocumentDiff::Hunks(hunks) = parse_document_diff(&diff.stdout, DIFF_LINE_LIMIT) else {
            return Err("binary or too large diff".to_string());
        };
        Ok(RevertContents {
            root,
            head,
            saved,
            original,
            hunks,
        })
    }
}

/// `relative` を指定して `git` が出力したパスから、そのファイル自身を選ぶ。指定は配下にも一致する
/// ため、階層の深さで判定する。macOSの `git` は分解されたファイル名を合成して出力するため、文字列は
/// 比較しない。以降の出力と照合できるように、`git` の表記を使うこと。
fn listed_file<P: AsRef<Path>, T>(
    relative: &Path,
    listed: impl IntoIterator<Item = (P, T)>,
) -> Option<(P, T)> {
    let depth = relative.components().count();
    listed
        .into_iter()
        .find(|(path, _)| path.as_ref().components().count() == depth)
}

/// 差し戻しの比較に使う、`git` から取得した内容。
struct RevertContents {
    root: PathBuf,
    head: String,
    saved: String,
    /// `HEAD` の内容を、作業ツリーへ書き出す場合の形式にしたもの。
    original: String,
    hunks: Vec<DocumentHunk>,
}

/// 本文として扱える内容。扱えない場合は、その理由。
fn text_content(content: Vec<u8>) -> Result<String, String> {
    if content.contains(&0) {
        return Err("binary file".to_string());
    }
    String::from_utf8(content).map_err(|_| "file is not valid UTF-8".to_string())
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
