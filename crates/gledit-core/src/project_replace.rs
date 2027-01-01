//! プロジェクト横断置換の全件走査と、プレビューに表示する内容（ADR-0058）。
//!
//! プロジェクトGrepは表示のために一致の件数を打ち切るため、その結果は使わずに対象のすべての
//! ファイルを走査し直す。一部のファイルだけを置き換えないように、上限を超えた場合と、読めない
//! ファイルがある場合は、置き換えの一覧を1件も返さない。

use std::collections::HashSet;
use std::fmt;
use std::fs::File;
use std::io::{self, ErrorKind, Read};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use ignore::gitignore::GitignoreBuilder;
use unicode_segmentation::UnicodeSegmentation;

use crate::buffer::{TextBuffer, TextSnapshot};
use crate::file_io::{FileFingerprint, FileFormat, normalize_path};
use crate::file_walk::{is_file, walk};
use crate::grep::{fitting_len, is_excluded, without_outer_blanks};
use crate::history::TextEdit;
use crate::multi_edit::{
    EditSource, MULTI_FILE_EDIT_COUNT_LIMIT, MULTI_FILE_EDIT_FILE_LIMIT,
    MULTI_FILE_EDIT_FILE_SIZE_LIMIT, MULTI_FILE_EDIT_TOTAL_SIZE_LIMIT,
};
use crate::position::ByteOffset;
use crate::regex_engine::{RegexError, SUBSTITUTE_EXPANSION_LIMIT};
use crate::search::line_content;
use crate::substitute::{SubstituteMatchResult, SubstituteMatcher, SubstituteSpec};
use crate::{DocumentId, DocumentRevision};

/// 1ファイルにつきプレビューに表示する、置き換える行の数の上限。
const SAMPLE_LINES: usize = 3;
/// 抜粋で、最初の置き換えより前に残す表示列数の上限。
const SAMPLE_CONTEXT_COLUMNS: usize = 24;
/// 抜粋の表示列数の上限。長い行を描画の前に切り詰める。
const SAMPLE_COLUMNS: usize = 100;
/// 先頭のこのバイト数にNULがあれば、残りを読まずにバイナリとみなす。
const BINARY_PROBE_LEN: u64 = 8 * 1024;
/// 上限を超える大きさのファイルを確かめるときに、一度に読み込むバイト数。
const LARGE_FILE_CHUNK_LEN: usize = 64 * 1024;
/// 上限を超える大きさのファイルで、一致を確かめる1行の上限。改行のないファイル全体を
/// メモリに載せないようにする。
const LARGE_FILE_LINE_LIMIT: usize = MULTI_FILE_EDIT_FILE_SIZE_LIMIT;

/// プレビューを固定する識別子。計画を作り直すと変わるため、確認した内容と違う計画を適用しない。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ReplacePreviewId(pub u64);

/// 置き換える前か後の、1行の抜粋。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplaceExcerpt {
    /// 前後の空白を除いた行。長い行は `…` で省略する。
    pub text: String,
    /// `text` のうち、置き換える部分（置き換えた後の行では、置き換えた部分）のバイト範囲。
    pub highlights: Vec<Range<usize>>,
}

/// 置き換える行の、前後の抜粋。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplaceSample {
    /// 1始まりの行番号。
    pub line: usize,
    pub before: ReplaceExcerpt,
    pub after: ReplaceExcerpt,
}

/// プレビューに表示する1ファイル。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplacePreviewFile {
    /// プロジェクトルートからの相対パス。
    pub label: String,
    /// 内容を変える置き換えの数。
    pub changes: usize,
    /// 開いている文書。`false` のファイルは直接保存するため、`u` で戻せない。
    pub open: bool,
    /// 先頭から数行分の抜粋。
    pub samples: Vec<ReplaceSample>,
}

/// 適用前に確認するプロジェクト横断置換。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplacePreview {
    pub id: ReplacePreviewId,
    pub pattern: String,
    pub replacement: String,
    /// `pattern` を正規表現として照合した。
    pub regex: bool,
    /// ラベルのパス順に並ぶ。
    pub files: Vec<ReplacePreviewFile>,
    /// 開いていないファイルがある場合の、元に戻せないことの注意。
    pub warning: Option<String>,
}

impl ReplacePreview {
    pub fn change_count(&self) -> usize {
        self.files.iter().map(|file| file.changes).sum()
    }
}

