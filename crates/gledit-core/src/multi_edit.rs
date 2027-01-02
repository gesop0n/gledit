//! 複数ファイルの編集計画（[`MultiFileEditPlan`]）の作成、一時ファイルの準備、置き換え
//! （ADR-0051）。
//!
//! ファイルを読み書きする処理は [`WorkspaceEffect`](crate::WorkspaceEffect) としてUIスレッドの
//! 外で実行し、開いている文書への適用と適用条件の確認は [`Workspace`](crate::Workspace) が行う。
//!
//! 編集の位置は、ファイルに保存される内容（末尾の改行を含む）で表す。開いている文書では、
//! 言語サーバーへ送る本文と同じである（ADR-0022）。

mod server_edit;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::ffi::OsString;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

pub use server_edit::FileSnapshots;
pub(crate) use server_edit::{Requester, ServerCopy, ServerEdit};

use crate::buffer::TextSnapshot;
use crate::editor::with_line_breaks;
use crate::file_io::{
    ExternalChange, FileFingerprint, FileFormat, FileIoError, FileMeta, FinalNewline, LineEnding,
    check_external_change, create_temp_file, normalize_path, unique_temp_path,
};
use crate::history::TextEdit;
use crate::position::ByteOffset;
use crate::{DocumentId, DocumentRevision};

/// 1回の編集で指定できる [`FileEdits`] の数の上限。
pub const MULTI_FILE_EDIT_FILE_LIMIT: usize = 1_000;
/// 1回の編集で指定できる置き換えの数の上限。
pub const MULTI_FILE_EDIT_COUNT_LIMIT: usize = 100_000;
/// 対象にできるファイルの大きさの上限。置き換え後の内容にも適用する。
pub const MULTI_FILE_EDIT_FILE_SIZE_LIMIT: usize = 8 * 1024 * 1024;
/// 全対象の置き換え前と置き換え後の内容を合計した大きさの上限。
pub const MULTI_FILE_EDIT_TOTAL_SIZE_LIMIT: usize = 64 * 1024 * 1024;

/// LSPの `Position`。行は0始まりで、`character` はUTF-16コード単位。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Utf16Position {
    pub line: usize,
    pub character: usize,
}

/// LSPの `TextEdit`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Utf16Edit {
    pub range: Range<Utf16Position>,
    pub new_text: String,
}

/// 1つのファイルへの置き換え。どちらの形式も、末尾の改行を含むファイル全体の位置で表し、
/// すべて適用前の内容を指す。同じ位置への挿入は、並んだ順に入る。
///
/// 同じファイルを別の表記（リンクや `./` を含むパス）で指定した場合は、表記の間で一致する
/// 置き換えを1回にする。同じ表記で指定した置き換えは、回数と順序を保つ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceEdits {
    Utf16(Vec<Utf16Edit>),
    /// UTF-8のバイト位置。
    Bytes(Vec<TextEdit>),
}

impl SourceEdits {
    fn len(&self) -> usize {
        match self {
            Self::Utf16(edits) => edits.len(),
            Self::Bytes(edits) => edits.len(),
        }
    }
}

/// 編集するファイルと置き換え。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileEdits {
    pub path: PathBuf,
    pub edits: SourceEdits,
}

/// 置き換えの範囲が正しくない理由。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RangeError {
    /// 行、列、バイト位置が内容の外にある。
    OutOfRange,
    /// サロゲートペアかUTF-8の文字の途中を指している。
    SplitCharacter,
    /// 開始が終了より後にある。
    Reversed,
    /// ほかの置き換えの範囲と重なる。
    Overlapping,
    /// CRLFの `\r` と `\n` の間を指している。
    SplitLineBreak,
}

/// 編集の全体を中止する理由。どの理由でも、文書とファイルは変更しない。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MultiFileEditError {
    OutsideProject(PathBuf),
    NotAFile(PathBuf),
    Binary(PathBuf),
    InvalidUtf8(PathBuf),
    ReadOnly(PathBuf),
    /// 別の名前を持つファイル。置き換えると、ほかの名前は古い内容のまま残る。
    HardLinked(PathBuf),
    Unreadable {
        path: PathBuf,
        message: String,
    },
    InvalidRange {
        path: PathBuf,
        error: RangeError,
    },
    NulInNewText(PathBuf),
    /// ファイル末尾の改行の有無が変わる。
    FinalNewline(PathBuf),
    /// 言語サーバーの置き換えが、同じファイルを2回指定している。
    RepeatedDocument(PathBuf),
    /// 言語サーバーへ要求した後に、文書が編集されたか開かれた。
    ChangedSinceRequest(PathBuf),
    /// 言語サーバーが、送った本文より前のバージョンを前提にしている。
    OldServerVersion(PathBuf),
    /// 言語サーバーが知らない未保存の変更がある。
    UnsavedChanges(PathBuf),
    /// 言語サーバーが持つ本文が、開いている文書の本文より古い。
    OutdatedServerText(PathBuf),
    /// 計画を作った後に、文書が編集された。
    DocumentChanged(PathBuf),
    /// 計画を作った後に、ファイルが開かれたか閉じられた。
    OpenStateChanged(PathBuf),
    /// 保存中か、保存を予約している。
    Saving(PathBuf),
    /// 計画を作った後に、ディスクのファイルが変更されたか削除された。
    ExternalChange(PathBuf),
    /// IMEの変換中の文字列がある。
    Composing(PathBuf),
    FileOperationInProgress,
    /// 適用する前に、フォルダを切り替えた。
    ProjectChanged,
    /// 置き換えを返した言語サーバーが、要求元の文書の担当ではなくなった。
    ServerChanged(PathBuf),
    TooManyFiles,
    TooManyEdits,
    /// ファイルか置き換え後の内容が大きすぎる。
    FileTooLarge(PathBuf),
    /// 全対象を合計した大きさが上限を超える。
    PlanTooLarge,
    TempFile {
        path: PathBuf,
        message: String,
    },
}

