//! [`Workspace`](crate::Workspace) と外部処理の境界（ADR-0009）。
//!
//! Workspaceは必要な外部処理を [`WorkspaceEffect`] として返し、呼び出し側が実行した結果を
//! [`WorkspaceEvent`] として受け取る。このクレートはスレッドも非同期ランタイムも持たないため、
//! どのExecutorで実行するかは呼び出し側が決める。子プロセスも起動しないため、クリップボード、
//! 外部フォーマッタ、`git`、言語サーバーは呼び出し側が実行する。

use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use tree_sitter::Tree;

use crate::buffer::TextSnapshot;
use crate::command_history::{HistoryChanges, HistoryData};
use crate::exclude::{DirectoryFilter, SearchExcludes};
use crate::file_io::{
    ExternalChange, FileFingerprint, FileFormat, FileIoError, FileMeta, check_external_change,
    load_utf8_file, normalize_path, save_file_atomic,
};
use crate::file_operation::{self, FileOperation, FileOperationResult, OpenPath};
use crate::file_walk::{DirectoryListing, FileListing, list_files, read_directory};
use crate::formatter::FormatterSpec;
use crate::fuzzy::{Candidates, FuzzyMatcher};
use crate::git::{
    DocumentDiff, DocumentHunk, FileDiff, GitDiffKind, GitIndexWrite, GitStatus, HunkRestoration,
    HunkRevertError,
};
use crate::grep::{GrepOverlay, GrepResult, grep_project};
use crate::history_io::{HistoryError, load_history, save_history};
use crate::language::{LanguageDefinition, LanguageId};
use crate::lsp::{EnvironmentSource, LspCommand, LspEvent};
use crate::multi_edit::{
    FailedFile, FileSnapshots, MultiFileEditError, MultiFileEditPlan, MultiFileEditReport,
    PlanRequest, StagedEdit,
};
use crate::position::ByteOffset;
use crate::project_replace::{ProjectReplaceError, ReplaceScan, ReplaceScanRequest, scan_project};
use crate::search::{SearchMatches, SearchQuery, find_matches};
use crate::substitute::{SubstituteMatchResult, SubstituteSpec, find_substitute_matches};
use crate::syntax;
use crate::{DocumentId, DocumentRevision};

/// 非同期要求の識別子。単調増加し、再利用しない。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RequestId(pub u64);

/// ファイルツリーで読み込むディレクトリの識別子。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DirectoryId(pub u64);

/// 言語サーバーへの要求の応答を待つ枠。枠ごとに同時に1件だけ待ち、ある枠の要求はほかの枠の
/// 要求を置き換えない（ADR-0052）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum LspRequestSlot {
    /// カーソル位置か文書全体についての、Normalモードで指示した要求。
    Normal,
    /// リネームやコードアクションなど、文書を書き換える要求。
    Edit,
    /// ワークスペース全体の検索。
    WorkspaceSearch,
    /// Insertモードの補完。
    Completion,
}

/// 後から出した要求が前の要求を置き換える単位。呼び出し側は、同じスロットの古いタスクを
/// 破棄してよい。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TaskSlot {
    OpenFile,
    Reload(DocumentId),
    ExternalCheck(DocumentId),
    /// ファイル名検索の候補の列挙。
    FileIndex,
    /// ファイル名検索の候補の絞り込み。
    FileFilter,
    /// プロジェクトGrep。
    ProjectGrep,
    /// 文書内検索。
    DocumentSearch,
    /// 置換の対象の照合。
    Substitute,
    /// プロジェクト横断置換の全件走査。
    ProjectReplace,
    /// 外部フォーマッタでの整形。
    Format(DocumentId),
    /// 構文解析。
    SyntaxParse(DocumentId),
    /// Gitの変更一覧の取得。
    GitStatus,
    /// 差分ビューの1ファイルの差分の取得。
    GitDiff,
    /// 本文の行差分の取得。
    DocumentDiff(DocumentId),
    /// ハンクの差し戻しに使う内容の取得。
    HunkRevert(DocumentId),
    /// 設定ファイルの読み込み。
    LoadConfig,
    /// LSPプロジェクトルートの解決。
    LspRoot(DocumentId),
    /// 言語サーバーへの `didChange` の送信待ち。
    LspSync(DocumentId),
    /// 言語サーバーへのリクエストの応答を待つ時間の計測。
    LspRequestTimeout(LspRequestSlot),
    /// ワークスペースシンボルを要求する前の待ち時間。
    WorkspaceSymbolSearch,
    /// ファイルツリーの1階層の読み込み。
    ReadDirectory(DirectoryId),
}