/// 走査の対象にする、開いている文書。ディスクの内容の代わりに、この本文を照合する。
#[derive(Debug, Clone)]
pub(crate) struct ScanDocument {
    pub(crate) id: DocumentId,
    pub(crate) revision: DocumentRevision,
    /// シンボリックリンクなどを解決した絶対パス。
    pub(crate) canonical_path: PathBuf,
    pub(crate) snapshot: TextSnapshot,
    pub(crate) format: FileFormat,
}

/// [`WorkspaceEffect::ScanProjectReplace`](crate::WorkspaceEffect::ScanProjectReplace) の入力。
#[derive(Debug)]
pub struct ReplaceScanRequest {
    pub(crate) root: PathBuf,
    pub(crate) spec: SubstituteSpec,
    pub(crate) documents: Vec<ScanDocument>,
}

/// 置き換えがあるファイル。
#[derive(Debug)]
pub(crate) struct ScannedFile {
    /// 編集の計画へ渡すパス。
    pub(crate) path: PathBuf,
    relative: PathBuf,
    /// リンクを解決した絶対パス。
    pub(crate) canonical_path: PathBuf,
    pub(crate) edits: Vec<TextEdit>,
    pub(crate) source: EditSource,
    pub(crate) samples: Vec<ReplaceSample>,
}

impl ScannedFile {
    pub(crate) fn label(&self) -> String {
        self.relative.to_string_lossy().into_owned()
    }
}

/// 走査の結果。
#[derive(Debug, Default)]
pub struct ReplaceScan {
    /// 相対パス順に並ぶ、内容が変わるファイル。
    pub(crate) files: Vec<ScannedFile>,
    /// 一致があるか。`files` が空でこの値が `true` なら、すべての一致が置き換えで変わらない。
    pub(crate) matched: bool,
}

/// 置き換えの一覧を作れない理由。どの理由でも、文書とファイルは変更しない。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectReplaceError {
    /// 正規表現を照合できない。`label` は、行が長すぎるファイル。
    Regex {
        label: Option<String>,
        error: RegexError,
    },
    /// ファイルかディレクトリを読めない。読み飛ばすと、一部だけの置き換えになる。
    Unreadable {
        label: String,
        message: String,
    },
    /// 除外の規則を解析できない。無視して走査すると、除外するはずのファイルも置き換える。
    IgnoreRules {
        message: String,
    },
    /// 大きすぎるファイルの行が長く、一致の有無を確かめられない。
    LineTooLong {
        label: String,
        limit: usize,
    },
    TooManyFiles {
        limit: usize,
    },
    TooManyMatches {
        limit: usize,
    },
    /// ファイルか置き換え後の内容が大きすぎる。
    FileTooLarge {
        label: String,
        limit: usize,
    },
    /// 置き換え前と置き換え後の内容の合計が大きすぎる。
    TotalTooLarge {
        limit: usize,
    },
    /// 正規表現のキャプチャを展開した文字列の合計が大きすぎる。
    ExpansionTooLarge {
        limit: usize,
    },
    Canceled,
}

impl fmt::Display for ProjectReplaceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        const MIB: usize = 1024 * 1024;
        match self {
            Self::Regex { label: None, error } => write!(f, "{error}"),
            Self::Regex {
                label: Some(label),
                error,
            } => write!(f, "{label}: {error}"),
            Self::Unreadable { label, message } => write!(f, "{label}: cannot read: {message}"),
            Self::IgnoreRules { message } => write!(f, "invalid ignore rules: {message}"),
            Self::LineTooLong { label, limit } => write!(
                f,
                "{label}: a line is longer than {} MiB and cannot be searched",
                limit / MIB
            ),
            Self::TooManyFiles { limit } => write!(f, "more than {limit} files would change"),
            Self::TooManyMatches { limit } => write!(f, "more than {limit} matches"),
            Self::FileTooLarge { label, limit } => {
                write!(f, "{label}: file is larger than {} MiB", limit / MIB)
            }
            Self::TotalTooLarge { limit } => write!(
                f,
                "the files are larger than {} MiB in total before and after replacing",
                limit / MIB
            ),
            Self::ExpansionTooLarge { limit } => write!(
                f,
                "the expanded replacement is larger than {} MiB",
                limit / MIB
            ),
            Self::Canceled => f.write_str("canceled"),
        }
    }
}

impl std::error::Error for ProjectReplaceError {}

fn unreadable(label: String, error: &io::Error) -> ProjectReplaceError {
    ProjectReplaceError::Unreadable {
        label,
        message: error.to_string(),
    }
}

