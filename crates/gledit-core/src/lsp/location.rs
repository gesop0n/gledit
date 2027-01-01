//! 位置を返すリクエスト（定義、参照、型定義、実装）の応答の解釈（ADR-0024、ADR-0030）。

use std::collections::HashSet;
use std::path::PathBuf;

use serde_json::Value;

use super::path_from_file_uri;

/// 保持する候補の上限。参照が非常に多いシンボルでも、一覧の表示と絞り込みを止めない。
const LOCATION_LIMIT: usize = 2_000;

/// 候補の位置。列はUTF-16コード単位。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct LocationTarget {
    pub(crate) path: PathBuf,
    pub(crate) line: usize,
    pub(crate) utf16_col: usize,
}

/// 応答から取り出した候補。
#[derive(Debug)]
pub(crate) struct Locations {
    pub(crate) targets: Vec<LocationTarget>,
    /// 上限を超えた候補を除いた。
    pub(crate) truncated: bool,
}

/// `null`、`Location`、`Location[]`、`LocationLink[]` を、届いた順の候補の位置にする。
/// ローカルのファイルではない位置と、解釈できない要素は除き、同じ位置は最初の1件だけを残す。
/// 残った候補は、先頭から [`LOCATION_LIMIT`] 件までにする。
pub(crate) fn parse_locations(result: &Value) -> Locations {
    let locations = match result {
        Value::Array(locations) => locations.as_slice(),
        location => std::slice::from_ref(location),
    };
    let mut seen = HashSet::new();
    let mut candidates = locations
        .iter()
        .filter_map(target)
        .filter(|target| seen.insert(target.clone()));
    let targets = candidates.by_ref().take(LOCATION_LIMIT).collect();
    let truncated = candidates.next().is_some();
    Locations { targets, truncated }
}

fn target(location: &Value) -> Option<LocationTarget> {
    // `LocationLink` は、対象の全体ではなく名前の位置へ移る。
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
    Some(LocationTarget {
        path: path_from_file_uri(uri.as_str()?)?,
        line: number("line")?,
        utf16_col: number("character")?,
    })
}
