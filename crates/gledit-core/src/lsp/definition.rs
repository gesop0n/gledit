//! `textDocument/definition` の応答の解釈（ADR-0024）。

use std::collections::HashSet;
use std::path::PathBuf;

use serde_json::Value;

use super::path_from_file_uri;

/// 定義の位置。列はUTF-16コード単位。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct DefinitionTarget {
    pub(crate) path: PathBuf,
    pub(crate) line: usize,
    pub(crate) utf16_col: usize,
}

/// `null`、`Location`、`Location[]`、`LocationLink[]` を、届いた順の定義の位置にする。
/// ローカルのファイルではない定義と、解釈できない要素は除き、同じ位置は最初の1件だけを残す。
pub(crate) fn parse_definitions(result: &Value) -> Vec<DefinitionTarget> {
    let locations = match result {
        Value::Array(locations) => locations.as_slice(),
        location => std::slice::from_ref(location),
    };
    let mut seen = HashSet::new();
    locations
        .iter()
        .filter_map(target)
        .filter(|target| seen.insert(target.clone()))
        .collect()
}

fn target(location: &Value) -> Option<DefinitionTarget> {
    // `LocationLink` は、定義の全体ではなく名前の位置へ移る。
    let (uri, range) = match location.get("targetUri") {
        Some(uri) => (
            uri,
            location
                .get("targetSelectionRange")
                .or_else(|| location.get("targetRange"))?,
        ),
        None => (location.get("uri")?, location.get("range")?),
    };
    let start = range.get("start")?;
    let number = |name| usize::try_from(start.get(name)?.as_u64()?).ok();
    Some(DefinitionTarget {
        path: path_from_file_uri(uri.as_str()?)?,
        line: number("line")?,
        utf16_col: number("character")?,
    })
}