/// `request` のルート以下のすべてのファイルと、開いている文書を走査する。対象のファイルは
/// プロジェクトGrepと同じで、大きさで読み飛ばさない。バイナリとUTF-8でないファイルは除く。
pub(crate) fn scan_project(
    request: &ReplaceScanRequest,
    cancel: &AtomicBool,
) -> Result<ReplaceScan, ProjectReplaceError> {
    let ReplaceScanRequest {
        root,
        spec,
        documents,
    } = request;
    let matcher = SubstituteMatcher::new(spec)
        .map_err(|error| ProjectReplaceError::Regex { label: None, error })?;
    let root_label = || root.display().to_string();
    // グローバルの除外の規則（`core.excludesFile`）の解析エラーは、走査ではログに出るだけで
    // 返らないため、先に読み込んで確かめる。
    if let (_, Some(error)) = GitignoreBuilder::new(root).build_global() {
        return Err(ProjectReplaceError::IgnoreRules {
            message: error.to_string(),
        });
    }
    let walk = walk(root).map_err(|error| ProjectReplaceError::Unreadable {
        label: root_label(),
        message: error.to_string(),
    })?;
    let canonical_root = root
        .canonicalize()
        .map_err(|error| unreadable(root_label(), &error))?;
    let mut scan = Scan {
        matcher,
        regex: spec.regex,
        cancel,
        result: ReplaceScan::default(),
        matches: 0,
        expanded: 0,
        total: 0,
    };
    let mut scanned = HashSet::new();

    for entry in walk {
        if cancel.load(Ordering::Relaxed) {
            return Err(ProjectReplaceError::Canceled);
        }
        let entry = entry.map_err(|error| {
            // ルートより上位の除外の規則の誤りは、項目ではなくエラーとして届く。
            let message = error.to_string();
            if error.io_error().is_some() {
                ProjectReplaceError::Unreadable {
                    label: root_label(),
                    message,
                }
            } else {
                ProjectReplaceError::IgnoreRules { message }
            }
        })?;
        // ルート以下の除外の規則の誤りは、そのディレクトリの項目に添えて届く。
        if let Some(error) = entry.error() {
            return Err(ProjectReplaceError::IgnoreRules {
                message: error.to_string(),
            });
        }
        if !is_file(&entry) {
            continue;
        }
        let Ok(relative) = entry.path().strip_prefix(root) else {
            continue;
        };
        // ルート内を指すリンクは、リンク先を走査するときに扱う。ルートの外を指すリンクは、編集の
        // 計画で拒否できるように対象に含める。
        if entry.path_is_symlink() && normalize_path(entry.path()).starts_with(&canonical_root) {
            continue;
        }
        // パスの解決はファイルシステムを参照するため、同じファイルを指す可能性がある場合だけ
        // 解決する。
        let may_be_open = documents.iter().any(|document| {
            entry.path_is_symlink()
                || document
                    .canonical_path
                    .file_name()
                    .is_some_and(|name| name.eq_ignore_ascii_case(entry.file_name()))
        });
        let open = may_be_open
            .then(|| normalize_path(entry.path()))
            .and_then(|canonical| {
                documents
                    .iter()
                    .find(|document| document.canonical_path == canonical)
            });
        match open {
            Some(document) => {
                if scanned.insert(document.id) {
                    scan.document(entry.path(), relative, document)?;
                }
            }
            None => scan.disk_file(entry.path(), relative)?,
        }
    }

    // まだディスクにない文書は走査に現れないため、保存すると走査の対象になるものを加える。
    for document in documents {
        if scanned.contains(&document.id) || document.canonical_path.exists() {
            continue;
        }
        let Ok(relative) = document.canonical_path.strip_prefix(&canonical_root) else {
            continue;
        };
        if !is_excluded(&canonical_root, relative) {
            scan.document(&document.canonical_path, relative, document)?;
        }
    }

    scan.result
        .files
        .sort_by(|a, b| a.relative.cmp(&b.relative));
    Ok(scan.result)
}

struct Scan<'a> {
    matcher: SubstituteMatcher<'a>,
    regex: bool,
    cancel: &'a AtomicBool,
    result: ReplaceScan,
    /// これまでに見つけた一致の数。
    matches: usize,
    /// 正規表現で展開した文字列の合計（バイト）。
    expanded: usize,
    /// 置き換えるファイルの、前後の内容の合計（バイト）。
    total: usize,
}

