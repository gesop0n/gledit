//! `textDocument/publishDiagnostics` の解釈と、文書の本文に対応付けた診断（ADR-0025）。

use std::ops::Range;
use std::path::PathBuf;

use serde_json::Value;

use super::{LspServerId, ServerGeneration, path_from_file_uri, single_line};
use crate::buffer::TextBuffer;
use crate::history::Splice;
use crate::position::ByteOffset;
use crate::render::DiagnosticUnderline;

/// 診断の重要度。後ろに並ぶ種類ほど軽い。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DiagnosticSeverity {
    Error,
    Warning,
    Information,
    Hint,
}

impl DiagnosticSeverity {
    /// 指定がない場合と、仕様にない値は `Error` にする。
    fn from_value(value: Option<&Value>) -> Self {
        match value.and_then(Value::as_u64) {
            Some(2) => Self::Warning,
            Some(3) => Self::Information,
            Some(4) => Self::Hint,
            _ => Self::Error,
        }
    }

    /// 本文に引く下線。`Information` と `Hint` には引かない。
    pub(crate) fn underline(self) -> Option<DiagnosticUnderline> {
        match self {
            Self::Error => Some(DiagnosticUnderline::Error),
            Self::Warning => Some(DiagnosticUnderline::Warning),
            Self::Information | Self::Hint => None,
        }
    }
}

/// 本文に対応付けた診断。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentDiagnostic {
    /// 本文のUTF-8バイト範囲。空の行を指す場合は空になる。
    pub range: Range<ByteOffset>,
    pub severity: DiagnosticSeverity,
    /// 改行を含まないメッセージ。
    pub message: String,
}

/// 文書が保持する、最新の診断の集合。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentDiagnostics {
    pub server: LspServerId,
    pub generation: ServerGeneration,
    /// 通知の `version`。
    pub lsp_version: Option<i32>,
    /// 開始位置と重要度の順に並ぶ。
    pub items: Vec<DocumentDiagnostic>,
}

impl DocumentDiagnostics {
    /// `published` を、サーバーが持つ本文 `text` の位置として解釈し、`splices` で現在の本文の
    /// 位置へ移す。
    pub(crate) fn new(
        server: LspServerId,
        generation: ServerGeneration,
        published: &PublishedDiagnostics,
        text: &TextBuffer,
        splices: &[Splice],
    ) -> Self {
        let mut items: Vec<_> = published
            .items
            .iter()
            .filter_map(|item| {
                let range = splices
                    .iter()
                    .try_fold(item.range_in(text), |range, splice| {
                        splice.shift_range(range)
                    })?;
                Some(DocumentDiagnostic {
                    range,
                    severity: item.severity,
                    message: item.message.clone(),
                })
            })
            .collect();
        items.sort_by_key(|item| (item.range.start, item.severity));
        Self {
            server,
            generation,
            lsp_version: published.version,
            items,
        }
    }

    /// 本文の置き換えに合わせて範囲を移す。置き換えた範囲と重なる診断は除く。
    pub(crate) fn follow(&mut self, splice: &Splice) {
        self.items
            .retain_mut(|item| match splice.shift_range(item.range.clone()) {
                Some(range) => {
                    item.range = range;
                    true
                }
                None => false,
            });
    }
}

/// `publishDiagnostics` の内容。
#[derive(Debug)]
pub(crate) struct PublishedDiagnostics {
    pub(crate) path: PathBuf,
    pub(crate) version: Option<i32>,
    items: Vec<PublishedDiagnostic>,
}

/// 通知の1件。位置は `(行, UTF-16の列)`。
#[derive(Debug)]
struct PublishedDiagnostic {
    start: (usize, usize),
    end: (usize, usize),
    severity: DiagnosticSeverity,
    message: String,
}

impl PublishedDiagnostic {
    /// `buffer` のUTF-8バイト範囲。文書と書記素の境界にそろえ、表示する幅がない範囲は1書記素に
    /// 広げる。
    fn range_in(&self, buffer: &TextBuffer) -> Range<ByteOffset> {
        let offset = |(line, column)| {
            buffer
                .line_utf16_to_byte(line, column)
                .unwrap_or(buffer.byte_len())
        };
        let start = buffer.clamp_to_grapheme_boundary(offset(self.start));
        // 書記素の途中で終わる範囲は、その書記素の全体を含める。
        let end = offset(self.end);
        let end = match buffer.clamp_to_grapheme_boundary(end) {
            floor if floor < end => buffer.next_grapheme_boundary(floor),
            floor => floor,
        };

        let line = buffer.byte_to_point(start).line;
        let line_start = buffer.line_start_byte(line).unwrap_or(start);
        let line_end = buffer.line_end_byte(line).unwrap_or(start);
        // 改行だけを指す範囲も、表示する幅がない。
        let next_line = buffer.line_start_byte(line + 1).unwrap_or(line_end);
        if start < end && (start < line_end || end > next_line) {
            start..end
        } else if line_start == line_end {
            line_start..line_start
        } else if start < line_end {
            start..buffer.next_grapheme_boundary(start)
        } else {
            buffer.prev_grapheme_boundary(line_end)..line_end
        }
    }
}

/// `publishDiagnostics` の `params`。ローカルのファイルの診断でなければ `None`。位置を解釈
/// できない要素は除く。
pub(crate) fn parse_publish_diagnostics(params: &Value) -> Option<PublishedDiagnostics> {
    Some(PublishedDiagnostics {
        path: path_from_file_uri(params.get("uri")?.as_str()?)?,
        version: params
            .get("version")
            .and_then(Value::as_i64)
            .and_then(|version| i32::try_from(version).ok()),
        items: params
            .get("diagnostics")?
            .as_array()?
            .iter()
            .filter_map(diagnostic)
            .collect(),
    })
}

fn diagnostic(value: &Value) -> Option<PublishedDiagnostic> {
    let range = value.get("range")?;
    let position = |name| {
        let position = range.get(name)?;
        let number = |field| usize::try_from(position.get(field)?.as_u64()?).ok();
        Some((number("line")?, number("character")?))
    };
    Some(PublishedDiagnostic {
        start: position("start")?,
        end: position("end")?,
        severity: DiagnosticSeverity::from_value(value.get("severity")),
        message: single_line(value.get("message")?.as_str()?),
    })
}
