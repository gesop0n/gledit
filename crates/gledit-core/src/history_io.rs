//! 履歴ファイルの場所、形式、ロックを取る読み書き（ADR-0050）。

use std::collections::VecDeque;
#[cfg(unix)]
use std::ffi::CString;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs::{self, File, TryLockError};
use std::io::{self, Read, Write};
#[cfg(unix)]
use std::os::fd::{AsRawFd, FromRawFd};
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::command_history::{
    HistoryChanges, HistoryData, MAX_ENTRY_BYTES, SearchHistoryEntry, SearchKind, SearchMode,
};
use crate::file_io::{create_temp_file_by, unique_temp_path};
use crate::search::CaseSensitivity;

/// 形式を読み手が解釈できない形で変更するときに増やす。
const FORMAT_VERSION: i64 = 1;
/// 読み書きする履歴ファイルの大きさの上限（バイト）。
const MAX_FILE_BYTES: usize = 1 << 20;
/// ほかのプロセスの保存を待つ時間の上限。
const LOCK_TIMEOUT: Duration = Duration::from_secs(1);
const LOCK_RETRY_INTERVAL: Duration = Duration::from_millis(10);

/// 履歴ファイルのパス。`var` は環境変数の値を返す。`$XDG_STATE_HOME/gledit/history.toml`、
/// `$HOME/.local/state/gledit/history.toml` の順に選ぶ。
pub fn history_path(var: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    // 相対パスを使うと、起動したディレクトリに履歴を書き出すため、無視する。
    let absolute = |name| {
        var(name)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    };
    absolute("XDG_STATE_HOME")
        .or_else(|| absolute("HOME").map(|home| home.join(".local").join("state")))
        .map(|base| base.join("gledit").join("history.toml"))
}

/// 履歴ファイルを読み書きできない理由。
#[derive(Debug)]
pub enum HistoryError {
    Io(io::Error),
    Corrupt(String),
    /// 対応していないバージョンの形式で書かれている。
    UnsupportedVersion(i64),
    /// シンボリックリンクや特殊ファイルのため、読み書きしない。
    NotRegular(PathBuf),
    /// ほかの名前からも参照されるファイルのため、権限も内容も変更しない。
    HardLinked(PathBuf),
    /// 大きさの上限を超えるため、読まない。中身が分からないので、消去の指示なしには置き換えない。
    TooLarge,
    /// ほかのプロセスがロックを持ったまま、待ち時間が過ぎた。
    Locked,
    /// 保存を無効にしたため、読み書きを中止した。
    Canceled,
}

impl fmt::Display for HistoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "I/O error: {err}"),
            Self::Corrupt(message) => write!(f, "invalid history file: {message}"),
            Self::UnsupportedVersion(version) => {
                write!(f, "unsupported format version {version}")
            }
            Self::NotRegular(path) => {
                write!(f, "not a regular file or directory: {}", path.display())
            }
            Self::HardLinked(path) => {
                write!(f, "file has other hard links: {}", path.display())
            }
            Self::TooLarge => write!(f, "the history file is larger than 1 MiB"),
            Self::Locked => write!(f, "locked by another process"),
            Self::Canceled => write!(f, "canceled"),
        }
    }
}

impl std::error::Error for HistoryError {}

impl From<io::Error> for HistoryError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

#[derive(Serialize, Deserialize)]
struct HistoryFile {
    version: i64,
    #[serde(default)]
    ex: VecDeque<String>,
    #[serde(default)]
    search: Vec<SearchRecord>,
}

/// 知らない値は既定値として扱い、その項目のためにファイル全体を読めなくしない。
#[derive(Serialize, Deserialize)]
struct SearchRecord {
    pattern: String,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    case: String,
}

impl From<SearchRecord> for SearchHistoryEntry {
    fn from(record: SearchRecord) -> Self {
        let kind = match record.kind.as_str() {
            "regex" => SearchKind::Regex,
            _ => SearchKind::Literal,
        };
        let case = match record.case.as_str() {
            "ignore" => CaseSensitivity::IgnoreCase,
            "exact" => CaseSensitivity::Exact,
            _ => CaseSensitivity::Smart,
        };
        Self {
            pattern: record.pattern,
            mode: SearchMode { kind, case },
        }
    }
}