impl Scan<'_> {
    fn document(
        &mut self,
        path: &Path,
        relative: &Path,
        document: &ScanDocument,
    ) -> Result<(), ProjectReplaceError> {
        let snapshot = &document.snapshot;
        let final_line_break = document.format.final_line_break(snapshot.is_empty());
        // 上限を超える文書は、全文を複製せずに確かめる。
        if snapshot.byte_len().0 > MULTI_FILE_EDIT_FILE_SIZE_LIMIT {
            let reader = ChunkReader {
                chunks: snapshot.chunks().chain([final_line_break]),
                rest: &[],
            };
            return self.reject_large_match(relative, reader);
        }
        // 編集の計画と同じ、保存される内容で位置を表す。
        let mut text = snapshot.slice_to_string(ByteOffset::ZERO..snapshot.byte_len());
        text.push_str(final_line_break);
        if text.contains('\0') {
            return Ok(());
        }
        let source = EditSource::Document {
            id: document.id,
            revision: document.revision,
        };
        let line_break = document.format.final_line_break(false);
        self.text(path, relative, &text, line_break, source)
    }

    fn disk_file(&mut self, path: &Path, relative: &Path) -> Result<(), ProjectReplaceError> {
        let label = || relative.to_string_lossy().into_owned();
        let limit = MULTI_FILE_EDIT_FILE_SIZE_LIMIT as u64;
        let mut file = match File::open(path) {
            Ok(file) => file,
            // 走査の途中で削除されたファイルには、置き換える内容がない。
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(unreadable(label(), &error)),
        };
        let size = file
            .metadata()
            .map_err(|error| unreadable(label(), &error))?
            .len();
        let mut bytes = Vec::new();
        (&mut file)
            .take(BINARY_PROBE_LEN)
            .read_to_end(&mut bytes)
            .map_err(|error| unreadable(label(), &error))?;
        if bytes.contains(&0) {
            return Ok(());
        }
        if size <= limit {
            // 開いた後に大きくなっても、上限を超えて読み込まない。
            let rest = limit + 1 - bytes.len() as u64;
            file.take(rest)
                .read_to_end(&mut bytes)
                .map_err(|error| unreadable(label(), &error))?;
        }
        if size > limit || bytes.len() as u64 > limit {
            let file = File::open(path).map_err(|error| unreadable(label(), &error))?;
            return self.reject_large_match(relative, file);
        }
        if bytes.contains(&0) {
            return Ok(());
        }
        let fingerprint = FileFingerprint::from_bytes(&bytes, None);
        let Ok(text) = String::from_utf8(bytes) else {
            return Ok(());
        };
        let source = EditSource::Disk {
            byte_len: fingerprint.byte_len,
            content_hash: fingerprint.content_hash,
        };
        let line_break = FileFormat::default().final_line_break(false);
        self.text(path, relative, &text, line_break, source)
    }

    /// 置き換えられない大きさの内容に一致があれば、エラーにする。
    fn reject_large_match(
        &self,
        relative: &Path,
        content: impl Read,
    ) -> Result<(), ProjectReplaceError> {
        if self.large_content_matches(relative, content)? {
            return Err(ProjectReplaceError::FileTooLarge {
                label: relative.to_string_lossy().into_owned(),
                limit: MULTI_FILE_EDIT_FILE_SIZE_LIMIT,
            });
        }
        Ok(())
    }

    /// 置き換えられない大きさの内容に一致があるか。全体をメモリに載せず、一定の大きさずつ読んで
    /// 1行ずつ確かめる。バイナリとUTF-8でない内容は `false`。長すぎる行があって一致の有無を
    /// 確かめられない場合はエラー。
    fn large_content_matches(
        &self,
        relative: &Path,
        mut content: impl Read,
    ) -> Result<bool, ProjectReplaceError> {
        let label = || relative.to_string_lossy().into_owned();
        let mut chunk = vec![0; LARGE_FILE_CHUNK_LEN];
        let mut line = Vec::new();
        let mut number = 0;
        // 上限より長い行の、残りを読み飛ばしている。
        let mut skipping = false;
        let mut too_long = false;
        let mut matched = false;
        // 正規表現で照合できない行。後ろでバイナリと分かれば無視する。
        let mut failure = None;
        // UTF-8でない行は `false`。
        let mut check = |number: usize, line: &[u8]| {
            let Ok(text) = std::str::from_utf8(line) else {
                return false;
            };
            if !matched && failure.is_none() {
                match self.matcher.matches_line(number, line_content(text)) {
                    Ok(found) => matched = found,
                    Err(error) => failure = Some(error),
                }
            }
            true
        };
        loop {
            if self.cancel.load(Ordering::Relaxed) {
                return Err(ProjectReplaceError::Canceled);
            }
            let read = match content.read(&mut chunk) {
                Ok(0) => break,
                Ok(read) => read,
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(error) => return Err(unreadable(label(), &error)),
            };
            if chunk[..read].contains(&0) {
                return Ok(false);
            }
            for piece in chunk[..read].split_inclusive(|&byte| byte == b'\n') {
                if !skipping && line.len() + piece.len() > LARGE_FILE_LINE_LIMIT {
                    (skipping, too_long) = (true, true);
                    line.clear();
                }
                if !skipping {
                    line.extend_from_slice(piece);
                }
                if piece.ends_with(b"\n") {
                    if !skipping && !check(number, &line) {
                        return Ok(false);
                    }
                    line.clear();
                    skipping = false;
                    number += 1;
                }
            }
        }
        if !line.is_empty() && !check(number, &line) {
            return Ok(false);
        }
        match failure {
            Some(error) => Err(ProjectReplaceError::Regex {
                label: Some(label()),
                error,
            }),
            None if !matched && too_long => Err(ProjectReplaceError::LineTooLong {
                label: label(),
                limit: LARGE_FILE_LINE_LIMIT,
            }),
            None => Ok(matched),
        }
    }

    /// `text`（保存される内容）の置き換えを集める。`line_break` は、空の内容へ挿入するときに
    /// 末尾へ付ける改行。
    fn text(
        &mut self,
        path: &Path,
        relative: &Path,
        text: &str,
        line_break: &str,
        source: EditSource,
    ) -> Result<(), ProjectReplaceError> {
        let label = || relative.to_string_lossy().into_owned();
        let snapshot = TextBuffer::from_text(text).snapshot();
        let lines = 0..snapshot.buffer().line_count();
        let too_many = ProjectReplaceError::TooManyMatches {
            limit: MULTI_FILE_EDIT_COUNT_LIMIT,
        };
        let remaining = MULTI_FILE_EDIT_COUNT_LIMIT - self.matches;
        let found = match self.matcher.find(&snapshot, lines, remaining, self.cancel) {
            SubstituteMatchResult::Matched { matches, .. } => matches,
            SubstituteMatchResult::TooMany { .. } => return Err(too_many),
            SubstituteMatchResult::TooLarge { limit } => {
                return Err(ProjectReplaceError::ExpansionTooLarge { limit });
            }
            SubstituteMatchResult::Failed(error) => {
                return Err(ProjectReplaceError::Regex {
                    label: Some(label()),
                    error,
                });
            }
            SubstituteMatchResult::Canceled => return Err(ProjectReplaceError::Canceled),
        };
        self.matches += found.len();
        self.result.matched |= !found.is_empty();
        if self.regex {
            self.expanded += found
                .iter()
                .map(|found| found.new_text.len())
                .sum::<usize>();
            if self.expanded > SUBSTITUTE_EXPANSION_LIMIT {
                return Err(ProjectReplaceError::ExpansionTooLarge {
                    limit: SUBSTITUTE_EXPANSION_LIMIT,
                });
            }
        }
        let changes: Vec<_> = found
            .into_iter()
            .filter(|found| text[found.range.start.0..found.range.end.0] != *found.new_text)
            .collect();
        if changes.is_empty() {
            return Ok(());
        }

        if self.result.files.len() == MULTI_FILE_EDIT_FILE_LIMIT {
            return Err(ProjectReplaceError::TooManyFiles {
                limit: MULTI_FILE_EDIT_FILE_LIMIT,
            });
        }
        // 本文のある文書は改行で終わる形で保存するため、空の内容への挿入には改行を付ける。
        // 付けても保存できない内容は、ADR-0051の計画の作成が全体を中止する。
        let terminator = match changes.last() {
            Some(last) if text.is_empty() && !last.new_text.ends_with('\n') => line_break,
            _ => "",
        };
        let removed: usize = changes
            .iter()
            .map(|change| change.range.end.0 - change.range.start.0)
            .sum();
        let added: usize = changes.iter().map(|change| change.new_text.len()).sum();
        let after = text.len() - removed + added + terminator.len();
        if text.len().max(after) > MULTI_FILE_EDIT_FILE_SIZE_LIMIT {
            return Err(ProjectReplaceError::FileTooLarge {
                label: label(),
                limit: MULTI_FILE_EDIT_FILE_SIZE_LIMIT,
            });
        }
        self.total += text.len() + after;
        if self.total > MULTI_FILE_EDIT_TOTAL_SIZE_LIMIT {
            return Err(ProjectReplaceError::TotalTooLarge {
                limit: MULTI_FILE_EDIT_TOTAL_SIZE_LIMIT,
            });
        }
        let mut edits: Vec<TextEdit> = changes
            .into_iter()
            .map(|change| TextEdit::new(change.range, &*change.new_text))
            .collect();
        // 抜粋には、末尾に付ける改行を含めない。
        let samples = samples(text, &edits);
        if let Some(last) = edits.last_mut() {
            last.new_text.push_str(terminator);
        }
        self.result.files.push(ScannedFile {
            path: path.to_path_buf(),
            relative: relative.to_path_buf(),
            canonical_path: normalize_path(path),
            samples,
            edits,
            source,
        });
        Ok(())
    }
}

