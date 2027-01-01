//! `textDocument/completion` と `completionItem/resolve` の応答の解釈と、スニペットの
//! プレーンテキストへの展開（ADR-0057）。

use std::collections::{BTreeMap, HashMap};
use std::ops::Range;

use serde_json::{Value, json};

use super::single_line;
use crate::multi_edit::{Utf16Edit, Utf16Position};

/// `insertTextFormat` の `Snippet`。
const SNIPPET_FORMAT: u64 = 2;
/// スニペットの入れ子と、同じ番号の参照をたどる深さの上限。
const SNIPPET_DEPTH_LIMIT: usize = 32;
/// 1回の応答で、スニペットの読み取りと展開に使える量の上限。使い切った後のスニペットは捨てる。
const SNIPPET_BUDGET: usize = 1 << 20;
/// 1回の応答から使う候補の数の上限。超えた分は捨て、入力が進んだら要求し直す。
const MAX_ITEMS: usize = 1000;
/// 本文に入れる文字列のバイト数の上限。主な置き換えは展開の前と後に適用し、超える候補は
/// 使わない。追加の編集は合計に適用し、超える場合はすべて使わない。
pub(crate) const MAX_INSERT_BYTES: usize = 64 * 1024;
/// 画面の表示と絞り込みに使う文字数の上限。
const MAX_SHOWN_CHARS: usize = 256;

/// `initialize` で宣言する `textDocument.completion`。
pub(crate) fn client_capability() -> Value {
    json!({
        "completionItem": {
            // スニペットのプレースホルダーは巡回できない。`false` にしても形式2で返すサーバー
            // には、`expand_snippet` で対応する。
            "snippetSupport": false,
            "insertReplaceSupport": true,
            "documentationFormat": ["plaintext", "markdown"],
            "resolveSupport": {"properties": ["detail", "documentation", "additionalTextEdits"]},
        },
        // 宣言しないと、サーバーは `Reference`（18）より後の種別を返さないことがある。
        "completionItemKind": {"valueSet": (1..=25).collect::<Vec<u8>>()},
        "contextSupport": true,
    })
}

/// `T` は、呼び出し側が決めた候補を置き換える位置。
#[derive(Debug, Clone)]
pub(crate) struct CompletionResponse<T> {
    /// `sortText` の順。
    pub items: Vec<(T, CompletionEntry)>,
    /// 入力が進んだら要求し直す必要がある。
    pub is_incomplete: bool,
}

/// 応答の1件の候補。
#[derive(Debug, Clone)]
pub(crate) struct CompletionEntry {
    /// 表示する名前。長い場合は省略してある。
    pub label: String,
    /// `fn` などの短い種別名。種別がない場合は空。
    pub kind: &'static str,
    /// 長い場合は省略してある。
    pub detail: Option<String>,
    /// 絞り込みに使う、小文字にした文字列。
    pub filter_key: String,
    pub preselect: bool,
    /// 本文に入れる文字列。スニペットは展開してある。
    pub text: String,
    /// 確定した後にカーソルを置く、`text` のバイト位置。
    pub cursor: usize,
    pub additional: AdditionalEdits,
    /// `completionItem/resolve` に送り返す、受け取ったままの候補。
    pub raw: Value,
}

/// 候補の `additionalTextEdits`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AdditionalEdits {
    /// キーがない。`completionItem/resolve` で追加されることがある。
    Unspecified,
    Edits(Vec<Utf16Edit>),
    /// 形式か位置の値が正しくないか、大きすぎる。一部だけを適用すると本文が壊れるため、
    /// すべて使わない。
    Invalid,
}

/// `CompletionItem[]` か `CompletionList` から、`place` が位置を返す候補を `sortText` の順に
/// 読み取る。`null` などの応答では空になる。
///
/// `place` には、`textEdit` が指定した置き換える範囲と、[`CompletionEntry::filter_key`] を渡す。
/// 表示名がない候補と、`textEdit` を読み取れない候補は使わない。
pub(crate) fn parse_completion<T>(
    result: &Value,
    mut place: impl FnMut(Option<&Range<Utf16Position>>, &str) -> Option<T>,
) -> CompletionResponse<T> {
    let items = result
        .as_array()
        .or_else(|| result.get("items")?.as_array());
    // (並べ替えに使う文字列, 表示名, 候補)
    let mut items: Vec<(&str, &str, &Value)> = items
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let label = field(item, "label")?;
            Some((field(item, "sortText").unwrap_or(label), label, item))
        })
        .collect();
    items.sort_by_key(|&(sort_text, ..)| sort_text);

    let mut is_incomplete = result.get("isIncomplete").and_then(Value::as_bool) == Some(true);
    let mut budget = SNIPPET_BUDGET;
    let mut placed = Vec::new();
    for (_, raw_label, item) in items {
        let Some((range, source)) = main_edit(item, raw_label) else {
            continue;
        };
        let filter_key = field(item, "filterText")
            .filter(|text| !text.is_empty())
            .unwrap_or(raw_label)
            .chars()
            .take(MAX_SHOWN_CHARS)
            .collect::<String>()
            .to_lowercase();
        let Some(placement) = place(range.as_ref(), &filter_key) else {
            continue;
        };
        if placed.len() == MAX_ITEMS {
            is_incomplete = true;
            break;
        }
        match parse_item(item, raw_label, source, filter_key, &mut budget) {
            Some(entry) => placed.push((placement, entry)),
            None => is_incomplete |= budget == 0,
        }
    }
    CompletionResponse {
        items: placed,
        is_incomplete,
    }
}