impl MultiFileEditError {
    pub fn path(&self) -> Option<&Path> {
        match self {
            Self::OutsideProject(path)
            | Self::NotAFile(path)
            | Self::Binary(path)
            | Self::InvalidUtf8(path)
            | Self::ReadOnly(path)
            | Self::HardLinked(path)
            | Self::Unreadable { path, .. }
            | Self::InvalidRange { path, .. }
            | Self::NulInNewText(path)
            | Self::FinalNewline(path)
            | Self::RepeatedDocument(path)
            | Self::ChangedSinceRequest(path)
            | Self::OldServerVersion(path)
            | Self::UnsavedChanges(path)
            | Self::OutdatedServerText(path)
            | Self::DocumentChanged(path)
            | Self::OpenStateChanged(path)
            | Self::Saving(path)
            | Self::ExternalChange(path)
            | Self::Composing(path)
            | Self::ServerChanged(path)
            | Self::FileTooLarge(path)
            | Self::TempFile { path, .. } => Some(path),
            Self::FileOperationInProgress
            | Self::ProjectChanged
            | Self::TooManyFiles
            | Self::TooManyEdits
            | Self::PlanTooLarge => None,
        }
    }

    /// パスを含まない理由の文。
    pub fn reason(&self) -> String {
        match self {
            Self::OutsideProject(_) => "outside the project".to_string(),
            Self::NotAFile(_) => "not a regular file".to_string(),
            Self::Binary(_) => FileIoError::BinaryFile.to_string(),
            Self::InvalidUtf8(_) => FileIoError::InvalidUtf8.to_string(),
            Self::ReadOnly(_) => "file is read-only or not writable".to_string(),
            Self::HardLinked(_) => "file has other hard links".to_string(),
            Self::Unreadable { message, .. } => format!("cannot read: {message}"),
            Self::InvalidRange { error, .. } => match error {
                RangeError::OutOfRange => "edit range is out of bounds",
                RangeError::SplitCharacter => "edit range splits a character",
                RangeError::Reversed => "edit range is reversed",
                RangeError::Overlapping => "edit ranges overlap",
                RangeError::SplitLineBreak => "edit range splits a line break",
            }
            .to_string(),
            Self::NulInNewText(_) => "replacement contains a NUL byte".to_string(),
            Self::FinalNewline(_) => "edit would change the final newline".to_string(),
            Self::RepeatedDocument(_) => "it lists the same document twice".to_string(),
            Self::ChangedSinceRequest(_) => "buffer changed".to_string(),
            Self::OldServerVersion(_) => "the server edited an old version".to_string(),
            Self::UnsavedChanges(_) => {
                "unsaved changes are unknown to the language server".to_string()
            }
            Self::OutdatedServerText(_) => {
                "the language server does not have the current content".to_string()
            }
            Self::DocumentChanged(_) => "buffer changed after the edit was planned".to_string(),
            Self::OpenStateChanged(_) => {
                "file was opened or closed after the edit was planned".to_string()
            }
            Self::Saving(_) => "save in progress".to_string(),
            Self::ExternalChange(_) => "file changed on disk".to_string(),
            Self::Composing(_) => "composing text".to_string(),
            Self::FileOperationInProgress => "file operation in progress".to_string(),
            Self::ProjectChanged => "the folder was switched".to_string(),
            Self::ServerChanged(_) => "the language server of this file changed".to_string(),
            Self::TooManyFiles => "too many files".to_string(),
            Self::TooManyEdits => "too many edits".to_string(),
            Self::FileTooLarge(_) => "file is too large".to_string(),
            Self::PlanTooLarge => "the files are too large in total".to_string(),
            Self::TempFile { message, .. } => format!("cannot write a temporary file: {message}"),
        }
    }
}

impl fmt::Display for MultiFileEditError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.path() {
            Some(path) => write!(f, "{}: {}", path.display(), self.reason()),
            None => f.write_str(&self.reason()),
        }
    }
}

impl std::error::Error for MultiFileEditError {}

/// 適用前に確認する対象のファイル。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewFile {
    /// リンクを解決した絶対パス。
    pub path: PathBuf,
    /// 内容を変える置き換えの数。
    pub changes: usize,
    /// 開いている文書。`false` のファイルは直接保存するため、`u` で戻せない。
    pub open: bool,
}

/// 適用前の確認に表示する内容。内容が変わらないファイルは含まない。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MultiFileEditPreview {
    pub files: Vec<PreviewFile>,
}

impl MultiFileEditPreview {
    pub fn change_count(&self) -> usize {
        self.files.iter().map(|file| file.changes).sum()
    }

    /// 開いていないため、適用すると直接保存されるファイル。
    pub fn unopened_files(&self) -> impl Iterator<Item = &Path> {
        self.paths(false)
    }

    pub fn open_files(&self) -> impl Iterator<Item = &Path> {
        self.paths(true)
    }

    fn paths(&self, open: bool) -> impl Iterator<Item = &Path> {
        self.files
            .iter()
            .filter(move |file| file.open == open)
            .map(|file| file.path.as_path())
    }

    /// 開いていないファイルがある場合の、元に戻せないことの注意。
    pub fn warning(&self) -> Option<String> {
        let count = self.unopened_files().count();
        let files = if count == 1 { "file" } else { "files" };
        (count > 0).then(|| {
            format!("{count} unopened {files} will be saved directly and cannot be undone with u")
        })
    }
}

/// 置き換えに失敗したファイル。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailedFile {
    pub path: PathBuf,
    pub message: String,
}

/// 適用の結果。置き換えの途中で失敗しても、完了した分は元に戻さない。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MultiFileEditReport {
    /// 編集して未保存のままの、開いている文書のファイル。
    pub edited: Vec<PathBuf>,
    /// 保存した、開いていないファイル。
    pub saved: Vec<PathBuf>,
    pub failed: Option<FailedFile>,
    /// 失敗したため保存しなかった、開いていないファイル。
    pub not_saved: Vec<PathBuf>,
    /// 削除できずに残った一時ファイル。
    pub leftover: Vec<FailedFile>,
}

/// 編集の要求の結末。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MultiFileEditOutcome {
    /// 何も変更せずに中止した。
    Canceled(MultiFileEditError),
    Applied(MultiFileEditReport),
}

/// 計画を作る時点で開いている、ファイルのある文書。
#[derive(Debug, Clone)]
pub(crate) struct OpenDocument {
    pub(crate) id: DocumentId,
    pub(crate) revision: DocumentRevision,
    pub(crate) file: FileMeta,
    pub(crate) snapshot: TextSnapshot,
}

/// [`MultiFileEditPlan`] を作るための入力。
#[derive(Debug)]
pub struct PlanRequest {
    pub(crate) root: PathBuf,
    pub(crate) files: Vec<PlanInput>,
    pub(crate) open: Vec<OpenDocument>,
    /// 言語サーバーが返した置き換えの場合の前提（ADR-0056）。行末を超える列は行末にそろえる。
    pub(crate) server: Option<ServerEdit>,
}