/// 文書の内容を、連結せずに先頭から読む。
struct ChunkReader<'a, I> {
    chunks: I,
    /// 読んでいるチャンクの残り。
    rest: &'a [u8],
}

impl<'a, I: Iterator<Item = &'a str>> Read for ChunkReader<'a, I> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        while self.rest.is_empty() {
            let Some(chunk) = self.chunks.next() else {
                return Ok(0);
            };
            self.rest = chunk.as_bytes();
        }
        self.rest.read(buffer)
    }
}

/// `edits`（開始順）がある先頭の [`SAMPLE_LINES`] 行の、前後の抜粋。
fn samples(text: &str, edits: &[TextEdit]) -> Vec<ReplaceSample> {
    let mut samples = Vec::new();
    let mut edits = edits.iter().peekable();
    let mut start = 0;
    // 空の内容にも、挿入できる行が1行ある。
    let lines = text
        .split_inclusive('\n')
        .chain(text.is_empty().then_some(""));
    for (number, raw) in lines.enumerate() {
        if samples.len() == SAMPLE_LINES || edits.peek().is_none() {
            break;
        }
        let line = line_content(raw);
        let mut after = String::new();
        let mut copied = 0;
        let mut removed = Vec::new();
        let mut added = Vec::new();
        // 一致は行をまたがないため、行末までに始まる置き換えはこの行のものになる。
        while let Some(edit) = edits.next_if(|edit| edit.range.start.0 <= start + line.len()) {
            let range = edit.range.start.0 - start..edit.range.end.0 - start;
            after.push_str(&line[copied..range.start]);
            added.push(after.len()..after.len() + edit.new_text.len());
            after.push_str(&edit.new_text);
            copied = range.end;
            removed.push(range);
        }
        if !removed.is_empty() {
            after.push_str(&line[copied..]);
            samples.push(ReplaceSample {
                line: number + 1,
                before: excerpt(line, &removed),
                after: excerpt(&after, &added),
            });
        }
        start += raw.len();
    }
    samples
}