/// 呼び出し側が持つ、プロジェクトごとの解決結果のキャッシュ（ADR-0062、ADR-0063）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectCache {
    /// `direnv` の環境と、Cargoのワークスペースルート。
    All,
    /// Cargoのワークスペースルート。
    WorkspaceRoots,
}

#[derive(Debug)]
pub enum WorkspaceEffect {
    ListFiles {
        request: RequestId,
        root: PathBuf,
        excludes: SearchExcludes,
        /// 列挙する件数の上限。
        limit: usize,
        /// Workspaceが結果を使わなくなると `true` にする。
        cancel: Arc<AtomicBool>,
    },
    /// 連続する入力で要求が増えるため、呼び出し側は短く待ってから実行してよい（ADR-0009）。
    FilterFiles {
        request: RequestId,
        query: String,
        candidates: Candidates,
    },
    /// `root` 以下のファイルから `query` を検索する（ADR-0019）。連続する入力で要求が増えるため、
    /// 呼び出し側は短く待ってから実行してよい。
    GrepProject {
        request: RequestId,
        root: PathBuf,
        query: String,
        /// `query` を正規表現として照合する（ADR-0054）。
        regex: bool,
        /// 開いている未保存の文書。
        overlays: Vec<GrepOverlay>,
        excludes: SearchExcludes,
        /// 返す一致の上限。
        limit: usize,
        /// Workspaceが結果を使わなくなると `true` にする。
        cancel: Arc<AtomicBool>,
    },
    SearchDocument {
        request: RequestId,
        document: DocumentId,
        revision: DocumentRevision,
        snapshot: TextSnapshot,
        query: SearchQuery,
        /// 一致が `limit` 件を超える場合は、この位置の前後を返す。
        origin: ByteOffset,
        limit: usize,
        /// 検索欄への入力中の要求。呼び出し側は、短く待ってから実行してよい。
        debounce: bool,
        /// Workspaceが結果を使わなくなると `true` にする。
        cancel: Arc<AtomicBool>,
    },
    /// 置換の対象になる一致をすべて集め、[`WorkspaceEvent::SubstituteMatchesFound`] で返す
    /// （ADR-0036）。
    FindSubstituteMatches {
        request: RequestId,
        document: DocumentId,
        revision: DocumentRevision,
        snapshot: TextSnapshot,
        spec: SubstituteSpec,
        /// 対象の行（0始まり、終端は含まない）。
        lines: Range<usize>,
        /// 一致がこの件数を超える場合は、一致を返さない。
        limit: usize,
        /// Workspaceが結果を使わなくなると `true` にする。
        cancel: Arc<AtomicBool>,
    },
    /// プロジェクト横断置換の対象のファイルをすべて走査し、
    /// [`WorkspaceEvent::ProjectReplaceScanned`] で返す（ADR-0058）。
    ScanProjectReplace {
        request: RequestId,
        job: ReplaceScanRequest,
        /// Workspaceが結果を使わなくなると `true` にする。
        cancel: Arc<AtomicBool>,
    },
    /// 外部フォーマッタで本文を整形する。呼び出し側は `formatter` をすぐに起動し、
    /// [`formatter_input`](crate::formatter_input) の本文を標準入力へ渡して、結果を
    /// [`WorkspaceEvent::DocumentFormatted`] で返す。
    FormatDocument {
        request: RequestId,
        document: DocumentId,
        revision: DocumentRevision,
        snapshot: TextSnapshot,
        formatter: FormatterSpec,
        /// 整形する本文の保存先の絶対パス。リンクは解決していない。リンク先は文書を開いた後にも
        /// 変わるため、呼び出し側は実行する時点で解決してから、そのディレクトリの環境で
        /// `formatter` を起動する（ADR-0063）。
        path: PathBuf,
        /// 保存前の整形か（ADR-0049）。保存を完了させるため、後の要求で置き換えない。
        for_save: bool,
    },
    /// 本文を解析して、構文ハイライトに使う構文木を作る（ADR-0015）。
    ParseSyntax {
        request: RequestId,
        document: DocumentId,
        revision: DocumentRevision,
        language: Arc<LanguageDefinition>,
        snapshot: TextSnapshot,
        /// 前回の構文木に、本文へ適用した編集を反映したもの。`None` は全体を解析する。
        old_tree: Option<Tree>,
        /// 連続する編集に追従する要求。呼び出し側は、短く待ってから実行してよい。
        debounce: bool,
        /// Workspaceが結果を使わなくなると `true` にする。
        cancel: Arc<AtomicBool>,
    },
    /// `root` を含むリポジトリの変更一覧を `git status` で取得する（ADR-0016）。`root` が
    /// リポジトリになければ `fallback` を使う。結果は [`WorkspaceEvent::GitStatusLoaded`] で返す。
    LoadGitStatus {
        request: RequestId,
        root: PathBuf,
        fallback: Option<PathBuf>,
    },
    /// 作業ツリーのルート `root` からの相対パス `path` の差分を取得し、
    /// [`WorkspaceEvent::GitDiffLoaded`] で返す。連続する選択の移動で要求が増えるため、
    /// 呼び出し側は短く待ってから実行してよい。
    LoadGitDiff {
        request: RequestId,
        root: PathBuf,
        path: PathBuf,
        kind: GitDiffKind,
    },
    /// 作業ツリーのルート `root` のインデックスを `write` のとおりに書き換え、
    /// [`WorkspaceEvent::GitIndexWritten`] で返す（ADR-0048）。同じリポジトリには、結果を返すまで
    /// 次の要求を出さない。呼び出し側は、最後まで実行する。
    WriteGitIndex {
        request: RequestId,
        root: PathBuf,
        write: GitIndexWrite,
    },
    /// ファイル `path` の、`HEAD` と保存済みの内容の行差分を取得し、
    /// [`WorkspaceEvent::DocumentDiffLoaded`] で返す。`root` は `path` の親ディレクトリ。
    LoadDocumentDiff {
        request: RequestId,
        document: DocumentId,
        root: PathBuf,
        path: PathBuf,
    },
    /// `git` で取得した内容から `hunk` の差し戻し（`<Space>hr`）を組み立てて、
    /// [`WorkspaceEvent::HunkRevertLoaded`] で返す（ADR-0047）。`root` は `path` の親ディレクトリ。
    /// 行の差分がハンクを持たない場合、`hunk` は `None`。
    LoadHunkRevert {
        request: RequestId,
        document: DocumentId,
        root: PathBuf,
        path: PathBuf,
        hunk: Option<DocumentHunk>,
    },
    /// システムクリップボードへの書き込み。呼び出し側はすぐに実行する。結果のイベントはない。
    WriteClipboard(String),
    /// 設定ファイル `path` を読み込み、[`WorkspaceEvent::ConfigLoaded`] で返す（ADR-0018）。
    LoadConfig {
        request: RequestId,
        path: PathBuf,
    },
    /// 履歴ファイル `path` を読み込み、[`WorkspaceEvent::HistoryLoaded`] で返す（ADR-0050）。
    /// `cancel` が `true` になると中止する。
    LoadHistory {
        request: RequestId,
        path: PathBuf,
        cancel: Arc<AtomicBool>,
    },
    /// 履歴ファイル `path` の最新の内容へ `changes` を適用して保存し、
    /// [`WorkspaceEvent::HistorySaved`] で返す。呼び出し側は、最後まで実行する。`cancel` が `true`
    /// になると、書き込まずに中止する。
    SaveHistory {
        request: RequestId,
        path: PathBuf,
        changes: HistoryChanges,
        cancel: Arc<AtomicBool>,
    },
    /// 絶対パス `path` のLSPプロジェクトルートを解決し、[`WorkspaceEvent::LspRootResolved`] で
    /// 返す（ADR-0017、ADR-0020）。`language` が `rust` なら `cargo locate-project --workspace`
    /// の結果を使い（ADR-0062）、失敗した場合とほかの言語では
    /// [`ProjectScope::lsp_root`](crate::ProjectScope::lsp_root) の規則で解決する。
    ResolveLspRoot {
        request: RequestId,
        document: DocumentId,
        language: LanguageId,
        path: PathBuf,
        workspace_root: PathBuf,
    },
    /// 呼び出し側が持つキャッシュを破棄する。呼び出し側はすぐに実行する。結果のイベントはない。
    InvalidateProjectCache(ProjectCache),
    /// 常駐する言語サーバーのプロセスへの操作。呼び出し側は、受け取った順にすぐ実行し、
    /// 結果を [`WorkspaceEvent::Lsp`] で返す（ADR-0020）。
    Lsp(LspCommand),
    /// 編集した本文を言語サーバーへ送る時期を知らせる（ADR-0022）。連続する入力で要求が増えるため、
    /// 呼び出し側は80ms待ってから [`Self::run`] を呼ぶ。
    ScheduleLspSync {
        request: RequestId,
        document: DocumentId,
    },
    /// 言語サーバーへのリクエストの応答を待つ時間を知らせる（ADR-0024）。呼び出し側は5秒待って
    /// から [`Self::run`] を呼ぶ。
    ScheduleLspRequestTimeout {
        request: RequestId,
        slot: LspRequestSlot,
    },
    /// ワークスペースシンボルの検索語を言語サーバーへ送る時期を知らせる（ADR-0053）。検索語が
    /// 変わるたびに要求が増えるため、呼び出し側は150ms待ってから [`Self::run`] を呼ぶ。
    ScheduleWorkspaceSymbolSearch {
        request: RequestId,
    },
    LoadFile {
        request: RequestId,
        path: PathBuf,
    },
    /// ファイルツリーに表示するディレクトリ `path` の直下を読む（ADR-0026、ADR-0060）。`root` は
    /// 除外の規則の基準にする検索ルート。
    ReadDirectory {
        request: RequestId,
        directory: DirectoryId,
        root: PathBuf,
        path: PathBuf,
        filter: DirectoryFilter,
    },
    /// ファイルツリーから指示されたファイル操作（ADR-0026）。呼び出し側は、最後まで実行する。
    FileOperation {
        request: RequestId,
        operation: FileOperation,
        workspace_root: PathBuf,
        /// 削除や移動で失ってはならない内容と、上書きしてはならないファイル。
        open_paths: Vec<OpenPath>,
    },
    ReloadFile {
        request: RequestId,
        document: DocumentId,
        revision: DocumentRevision,
        path: PathBuf,
    },
    CheckExternalChange {
        request: RequestId,
        document: DocumentId,
        path: PathBuf,
        fingerprint: FileFingerprint,
    },
    SaveFile {
        request: RequestId,
        document: DocumentId,
        revision: DocumentRevision,
        path: PathBuf,
        snapshot: TextSnapshot,
        format: FileFormat,
        expected: Option<FileFingerprint>,
        force: bool,
        /// 別の表記を指定して保存する場合の、文書自身のパスとフィンガープリント。`path` が同じ
        /// ファイルを指していたら、通常の保存として競合を確認する。
        own: Option<(PathBuf, Option<FileFingerprint>)>,
        /// ほかの文書が開いているファイルの解決した表記。`path` がこれらを指す場合は保存しない。
        others: Vec<PathBuf>,
    },
    /// 言語サーバーの置き換えを後で照合するために、対象のパスが指すファイルを記録する
    /// （ADR-0056）。内容は、`root` の中にあり、`open`（開いている文書のパス）のどれとも同じ
    /// ファイルでない `targets` だけを読み込む。
    SnapshotFiles {
        request: RequestId,
        root: PathBuf,
        targets: Vec<PathBuf>,
        open: Vec<PathBuf>,
    },
    /// 複数ファイルの編集を検証して計画を作る（ADR-0051）。開いていないファイルは読み込む。
    PlanMultiFileEdit {
        request: RequestId,
        job: PlanRequest,
    },
    /// 対象がディスク上で計画の時点のままであることを確かめ、開いていないファイルの置き換え後の
    /// 内容を一時ファイルへ書き出す。
    StageMultiFileEdit {
        request: RequestId,
        plan: Arc<MultiFileEditPlan>,
        /// 言語サーバーの置き換えの要求元。対象でなくても、ディスク上で変わっていないことを
        /// 確かめる。
        requester: Option<Box<FileMeta>>,
    },
    /// すべての一時ファイルを書き出した後に、対象が変わっていないことを確かめ直す。
    VerifyMultiFileEdit {
        request: RequestId,
        plan: Arc<MultiFileEditPlan>,
        /// 開いている文書の解決した表記。開いていないファイルとして計画した対象を、別の表記で
        /// 開いていないことも確かめる。
        open: Vec<PathBuf>,
        /// [`Self::StageMultiFileEdit`] と同じ。
        requester: Option<Box<FileMeta>>,
    },
    /// 一時ファイルを置き換え先へ順に移す。呼び出し側は、最後まで実行する。
    CommitMultiFileEdit {
        request: RequestId,
        staged: StagedEdit,
    },
    /// 破棄した編集の一時ファイルを削除する。呼び出し側は、最後まで実行する。
    DiscardStagedEdit {
        request: RequestId,
        staged: StagedEdit,
    },
}