impl From<&SearchHistoryEntry> for SearchRecord {
    fn from(entry: &SearchHistoryEntry) -> Self {
        let kind = match entry.mode.kind {
            SearchKind::Literal => "literal",
            SearchKind::Regex => "regex",
        };
        let case = match entry.mode.case {
            CaseSensitivity::Smart => "smart",
            CaseSensitivity::IgnoreCase => "ignore",
            CaseSensitivity::Exact => "exact",
        };
        Self {
            pattern: entry.pattern.clone(),
            kind: kind.to_string(),
            case: case.to_string(),
        }
    }
}

fn decode(text: &str) -> Result<HistoryData, HistoryError> {
    let corrupt =
        |err: toml::de::Error| HistoryError::Corrupt(err.message().replace(char::is_control, " "));
    let table = toml::from_str::<toml::Table>(text).map_err(corrupt)?;
    if table.is_empty() {
        return Ok(HistoryData::default());
    }
    // 形式が異なると項目の型も変わりうるため、内容より先にバージョンを確かめる。
    if let Some(version) = table.get("version").and_then(toml::Value::as_integer)
        && version != FORMAT_VERSION
    {
        return Err(HistoryError::UnsupportedVersion(version));
    }
    let file: HistoryFile = table.try_into().map_err(corrupt)?;
    let data = HistoryData {
        ex: file.ex,
        search: file.search.into_iter().map(Into::into).collect(),
    };
    let lengths = data.ex.iter().map(String::len);
    let mut lengths = lengths.chain(data.search.iter().map(|entry| entry.pattern.len()));
    if lengths.any(|length| length > MAX_ENTRY_BYTES) {
        return Err(HistoryError::Corrupt("an entry is too long".to_string()));
    }
    // 変更なしで適用すると、空白だけの項目と連続する重複を除いた、新しい項目だけになる。
    Ok(HistoryChanges::default().apply_to(data))
}

/// [`MAX_FILE_BYTES`] に収まるまで、古い項目を除いて書き出す。
fn encode(mut data: HistoryData) -> Result<String, HistoryError> {
    loop {
        let file = HistoryFile {
            version: FORMAT_VERSION,
            ex: data.ex.clone(),
            search: data.search.iter().map(Into::into).collect(),
        };
        let text = toml::to_string(&file).map_err(|err| HistoryError::Corrupt(err.to_string()))?;
        if text.len() <= MAX_FILE_BYTES {
            return Ok(text);
        }
        if data.ex.len() >= data.search.len() {
            data.ex.pop_front();
        } else {
            data.search.pop_front();
        }
    }
}

fn ensure_not_canceled(cancel: &AtomicBool) -> Result<(), HistoryError> {
    if cancel.load(Ordering::Relaxed) {
        return Err(HistoryError::Canceled);
    }
    Ok(())
}

/// 履歴ファイルを読む。ファイルがなければ空。ファイルとディレクトリは、所有者だけが使える権限に
/// そろえる。
///
/// 書き込みは `rename` で置き換えるため、ロックを取らずに読む。
pub(crate) fn load_history(path: &Path, cancel: &AtomicBool) -> Result<HistoryData, HistoryError> {
    ensure_not_canceled(cancel)?;
    let directory = match HistoryDirectory::open(parent_of(path)?) {
        Err(HistoryError::Io(err)) if err.kind() == io::ErrorKind::NotFound => {
            return Ok(HistoryData::default());
        }
        opened => opened?,
    };
    read_history(&directory, file_name_of(path)?, cancel)
}

/// ロックを取り、ファイルの最新の内容へ `changes` を適用して置き換える。内容が壊れている場合は
/// 空の履歴へ適用する。`cancel` が `true` になると、置き換えずに中止する。
pub(crate) fn save_history(
    path: &Path,
    changes: &HistoryChanges,
    cancel: &AtomicBool,
) -> Result<(), HistoryError> {
    ensure_not_canceled(cancel)?;
    let parent = parent_of(path)?;
    create_directory(parent)?;
    let directory = HistoryDirectory::open(parent)?;
    let name = file_name_of(path)?;
    // ロックは、戻るときにファイルを閉じると解放される。
    let _lock = lock(&directory, name, cancel)?;
    ensure_not_canceled(cancel)?;
    let latest = match read_history(&directory, name, cancel) {
        Ok(data) => data,
        Err(HistoryError::Corrupt(_)) => HistoryData::default(),
        // 中身が分からないファイルは失わせない。利用者が消去を指示した場合は置き換える。
        Err(HistoryError::UnsupportedVersion(_) | HistoryError::TooLarge) if changes.cleared => {
            HistoryData::default()
        }
        Err(err) => return Err(err),
    };
    let text = encode(changes.apply_to(latest))?;
    replace_private_file(&directory, name, &text, cancel)
}

