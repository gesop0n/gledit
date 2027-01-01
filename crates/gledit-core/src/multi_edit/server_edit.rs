//! 言語サーバーが返した置き換え（ADR-0056）を適用する条件。
//!
//! サーバーは、要求を受け取った時点の内容の位置で置き換えを返す。リンクなどの別の表記は
//! パスを解決するまで同じファイルと分からないため、条件は計画を作るスレッドで確かめる。

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::{FileIdentity, FileStamp, MultiFileEditError, read_limited};
use crate::file_io::{FileFingerprint, normalize_path};
use crate::lsp::{LspServerId, ServerGeneration};
use crate::{DocumentId, DocumentRevision};

/// 開いている文書の本文と、言語サーバーが置き換えの位置を決めた内容の関係。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ServerCopy {
    /// 現在の本文を、`version` としてサーバーへ送っている。
    Current { version: i32 },
    /// サーバーへ本文を送っていないためディスクの内容を指し、現在の本文に未保存の変更はない。
    Disk,
    /// サーバーへ本文を送っておらず、ディスクの内容が本文と食い違う。削除された場合を含む。
    Diverged,
    /// 要求した後に本文が変わったか、要求した後に開いた。
    ChangedSinceRequest,
    /// サーバーが知らない未保存の変更がある。
    Unsaved,
    /// サーバーが持つ本文が、現在の本文より古い。
    Outdated,
}

/// 置き換えを要求した文書と、要求を受け取ったサーバー。
#[derive(Debug, Clone)]
pub(crate) struct Requester {
    pub(crate) server: LspServerId,
    pub(crate) generation: ServerGeneration,
    pub(crate) document: DocumentId,
    /// 要求した時点の本文のバージョン。
    pub(crate) revision: DocumentRevision,
    /// 要求した時点の、解決した表記。
    pub(crate) path: PathBuf,
}

/// 言語サーバーが返した置き換えの前提。
#[derive(Debug, Default)]
pub(crate) struct ServerEdit {
    /// サーバーが前提にした文書のバージョン。キーは、[`super::FileEdits`] のパス。
    pub(crate) versions: HashMap<PathBuf, i32>,
    /// 開いている文書ごとの状態。ない文書は、要求した後に開いたものとして扱う。
    pub(crate) documents: HashMap<DocumentId, ServerCopy>,
    /// サーバーが置き換えの位置を決めた時点の、置き換える対象。`None` は照合しない。
    pub(crate) snapshots: Option<Arc<FileSnapshots>>,
    /// 適用するまで状態を確かめる要求元。
    pub(crate) requester: Option<Requester>,
}

impl ServerEdit {
    /// `specified` のパスで指定された置き換えを、開いている `document` へ適用できるかを
    /// 確かめる。`path` は解決した表記。
    pub(super) fn check_open(
        &self,
        document: DocumentId,
        specified: &Path,
        path: &Path,
    ) -> Result<(), MultiFileEditError> {
        let path = || path.to_path_buf();
        match self.documents.get(&document) {
            Some(&ServerCopy::Current { version }) => match self.versions.get(specified) {
                Some(&expected) if expected != version => {
                    Err(MultiFileEditError::OldServerVersion(path()))
                }
                _ => Ok(()),
            },
            // 本文を送っていない文書のバージョンは、サーバーの前提を確かめられない。
            Some(ServerCopy::Disk) if self.versions.contains_key(specified) => {
                Err(MultiFileEditError::OldServerVersion(path()))
            }
            Some(ServerCopy::Disk) => Ok(()),
            Some(ServerCopy::Diverged) => Err(MultiFileEditError::ExternalChange(path())),
            Some(ServerCopy::Unsaved) => Err(MultiFileEditError::UnsavedChanges(path())),
            Some(ServerCopy::Outdated) => Err(MultiFileEditError::OutdatedServerText(path())),
            Some(ServerCopy::ChangedSinceRequest) | None => {
                Err(MultiFileEditError::ChangedSinceRequest(path()))
            }
        }
    }