/// 読み込んだ本文とファイル情報。
pub type LoadResult = Result<(String, FileMeta), FileIoError>;

/// 設定ファイルの内容。`Ok(None)` はファイルがない場合で、`Err` は読み込めない理由。
pub type ConfigFileResult = Result<Option<String>, String>;

#[derive(Debug)]
pub enum WorkspaceEvent {
    DirectoryLoaded {
        request: RequestId,
        path: PathBuf,
        result: Result<DirectoryListing, FileIoError>,
    },
    FileOperationFinished {
        request: RequestId,
        operation: FileOperation,
        result: FileOperationResult,
    },
    ConfigLoaded {
        request: RequestId,
        result: ConfigFileResult,
    },
    HistoryLoaded {
        request: RequestId,
        result: Result<HistoryData, HistoryError>,
    },
    HistorySaved {
        request: RequestId,
        result: Result<(), HistoryError>,
    },
    LspRootResolved {
        request: RequestId,
        document: DocumentId,
        root: PathBuf,
    },
    Lsp(LspEvent),
    /// 外部コマンドの基本の環境が決まった。`:lsp-info` に表示する（ADR-0061）。
    CommandEnvironmentReady {
        source: EnvironmentSource,
    },
    /// [`WorkspaceEffect::ScheduleLspSync`] の待ち時間が過ぎた。
    LspSyncDue {
        request: RequestId,
        document: DocumentId,
    },
    /// [`WorkspaceEffect::ScheduleLspRequestTimeout`] の待ち時間が過ぎた。
    LspRequestTimedOut {
        request: RequestId,
    },
    /// [`WorkspaceEffect::ScheduleWorkspaceSymbolSearch`] の待ち時間が過ぎた。
    WorkspaceSymbolSearchDue {
        request: RequestId,
    },
    FilesListed {
        request: RequestId,
        result: Result<FileListing, FileIoError>,
    },
    FilesFiltered {
        request: RequestId,
        /// 一致した候補の位置。順位の高い順。
        matches: Vec<usize>,
    },
    ProjectGrepped {
        request: RequestId,
        result: Result<GrepResult, FileIoError>,
    },
    SearchCompleted {
        request: RequestId,
        document: DocumentId,
        /// 検索した本文のバージョン。
        revision: DocumentRevision,
        matches: SearchMatches,
    },
    SubstituteMatchesFound {
        request: RequestId,
        document: DocumentId,
        /// 照合した本文のバージョン。
        revision: DocumentRevision,
        result: SubstituteMatchResult,
    },
    ProjectReplaceScanned {
        request: RequestId,
        result: Result<ReplaceScan, ProjectReplaceError>,
    },
    SyntaxParsed {
        request: RequestId,
        document: DocumentId,
        /// 解析した本文のバージョン。
        revision: DocumentRevision,
        language: LanguageId,
        tree: Tree,
    },
    DocumentFormatted {
        request: RequestId,
        document: DocumentId,
        /// 整形した本文のバージョン。
        revision: DocumentRevision,
        /// フォーマッタの出力。失敗した場合は、表示する説明。
        result: Result<String, String>,
    },
    GitStatusLoaded {
        request: RequestId,
        /// 失敗した場合は、表示する説明。
        result: Result<GitStatus, String>,
    },
    GitDiffLoaded {
        request: RequestId,
        /// 失敗した場合は、表示する説明。
        result: Result<FileDiff, String>,
    },
    GitIndexWritten {
        request: RequestId,
        /// 失敗した場合は、表示する説明。
        result: Result<(), String>,
    },
    DocumentDiffLoaded {
        request: RequestId,
        document: DocumentId,
        /// 差分を取得したファイル。
        path: PathBuf,
        /// 保存済みの内容と `HEAD` の差分。リポジトリの外では空。
        result: Result<DocumentDiff, String>,
        /// 差分を取得した時点の `HEAD` のコミット。リポジトリの外やコミットがない場合は `None`。
        head: Option<String>,
    },
    HunkRevertLoaded {
        request: RequestId,
        document: DocumentId,
        /// 内容を取得したファイル。
        path: PathBuf,
        result: Result<HunkRestoration, HunkRevertError>,
    },
    FileLoaded {
        request: RequestId,
        /// 要求したパスを解決した表記。ファイルがない場合も設定する。
        canonical_path: PathBuf,
        result: LoadResult,
    },
    FileReloaded {
        request: RequestId,
        document: DocumentId,
        /// 再読み込みを要求した時点のバージョン。
        revision: DocumentRevision,
        result: LoadResult,
    },
    ExternalChangeChecked {
        request: RequestId,
        document: DocumentId,
        result: Result<ExternalChange, FileIoError>,
    },
    FileSaved {
        request: RequestId,
        document: DocumentId,
        /// 保存した本文のバージョン。
        revision: DocumentRevision,
        path: PathBuf,
        /// 別の表記で指定した `path` が、保存の時点で文書自身のファイルを指していたか。
        to_own_file: bool,
        result: Result<FileMeta, FileIoError>,
        /// 保存を終えた時点で `path` にファイルがあるか。
        target_exists: bool,
    },
    FilesSnapshotted {
        request: RequestId,
        snapshots: FileSnapshots,
    },
    MultiFileEditPlanned {
        request: RequestId,
        /// リンクを解決したルート。
        root: PathBuf,
        result: Result<MultiFileEditPlan, MultiFileEditError>,
    },
    MultiFileEditStaged {
        request: RequestId,
        result: Result<StagedEdit, MultiFileEditError>,
        /// 準備に失敗して、削除もできなかった一時ファイル。
        leftover: Vec<FailedFile>,
    },
    MultiFileEditVerified {
        request: RequestId,
        result: Result<(), MultiFileEditError>,
    },
    MultiFileEditCommitted {
        request: RequestId,
        /// 開いている文書のファイルは含まない。
        report: MultiFileEditReport,
    },
    StagedEditDiscarded {
        request: RequestId,
        /// 削除できなかった一時ファイル。
        leftover: Vec<FailedFile>,
    },
}

