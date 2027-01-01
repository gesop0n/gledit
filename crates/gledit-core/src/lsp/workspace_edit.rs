//! `WorkspaceEdit` の解釈（ADR-0056）。

use std::collections::HashSet;
use std::path::PathBuf;

use serde_json::Value;

use super::path_from_file_uri;
use crate::multi_edit::{Utf16Edit, Utf16Position};

/// 1つの文書への置き換え。
#[derive(Debug)]
pub(crate) struct DocumentEdit {
    pub(crate) path: PathBuf,
    /// サーバーが置き換えの前提にした文書のバージョン。
    pub(crate) version: Option<i32>,
    pub(crate) edits: Vec<Utf16Edit>,
}

/// `WorkspaceEdit` の全体を適用しない理由。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WorkspaceEditError {
    ResourceOperation,
    NotAFile,
    RepeatedDocument,
    Invalid,
}

impl WorkspaceEditError {
    /// ステータスバーに表示する理由。
    pub(crate) fn reason(self) -> &'static str {
        match self {
            Self::ResourceOperation => "it creates, renames, or deletes files",
            Self::NotAFile => "it edits a document that is not a local file",
            Self::RepeatedDocument => "it lists the same document twice",
            Self::Invalid => "the server returned an invalid edit",
        }
    }
}

/// 文書ごとの置き換え。置き換えのない文書は含まない。`null` は置き換えなしとして扱う。
pub(crate) fn parse_workspace_edit(value: &Value) -> Result<Vec<DocumentEdit>, WorkspaceEditError> {
    if value.is_null() {
        return Ok(Vec::new());
    }
    let object = value.as_object().ok_or(WorkspaceEditError::Invalid)?;
    let field = |name| object.get(name).filter(|value| !value.is_null());
    // 両方ある場合は、文書のバージョンを持つ `documentChanges` を使う。
    let mut documents = match (field("documentChanges"), field("changes")) {
        (Some(changes), _) => document_changes(changes)?,
        (None, Some(changes)) => changes_by_uri(changes)?,
        (None, None) => Vec::new(),
    };
    documents.retain(|document| !document.edits.is_empty());
    Ok(documents)
}

fn document_changes(value: &Value) -> Result<Vec<DocumentEdit>, WorkspaceEditError> {
    let changes = value.as_array().ok_or(WorkspaceEditError::Invalid)?;
    // `kind` を持つ要素は、ファイルの作成、名前の変更、削除。
    if changes.iter().any(|change| change.get("kind").is_some()) {
        return Err(WorkspaceEditError::ResourceOperation);
    }
    let mut seen = HashSet::new();
    changes
        .iter()
        .map(|change| {
            let document = change
                .get("textDocument")
                .ok_or(WorkspaceEditError::Invalid)?;
            let path = file_path(
                document
                    .get("uri")
                    .and_then(Value::as_str)
                    .ok_or(WorkspaceEditError::Invalid)?,
            )?;
            // 2件目の位置は1件目を適用した後の本文を指すため、同時の置き換えにまとめられない。
            if !seen.insert(path.clone()) {
                return Err(WorkspaceEditError::RepeatedDocument);
            }
            let version = match document.get("version") {
                None | Some(Value::Null) => None,
                Some(version) => Some(
                    version
                        .as_i64()
                        .and_then(|version| i32::try_from(version).ok())
                        .ok_or(WorkspaceEditError::Invalid)?,
                ),
            };
            Ok(DocumentEdit {
                path,
                version,
                edits: text_edits(change.get("edits"))?,
            })
        })
        .collect()
}

fn changes_by_uri(value: &Value) -> Result<Vec<DocumentEdit>, WorkspaceEditError> {
    value
        .as_object()
        .ok_or(WorkspaceEditError::Invalid)?
        .iter()
        .map(|(uri, edits)| {
            Ok(DocumentEdit {
                path: file_path(uri)?,
                version: None,
                edits: text_edits(Some(edits))?,
            })
        })
        .collect()
}

fn file_path(uri: &str) -> Result<PathBuf, WorkspaceEditError> {
    path_from_file_uri(uri).ok_or(WorkspaceEditError::NotAFile)
}

fn text_edits(value: Option<&Value>) -> Result<Vec<Utf16Edit>, WorkspaceEditError> {
    value
        .and_then(Value::as_array)
        .ok_or(WorkspaceEditError::Invalid)?
        .iter()
        .map(|edit| {
            let range = edit.get("range").ok_or(WorkspaceEditError::Invalid)?;
            Ok(Utf16Edit {
                range: position(range.get("start"))?..position(range.get("end"))?,
                new_text: edit
                    .get("newText")
                    .and_then(Value::as_str)
                    .ok_or(WorkspaceEditError::Invalid)?
                    .to_string(),
            })
        })
        .collect()
}

/// LSPの `uinteger`（上限は `2^31 - 1`）に収まらない行と列は、別の位置に丸めずに拒否する。
fn position(value: Option<&Value>) -> Result<Utf16Position, WorkspaceEditError> {
    let value = value.ok_or(WorkspaceEditError::Invalid)?;
    let number = |name| {
        value
            .get(name)
            .and_then(Value::as_u64)
            .and_then(|number| i32::try_from(number).ok())
            .and_then(|number| usize::try_from(number).ok())
            .ok_or(WorkspaceEditError::Invalid)
    };
    Ok(Utf16Position {
        line: number("line")?,
        character: number("character")?,
    })
}