    /// `specified` が、サーバーが置き換えの位置を決めた時点と同じ `path` に解決されることを
    /// 確かめる。開いている文書を指すリンクへの差し替えも拒否できるように、開いているかどうかで
    /// 分ける前に呼ぶ。
    pub(super) fn check_resolution(
        &self,
        specified: &Path,
        path: &Path,
    ) -> Result<(), MultiFileEditError> {
        let Some(snapshots) = &self.snapshots else {
            return Ok(());
        };
        let same = snapshots
            .0
            .get(specified)
            .is_some_and(|snapshot| snapshot.path == path);
        if same {
            Ok(())
        } else {
            Err(MultiFileEditError::ExternalChange(specified.to_path_buf()))
        }
    }

    /// 開いていないファイルが、サーバーが位置を決めた時点のままであることを確かめる。
    pub(super) fn check_unopened(
        &self,
        specified: &Path,
        path: &Path,
        stamp: &FileStamp,
        fingerprint: &FileFingerprint,
    ) -> Result<(), MultiFileEditError> {
        let Some(snapshots) = &self.snapshots else {
            return Ok(());
        };
        let unchanged = snapshots
            .0
            .get(specified)
            .and_then(|snapshot| snapshot.content.as_ref())
            .is_some_and(|(recorded, content)| recorded == stamp && content == fingerprint);
        if unchanged {
            Ok(())
        } else {
            Err(MultiFileEditError::ExternalChange(path.to_path_buf()))
        }
    }
}

/// 置き換える対象の、ある時点の状態。言語サーバーの置き換えを適用する前に、指定したパスが
/// 同じファイルを指し、開いていないファイルの内容が変わっていないことを確かめる。
#[derive(Debug, Default)]
pub struct FileSnapshots(HashMap<PathBuf, FileSnapshot>);

#[derive(Debug)]
struct FileSnapshot {
    /// リンクを解決した表記。ファイルがない場合も記録する。
    path: PathBuf,
    /// 読み込んだ内容。開いている文書のファイル、プロジェクトの外、通常のファイルとして
    /// 読めない対象と、大きさの上限を超える対象は持たない。
    content: Option<(FileStamp, FileFingerprint)>,
}

impl FileSnapshots {
    /// `specified` の内容を読み込んだかどうか。
    #[cfg(test)]
    pub(crate) fn has_content(&self, specified: &Path) -> bool {
        self.0
            .get(specified)
            .is_some_and(|snapshot| snapshot.content.is_some())
    }

    /// `targets` のパスが指すファイルを記録する。内容は、解決した表記が `root` の中にあり、
    /// `open`（開いている文書のパス）のどれとも同じファイルでない場合だけ読み込む。
    pub(crate) fn take(root: &Path, targets: Vec<PathBuf>, open: Vec<PathBuf>) -> Self {
        let root = normalize_path(root);
        // 別名のリンクも同じファイルと分かるように、実体と解決した表記で照合する。
        let open: HashSet<FileIdentity> = open
            .iter()
            .flat_map(|path| {
                let path = normalize_path(path);
                [FileIdentity::of(&path), FileIdentity::Path(path)]
            })
            .collect();
        let is_open = |path: &Path| {
            open.contains(&FileIdentity::of(path))
                || open.contains(&FileIdentity::Path(path.to_path_buf()))
        };
        let read = |path: &Path| {
            // FIFOなどは、開くと読み込みが終わらないことがある。
            let metadata = fs::symlink_metadata(path)
                .ok()
                .filter(fs::Metadata::is_file)?;
            let stamp = FileStamp::of(&metadata);
            let bytes = read_limited(path, metadata.len()).ok()?;
            let fingerprint = FileFingerprint::from_bytes(&bytes, stamp.modified);
            Some((stamp, fingerprint))
        };
        Self(
            targets
                .into_iter()
                .map(|specified| {
                    let path = normalize_path(&specified);
                    let content = (path.starts_with(&root) && !is_open(&path))
                        .then(|| read(&path))
                        .flatten();
                    (specified, FileSnapshot { path, content })
                })
                .collect(),
        )
    }
}