impl WorkspaceEffect {
    /// 結果を受け取る要求の識別子。結果のない操作では `None`。
    pub fn request(&self) -> Option<RequestId> {
        match self {
            Self::ListFiles { request, .. }
            | Self::FilterFiles { request, .. }
            | Self::GrepProject { request, .. }
            | Self::SearchDocument { request, .. }
            | Self::FindSubstituteMatches { request, .. }
            | Self::ScanProjectReplace { request, .. }
            | Self::LoadFile { request, .. }
            | Self::ReloadFile { request, .. }
            | Self::CheckExternalChange { request, .. }
            | Self::SaveFile { request, .. }
            | Self::FormatDocument { request, .. }
            | Self::ParseSyntax { request, .. }
            | Self::LoadGitStatus { request, .. }
            | Self::LoadGitDiff { request, .. }
            | Self::WriteGitIndex { request, .. }
            | Self::LoadDocumentDiff { request, .. }
            | Self::LoadHunkRevert { request, .. }
            | Self::ResolveLspRoot { request, .. }
            | Self::ScheduleLspSync { request, .. }
            | Self::ScheduleLspRequestTimeout { request, .. }
            | Self::ScheduleWorkspaceSymbolSearch { request }
            | Self::ReadDirectory { request, .. }
            | Self::FileOperation { request, .. }
            | Self::LoadConfig { request, .. }
            | Self::LoadHistory { request, .. }
            | Self::SaveHistory { request, .. }
            | Self::SnapshotFiles { request, .. }
            | Self::PlanMultiFileEdit { request, .. }
            | Self::StageMultiFileEdit { request, .. }
            | Self::CommitMultiFileEdit { request, .. }
            | Self::VerifyMultiFileEdit { request, .. }
            | Self::DiscardStagedEdit { request, .. } => Some(*request),
            Self::WriteClipboard(_) | Self::InvalidateProjectCache(_) | Self::Lsp(_) => None,
        }
    }