#[derive(Debug)]
pub(crate) struct PlanInput {
    /// 呼び出し側が指定した表記。`./a.txt` と `a.txt` は別の表記になる。
    pub(crate) spelling: OsString,
    /// 作業ディレクトリから解決したパス。
    pub(crate) path: PathBuf,
    pub(crate) edits: SourceEdits,
}

/// 呼び出し側が置き換えを計算したときの内容。計画の対象が同じ内容であることを確かめるために使う。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EditSource {
    Document {
        id: DocumentId,
        revision: DocumentRevision,
    },
    /// ディスクのファイルの内容。
    Disk {
        byte_len: u64,
        content_hash: [u64; 2],
    },
}

/// 検証を終えた編集の計画。開いている文書は `DocumentId` と `DocumentRevision`、開いていない
/// ファイルは読み込んだ内容のハッシュとメタデータで固定する。
#[derive(Debug)]
pub struct MultiFileEditPlan {
    /// リンクを解決したプロジェクトルート。
    pub(crate) root: PathBuf,
    pub(crate) files: Vec<PlannedFile>,
}

#[derive(Debug)]
pub(crate) struct PlannedFile {
    /// リンクを解決した絶対パス。
    pub(crate) path: PathBuf,
    changes: usize,
    pub(crate) target: PlannedTarget,
}

#[derive(Debug)]
pub(crate) enum PlannedTarget {
    Open {
        document: DocumentId,
        revision: DocumentRevision,
        file: Box<FileMeta>,
        /// バッファの位置で表した、開始順の置き換え。
        edits: Vec<TextEdit>,
    },
    Unopened {
        fingerprint: FileFingerprint,
        stamp: FileStamp,
        content: String,
    },
}

impl MultiFileEditPlan {
    pub fn preview(&self) -> MultiFileEditPreview {
        MultiFileEditPreview {
            files: self
                .files
                .iter()
                .map(|file| PreviewFile {
                    path: file.path.clone(),
                    changes: file.changes,
                    open: matches!(file.target, PlannedTarget::Open { .. }),
                })
                .collect(),
        }
    }

    /// 計画の対象が `sources`（リンクを解決したパスと、置き換えを計算した内容）と過不足なく
    /// 一致するか。
    pub(crate) fn matches_sources(&self, sources: &HashMap<PathBuf, EditSource>) -> bool {
        self.files.len() == sources.len()
            && self.files.iter().all(|file| {
                sources
                    .get(&file.path)
                    .is_some_and(|source| match (&file.target, *source) {
                        (
                            PlannedTarget::Open {
                                document, revision, ..
                            },
                            EditSource::Document {
                                id,
                                revision: scanned,
                            },
                        ) => *document == id && *revision == scanned,
                        (
                            PlannedTarget::Unopened { fingerprint, .. },
                            EditSource::Disk {
                                byte_len,
                                content_hash,
                            },
                        ) => {
                            fingerprint.byte_len == byte_len
                                && fingerprint.content_hash == content_hash
                        }
                        _ => false,
                    })
            })
    }

    /// `request` のすべてのファイルを検証して計画を作る。開いていないファイルは読み込む。
    /// 1つ目の戻り値は、リンクを解決したルート。
    pub(crate) fn build(request: PlanRequest) -> (PathBuf, Result<Self, MultiFileEditError>) {
        let root = normalize_path(&request.root);
        let server = request.server.as_ref();
        let plan = Self::plan_files(&root, request.files, &request.open, server).map(|files| {
            MultiFileEditPlan {
                root: root.clone(),
                files,
            }
        });
        (root, plan)
    }

    fn plan_files(
        root: &Path,
        inputs: Vec<PlanInput>,
        open_documents: &[OpenDocument],
        server: Option<&ServerEdit>,
    ) -> Result<Vec<PlannedFile>, MultiFileEditError> {
        if inputs.len() > MULTI_FILE_EDIT_FILE_LIMIT {
            return Err(MultiFileEditError::TooManyFiles);
        }
        let edits: usize = inputs.iter().map(|input| input.edits.len()).sum();
        if edits > MULTI_FILE_EDIT_COUNT_LIMIT {
            return Err(MultiFileEditError::TooManyEdits);
        }

        let mut open = HashMap::new();
        for document in open_documents {
            let path = normalize_path(&document.file.path);
            open.insert(FileIdentity::of(&path), document);
            open.insert(
                FileIdentity::Path(document.file.canonical_path.clone()),
                document,
            );
        }

        // 同じファイルを指すパスは、最初に現れた順の1件にまとめる。
        let mut groups: Vec<(PathBuf, Vec<PlanInput>)> = Vec::new();
        let mut indices = HashMap::new();
        #[cfg(unix)]
        let mut files_by_id = HashMap::new();
        for input in inputs {
            let path = normalize_path(&input.path);
            if !path.starts_with(root) {
                return Err(MultiFileEditError::OutsideProject(path));
            }
            if let Some(server) = server {
                server.check_resolution(&input.path, &path)?;
            }
            let index = *indices.entry(path.clone()).or_insert_with(|| {
                groups.push((path.clone(), Vec::new()));
                groups.len() - 1
            });
            // 解決した表記が違うのに同じファイルの場合は、別の名前を持っている。
            #[cfg(unix)]
            if let Ok(metadata) = fs::metadata(&path)
                && *files_by_id.entry(FileId::of(&metadata)).or_insert(index) != index
            {
                return Err(MultiFileEditError::HardLinked(path));
            }
            groups[index].1.push(input);
        }

        let mut files = Vec::with_capacity(groups.len());
        let mut total = 0;
        for (path, inputs) in groups {
            // サーバーの2件の置き換えは、両方が適用前の本文を指すとは限らないため、まとめない。
            if server.is_some() && inputs.len() > 1 {
                return Err(MultiFileEditError::RepeatedDocument(path));
            }
            let document = open
                .get(&FileIdentity::of(&path))
                .or_else(|| open.get(&FileIdentity::Path(path.clone())))
                .copied();
            let planned = match document {
                Some(document) => {
                    if let Some(server) = server {
                        for input in &inputs {
                            server.check_open(document.id, &input.path, &path)?;
                        }
                    }
                    plan_open(root, path, document, inputs, server.is_some(), &mut total)?
                }
                None => plan_unopened(path, inputs, server, &mut total)?,
            };
            files.extend(planned);
        }
        Ok(files)
    }

