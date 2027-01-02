use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use crate::buffer::TextSnapshot;

static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

const MAX_TEMP_FILE_ATTEMPTS: usize = 128;
const MAX_SYMLINK_HOPS: usize = 40;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum LineEnding {
    #[default]
    Lf,
    Crlf,
}

impl LineEnding {
    pub fn detect(text: &str) -> Self {
        let mut crlf = 0usize;
        let mut lf = 0usize;
        let bytes = text.as_bytes();
        for (i, &b) in bytes.iter().enumerate() {
            if b == b'\n' {
                if i > 0 && bytes[i - 1] == b'\r' {
                    crlf += 1;
                } else {
                    lf += 1;
                }
            }
        }
        if crlf > lf { Self::Crlf } else { Self::Lf }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Lf => "\n",
            Self::Crlf => "\r\n",
        }
    }
}

/// How a file is terminated. The buffer never holds the line break at the end of a file, because it
/// ends the last line rather than starting another one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FinalNewline {
    /// The file ends with a line break, or is new or empty: a buffer with text gets one.
    #[default]
    IfNotEmpty,
    /// The file is a single empty line, which an empty buffer has to keep.
    Always,
    /// The file has no line break at its end.
    Never,
}

impl FinalNewline {
    /// 内容が空か（`empty`）、改行で終わるか（`terminated`）、末尾の改行を除くと空か
    /// （`rest_empty`）から求める。
    pub(crate) fn of(empty: bool, terminated: bool, rest_empty: bool) -> Self {
        match (terminated, rest_empty) {
            (true, true) => Self::Always,
            (false, _) if !empty => Self::Never,
            _ => Self::IfNotEmpty,
        }
    }
}

/// The parts of a file's bytes that the buffer does not keep as they were.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct FileFormat {
    pub line_ending: LineEnding,
    pub final_newline: FinalNewline,
}

impl FileFormat {
    /// この形式で保存するときに、本文の後ろに付ける改行。付けない場合は空文字列。
    pub(crate) fn final_line_break(self, empty: bool) -> &'static str {
        let terminated = match self.final_newline {
            FinalNewline::IfNotEmpty => !empty,
            FinalNewline::Always => true,
            FinalNewline::Never => false,
        };
        if terminated {
            self.line_ending.as_str()
        } else {
            ""
        }
    }

    /// `text` の形式と、末尾の改行を除いた長さ。
    pub(crate) fn detect(text: &str) -> (Self, usize) {
        let line_ending = LineEnding::detect(text);
        let was_empty = text.is_empty();
        let (body, terminated) = match text.strip_suffix('\n') {
            Some(body) => (body.strip_suffix('\r').unwrap_or(body), true),
            None => (text, false),
        };
        let final_newline = FinalNewline::of(was_empty, terminated, body.is_empty());
        let format = Self {
            line_ending,
            final_newline,
        };
        (format, body.len())
    }

    /// Detects the format of `text` and removes the final line break from it.
    fn take_from(text: &mut String) -> Self {
        let (format, body_len) = Self::detect(text);
        text.truncate(body_len);
        format
    }
}

/// Disk state snapshot used to detect external modifications without false positives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileFingerprint {
    pub modified: Option<SystemTime>,
    pub byte_len: u64,
    pub content_hash: [u64; 2],
}