fn parent_of(path: &Path) -> io::Result<&Path> {
    path.parent()
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))
}

fn file_name_of(path: &Path) -> io::Result<&OsStr> {
    path.file_name()
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))
}

fn create_directory(directory: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(directory)
}

/// [`HistoryDirectory`] の中のファイルの開き方。
#[derive(Clone, Copy)]
enum Access {
    Read,
    /// 読み書きで開き、なければ作る。
    ReadWrite,
    /// 書き込みで作る。既にあれば失敗する。
    CreateNew,
}

/// 検証した履歴のディレクトリ。
///
/// Unixでは、開いたディレクトリを基準に中のファイルを操作する。確認の後にパスがシンボリック
/// リンクへ置き換わっても、別のディレクトリを読み書きしない。
struct HistoryDirectory {
    path: PathBuf,
    #[cfg(unix)]
    handle: File,
}

impl HistoryDirectory {
    /// シンボリックリンクとディレクトリでないものは拒否し、所有者だけが使える権限にする。
    fn open(path: &Path) -> Result<Self, HistoryError> {
        if !fs::symlink_metadata(path)?.is_dir() {
            return Err(HistoryError::NotRegular(path.to_path_buf()));
        }
        #[cfg(unix)]
        let handle = {
            let mut options = fs::OpenOptions::new();
            options.read(true);
            // 確認の後にリンクへ置き換わっても、辿らない。
            std::os::unix::fs::OpenOptionsExt::custom_flags(
                &mut options,
                libc::O_NOFOLLOW | libc::O_DIRECTORY,
            );
            let handle = options.open(path)?;
            set_mode(&handle, 0o700)?;
            handle
        };
        Ok(Self {
            path: path.to_path_buf(),
            #[cfg(unix)]
            handle,
        })
    }

    /// `name` を開き、所有者だけが読み書きできる権限にする。シンボリックリンク、特殊ファイル、
    /// ほかの名前からも参照されるファイルは拒否する。
    fn open_private(&self, name: &OsStr, access: Access) -> Result<File, HistoryError> {
        let path = self.path.join(name);
        let not_regular = || HistoryError::NotRegular(path.clone());
        #[cfg(not(unix))]
        if fs::symlink_metadata(&path).is_ok_and(|metadata| !metadata.is_file()) {
            return Err(not_regular());
        }
        let file = self
            .open_file(name, access)
            .map_err(|err| match err.raw_os_error() {
                // リンクは `O_NOFOLLOW` のため、ディレクトリは書き込みで開くため、失敗する。
                #[cfg(unix)]
                Some(libc::ELOOP | libc::EISDIR) => not_regular(),
                _ => err.into(),
            })?;
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            return Err(not_regular());
        }
        #[cfg(unix)]
        if std::os::unix::fs::MetadataExt::nlink(&metadata) > 1 {
            return Err(HistoryError::HardLinked(path));
        }
        make_private(&file)?;
        Ok(file)
    }
}

#[cfg(unix)]
impl HistoryDirectory {
    fn open_file(&self, name: &OsStr, access: Access) -> io::Result<File> {
        const MODE: libc::c_uint = 0o600;
        let access = match access {
            Access::Read => libc::O_RDONLY,
            Access::ReadWrite => libc::O_RDWR | libc::O_CREAT,
            Access::CreateNew => libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
        };
        // リンクを辿らず、FIFOを開いても相手を待たない。
        let flags = access | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;
        let name = c_name(name)?;
        // SAFETY: `handle` は開いたままのディレクトリのFD、`name` はNUL終端の文字列。
        let descriptor =
            unsafe { libc::openat(self.handle.as_raw_fd(), name.as_ptr(), flags, MODE) };
        if descriptor < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `openat` が返した新しいFDで、ほかに所有者はいない。
        Ok(unsafe { File::from_raw_fd(descriptor) })
    }

    fn rename(&self, from: &OsStr, to: &OsStr) -> io::Result<()> {
        let (from, to) = (c_name(from)?, c_name(to)?);
        let directory = self.handle.as_raw_fd();
        // SAFETY: `directory` は開いたままのディレクトリのFD、`from` と `to` はNUL終端の文字列。
        check(unsafe { libc::renameat(directory, from.as_ptr(), directory, to.as_ptr()) })
    }