    /// すべての対象が、ディスク上で計画の時点のままであることを確かめる。
    pub(crate) fn verify(&self) -> Result<(), MultiFileEditError> {
        for file in &self.files {
            match &file.target {
                PlannedTarget::Open { file: meta, .. } => {
                    ensure_same_location(&self.root, &meta.path, &file.path)?;
                    ensure_open_file_unchanged(&file.path, meta)?;
                }
                PlannedTarget::Unopened {
                    fingerprint, stamp, ..
                } => ensure_unchanged(&self.root, &file.path, stamp, fingerprint)?,
            }
        }
        Ok(())
    }

    /// [`Self::verify`] に加えて、開いていないファイルとして計画した対象を `open` の文書が
    /// 別の表記で開いていないことと、`requester` のファイルが変わっていないことを確かめる。
    /// `open` は、開いている文書の解決した表記。
    pub(crate) fn verify_with_open(
        &self,
        open: &[PathBuf],
        requester: Option<&FileMeta>,
    ) -> Result<(), MultiFileEditError> {
        self.verify()?;
        ensure_requester_unchanged(requester)?;
        let open: HashSet<FileIdentity> = open.iter().map(|path| FileIdentity::of(path)).collect();
        for file in &self.files {
            if matches!(file.target, PlannedTarget::Unopened { .. })
                && open.contains(&FileIdentity::of(&file.path))
            {
                return Err(MultiFileEditError::OpenStateChanged(file.path.clone()));
            }
        }
        Ok(())
    }

    /// [`Self::verify`] と `requester` の確認の後に、開いていないファイルの置き換え後の内容を
    /// 一時ファイルへ書き出す。失敗した場合は書き出した一時ファイルを削除し、削除できなかった
    /// ものを2つ目に返す。
    pub(crate) fn stage(
        &self,
        requester: Option<&FileMeta>,
    ) -> (Result<StagedEdit, MultiFileEditError>, Vec<FailedFile>) {
        if let Err(error) = self
            .verify()
            .and_then(|()| ensure_requester_unchanged(requester))
        {
            return (Err(error), Vec::new());
        }
        let mut staged = StagedEdit {
            root: self.root.clone(),
            files: Vec::new(),
            requester: None,
        };
        for file in &self.files {
            let PlannedTarget::Unopened {
                fingerprint,
                stamp,
                content,
            } = &file.target
            else {
                continue;
            };
            if let Err(err) = staged.write(&file.path, content, fingerprint, stamp) {
                let error = MultiFileEditError::TempFile {
                    path: file.path.clone(),
                    message: err.to_string(),
                };
                return (Err(error), staged.discard());
            }
        }
        (Ok(staged), Vec::new())
    }
}

/// 開いていないファイルの置き換え後の内容を書き出した一時ファイル。
#[derive(Debug)]
pub struct StagedEdit {
    /// リンクを解決したプロジェクトルート。
    root: PathBuf,
    files: Vec<StagedFile>,
    /// 置き換える直前に確かめる、言語サーバーの置き換えの要求元。
    requester: Option<Box<FileMeta>>,
}

#[derive(Debug)]
struct StagedFile {
    target: PathBuf,
    fingerprint: FileFingerprint,
    stamp: FileStamp,
    temp: TempFile,
}

impl StagedEdit {
    pub(crate) fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    fn write(
        &mut self,
        target: &Path,
        content: &str,
        fingerprint: &FileFingerprint,
        stamp: &FileStamp,
    ) -> io::Result<()> {
        let parent = target
            .parent()
            .ok_or_else(|| io::Error::other("no parent directory"))?;
        let (mut file, temp) = TempFile::create(parent)?;
        self.files.push(StagedFile {
            target: target.to_path_buf(),
            fingerprint: fingerprint.clone(),
            stamp: stamp.clone(),
            temp,
        });
        file.write_all(content.as_bytes())?;
        // パスで指定すると、差し替えられた別のファイルの権限を変えることがある。
        file.set_permissions(stamp.permissions.clone())?;
        file.sync_all()?;
        let metadata = file.metadata()?;
        if let Some(staged) = self.files.last_mut() {
            staged.temp.written = Some((FileStamp::of(&metadata), metadata.len()));
        }
        Ok(())
    }

    /// [`Self::commit`] の直前に `requester` のファイルを確かめる。
    pub(crate) fn require(&mut self, requester: Option<Box<FileMeta>>) {
        self.requester = requester;
    }

    /// 順に置き換える。失敗した時点で止め、残りは置き換えない。置き換える直前にも対象を
    /// 確かめ、ほかのプロセスの変更は上書きしない。要求元が変わっている場合は、どれも
    /// 置き換えない。
    pub(crate) fn commit(self) -> MultiFileEditReport {
        let mut report = MultiFileEditReport::default();
        let mut files = self.files.into_iter();
        if let Err(error) = ensure_requester_unchanged(self.requester.as_deref()) {
            report.failed = error.path().map(|path| FailedFile {
                path: path.to_path_buf(),
                message: error.reason(),
            });
        }
        while report.failed.is_none()
            && let Some(mut file) = files.next()
        {
            let result = ensure_unchanged(&self.root, &file.target, &file.stamp, &file.fingerprint)
                .map_err(|err| err.reason())
                .and_then(|()| file.temp.rename_to(&file.target));
            match result {
                Ok(()) => report.saved.push(file.target),
                Err(message) => {
                    report.leftover.extend(file.temp.remove());
                    report.failed = Some(FailedFile {
                        path: file.target,
                        message,
                    });
                    break;
                }
            }
        }
        for mut file in files {
            report.leftover.extend(file.temp.remove());
            report.not_saved.push(file.target);
        }
        report
    }

    /// 一時ファイルを削除し、削除できなかったものを返す。
    pub(crate) fn discard(self) -> Vec<FailedFile> {
        self.files
            .into_iter()
            .filter_map(|mut file| file.temp.remove())
            .collect()
    }
}

/// 置き換え先と同じディレクトリに作った一時ファイル。置き換える前と削除する前に、作成した
/// ファイルのままかを確かめる。
#[derive(Debug)]
struct TempFile {
    /// 置き換えたか、削除を試みた後は `None`。
    path: Option<PathBuf>,
    /// 作成した時点の親ディレクトリ。
    directory: FileId,
    id: FileId,
    /// 書き出しを終えた時点のメタデータと大きさ。書き出しに失敗した場合は `None`。
    written: Option<(FileStamp, u64)>,
}

