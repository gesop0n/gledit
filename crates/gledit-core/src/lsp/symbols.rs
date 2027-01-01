//! `textDocument/documentSymbol` の応答（ADR-0045）と `workspace/symbol` の応答（ADR-0053）を、
//! 出現順の平坦な候補にする。

use std::path::Path;

use serde_json::Value;

use super::{LocationTarget, path_from_file_uri, single_line};
use crate::buffer::TextBuffer;

/// 保持する候補の上限。
const SYMBOL_LIMIT: usize = 2_000;

/// シンボル名と、親の名前をつないだ文字列の、それぞれの上限（文字数）。親の名前は子の数だけ
/// 複製するため、上限がないと応答の大きさの何倍ものメモリを確保する。
const NAME_CHAR_LIMIT: usize = 256;

/// `SymbolKind` の1から順の短い表記。
const KIND_LABELS: [&str; 26] = [
    "file", "mod", "ns", "pkg", "class", "method", "prop", "field", "ctor", "enum", "iface", "fn",
    "var", "const", "str", "num", "bool", "array", "obj", "key", "null", "member", "struct",
    "event", "op", "type",
];

/// 候補の1件。列はUTF-16コード単位。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Symbol {
    pub(crate) name: String,
    /// 種別の短い表記。
    pub(crate) kind: &'static str,
    /// 親のシンボル名。階層形式では、外側から順に `::` でつなぐ。
    pub(crate) container: Option<String>,
    pub(crate) line: usize,
    pub(crate) utf16_col: usize,
}

/// 応答から取り出した候補。
#[derive(Debug, Default)]
pub(crate) struct DocumentSymbols {
    pub(crate) symbols: Vec<Symbol>,
    /// 上限を超えた候補を除いた。
    pub(crate) truncated: bool,
}

/// `DocumentSymbol[]` か `SymbolInformation[]` を、届いた順の候補にする。階層は親を先にして
/// 深さ優先でたどる。`null` など配列でない応答は空になる。名前か位置がないシンボルと、
/// `document` 以外のファイルを指す `SymbolInformation` は除く。残った候補は、先頭から
/// [`SYMBOL_LIMIT`] 件までにする。名前と親の名前は、先頭から [`NAME_CHAR_LIMIT`] 文字までにする。
/// `DocumentSymbol` の位置は `selectionRange` の開始とし、それがないか `buffer` の外を指すときは
/// `range` の開始とする。
pub(crate) fn parse_document_symbols(
    result: &Value,
    document: &Path,
    buffer: &TextBuffer,
) -> DocumentSymbols {
    let mut found = DocumentSymbols::default();
    for item in elements(Some(result)) {
        if found.truncated {
            break;
        }
        match item.get("location") {
            Some(location) => found.push_flat(item, location, document),
            None => found.push_tree(item, None, buffer),
        }
    }
    found
}

/// ワークスペースシンボルの候補の1件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorkspaceSymbol {
    pub(crate) name: String,
    /// 種別の短い表記。
    pub(crate) kind: &'static str,
    /// 親のシンボル名。
    pub(crate) container: Option<String>,
    pub(crate) target: LocationTarget,
}

/// `workspace/symbol` の応答から取り出した候補。
#[derive(Debug, Default)]
pub(crate) struct WorkspaceSymbols {
    pub(crate) symbols: Vec<WorkspaceSymbol>,
    /// 上限を超えた候補を除いた。
    pub(crate) truncated: bool,
}

/// `SymbolInformation[]` か `WorkspaceSymbol[]` を、届いた順の候補にする。`null` など配列で
/// ない応答は空になる。名前がないシンボル、ローカルのファイル以外を指すシンボル、
/// `location.range` がない（`workspaceSymbol/resolve` で補う）シンボルは除く。残った候補は、
/// 先頭から [`SYMBOL_LIMIT`] 件までにする。名前と親の名前は、先頭から [`NAME_CHAR_LIMIT`] 文字
/// までにする。
pub(crate) fn parse_workspace_symbols(result: &Value) -> WorkspaceSymbols {
    let mut candidates = elements(Some(result)).iter().filter_map(workspace_symbol);
    let symbols = candidates.by_ref().take(SYMBOL_LIMIT).collect();
    let truncated = candidates.next().is_some();
    WorkspaceSymbols { symbols, truncated }
}