impl FileFingerprint {
    pub fn from_bytes(bytes: &[u8], modified: Option<SystemTime>) -> Self {
        Self {
            modified,
            byte_len: bytes.len() as u64,
            content_hash: hash_bytes_128(bytes),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileMeta {
    pub path: PathBuf,
    /// `path` のシンボリックリンクなどを解決した表記。読み込みと保存のときに計算し、
    /// 同じファイルかどうかの判定に使う。
    pub canonical_path: PathBuf,
    pub format: FileFormat,
    pub fingerprint: FileFingerprint,
    /// Whether `fingerprint` describes a file that was actually read or written. `false` for a
    /// new file that has not been saved yet.
    pub existed_on_disk: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExternalChange {
    Unchanged,
    /// Metadata (`mtime` or size) changed, but file content is byte-for-byte identical.
    MetadataOnly(FileFingerprint),
    /// Disk content genuinely changed since the last load/save.
    ContentChanged(FileFingerprint),
    /// File no longer exists on disk.
    Missing,
}

#[derive(Debug)]
pub enum FileIoError {
    Io(std::io::Error),
    InvalidUtf8,
    BinaryFile,
    ExternalConflict,
    /// 保存先を別の文書が開いている。
    OpenElsewhere,
    /// 操作の対象が、リンクを解決するとワークスペースの外にある。
    OutsideWorkspace,
    /// 削除を確認した後に、対象の種類が変わった。
    EntryChanged,
    /// 削除や移動の対象に、未保存の内容がある文書がある。
    UnsavedChanges,
}

impl fmt::Display for FileIoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "I/O error: {err}"),
            Self::InvalidUtf8 => write!(f, "file is not valid UTF-8"),
            Self::BinaryFile => write!(f, "binary file is not supported"),
            Self::ExternalConflict => {
                write!(f, "file was modified externally on disk")
            }
            Self::OpenElsewhere => write!(f, "file is open in another document"),
            Self::OutsideWorkspace => write!(f, "outside the workspace"),
            Self::EntryChanged => write!(f, "the entry changed since it was listed"),
            Self::UnsavedChanges => write!(f, "an open document has unsaved changes"),
        }
    }
}

impl std::error::Error for FileIoError {}

impl From<std::io::Error> for FileIoError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}

/// Loads a UTF-8 text file from disk, rejecting invalid UTF-8 and NUL-containing binary files. The
/// returned text does not include the final line break; [`FileMeta::format`] remembers it.
pub fn load_utf8_file(path: &Path) -> Result<(String, FileMeta), FileIoError> {
    let resolved = resolve_target_path(path)?;
    let metadata = fs::metadata(&resolved)?;
    let bytes = fs::read(&resolved)?;

    if bytes.contains(&0) {
        return Err(FileIoError::BinaryFile);
    }
    let mut text = String::from_utf8(bytes).map_err(|_| FileIoError::InvalidUtf8)?;
    let fingerprint = FileFingerprint::from_bytes(text.as_bytes(), metadata.modified().ok());
    let format = FileFormat::take_from(&mut text);

    let meta = FileMeta {
        path: path.to_path_buf(),
        canonical_path: normalize_path(path),
        format,
        fingerprint,
        existed_on_disk: true,
    };
    Ok((text, meta))
}

/// Checks whether the file on disk has changed compared to `expected`.
///
/// Only hashes the file contents if `mtime` or `byte_len` differs.
pub fn check_external_change(
    path: &Path,
    expected: &FileFingerprint,
) -> Result<ExternalChange, FileIoError> {
    let resolved = resolve_target_path(path)?;
    let metadata = match fs::metadata(&resolved) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ExternalChange::Missing);
        }
        Err(err) => return Err(FileIoError::Io(err)),
    };

    let modified = metadata.modified().ok();
    let byte_len = metadata.len();
    if modified == expected.modified && byte_len == expected.byte_len {
        return Ok(ExternalChange::Unchanged);
    }

    let bytes = fs::read(&resolved)?;
    let current = FileFingerprint::from_bytes(&bytes, modified);
    if current.byte_len == expected.byte_len && current.content_hash == expected.content_hash {
        Ok(ExternalChange::MetadataOnly(current))
    } else {
        Ok(ExternalChange::ContentChanged(current))
    }
}

/// Atomically writes `snapshot` to `path` using a sibling temporary file and `rename`.
///
/// `expected` describes what the caller believes is on disk: `Some` for an existing file with
/// that fingerprint, `None` for a file that does not exist yet. Unless `force` is set, the save
/// aborts with [`FileIoError::ExternalConflict`] when the disk disagrees (modified, deleted, or
/// created by someone else), both before writing and again right before the `rename`.
pub fn save_file_atomic(
    path: &Path,
    snapshot: &TextSnapshot,
    format: FileFormat,
    expected: Option<&FileFingerprint>,
    force: bool,
) -> Result<FileMeta, FileIoError> {
    write_atomically(path, snapshot, format, expected, force, || {})
}