    fn remove(&self, name: &OsStr) -> io::Result<()> {
        let name = c_name(name)?;
        // SAFETY: `handle` は開いたままのディレクトリのFD、`name` はNUL終端の文字列。
        check(unsafe { libc::unlinkat(self.handle.as_raw_fd(), name.as_ptr(), 0) })
    }
}

#[cfg(unix)]
fn c_name(name: &OsStr) -> io::Result<CString> {
    Ok(CString::new(name.as_bytes())?)
}

#[cfg(unix)]
fn check(result: libc::c_int) -> io::Result<()> {
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(unix))]
impl HistoryDirectory {
    fn open_file(&self, name: &OsStr, access: Access) -> io::Result<File> {
        let mut options = fs::OpenOptions::new();
        match access {
            Access::Read => options.read(true),
            Access::ReadWrite => options.read(true).write(true).create(true).truncate(false),
            Access::CreateNew => options.write(true).create_new(true),
        };
        options.open(self.path.join(name))
    }

    fn rename(&self, from: &OsStr, to: &OsStr) -> io::Result<()> {
        fs::rename(self.path.join(from), self.path.join(to))
    }

    fn remove(&self, name: &OsStr) -> io::Result<()> {
        fs::remove_file(self.path.join(name))
    }
}

/// umaskや以前の権限に関係なく、`file` の権限を `mode` にする。
#[cfg(unix)]
fn set_mode(file: &File, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    if file.metadata()?.permissions().mode() & 0o7777 != mode {
        file.set_permissions(fs::Permissions::from_mode(mode))?;
    }
    Ok(())
}

/// 所有者だけが読み書きできるようにする。
fn make_private(file: &File) -> io::Result<()> {
    #[cfg(unix)]
    set_mode(file, 0o600)?;
    Ok(())
}

/// 履歴ファイルの内容を読む。ファイルがなければ空。
fn read_history(
    directory: &HistoryDirectory,
    name: &OsStr,
    cancel: &AtomicBool,
) -> Result<HistoryData, HistoryError> {
    let file = match directory.open_private(name, Access::Read) {
        Err(HistoryError::Io(err)) if err.kind() == io::ErrorKind::NotFound => {
            return Ok(HistoryData::default());
        }
        opened => opened?,
    };
    ensure_not_canceled(cancel)?;
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_FILE_BYTES {
        return Err(HistoryError::TooLarge);
    }
    let data = String::from_utf8(bytes)
        .map_err(|err| HistoryError::Corrupt(err.to_string()))
        .and_then(|text| decode(&text));
    ensure_not_canceled(cancel)?;
    data
}

/// 置き換える履歴ファイルは保存のたびに別のファイルになるため、隣のロックファイルを使う。
fn lock(
    directory: &HistoryDirectory,
    name: &OsStr,
    cancel: &AtomicBool,
) -> Result<File, HistoryError> {
    let mut lock_name = name.to_os_string();
    lock_name.push(".lock");
    let file = directory.open_private(&lock_name, Access::ReadWrite)?;

    let deadline = Instant::now() + LOCK_TIMEOUT;
    loop {
        ensure_not_canceled(cancel)?;
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                thread::sleep(LOCK_RETRY_INTERVAL);
            }
            Err(TryLockError::WouldBlock) => return Err(HistoryError::Locked),
            Err(TryLockError::Error(err)) => return Err(err.into()),
        }
    }
}

fn replace_private_file(
    directory: &HistoryDirectory,
    name: &OsStr,
    text: &str,
    cancel: &AtomicBool,
) -> Result<(), HistoryError> {
    ensure_not_canceled(cancel)?;
    // 書き込みの途中も、ほかの利用者が開けない権限で作る。
    let (mut file, temporary) = create_temp_file_by(
        || unique_temp_path(&directory.path),
        |path| directory.open_file(file_name_of(path)?, Access::CreateNew),
    )?;
    let temporary = file_name_of(&temporary)?;
    let mut write = || -> Result<(), HistoryError> {
        ensure_not_canceled(cancel)?;
        make_private(&file)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        ensure_not_canceled(cancel)?;
        Ok(directory.rename(temporary, name)?)
    };
    let written = write();
    if written.is_err() {
        let _ = directory.remove(temporary);
    }
    written
}