impl TempFile {
    fn create(parent: &Path) -> io::Result<(File, Self)> {
        let directory = FileId::of(&fs::symlink_metadata(parent)?);
        // 元のファイルより広い権限で内容が読まれないように、所有者だけの権限で作る。
        let (file, path) = create_temp_file(true, || unique_temp_path(parent))?;
        let metadata = file.metadata().inspect_err(|_| {
            let _ = fs::remove_file(&path);
        })?;
        let temp = Self {
            path: Some(path),
            directory,
            id: FileId::of(&metadata),
            written: None,
        };
        Ok((file, temp))
    }

    /// 作成したファイルのままであれば、そのパス。親ディレクトリが移されたか、ファイルが別の
    /// ファイルやリンクに差し替えられたか、書き出した後に変更された場合は理由を返す。
    fn checked_path(&self) -> Result<&Path, String> {
        let path = self
            .path
            .as_deref()
            .ok_or("temporary file is already gone")?;
        let parent = path.parent().ok_or("no parent directory")?;
        let directory = fs::symlink_metadata(parent).map_err(|err| err.to_string())?;
        if normalize_path(parent) != parent || FileId::of(&directory) != self.directory {
            return Err("directory of the temporary file was moved or replaced".to_string());
        }
        let metadata = fs::symlink_metadata(path).map_err(|err| err.to_string())?;
        let unchanged = metadata.is_file()
            && FileId::of(&metadata) == self.id
            && self.written.as_ref().is_none_or(|(stamp, length)| {
                FileStamp::of(&metadata) == *stamp && metadata.len() == *length
            });
        if unchanged {
            Ok(path)
        } else {
            Err("temporary file was replaced or changed".to_string())
        }
    }

    fn rename_to(&mut self, target: &Path) -> Result<(), String> {
        fs::rename(self.checked_path()?, target).map_err(|err| FileIoError::Io(err).to_string())?;
        self.path = None;
        Ok(())
    }

    /// 作成したファイルのままの場合だけ削除する。削除できなかった場合は、残った可能性のある
    /// 一時ファイルと理由を返す。
    fn remove(&mut self) -> Option<FailedFile> {
        let result = self
            .checked_path()
            .and_then(|path| fs::remove_file(path).map_err(|err| err.to_string()));
        let path = self.path.take()?;
        result.err().map(|message| FailedFile { path, message })
    }
}

impl Drop for TempFile {
    /// 通常は置き換えるか [`StagedEdit::discard`] で削除する。ここで削除するのは、結果を
    /// 反映せずにアプリを終了する場合である。
    fn drop(&mut self) {
        let _ = self.remove();
    }
}

/// デバイスとinode。Unix以外では区別できないため、どのファイルも同じ値になる。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct FileId(u64, u64);

impl FileId {
    fn of(metadata: &fs::Metadata) -> Self {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Self(metadata.dev(), metadata.ino())
        }
        #[cfg(not(unix))]
        {
            let _ = metadata;
            Self(0, 0)
        }
    }
}

/// 同じ内容の別のファイルへの差し替えや、権限の変更を検知するためのメタデータ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FileStamp {
    modified: Option<SystemTime>,
    permissions: fs::Permissions,
    id: FileId,
    /// 所有者とグループ。
    #[cfg(unix)]
    owner: (u32, u32),
}

impl FileStamp {
    fn of(metadata: &fs::Metadata) -> Self {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Self {
            modified: metadata.modified().ok(),
            permissions: metadata.permissions(),
            id: FileId::of(metadata),
            #[cfg(unix)]
            owner: (metadata.uid(), metadata.gid()),
        }
    }
}

/// 指定されたパスが開いている文書のファイルかを判定するキー。解決した表記が違っても、開いて
/// いるファイルを開いていないファイルとして書き換えないようにする。
#[derive(Debug, PartialEq, Eq, Hash)]
enum FileIdentity {
    #[cfg(unix)]
    Inode(FileId),
    Path(PathBuf),
}

impl FileIdentity {
    /// `path` はリンクを解決した表記。
    fn of(path: &Path) -> Self {
        #[cfg(unix)]
        if let Ok(metadata) = fs::metadata(path) {
            return Self::Inode(FileId::of(&metadata));
        }
        Self::Path(path.to_path_buf())
    }
}

fn unreadable(path: &Path, err: &io::Error) -> MultiFileEditError {
    MultiFileEditError::Unreadable {
        path: path.to_path_buf(),
        message: err.to_string(),
    }
}

/// 置き換えられるファイル（ほかの名前を持たない、書き込める通常のファイル）であることを
/// 確かめる。内容は変更しない。
fn ensure_replaceable(path: &Path, metadata: &fs::Metadata) -> Result<(), MultiFileEditError> {
    if !metadata.is_file() {
        return Err(MultiFileEditError::NotAFile(path.to_path_buf()));
    }
    #[cfg(unix)]
    if std::os::unix::fs::MetadataExt::nlink(metadata) > 1 {
        return Err(MultiFileEditError::HardLinked(path.to_path_buf()));
    }
    // アトミックな置き換えはディレクトリの権限だけで成功するため、ファイルの権限を確かめる。
    let writable =
        !metadata.permissions().readonly() && OpenOptions::new().write(true).open(path).is_ok();
    if writable {
        Ok(())
    } else {
        Err(MultiFileEditError::ReadOnly(path.to_path_buf()))
    }
}

/// まだ保存していない新しいファイルの文書は、ファイルがなくてもよい。
fn ensure_replaceable_if_exists(path: &Path) -> Result<(), MultiFileEditError> {
    match fs::metadata(path) {
        Ok(metadata) => ensure_replaceable(path, &metadata),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        Err(err) => Err(unreadable(path, &err)),
    }
}

/// 開いている文書のファイルが、読み込んだか保存した内容のままであることを確かめる。外部の
/// プロセスが大きなファイルに置き換えても読み込まないように、大きさを先に確かめる。
fn ensure_open_file_unchanged(path: &Path, file: &FileMeta) -> Result<(), MultiFileEditError> {
    let changed = || MultiFileEditError::ExternalChange(path.to_path_buf());
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == ErrorKind::NotFound && !file.existed_on_disk => return Ok(()),
        Err(err) if err.kind() == ErrorKind::NotFound => return Err(changed()),
        Err(err) => return Err(unreadable(path, &err)),
    };
    ensure_replaceable(path, &metadata)?;
    if metadata.len() > MULTI_FILE_EDIT_FILE_SIZE_LIMIT as u64 {
        return Err(MultiFileEditError::FileTooLarge(path.to_path_buf()));
    }
    if !file.existed_on_disk {
        // 後から作られたファイルは、空であれば失う内容がない。
        return if metadata.len() == 0 {
            Ok(())
        } else {
            Err(changed())
        };
    }
    if metadata.len() != file.fingerprint.byte_len {
        return Err(changed());
    }
    let bytes = read_limited(path, metadata.len())?;
    if FileFingerprint::from_bytes(&bytes, None).content_hash == file.fingerprint.content_hash {
        Ok(())
    } else {
        Err(changed())
    }
}