/// [`save_file_atomic`] with a hook that runs between writing the temporary file and the final
/// conflict check, so tests can modify the target in that window.
fn write_atomically(
    path: &Path,
    snapshot: &TextSnapshot,
    format: FileFormat,
    expected: Option<&FileFingerprint>,
    force: bool,
    before_commit: impl FnOnce(),
) -> Result<FileMeta, FileIoError> {
    let verify = || {
        if force {
            Ok(())
        } else {
            verify_disk_state(path, expected)
        }
    };
    verify()?;

    let target = resolve_target_path(path)?;
    let existing_permissions = fs::metadata(&target).ok().map(|m| m.permissions());

    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));

    let serialized = serialize(snapshot, format);
    // 置き換える場合は、元のファイルより広い権限で内容が読まれないように作る。新しい
    // ファイルは、そのままプロセスの既定の権限にする。
    let (mut file, tmp_path) =
        create_temp_file(existing_permissions.is_some(), || unique_temp_path(parent))?;
    let write_result = (|| -> Result<Option<SystemTime>, FileIoError> {
        file.write_all(serialized.as_bytes())?;
        file.sync_all()?;
        if let Some(perms) = &existing_permissions {
            file.set_permissions(perms.clone())?;
        }
        // Read from our own handle: after the rename another process may already have touched
        // `target`, and its mtime must not be taken for ours.
        let modified = file.metadata()?.modified().ok();
        before_commit();
        verify()?;
        // 書き込みの間に権限が変えられた場合やファイルが作られた場合は、その権限を広げない。
        if let Ok(metadata) = fs::metadata(&target)
            && existing_permissions.as_ref() != Some(&metadata.permissions())
        {
            if !force {
                return Err(FileIoError::ExternalConflict);
            }
            file.set_permissions(metadata.permissions())?;
        }
        fs::rename(&tmp_path, &target)?;
        Ok(modified)
    })();

    let modified = match write_result {
        Ok(modified) => modified,
        Err(err) => {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }
    };

    Ok(FileMeta {
        path: path.to_path_buf(),
        canonical_path: normalize_path(path),
        format,
        fingerprint: FileFingerprint::from_bytes(serialized.as_bytes(), modified),
        existed_on_disk: true,
    })
}

fn verify_disk_state(path: &Path, expected: Option<&FileFingerprint>) -> Result<(), FileIoError> {
    let conflict = match expected {
        Some(fingerprint) => matches!(
            check_external_change(path, fingerprint)?,
            ExternalChange::ContentChanged(_) | ExternalChange::Missing
        ),
        // An empty file that appeared in the meantime has nothing to lose.
        None => fs::metadata(resolve_target_path(path)?).is_ok_and(|meta| meta.len() > 0),
    };
    if conflict {
        Err(FileIoError::ExternalConflict)
    } else {
        Ok(())
    }
}

/// 同じファイルを指すパスを同じ表記にそろえる。存在しないファイルは、存在する祖先ディレクトリを
/// `canonicalize` して残りの名前を結合する。リンク先がまだないシンボリックリンクは、保存で
/// 書き込むリンク先のパスにする。
pub fn normalize_path(path: &Path) -> PathBuf {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    // リンク先がまだ存在しないシンボリックリンクも、保存で書き込む先と同じ表記にする。
    let target = resolve_target_path(&absolute).unwrap_or(absolute);
    for ancestor in target.ancestors() {
        let Ok(base) = ancestor.canonicalize() else {
            continue;
        };
        return match target.strip_prefix(ancestor) {
            Ok(rest) if !rest.as_os_str().is_empty() => base.join(rest),
            _ => base,
        };
    }
    target
}

/// Follows symlinks to the path that should be read or replaced. Unlike `canonicalize`, this also
/// resolves links whose target does not exist yet, so saving never replaces the link itself.
fn resolve_target_path(path: &Path) -> std::io::Result<PathBuf> {
    let mut current = path.to_path_buf();
    for _ in 0..MAX_SYMLINK_HOPS {
        match fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_symlink() => {
                let link = fs::read_link(&current)?;
                current = match current.parent() {
                    // `join` keeps `link` as is when it is absolute.
                    Some(parent) => parent.join(link),
                    None => link,
                };
            }
            _ => return Ok(current),
        }
    }
    Err(std::io::Error::other("too many levels of symbolic links"))
}