fn field<'a>(item: &'a Value, name: &str) -> Option<&'a str> {
    item.get(name).and_then(Value::as_str)
}

/// `textEdit` の置き換える範囲と、本文に入れる文字列（展開する前）。
fn main_edit<'a>(
    item: &'a Value,
    raw_label: &'a str,
) -> Option<(Option<Range<Utf16Position>>, &'a str)> {
    match item.get("textEdit") {
        Some(edit) if !edit.is_null() => {
            // `InsertReplaceEdit` は、カーソルより後ろを残す `insert` を使う。
            let range = edit.get("range").or_else(|| edit.get("insert"))?;
            Some((Some(parse_range(range)?), edit.get("newText")?.as_str()?))
        }
        _ => Some((None, field(item, "insertText").unwrap_or(raw_label))),
    }
}

/// 表示名が空の候補と、本文に入れられない候補は `None`。
fn parse_item(
    item: &Value,
    raw_label: &str,
    source: &str,
    filter_key: String,
    budget: &mut usize,
) -> Option<CompletionEntry> {
    let label = shown_text(raw_label);
    // NULを含むファイルは開けないため、本文に書き込まない。
    if label.is_empty() || source.len() > MAX_INSERT_BYTES || source.contains('\0') {
        return None;
    }
    let snippet = item.get("insertTextFormat").and_then(Value::as_u64) == Some(SNIPPET_FORMAT);
    let (text, cursor) = if snippet {
        expand_snippet(source, budget)?
    } else {
        (source.to_string(), source.len())
    };
    Some(CompletionEntry {
        kind: item
            .get("kind")
            .and_then(Value::as_u64)
            .map_or("", kind_label),
        detail: field(item, "detail")
            .map(shown_text)
            .filter(|detail| !detail.is_empty()),
        filter_key,
        preselect: item.get("preselect").and_then(Value::as_bool) == Some(true),
        text,
        cursor,
        additional: parse_additional_edits(item),
        raw: item.clone(),
        label,
    })
}

/// 1行にする。[`MAX_SHOWN_CHARS`] より長い場合は、末尾の `…` を含めてその文字数にする。
fn shown_text(text: &str) -> String {
    let mut text = single_line(text);
    let mut ends = text.char_indices().map(|(end, _)| end);
    if let (Some(end), Some(_)) = (ends.nth(MAX_SHOWN_CHARS - 1), ends.next()) {
        text.truncate(end);
        text.push('…');
    }
    text
}

/// 候補か、`completionItem/resolve` の応答の `additionalTextEdits` を読み取る。
pub(crate) fn parse_additional_edits(item: &Value) -> AdditionalEdits {
    match item.get("additionalTextEdits") {
        None => AdditionalEdits::Unspecified,
        Some(Value::Null) => AdditionalEdits::Edits(Vec::new()),
        Some(edits) => edits
            .as_array()
            .and_then(|edits| {
                let mut bytes = 0;
                edits
                    .iter()
                    .map(|edit| {
                        let new_text = edit.get("newText")?.as_str()?;
                        bytes += new_text.len();
                        if bytes > MAX_INSERT_BYTES || new_text.contains('\0') {
                            return None;
                        }
                        Some(Utf16Edit {
                            range: parse_range(edit.get("range")?)?,
                            new_text: new_text.to_string(),
                        })
                    })
                    .collect::<Option<Vec<_>>>()
            })
            .map_or(AdditionalEdits::Invalid, AdditionalEdits::Edits),
    }
}

/// 値が `uinteger`（32ビット）に収まらない範囲と、開始が終了より後の範囲は `None`。
fn parse_range(range: &Value) -> Option<Range<Utf16Position>> {
    let position = |name: &str| {
        let position = range.get(name)?;
        let value = |name: &str| u32::try_from(position.get(name)?.as_u64()?).ok();
        Some((value("line")?, value("character")?))
    };
    let (start, end) = (position("start")?, position("end")?);
    let utf16 = |(line, character): (u32, u32)| Utf16Position {
        line: line as usize,
        character: character as usize,
    };
    (start <= end).then(|| utf16(start)..utf16(end))
}

