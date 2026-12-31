//! 文書同期の能力、まだ送っていない変更、通知の内容（ADR-0022）。

use std::ops::Range;
use std::path::Path;

use serde_json::{Value, json};

use crate::buffer::TextBuffer;
use crate::history::Splice;
use crate::position::ByteOffset;

/// `TextDocumentSyncKind`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SyncKind {
    None,
    Full,
    Incremental,
}

impl SyncKind {
    fn from_value(value: &Value) -> Self {
        match value.as_u64() {
            Some(0) => Self::None,
            Some(2) => Self::Incremental,
            // 知らない方式でも、全文を送れば本文はそろう。
            _ => Self::Full,
        }
    }
}

/// `didSave` の送り方。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SaveOptions {
    pub(crate) include_text: bool,
}

/// `initialize` の応答の `capabilities.textDocumentSync`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TextDocumentSync {
    /// `didOpen` と `didClose` を送る。
    pub(crate) open_close: bool,
    pub(crate) change: SyncKind,
    /// `None` は `didSave` を送らない。
    pub(crate) save: Option<SaveOptions>,
}

/// サーバーが指定しない場合は、どのサーバーの本文もそろうように全文を同期する。
impl Default for TextDocumentSync {
    fn default() -> Self {
        Self {
            open_close: true,
            change: SyncKind::Full,
            save: None,
        }
    }
}

impl TextDocumentSync {
    /// 数値の形式とオブジェクトの形式を解釈する。オブジェクトで省略した項目は、仕様どおり
    /// 通知を送らない。
    pub(crate) fn from_capability(capability: Option<&Value>) -> Self {
        match capability {
            Some(number @ Value::Number(_)) => {
                let change = SyncKind::from_value(number);
                let synced = change != SyncKind::None;
                Self {
                    open_close: synced,
                    change,
                    save: synced.then_some(SaveOptions {
                        include_text: false,
                    }),
                }
            }
            Some(Value::Object(options)) => Self {
                open_close: options.get("openClose").and_then(Value::as_bool) == Some(true),
                change: options
                    .get("change")
                    .map_or(SyncKind::None, SyncKind::from_value),
                save: match options.get("save") {
                    Some(Value::Bool(true)) => Some(SaveOptions {
                        include_text: false,
                    }),
                    Some(Value::Object(save)) => Some(SaveOptions {
                        include_text: save.get("includeText").and_then(Value::as_bool)
                            == Some(true),
                    }),
                    _ => None,
                },
            },
            _ => Self::default(),
        }
    }
}

/// 1つの編集を、編集する直前の本文の `(行, UTF-16の列)` で表したもの。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LspContentChange {
    start: (usize, usize),
    end: (usize, usize),
    text: String,
}

impl LspContentChange {
    /// `buffer` の `range` を `text` に置き換える編集。
    ///
    /// LSPの位置は改行の `\r` と `\n` の間を表せないため、そこで区切る範囲は改行の全体まで
    /// 広げる。
    pub(crate) fn new(buffer: &TextBuffer, range: Range<ByteOffset>, text: &str) -> Self {
        let splits_line_break = |at: ByteOffset| {
            at > ByteOffset::ZERO
                && at < buffer.byte_len()
                && buffer.slice_to_string(ByteOffset(at.0 - 1)..ByteOffset(at.0 + 1)) == "\r\n"
        };
        let Range { mut start, mut end } = range;
        let mut text = text.to_string();
        if splits_line_break(start) {
            start.0 -= 1;
            text.insert(0, '\r');
        }
        if splits_line_break(end) {
            end.0 += 1;
            text.push('\n');
        }
        Self {
            start: buffer.byte_to_line_utf16(start),
            end: buffer.byte_to_line_utf16(end),
            text,
        }
    }

    fn to_value(&self) -> Value {
        let position =
            |(line, character): (usize, usize)| json!({"line": line, "character": character});
        json!({
            "range": {"start": position(self.start), "end": position(self.end)},
            "text": self.text,
        })
    }
}

/// 言語サーバーへまだ送っていない、本文の変更。
#[derive(Debug, Default)]
pub(crate) struct PendingLspChanges {
    changes: Vec<LspContentChange>,
    /// 本文の全体を置き換えた。次は全文を送るため、`changes` は持たない。
    full: bool,
    /// サーバーが持つ本文。変更がない間は `None`。
    server_text: Option<TextBuffer>,
    /// `server_text` を現在の本文にする置き換え。適用した順に並ぶ。
    splices: Vec<Splice>,
}

impl PendingLspChanges {
    pub(crate) fn is_empty(&self) -> bool {
        self.changes.is_empty() && !self.full
    }

    /// 次に全文を送る場合は、編集ごとの変更を記録する必要がない。
    pub(crate) fn is_full(&self) -> bool {
        self.full
    }

    pub(crate) fn push(&mut self, change: LspContentChange) {
        if !self.full {
            self.changes.push(change);
        }
    }

    pub(crate) fn replace_all(&mut self) {
        self.changes.clear();
        self.splices.clear();
        self.server_text = None;
        self.full = true;
    }

    /// 本文を置き換える直前に呼び、最初の変更の前の本文を残す。
    pub(crate) fn keep_server_text(&mut self, buffer: &TextBuffer) {
        if !self.full {
            self.server_text.get_or_insert_with(|| buffer.clone());
        }
    }

    /// 本文を置き換えた後に呼ぶ。
    pub(crate) fn follow(&mut self, splice: Splice) {
        if !self.full {
            self.splices.push(splice);
        }
    }

    /// サーバーが持つ本文と、それを現在の本文 `current` にする置き換え。診断の位置はこの本文を
    /// 指す。本文の全体を置き換えた変更を送っていない場合は、対応付けられないため `None`。
    pub(crate) fn server_text<'a>(
        &'a self,
        current: &'a TextBuffer,
    ) -> Option<(&'a TextBuffer, &'a [Splice])> {
        (!self.full).then(|| {
            let text = self.server_text.as_ref().unwrap_or(current);
            (text, self.splices.as_slice())
        })
    }

    /// `didChange` の `contentChanges`。サーバーが全文の同期だけに対応する場合と、本文の全体を
    /// 置き換えた場合は、`text` の全文を1件で送る。
    pub(crate) fn content_changes(&self, kind: SyncKind, text: impl FnOnce() -> String) -> Value {
        if kind == SyncKind::Incremental && !self.full {
            self.changes
                .iter()
                .map(LspContentChange::to_value)
                .collect()
        } else {
            json!([{"text": text()}])
        }
    }
}

/// `textDocument/didOpen` などの `languageId`。
pub(crate) fn language_id(language: &'static str, path: &Path) -> &'static str {
    let extension = path.extension().and_then(|extension| extension.to_str());
    match (language, extension) {
        ("cpp", Some("c")) => "c",
        ("javascript", Some("jsx")) => "javascriptreact",
        ("typescript", Some("tsx")) => "typescriptreact",
        _ => language,
    }
}