pub(crate) fn unique_temp_path(parent: &Path) -> PathBuf {
    let pid = std::process::id();
    let seq = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    parent.join(format!(".gledit-tmp-{pid}-{seq}"))
}

/// Creates a temporary file that did not exist before, trying another name on collision. Only the
/// returned path belongs to the caller and may be removed.
///
/// `owner_only` のファイルは、Unixでは作成の時点から所有者だけが読み書きできる。
pub(crate) fn create_temp_file(
    owner_only: bool,
    next_path: impl FnMut() -> PathBuf,
) -> std::io::Result<(File, PathBuf)> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    if owner_only {
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    }
    #[cfg(not(unix))]
    let _ = owner_only;
    create_temp_file_by(next_path, |path| options.open(path))
}

/// [`create_temp_file`] の作り方を `create` に差し替える。`create` は、ファイルが既にある場合に
/// [`std::io::ErrorKind::AlreadyExists`] を返す。
pub(crate) fn create_temp_file_by(
    mut next_path: impl FnMut() -> PathBuf,
    mut create: impl FnMut(&Path) -> std::io::Result<File>,
) -> std::io::Result<(File, PathBuf)> {
    for _ in 0..MAX_TEMP_FILE_ATTEMPTS {
        let path = next_path();
        match create(&path) {
            Ok(file) => return Ok((file, path)),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(err),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "could not create a unique temporary file",
    ))
}

fn serialize(snapshot: &TextSnapshot, format: FileFormat) -> String {
    let mut out = String::with_capacity(snapshot.byte_len().0);
    let line_count = snapshot.line_count();
    let eol = format.line_ending.as_str();
    for line_idx in 0..line_count {
        if let Some(text) = snapshot.line_text(line_idx) {
            out.push_str(&text);
        }
        if line_idx + 1 < line_count {
            out.push_str(eol);
        }
    }
    out.push_str(format.final_line_break(snapshot.is_empty()));
    out
}