fn workspace_symbol(item: &Value) -> Option<WorkspaceSymbol> {
    let location = item.get("location")?;
    let (line, utf16_col) = start_of(location.get("range"))?;
    let path = path_from_file_uri(location.get("uri")?.as_str()?)?;
    Some(WorkspaceSymbol {
        name: name_of(item, "name")?,
        kind: kind_label(item.get("kind")),
        container: name_of(item, "containerName"),
        target: LocationTarget {
            path,
            line,
            utf16_col,
        },
    })
}

impl DocumentSymbols {
    /// `DocumentSymbol` と、その子孫を追加する。
    fn push_tree(&mut self, node: &Value, container: Option<&str>, buffer: &TextBuffer) {
        let name = name_of(node, "name");
        // 定義全体の先頭には属性や修飾子があるため、名前の位置を優先する。
        let position = start_of(node.get("selectionRange"))
            .filter(|&position| contains(buffer, position))
            .or_else(|| start_of(node.get("range")));
        if let (Some(name), Some(position)) = (&name, position) {
            self.push(node, name.clone(), container.map(str::to_string), position);
        }
        let children = elements(node.get("children"));
        if children.is_empty() {
            return;
        }
        let inner = match (container, name) {
            (Some(outer), Some(name)) => Some(clip(&format!("{outer}::{name}")).to_string()),
            (None, name) => name,
            (Some(outer), None) => Some(outer.to_string()),
        };
        for child in children {
            if self.truncated {
                return;
            }
            self.push_tree(child, inner.as_deref(), buffer);
        }
    }

    /// `document` を指す `SymbolInformation` を追加する。
    fn push_flat(&mut self, item: &Value, location: &Value, document: &Path) {
        let path = location
            .get("uri")
            .and_then(Value::as_str)
            .and_then(path_from_file_uri);
        if path.as_deref() != Some(document) {
            return;
        }
        if let (Some(name), Some(position)) =
            (name_of(item, "name"), start_of(location.get("range")))
        {
            self.push(item, name, name_of(item, "containerName"), position);
        }
    }

    fn push(
        &mut self,
        item: &Value,
        name: String,
        container: Option<String>,
        (line, utf16_col): (usize, usize),
    ) {
        if self.symbols.len() == SYMBOL_LIMIT {
            self.truncated = true;
            return;
        }
        self.symbols.push(Symbol {
            name,
            kind: kind_label(item.get("kind")),
            container,
            line,
            utf16_col,
        });
    }
}

fn elements(value: Option<&Value>) -> &[Value] {
    value.and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

/// `field` の名前を、[`NAME_CHAR_LIMIT`] 文字までの1行にする。空の名前は `None`。
fn name_of(item: &Value, field: &str) -> Option<String> {
    // 長い名前の全体を写さないように、1行にする前に切り詰める。
    Some(single_line(clip(item.get(field)?.as_str()?))).filter(|name| !name.is_empty())
}

/// `text` の先頭から [`NAME_CHAR_LIMIT`] 文字まで。
fn clip(text: &str) -> &str {
    text.char_indices()
        .nth(NAME_CHAR_LIMIT)
        .map_or(text, |(end, _)| &text[..end])
}

/// `(行, UTF-16の列)` が、`buffer` の行数と行の長さに収まるか。
fn contains(buffer: &TextBuffer, (line, utf16_col): (usize, usize)) -> bool {
    let (Some(start), Some(end)) = (buffer.line_start_byte(line), buffer.line_end_byte(line))
    else {
        return false;
    };
    utf16_col <= buffer.byte_to_utf16(end).0 - buffer.byte_to_utf16(start).0
}

/// `range` の開始の `(行, UTF-16の列)`。LSPの `uinteger` を超える値は、後の行番号の計算で
/// あふれるため `None`。
fn start_of(range: Option<&Value>) -> Option<(usize, usize)> {
    let start = range?.get("start")?;
    let number = |name| {
        let value = u32::try_from(start.get(name)?.as_u64()?).ok()?;
        usize::try_from(value).ok()
    };
    Some((number("line")?, number("character")?))
}

fn kind_label(kind: Option<&Value>) -> &'static str {
    kind.and_then(Value::as_u64)
        .and_then(|kind| usize::try_from(kind).ok()?.checked_sub(1))
        .and_then(|index| KIND_LABELS.get(index).copied())
        // 仕様にない種別のシンボルも、一覧から移れるように残す。
        .unwrap_or("symbol")
}