    /// 置き換えの単位。保存（保存前の整形を含む）、ファイル操作、インデックスの書き込み、履歴の読み書き、
    /// 複数ファイルの編集は最後まで実行する必要があるため `None` を返す。
    pub fn slot(&self) -> Option<TaskSlot> {
        match self {
            Self::ListFiles { .. } => Some(TaskSlot::FileIndex),
            Self::FilterFiles { .. } => Some(TaskSlot::FileFilter),
            Self::GrepProject { .. } => Some(TaskSlot::ProjectGrep),
            Self::SearchDocument { .. } => Some(TaskSlot::DocumentSearch),
            Self::FindSubstituteMatches { .. } => Some(TaskSlot::Substitute),
            Self::ScanProjectReplace { .. } => Some(TaskSlot::ProjectReplace),
            Self::LoadFile { .. } => Some(TaskSlot::OpenFile),
            Self::ReloadFile { document, .. } => Some(TaskSlot::Reload(*document)),
            Self::CheckExternalChange { document, .. } => Some(TaskSlot::ExternalCheck(*document)),
            Self::FormatDocument {
                document,
                for_save: false,
                ..
            } => Some(TaskSlot::Format(*document)),
            Self::ParseSyntax { document, .. } => Some(TaskSlot::SyntaxParse(*document)),
            Self::LoadGitStatus { .. } => Some(TaskSlot::GitStatus),
            Self::LoadGitDiff { .. } => Some(TaskSlot::GitDiff),
            Self::LoadDocumentDiff { document, .. } => Some(TaskSlot::DocumentDiff(*document)),
            Self::LoadHunkRevert { document, .. } => Some(TaskSlot::HunkRevert(*document)),
            Self::LoadConfig { .. } => Some(TaskSlot::LoadConfig),
            Self::ResolveLspRoot { document, .. } => Some(TaskSlot::LspRoot(*document)),
            Self::ScheduleLspSync { document, .. } => Some(TaskSlot::LspSync(*document)),
            Self::ScheduleLspRequestTimeout { slot, .. } => {
                Some(TaskSlot::LspRequestTimeout(*slot))
            }
            Self::ScheduleWorkspaceSymbolSearch { .. } => Some(TaskSlot::WorkspaceSymbolSearch),
            Self::ReadDirectory { directory, .. } => Some(TaskSlot::ReadDirectory(*directory)),
            Self::SaveFile { .. }
            | Self::WriteGitIndex { .. }
            | Self::FormatDocument { for_save: true, .. }
            | Self::FileOperation { .. }
            | Self::LoadHistory { .. }
            | Self::SaveHistory { .. }
            | Self::SnapshotFiles { .. }
            | Self::PlanMultiFileEdit { .. }
            | Self::StageMultiFileEdit { .. }
            | Self::CommitMultiFileEdit { .. }
            | Self::VerifyMultiFileEdit { .. }
            | Self::DiscardStagedEdit { .. }
            | Self::WriteClipboard(_)
            | Self::InvalidateProjectCache(_)
            | Self::Lsp(_) => None,
        }
    }