/// 要求元のファイルが、文書が最後に読み込んだか保存した内容のままであることを確かめる。判定の
/// 基準は外部変更の確認（ADR-0007）と同じで、本文の未保存の編集は問わない。言語サーバーの
/// 置き換えは、対象に含まない要求元の内容からも決まる。
fn ensure_requester_unchanged(requester: Option<&FileMeta>) -> Result<(), MultiFileEditError> {
    let Some(file) = requester else {
        return Ok(());
    };
    let path = &file.canonical_path;
    let changed = || MultiFileEditError::ExternalChange(path.clone());
    if normalize_path(&file.path) != *path {
        return Err(changed());
    }
    // 大きなファイルに置き換わっていても読み込まないように、大きさを先に確かめる。
    if fs::metadata(path).is_ok_and(|metadata| metadata.len() != file.fingerprint.byte_len) {
        return Err(changed());
    }
    match check_external_change(path, &file.fingerprint) {
        Ok(ExternalChange::Unchanged | ExternalChange::MetadataOnly(_)) => Ok(()),
        // まだ保存していない新しいファイルは、ないままでよい。
        Ok(ExternalChange::Missing) if !file.existed_on_disk => Ok(()),
        Ok(ExternalChange::Missing | ExternalChange::ContentChanged(_)) => Err(changed()),
        Err(err) => Err(MultiFileEditError::Unreadable {
            path: path.clone(),
            message: err.to_string(),
        }),
    }
}

/// 親ディレクトリを含めてリンクを解決し直し、`spelled` が計画の時点と同じ、ルートの中の場所を
/// 指すことを確かめる。
fn ensure_same_location(
    root: &Path,
    spelled: &Path,
    planned: &Path,
) -> Result<(), MultiFileEditError> {
    let current = normalize_path(spelled);
    if !current.starts_with(root) {
        Err(MultiFileEditError::OutsideProject(current))
    } else if current != planned {
        Err(MultiFileEditError::ExternalChange(planned.to_path_buf()))
    } else {
        Ok(())
    }
}

/// 読み込んでからファイルが差し替えられても変更されてもいないことを確かめる。
fn ensure_unchanged(
    root: &Path,
    path: &Path,
    stamp: &FileStamp,
    expected: &FileFingerprint,
) -> Result<(), MultiFileEditError> {
    ensure_same_location(root, path, path)?;
    let changed = || MultiFileEditError::ExternalChange(path.to_path_buf());
    // 読み込んだ後にリンクへ置き換えられると、置き換えがリンクそのものを上書きする。
    let metadata = fs::symlink_metadata(path).map_err(|_| changed())?;
    if !metadata.is_file() {
        return Err(changed());
    }
    ensure_replaceable(path, &metadata)?;
    if FileStamp::of(&metadata) != *stamp || metadata.len() != expected.byte_len {
        return Err(changed());
    }
    let bytes = read_limited(path, metadata.len())?;
    let current = FileFingerprint::from_bytes(&bytes, None);
    if current.byte_len == expected.byte_len && current.content_hash == expected.content_hash {
        Ok(())
    } else {
        Err(changed())
    }
}

/// 上限を超えて読み込まないように、`path` を読み込む。`length` は取得済みの大きさで、上限を
/// 超えていれば開かない。
fn read_limited(path: &Path, length: u64) -> Result<Vec<u8>, MultiFileEditError> {
    let limit = MULTI_FILE_EDIT_FILE_SIZE_LIMIT;
    if length > limit as u64 {
        return Err(MultiFileEditError::FileTooLarge(path.to_path_buf()));
    }
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|file| file.take(limit as u64 + 1).read_to_end(&mut bytes))
        .map_err(|err| unreadable(path, &err))?;
    if bytes.len() > limit {
        return Err(MultiFileEditError::FileTooLarge(path.to_path_buf()));
    }
    Ok(bytes)
}

fn plan_unopened(
    path: PathBuf,
    inputs: Vec<PlanInput>,
    server: Option<&ServerEdit>,
    total: &mut usize,
) -> Result<Option<PlannedFile>, MultiFileEditError> {
    let metadata = fs::symlink_metadata(&path).map_err(|err| unreadable(&path, &err))?;
    ensure_replaceable(&path, &metadata)?;
    let stamp = FileStamp::of(&metadata);
    let bytes = read_limited(&path, metadata.len())?;
    if bytes.contains(&0) {
        return Err(MultiFileEditError::Binary(path));
    }
    let fingerprint = FileFingerprint::from_bytes(&bytes, stamp.modified);
    if let Some(server) = server {
        for input in &inputs {
            server.check_unopened(&input.path, &path, &stamp, &fingerprint)?;
        }
    }
    let Ok(text) = String::from_utf8(bytes) else {
        return Err(MultiFileEditError::InvalidUtf8(path));
    };

    let (format, _) = FileFormat::detect(&text);
    let edits = resolve_edits(&path, &text, format.line_ending, inputs, server.is_some())?;
    let content = edited_content(&path, &text, &edits, total)?;
    if content == text {
        return Ok(None);
    }
    ensure_final_newline(&path, &text, &content, format)?;
    Ok(Some(PlannedFile {
        changes: count_changes(&text, &edits),
        path,
        target: PlannedTarget::Unopened {
            fingerprint,
            stamp,
            content,
        },
    }))
}