/// `line` のうち、`changed`（開始順で重ならない）の最初の範囲が見える部分を切り出す。
fn excerpt(line: &str, changed: &[Range<usize>]) -> ReplaceExcerpt {
    let shown = without_outer_blanks(line);
    let first = changed.first().map_or(line.len(), |range| range.start);
    let mut start = shown.start.min(first);
    let end = changed
        .last()
        .map_or(shown.end, |range| shown.end.max(range.end))
        .max(first);
    let head = &line[start..first];
    let context = fitting_len(head.graphemes(true).rev(), SAMPLE_CONTEXT_COLUMNS);
    let cut_head = context < head.len();
    if cut_head {
        start = first - context;
    }
    let shown_end = start + fitting_len(line[start..end].graphemes(true), SAMPLE_COLUMNS);

    let mut text = String::from(if cut_head { "…" } else { "" });
    let offset = text.len();
    // タブなどの制御文字は1行の一覧に表示できないため、同じバイト数の空白にする。
    text.extend(
        line[start..shown_end]
            .chars()
            .map(|ch| if ch.is_ascii_control() { ' ' } else { ch }),
    );
    if shown_end < end {
        text.push('…');
    }
    let highlights = changed
        .iter()
        .filter_map(|range| {
            let from = range.start.clamp(start, shown_end);
            let to = range.end.clamp(start, shown_end);
            (from < to).then(|| offset + from - start..offset + to - start)
        })
        .collect();
    ReplaceExcerpt { text, highlights }
}