    /// ファイルI/O、絞り込み、検索、置換の照合、構文解析を実行して結果を返す。時間がかかるため、UIスレッドの
    /// 外で呼ぶ。[`Self::WriteClipboard`]、[`Self::FormatDocument`]、[`Self::LoadConfig`]、
    /// [`Self::ResolveLspRoot`]、[`Self::InvalidateProjectCache`]、[`Self::Lsp`]、`git` を実行する
    /// 要求は呼び出し側が実行するため、`None` を返す。打ち切られた構文解析も `None` を返す。
    ///
    /// [`Self::ScheduleLspSync`]、[`Self::ScheduleLspRequestTimeout`]、
    /// [`Self::ScheduleWorkspaceSymbolSearch`] はここでは待たないため、呼び出し側が呼ぶ前に待つ。
    pub fn run(self) -> Option<WorkspaceEvent> {
        let event = match self {
            Self::WriteClipboard(_)
            | Self::LoadConfig { .. }
            | Self::ResolveLspRoot { .. }
            | Self::InvalidateProjectCache(_)
            | Self::Lsp(_)
            | Self::FormatDocument { .. }
            | Self::LoadGitStatus { .. }
            | Self::LoadGitDiff { .. }
            | Self::WriteGitIndex { .. }
            | Self::LoadDocumentDiff { .. }
            | Self::LoadHunkRevert { .. } => return None,
            Self::LoadHistory {
                request,
                path,
                cancel,
            } => WorkspaceEvent::HistoryLoaded {
                request,
                result: load_history(&path, &cancel),
            },
            Self::SaveHistory {
                request,
                path,
                changes,
                cancel,
            } => WorkspaceEvent::HistorySaved {
                request,
                result: save_history(&path, &changes, &cancel),
            },
            Self::ScheduleLspSync { request, document } => {
                WorkspaceEvent::LspSyncDue { request, document }
            }
            Self::ScheduleLspRequestTimeout { request, .. } => {
                WorkspaceEvent::LspRequestTimedOut { request }
            }
            Self::ScheduleWorkspaceSymbolSearch { request } => {
                WorkspaceEvent::WorkspaceSymbolSearchDue { request }
            }
            Self::ParseSyntax {
                request,
                document,
                revision,
                language,
                snapshot,
                old_tree,
                cancel,
                ..
            } => WorkspaceEvent::SyntaxParsed {
                request,
                document,
                revision,
                language: language.id().clone(),
                tree: syntax::parse(&language, &snapshot, old_tree.as_ref(), &cancel)?,
            },
            Self::SearchDocument {
                request,
                document,
                revision,
                snapshot,
                query,
                origin,
                limit,
                cancel,
                ..
            } => WorkspaceEvent::SearchCompleted {
                request,
                document,
                revision,
                matches: find_matches(&snapshot, &query, origin, limit, &cancel),
            },
            Self::FindSubstituteMatches {
                request,
                document,
                revision,
                snapshot,
                spec,
                lines,
                limit,
                cancel,
            } => WorkspaceEvent::SubstituteMatchesFound {
                request,
                document,
                revision,
                result: find_substitute_matches(&snapshot, &spec, lines, limit, &cancel),
            },
            Self::ScanProjectReplace {
                request,
                job,
                cancel,
            } => WorkspaceEvent::ProjectReplaceScanned {
                request,
                result: scan_project(&job, &cancel),
            },
            Self::ListFiles {
                request,
                root,
                excludes,
                limit,
                cancel,
            } => WorkspaceEvent::FilesListed {
                request,
                result: list_files(&root, &excludes, limit, &cancel),
            },
            Self::FilterFiles {
                request,
                query,
                candidates,
            } => WorkspaceEvent::FilesFiltered {
                request,
                matches: FuzzyMatcher::new().rank(&query, candidates.iter()),
            },
            Self::GrepProject {
                request,
                root,
                query,
                regex,
                overlays,
                excludes,
                limit,
                cancel,
            } => WorkspaceEvent::ProjectGrepped {
                request,
                result: grep_project(&root, &query, regex, &overlays, &excludes, limit, &cancel),
            },
            Self::ReadDirectory {
                request,
                root,
                path,
                filter,
                ..
            } => WorkspaceEvent::DirectoryLoaded {
                request,
                result: read_directory(&root, &path, &filter),
                path,
            },
            Self::FileOperation {
                request,
                operation,
                workspace_root,
                open_paths,
            } => WorkspaceEvent::FileOperationFinished {
                request,
                result: file_operation::run(&operation, &workspace_root, &open_paths),
                operation,
            },
            Self::LoadFile { request, path } => WorkspaceEvent::FileLoaded {
                request,
                canonical_path: normalize_path(&path),
                result: load_utf8_file(&path),
            },
            Self::ReloadFile {
                request,
                document,
                revision,
                path,
            } => WorkspaceEvent::FileReloaded {
                request,
                document,
                revision,
                result: load_utf8_file(&path),
            },
            Self::CheckExternalChange {
                request,
                document,
                path,
                fingerprint,
            } => WorkspaceEvent::ExternalChangeChecked {
                request,
                document,
                result: check_external_change(&path, &fingerprint),
            },
            Self::SaveFile {
                request,
                document,
                revision,
                path,
                snapshot,
                format,
                expected,
                force,
                own,
                others,
            } => {
                let canonical_path = normalize_path(&path);
                // 文書のパスがシンボリックリンクだと、読み込んだ後にリンク先が変わっていることが
                // あるため、保存の時点で解決し直して比べる。
                let own = own.filter(|(own_path, _)| normalize_path(own_path) == canonical_path);
                let to_own_file = own.is_some();
                let result = if own.is_none() && others.contains(&canonical_path) {
                    Err(FileIoError::OpenElsewhere)
                } else {
                    let expected = own.and_then(|(_, fingerprint)| fingerprint).or(expected);
                    save_file_atomic(&path, &snapshot, format, expected.as_ref(), force)
                };
                let target_exists = path.exists();
                WorkspaceEvent::FileSaved {
                    request,
                    document,
                    revision,
                    path,
                    to_own_file,
                    result,
                    target_exists,
                }
            }
            Self::SnapshotFiles {
                request,
                root,
                targets,
                open,
            } => WorkspaceEvent::FilesSnapshotted {
                request,
                snapshots: FileSnapshots::take(&root, targets, open),
            },
            Self::PlanMultiFileEdit { request, job } => {
                let (root, result) = MultiFileEditPlan::build(job);
                WorkspaceEvent::MultiFileEditPlanned {
                    request,
                    root,
                    result,
                }
            }
            Self::StageMultiFileEdit {
                request,
                plan,
                requester,
            } => {
                let (result, leftover) = plan.stage(requester.as_deref());
                WorkspaceEvent::MultiFileEditStaged {
                    request,
                    result,
                    leftover,
                }
            }
            Self::VerifyMultiFileEdit {
                request,
                plan,
                open,
                requester,
            } => WorkspaceEvent::MultiFileEditVerified {
                request,
                result: plan.verify_with_open(&open, requester.as_deref()),
            },
            Self::DiscardStagedEdit { request, staged } => WorkspaceEvent::StagedEditDiscarded {
                request,
                leftover: staged.discard(),
            },
            Self::CommitMultiFileEdit { request, staged } => {
                WorkspaceEvent::MultiFileEditCommitted {
                    request,
                    report: staged.commit(),
                }
            }
        };
        Some(event)
    }
}