/// `specified` は、指定されたパスのリンクを解決した表記。
fn plan_open(
    root: &Path,
    specified: PathBuf,
    document: &OpenDocument,
    inputs: Vec<PlanInput>,
    clamp_columns: bool,
    total: &mut usize,
) -> Result<Option<PlannedFile>, MultiFileEditError> {
    let path = document.file.canonical_path.clone();
    // 開いた後にリンク先が変わった文書や、ルートの外の実体を持つ文書は対象にしない。
    ensure_same_location(root, &document.file.path, &path)?;
    // 文書と違う解決済みの表記が同じファイルを指す場合は、別の名前を持っている。
    if specified != path {
        return Err(MultiFileEditError::HardLinked(specified));
    }
    ensure_replaceable_if_exists(&path)?;
    let snapshot = &document.snapshot;
    if snapshot.byte_len().0 > MULTI_FILE_EDIT_FILE_SIZE_LIMIT {
        return Err(MultiFileEditError::FileTooLarge(path));
    }
    let mut text = snapshot.slice_to_string(ByteOffset::ZERO..snapshot.byte_len());
    let body_len = text.len();
    let format = document.file.format;
    text.push_str(format.final_line_break(snapshot.is_empty()));

    let edits = resolve_edits(&path, &text, format.line_ending, inputs, clamp_columns)?;
    let content = edited_content(&path, &text, &edits, total)?;
    if content == text {
        return Ok(None);
    }
    ensure_final_newline(&path, &text, &content, format)?;
    let Some(body) = buffer_text(&content, format) else {
        return Err(MultiFileEditError::FinalNewline(path));
    };
    let changes = count_changes(&text, &edits);
    Ok(Some(PlannedFile {
        changes,
        target: PlannedTarget::Open {
            document: document.id,
            revision: document.revision,
            file: Box::new(document.file.clone()),
            edits: buffer_edits(&text[..body_len], edits, body),
        },
        path,
    }))
}

/// `edits` を適用した内容。大きさの上限を超える場合は、内容を作らずに中止する。
fn edited_content(
    path: &Path,
    text: &str,
    edits: &[TextEdit],
    total: &mut usize,
) -> Result<String, MultiFileEditError> {
    let removed: usize = edits
        .iter()
        .map(|edit| edit.range.end.0 - edit.range.start.0)
        .sum();
    let added: usize = edits.iter().map(|edit| edit.new_text.len()).sum();
    let length = text.len() - removed + added;
    if length > MULTI_FILE_EDIT_FILE_SIZE_LIMIT {
        return Err(MultiFileEditError::FileTooLarge(path.to_path_buf()));
    }
    *total += text.len() + length;
    if *total > MULTI_FILE_EDIT_TOTAL_SIZE_LIMIT {
        return Err(MultiFileEditError::PlanTooLarge);
    }
    Ok(apply(text, edits))
}

/// 入力を、検証を終えた開始順のバイト位置の置き換えにする。改行はファイルの改行コードに
/// そろえる。`clamp_columns` の場合は、行末を超えるUTF-16の列を行末にそろえる。
fn resolve_edits(
    path: &Path,
    text: &str,
    line_ending: LineEnding,
    inputs: Vec<PlanInput>,
    clamp_columns: bool,
) -> Result<Vec<TextEdit>, MultiFileEditError> {
    let invalid = |error| MultiFileEditError::InvalidRange {
        path: path.to_path_buf(),
        error,
    };
    let mut lines = None;
    // (表記の番号, 置き換え)。指定した順に並べる。
    let mut specified: Vec<(usize, TextEdit)> = Vec::new();
    let mut spellings = HashMap::new();
    for input in inputs {
        let ranges: Vec<(Result<Range<usize>, RangeError>, String)> = match input.edits {
            SourceEdits::Utf16(edits) => {
                let lines = lines.get_or_insert_with(|| Lines::new(text));
                edits
                    .into_iter()
                    .map(|edit| (lines.range(edit.range, clamp_columns), edit.new_text))
                    .collect()
            }
            SourceEdits::Bytes(edits) => edits
                .into_iter()
                .map(|edit| {
                    let range = byte_offset(text, edit.range.start)
                        .and_then(|start| Ok(start..byte_offset(text, edit.range.end)?));
                    (range, edit.new_text)
                })
                .collect(),
        };
        let next = spellings.len();
        let spelling = *spellings.entry(input.spelling).or_insert(next);
        for (range, new_text) in ranges {
            let range = range.map_err(invalid)?;
            if range.start > range.end {
                return Err(invalid(RangeError::Reversed));
            }
            if new_text.contains('\0') {
                return Err(MultiFileEditError::NulInNewText(path.to_path_buf()));
            }
            let edit = TextEdit::new(
                ByteOffset(range.start)..ByteOffset(range.end),
                with_line_breaks(&new_text, line_ending.as_str()),
            );
            specified.push((spelling, edit));
        }
    }

    let mut edits = merge_spellings(&specified);
    // 安定ソートのため、同じ位置への置き換えは指定した順に並ぶ。
    edits.sort_by_key(|edit| edit.range.start);
    if edits
        .windows(2)
        .any(|pair| pair[1].range.start < pair[0].range.end)
    {
        return Err(invalid(RangeError::Overlapping));
    }
    Ok(edits)
}

/// 別の表記の間で一致する置き換えを1回にする。表記ごとに数えて同じ回数目の一致する置き換えを、
/// 同じ置き換えとみなす。同じ位置の置き換えは、各表記の中の順序を保ちながら、全体で先に指定した
/// ものから並べる。表記の間で順序が食い違う場合は、すべての置き換えを全体の指定順にする。
fn merge_spellings(specified: &[(usize, TextEdit)]) -> Vec<TextEdit> {
    let mut occurrences = HashMap::new();
    let mut indices = HashMap::new();
    let mut previous = HashMap::new();
    // 最初に指定した順の置き換え。`followers` はそれより後に並べる置き換え、`waiting` は先に
    // 並べる置き換えの残りの数。
    let mut merged: Vec<&TextEdit> = Vec::new();
    let mut followers: Vec<Vec<usize>> = Vec::new();
    let mut waiting: Vec<usize> = Vec::new();
    for (spelling, edit) in specified {
        let key = (edit.range.start.0, edit.range.end.0, edit.new_text.as_str());
        let occurrence = occurrences.entry((*spelling, key)).or_insert(0);
        *occurrence += 1;
        let index = *indices.entry((key, *occurrence)).or_insert_with(|| {
            merged.push(edit);
            followers.push(Vec::new());
            waiting.push(0);
            merged.len() - 1
        });
        if let Some(before) = previous.insert((*spelling, edit.range.start.0), index) {
            followers[before].push(index);
            waiting[index] += 1;
        }
    }

    let mut ready: BTreeSet<usize> = (0..merged.len())
        .filter(|&index| waiting[index] == 0)
        .collect();
    let mut result = Vec::with_capacity(merged.len());
    while let Some(next) = ready.pop_first() {
        for &follower in &followers[next] {
            waiting[follower] -= 1;
            if waiting[follower] == 0 {
                ready.insert(follower);
            }
        }
        result.push(merged[next].clone());
    }
    // 順序が食い違うと、順序の条件が循環する置き換えが残る。
    if result.len() < merged.len() {
        return merged.into_iter().cloned().collect();
    }
    result
}