/// Computes a fast, deterministic 128-bit pair of independent 64-bit hashes (FNV-1a variants).
fn hash_bytes_128(bytes: &[u8]) -> [u64; 2] {
    let mut h1: u64 = 0xcbf29ce484222325;
    let mut h2: u64 = 0x84222325cbf29ce4;
    for &b in bytes {
        h1 ^= u64::from(b);
        h1 = h1.wrapping_mul(0x100000001b3);
        h2 = h2.wrapping_mul(0x9e3779b97f4a7c15);
        h2 ^= u64::from(b).wrapping_add(0x517cc1b727220a95);
    }
    [h1, h2]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::buffer::TextBuffer;

    fn temp_test_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "gledit-test-{name}-{}-{}",
            std::process::id(),
            TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn load_rejects_binary_and_invalid_utf8_files() {
        let dir = temp_test_dir("reject");
        let bin_path = dir.join("bin.dat");
        fs::write(&bin_path, b"abc\0def").unwrap();
        assert!(matches!(
            load_utf8_file(&bin_path),
            Err(FileIoError::BinaryFile)
        ));

        let bad_utf8 = dir.join("bad.txt");
        fs::write(&bad_utf8, [0xff, 0xfe, 0x01]).unwrap();
        assert!(matches!(
            load_utf8_file(&bad_utf8),
            Err(FileIoError::InvalidUtf8)
        ));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn atomic_save_preserves_line_ending_and_detects_external_conflict() {
        let dir = temp_test_dir("atomic");
        let path = dir.join("sample.txt");
        fs::write(&path, "first\r\nsecond\r\n").unwrap();

        let (text, meta) = load_utf8_file(&path).unwrap();
        assert_eq!(text, "first\r\nsecond");
        assert_eq!(meta.format.line_ending, LineEnding::Crlf);

        let mut buf = TextBuffer::from_text(&text);
        buf.insert(crate::ByteOffset(0), "日本語 ");

        // External process modifies disk file before save.
        fs::write(&path, "external change\r\n").unwrap();
        assert!(matches!(
            check_external_change(&path, &meta.fingerprint).unwrap(),
            ExternalChange::ContentChanged(_)
        ));

        // Normal save aborts with ExternalConflict.
        assert!(matches!(
            save_file_atomic(
                &path,
                &buf.snapshot(),
                meta.format,
                Some(&meta.fingerprint),
                false
            ),
            Err(FileIoError::ExternalConflict)
        ));
        assert_eq!(fs::read_to_string(&path).unwrap(), "external change\r\n");

        // Force save overwrites atomically while preserving CRLF.
        let updated_meta = save_file_atomic(
            &path,
            &buf.snapshot(),
            meta.format,
            Some(&meta.fingerprint),
            true,
        )
        .unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "日本語 first\r\nsecond\r\n"
        );
        assert_eq!(
            check_external_change(&path, &updated_meta.fingerprint).unwrap(),
            ExternalChange::Unchanged
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_refuses_to_recreate_a_deleted_file_or_clobber_a_new_one() {
        let dir = temp_test_dir("deleted");
        let path = dir.join("gone.txt");
        fs::write(&path, "original").unwrap();
        let (_, meta) = load_utf8_file(&path).unwrap();
        fs::remove_file(&path).unwrap();
        let buf = TextBuffer::from_text("edited");
        let format = FileFormat::default();

        assert!(matches!(
            save_file_atomic(
                &path,
                &buf.snapshot(),
                format,
                Some(&meta.fingerprint),
                false
            ),
            Err(FileIoError::ExternalConflict)
        ));
        assert!(!path.exists());
        save_file_atomic(
            &path,
            &buf.snapshot(),
            format,
            Some(&meta.fingerprint),
            true,
        )
        .unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "edited\n");

        // A path that was expected to be new now holds someone else's content.
        assert!(matches!(
            save_file_atomic(&path, &buf.snapshot(), format, None, false),
            Err(FileIoError::ExternalConflict)
        ));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn change_made_while_writing_is_detected_before_rename() {
        let dir = temp_test_dir("race");
        let path = dir.join("race.txt");
        fs::write(&path, "original").unwrap();
        let (_, meta) = load_utf8_file(&path).unwrap();
        let buf = TextBuffer::from_text("mine");

        let result = write_atomically(
            &path,
            &buf.snapshot(),
            meta.format,
            Some(&meta.fingerprint),
            false,
            || fs::write(&path, "written by an agent").unwrap(),
        );

        assert!(matches!(result, Err(FileIoError::ExternalConflict)));
        assert_eq!(fs::read_to_string(&path).unwrap(), "written by an agent");
        assert_eq!(
            fs::read_dir(&dir).unwrap().count(),
            1,
            "temp file left over"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn temp_file_collision_keeps_the_existing_file_and_tries_another_name() {
        let dir = temp_test_dir("collision");
        let taken = dir.join("taken");
        let free = dir.join("free");
        fs::write(&taken, "someone else's").unwrap();

        let mut names = [taken.clone(), free.clone()].into_iter();
        let (_, created) = create_temp_file(false, || names.next().unwrap()).unwrap();
        assert_eq!(created, free);
        assert_eq!(fs::read_to_string(&taken).unwrap(), "someone else's");

        assert!(create_temp_file(false, || taken.clone()).is_err());
        assert_eq!(fs::read_to_string(&taken).unwrap(), "someone else's");
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn saving_does_not_restore_permissions_that_were_changed_while_writing() {
        use std::os::unix::fs::PermissionsExt;

        let dir = temp_test_dir("mode");
        let path = dir.join("a.txt");
        let set = |mode| fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        let mode = || fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        fs::write(&path, "old\n").unwrap();
        let (_, meta) = load_utf8_file(&path).unwrap();
        let snapshot = TextBuffer::from_text("new").snapshot();

        // 強制しない保存は中止し、強制する保存は変更後の権限のまま書き込む。
        for (force, content) in [(false, "old\n"), (true, "new\n")] {
            set(0o644);
            let result = write_atomically(
                &path,
                &snapshot,
                meta.format,
                Some(&meta.fingerprint),
                force,
                || set(0o600),
            );

            assert_eq!(result.is_ok(), force);
            assert!(force || matches!(result, Err(FileIoError::ExternalConflict)));
            assert_eq!(fs::read_to_string(&path).unwrap(), content);
            assert_eq!(mode(), 0o600);
            assert_eq!(
                fs::read_dir(&dir).unwrap().count(),
                1,
                "temp file left over"
            );
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn saving_a_new_file_does_not_widen_a_file_created_while_writing() {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

        let snapshot = TextBuffer::from_text("new").snapshot();
        // 強制しない保存は中止し、強制する保存は作られたファイルの権限で書き込む。
        for (force, content) in [(false, ""), (true, "new\n")] {
            let dir = temp_test_dir("created");
            let path = dir.join("a.txt");

            let result =
                write_atomically(&path, &snapshot, FileFormat::default(), None, force, || {
                    let mut options = OpenOptions::new();
                    options.write(true).create_new(true).mode(0o600);
                    options.open(&path).unwrap();
                });

            assert_eq!(result.is_ok(), force);
            assert!(force || matches!(result, Err(FileIoError::ExternalConflict)));
            assert_eq!(fs::read_to_string(&path).unwrap(), content);
            let mode = fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
            assert_eq!(
                fs::read_dir(&dir).unwrap().count(),
                1,
                "temp file left over"
            );
            let _ = fs::remove_dir_all(&dir);
        }
    }

    // 作成の時点の権限は、書き換えを終えたファイルからは観察できない。
    #[cfg(unix)]
    #[test]
    fn an_owner_only_temp_file_is_private_from_the_moment_it_is_created() {
        use std::os::unix::fs::PermissionsExt;

        let dir = temp_test_dir("private");
        let (file, _) = create_temp_file(true, || dir.join("private")).unwrap();
        assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn saving_through_a_broken_symlink_chain_creates_the_target_and_keeps_the_links() {
        use std::os::unix::fs::symlink;

        let dir = temp_test_dir("symlink");
        fs::create_dir(dir.join("sub")).unwrap();
        let link = dir.join("link.txt");
        let middle = dir.join("sub").join("middle.txt");
        // Relative targets are resolved against the directory of the link that contains them.
        symlink("sub/middle.txt", &link).unwrap();
        symlink("../target.txt", &middle).unwrap();

        let buf = TextBuffer::from_text("hello");
        let format = FileFormat::default();
        save_file_atomic(&link, &buf.snapshot(), format, None, false).unwrap();

        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
        assert!(fs::symlink_metadata(&middle).unwrap().is_symlink());
        assert_eq!(
            fs::read_to_string(dir.join("target.txt")).unwrap(),
            "hello\n"
        );

        // A loop is an error rather than something to overwrite.
        let looped = dir.join("loop");
        symlink("loop", &looped).unwrap();
        assert!(save_file_atomic(&looped, &buf.snapshot(), format, None, true).is_err());
        assert!(fs::symlink_metadata(&looped).unwrap().is_symlink());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn final_line_break_is_kept_out_of_the_buffer_and_written_back() {
        let dir = temp_test_dir("final-newline");
        let path = dir.join("f.txt");
        // (file, buffer, lines)
        let cases = [
            ("", "", 1),
            ("\n", "", 1),
            ("\r\n", "", 1),
            ("a", "a", 1),
            ("a\nb", "a\nb", 2),
            ("a\nb\n", "a\nb", 2),
            ("a\r\nb\r\n", "a\r\nb", 2),
            ("a\n\n", "a\n", 2),
        ];
        for (file, text, lines) in cases {
            fs::write(&path, file).unwrap();
            let (loaded, meta) = load_utf8_file(&path).unwrap();
            let buf = TextBuffer::from_text(&loaded);
            assert_eq!(
                (loaded.as_str(), buf.line_count()),
                (text, lines),
                "{file:?}"
            );

            let saved = save_file_atomic(
                &path,
                &buf.snapshot(),
                meta.format,
                Some(&meta.fingerprint),
                false,
            )
            .unwrap();
            assert_eq!(fs::read_to_string(&path).unwrap(), file, "{file:?}");
            assert_eq!(
                saved.fingerprint.content_hash,
                meta.fingerprint.content_hash
            );
        }

        // Emptying a file leaves it empty rather than with one blank line.
        fs::write(&path, "a\n").unwrap();
        let (_, meta) = load_utf8_file(&path).unwrap();
        save_file_atomic(
            &path,
            &TextBuffer::new().snapshot(),
            meta.format,
            None,
            true,
        )
        .unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "");
        let _ = fs::remove_dir_all(&dir);
    }
}