fn kind_label(kind: u64) -> &'static str {
    match kind {
        1 => "text",
        2 => "method",
        3 => "fn",
        4 => "ctor",
        5 => "field",
        6 => "var",
        7 => "class",
        8 => "iface",
        9 => "mod",
        10 => "prop",
        11 => "unit",
        12 => "value",
        13 => "enum",
        14 => "kw",
        15 => "snip",
        16 => "color",
        17 => "file",
        18 => "ref",
        19 => "dir",
        20 => "variant",
        21 => "const",
        22 => "struct",
        23 => "event",
        24 => "op",
        25 => "type",
        _ => "",
    }
}

/// スニペットをプレーンテキストにし、カーソルを置くバイト位置とともに返す。
///
/// プレースホルダーは既定値、選択肢は最初の項目、変数は既定値か空になる。カーソルは、中身が
/// 空のタブストップのうち番号が最も小さいもの、次に `$0`、どちらもなければ末尾に置く。
///
/// `budget` を使い切るか、展開した文字列が [`MAX_INSERT_BYTES`] を超える場合は `None`。
fn expand_snippet(source: &str, budget: &mut usize) -> Option<(String, usize)> {
    let nodes = SnippetParser {
        rest: source,
        depth: 0,
        budget,
    }
    .nodes(false);
    let mut defaults = HashMap::new();
    collect_defaults(&nodes, &mut defaults);
    let mut renderer = SnippetRenderer {
        defaults,
        text: String::new(),
        stops: BTreeMap::new(),
        active: Vec::new(),
        budget,
        oversized: false,
    };
    renderer.render(&nodes);
    if renderer.oversized || *renderer.budget == 0 {
        return None;
    }
    let cursor = renderer
        .stops
        .iter()
        .find(|(index, _)| **index != 0)
        .map(|(_, position)| *position)
        .or_else(|| renderer.stops.get(&0).copied())
        .unwrap_or(renderer.text.len());
    Some((renderer.text, cursor))
}

enum SnippetNode {
    Text(String),
    Tabstop {
        index: u32,
        content: Vec<SnippetNode>,
    },
}

struct SnippetParser<'a, 'b> {
    rest: &'a str,
    depth: usize,
    /// 閉じていない構文は後ろまで読んでから読み直すため、読んだ文字数も数える。
    budget: &'b mut usize,
}

impl SnippetParser<'_, '_> {
    fn peek(&self) -> Option<char> {
        self.rest.chars().next()
    }

    fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        *self.budget = self.budget.checked_sub(1)?;
        self.rest = &self.rest[ch.len_utf8()..];
        Some(ch)
    }

    fn eat(&mut self, expected: char) -> bool {
        let found = self.peek() == Some(expected);
        if found {
            self.bump();
        }
        found
    }

    fn take_while(&mut self, accept: impl Fn(char) -> bool) -> &str {
        let end = self.rest.find(|ch| !accept(ch)).unwrap_or(self.rest.len());
        let (taken, rest) = self.rest.split_at(end);
        *self.budget = self.budget.saturating_sub(taken.len());
        self.rest = rest;
        taken
    }

    /// `nested` の場合は、対応する `}` まで読む。`}` がない場合は末尾まで読む。
    fn nodes(&mut self, nested: bool) -> Vec<SnippetNode> {
        let mut nodes = Vec::new();
        let mut text = String::new();
        while let Some(ch) = self.bump() {
            match ch {
                '}' if nested => break,
                '\\' => match self.peek() {
                    Some(escaped @ ('$' | '}' | '\\')) => {
                        self.bump();
                        text.push(escaped);
                    }
                    _ => text.push('\\'),
                },
                '$' => {
                    let after_dollar = self.rest;
                    match self.element() {
                        Some(element) => {
                            if !text.is_empty() {
                                nodes.push(SnippetNode::Text(std::mem::take(&mut text)));
                            }
                            nodes.extend(element);
                        }
                        None => {
                            self.rest = after_dollar;
                            text.push('$');
                        }
                    }
                }
                ch => text.push(ch),
            }
        }
        if !text.is_empty() {
            nodes.push(SnippetNode::Text(text));
        }
        nodes
    }

    /// `$` の後ろの要素。スニペットの構文でない場合は `None`。
    fn element(&mut self) -> Option<Vec<SnippetNode>> {
        let braced = self.eat('{');
        let first = self.peek()?;
        let index = if first.is_ascii_digit() {
            let digits = self.take_while(|ch| ch.is_ascii_digit());
            Some(digits.parse().ok()?)
        } else if first.is_ascii_alphabetic() || first == '_' {
            self.take_while(|ch| ch.is_ascii_alphanumeric() || ch == '_');
            None
        } else {
            return None;
        };
        let tabstop = |content| match index {
            Some(index) => vec![SnippetNode::Tabstop { index, content }],
            // 変数の値は持たないため、既定値をそのまま入れる。
            None => content,
        };
        if !braced {
            return Some(tabstop(Vec::new()));
        }
        match self.bump()? {
            '}' => Some(tabstop(Vec::new())),
            ':' if self.depth < SNIPPET_DEPTH_LIMIT => {
                self.depth += 1;
                let content = self.nodes(true);
                self.depth -= 1;
                Some(tabstop(content))
            }
            '|' if index.is_some() => {
                let choice = self.first_choice()?;
                Some(tabstop(vec![SnippetNode::Text(choice)]))
            }
            '/' => {
                self.skip_transform()?;
                Some(tabstop(Vec::new()))
            }
            _ => None,
        }
    }

    /// `a,b,c|}` を読み、最初の選択肢を返す。
    fn first_choice(&mut self) -> Option<String> {
        let mut first = String::new();
        let mut in_first = true;
        loop {
            let ch = match self.bump()? {
                '\\' if self
                    .peek()
                    .is_some_and(|ch| matches!(ch, '$' | '}' | '\\' | ',' | '|')) =>
                {
                    self.bump()?
                }
                ',' => {
                    in_first = false;
                    continue;
                }
                '|' if self.eat('}') => return Some(first),
                ch => ch,
            };
            if in_first {
                first.push(ch);
            }
        }
    }

    /// 変換 `/正規表現/書式/フラグ}` の、最初の `/` より後ろを読み飛ばす。
    fn skip_transform(&mut self) -> Option<()> {
        self.skip_past('/')?;
        // 書式の `${1:/upcase}` の `/` は区切りにしない。
        let mut depth = 0usize;
        loop {
            match self.bump()? {
                '\\' => {
                    self.bump()?;
                }
                '$' if self.eat('{') => depth += 1,
                '}' if depth > 0 => depth -= 1,
                '/' if depth == 0 => break,
                _ => {}
            }
        }
        self.skip_past('}')
    }

    fn skip_past(&mut self, end: char) -> Option<()> {
        loop {
            match self.bump()? {
                '\\' => {
                    self.bump()?;
                }
                ch if ch == end => return Some(()),
                _ => {}
            }
        }
    }
}

/// 番号ごとに、最初に現れた空でない中身。中身のない `$N` はこの中身を表示する。
fn collect_defaults<'n>(nodes: &'n [SnippetNode], defaults: &mut HashMap<u32, &'n [SnippetNode]>) {
    for node in nodes {
        if let SnippetNode::Tabstop { index, content } = node
            && !content.is_empty()
        {
            defaults.entry(*index).or_insert(content);
            collect_defaults(content, defaults);
        }
    }
}

struct SnippetRenderer<'n, 'b> {
    defaults: HashMap<u32, &'n [SnippetNode]>,
    text: String,
    /// 中身が空のタブストップの、番号ごとの最初の位置。
    stops: BTreeMap<u32, usize>,
    /// 展開している番号。自分を参照する中身を繰り返し展開しない。
    active: Vec<u32>,
    budget: &'b mut usize,
    /// 展開した文字列が [`MAX_INSERT_BYTES`] を超えた。
    oversized: bool,
}

impl<'n> SnippetRenderer<'n, '_> {
    fn render(&mut self, nodes: &'n [SnippetNode]) {
        for node in nodes {
            if self.oversized {
                return;
            }
            let cost = match node {
                SnippetNode::Text(text) => 1 + text.len(),
                SnippetNode::Tabstop { .. } => 1,
            };
            let Some(budget) = self.budget.checked_sub(cost) else {
                *self.budget = 0;
                return;
            };
            *self.budget = budget;
            match node {
                SnippetNode::Text(text) => {
                    if self.text.len() + text.len() > MAX_INSERT_BYTES {
                        self.oversized = true;
                    } else {
                        self.text.push_str(text);
                    }
                }
                SnippetNode::Tabstop { index, content } => {
                    let content = if content.is_empty() {
                        self.defaults.get(index).copied().unwrap_or_default()
                    } else {
                        content
                    };
                    if content.is_empty() {
                        self.stops.entry(*index).or_insert(self.text.len());
                    } else if !self.active.contains(index)
                        && self.active.len() < SNIPPET_DEPTH_LIMIT
                    {
                        self.active.push(*index);
                        self.render(content);
                        self.active.pop();
                    }
                }
            }
        }
    }
}