/// LSPの位置をバイト位置にする変換表。
struct Lines<'a> {
    text: &'a str,
    starts: Vec<usize>,
}

impl<'a> Lines<'a> {
    fn new(text: &'a str) -> Self {
        let breaks = text.match_indices('\n').map(|(at, _)| at + 1);
        Self {
            text,
            starts: std::iter::once(0).chain(breaks).collect(),
        }
    }

    /// `clamp_columns` の場合は、行末を超える列を行末にそろえる（LSP 3.17の `Position`）。
    fn range(
        &self,
        range: Range<Utf16Position>,
        clamp_columns: bool,
    ) -> Result<Range<usize>, RangeError> {
        let offsets =
            self.offset(range.start, clamp_columns)?..self.offset(range.end, clamp_columns)?;
        // 行末にそろえると逆向きの範囲が空の範囲になることがあるため、受け取った位置で比べる。
        if (range.start.line, range.start.character) > (range.end.line, range.end.character) {
            return Err(RangeError::Reversed);
        }
        Ok(offsets)
    }

    fn offset(&self, position: Utf16Position, clamp_column: bool) -> Result<usize, RangeError> {
        let start = *self
            .starts
            .get(position.line)
            .ok_or(RangeError::OutOfRange)?;
        let line = match self.starts.get(position.line + 1) {
            Some(&next) => {
                let line = &self.text[start..next - 1];
                line.strip_suffix('\r').unwrap_or(line)
            }
            None => &self.text[start..],
        };
        let mut chars = line.chars();
        let (mut column, mut offset) = (0, start);
        while column < position.character {
            let Some(ch) = chars.next() else {
                return if clamp_column {
                    Ok(offset)
                } else {
                    Err(RangeError::OutOfRange)
                };
            };
            column += ch.len_utf16();
            offset += ch.len_utf8();
        }
        if column == position.character {
            Ok(offset)
        } else {
            Err(RangeError::SplitCharacter)
        }
    }
}

fn byte_offset(text: &str, offset: ByteOffset) -> Result<usize, RangeError> {
    if offset.0 > text.len() {
        Err(RangeError::OutOfRange)
    } else if !text.is_char_boundary(offset.0) {
        Err(RangeError::SplitCharacter)
    } else if text[..offset.0].ends_with('\r') && text[offset.0..].starts_with('\n') {
        Err(RangeError::SplitLineBreak)
    } else {
        Ok(offset.0)
    }
}

/// 開始順に並ぶ重ならない `edits` を適用した内容。
fn apply(text: &str, edits: &[TextEdit]) -> String {
    let mut result = String::with_capacity(text.len());
    let mut at = 0;
    for edit in edits {
        result.push_str(&text[at..edit.range.start.0]);
        result.push_str(&edit.new_text);
        at = edit.range.end.0;
    }
    result.push_str(&text[at..]);
    result
}

fn count_changes(text: &str, edits: &[TextEdit]) -> usize {
    edits
        .iter()
        .filter(|edit| text[edit.range.start.0..edit.range.end.0] != edit.new_text)
        .count()
}

/// 末尾の改行の有無を変える編集と、`format` の文書の本文では表せない内容を拒否する。開いて
/// いるかどうかで保存結果が変わらないように、どちらのファイルにも同じ条件を使う。空になる
/// 場合と、空の内容への挿入は、末尾の改行の有無が変わってもよい。
fn ensure_final_newline(
    path: &Path,
    old: &str,
    new: &str,
    format: FileFormat,
) -> Result<(), MultiFileEditError> {
    let kept = old.is_empty() || new.is_empty() || old.ends_with('\n') == new.ends_with('\n');
    let representable = match format.final_newline {
        FinalNewline::Never => true,
        FinalNewline::Always => new.ends_with('\n'),
        // 改行だけの内容は、本文が空になって改行を保存できない。
        FinalNewline::IfNotEmpty => {
            new.is_empty() || new.ends_with('\n') && !matches!(new, "\n" | "\r\n")
        }
    };
    if kept && representable {
        Ok(())
    } else {
        Err(MultiFileEditError::FinalNewline(path.to_path_buf()))
    }
}

/// 保存すると `content` になるバッファの内容。末尾の改行はバッファの外にあるため、表せない
/// 場合は `None`。
fn buffer_text(content: &str, format: FileFormat) -> Option<&str> {
    let body = if format.final_line_break(false).is_empty() {
        content
    } else {
        content
            .strip_suffix(format.line_ending.as_str())
            .unwrap_or(content)
    };
    let saved = format!("{body}{}", format.final_line_break(body.is_empty()));
    (saved == content).then_some(body)
}

/// 末尾の改行を含む内容への置き換え `edits` を、`body` を `new_body` にするバッファの置き換えに
/// する。末尾の改行に触れる置き換えがなければ、そのまま使う。
fn buffer_edits(body: &str, mut edits: Vec<TextEdit>, new_body: &str) -> Vec<TextEdit> {
    let mut kept = edits.partition_point(|edit| edit.range.end.0 <= body.len());
    if kept == edits.len() && apply(body, &edits) == new_body {
        return edits;
    }
    // 残りは、末尾の改行の手前で終わる1つの置き換えにまとめる。開始は置き換えの前後で内容が
    // 同じ範囲に置く必要があるため、足りなければ手前の置き換えもまとめる。
    loop {
        let removed: usize = edits[..kept]
            .iter()
            .map(|edit| edit.range.end.0 - edit.range.start.0)
            .sum();
        let added: usize = edits[..kept].iter().map(|edit| edit.new_text.len()).sum();
        let floor = edits[..kept].last().map_or(0, |edit| edit.range.end.0);
        let next = edits
            .get(kept)
            .map_or(body.len(), |edit| edit.range.start.0);
        let start = (new_body.len() + removed)
            .checked_sub(added)
            .map(|limit| next.min(body.len()).min(limit))
            .filter(|&start| start >= floor);
        let Some(start) = start else {
            kept -= 1;
            continue;
        };
        let new_start = start + added - removed;
        edits.truncate(kept);
        if start < body.len() || new_start < new_body.len() {
            edits.push(TextEdit::new(
                ByteOffset(start)..ByteOffset(body.len()),
                &new_body[new_start..],
            ));
        }
        return edits;
    }
}
