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
    /// サーバーが指した範囲。`range` は表示できるように広げるため、送り返す位置は別に持つ。
    pub(crate) source: Range<SourcePosition>,
    pub severity: DiagnosticSeverity,
    /// 改行を含まないメッセージ。
    pub message: String,
    /// `codeAction` の `context` で送り返す、通知の要素。
    pub(crate) published: Value,
    /// 受け取った後の置き換えで、行か列が変わった可能性がある。
    pub(crate) moved: bool,
}

/// サーバーが指した位置。表示のための書記素の境界への調整はしない。後ろに並ぶ種類ほど後ろを指す。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum SourcePosition {
    /// 本文の位置。書記素の途中を指すことがある。
    Byte(ByteOffset),
    /// 末尾の改行より後ろ。本文は末尾の改行を持たないため、バイト位置で表せない。
    AfterFinalNewline,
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
                let source = item.source_in(text);
                let mut diagnostic = DocumentDiagnostic {
                    range: displayed(aligned(&source, text), text),
                    source,
                    severity: item.severity,
                    message: item.message.clone(),
                    published: item.value.clone(),
                    moved: false,
                };
                splices
                    .iter()
                    .all(|splice| diagnostic.follow(splice))
                    .then_some(diagnostic)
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
        self.items.retain_mut(|item| item.follow(splice));
    }
}

impl DocumentDiagnostic {
    /// 置き換えに合わせて範囲を移す。表示する範囲か指した範囲が置き換えた範囲と重なる場合は
    /// `false`。
    fn follow(&mut self, splice: &Splice) -> bool {
        // 範囲より前の置き換えは、バイト位置が同じでも行と列を変えることがある。末尾の改行より
        // 後ろは、どの置き換えでも行が変わり得る。
        self.moved |= match self.source.end {
            SourcePosition::Byte(end) => splice.starts_before(self.range.end.max(end)),
            SourcePosition::AfterFinalNewline => true,
        };
        let Some(range) = splice.shift_range(self.range.clone()) else {
            return false;
        };
        let Some(source) = self.followed_source(splice, range.start) else {
            return false;
        };
        self.source = source;
        self.range = range;
        true
    }

    /// `source` を移した範囲。置き換えた範囲と重なる場合は `None`。指した範囲は、表示する範囲の
    /// 後ろの改行を含むことがあるため、重なりを別に調べる。`start` は `range` の始点の移った先。
    fn followed_source(&self, splice: &Splice, start: ByteOffset) -> Option<Range<SourcePosition>> {
        use SourcePosition::{AfterFinalNewline, Byte};

        Some(match (self.source.start, self.source.end) {
            // 幅のない範囲は、表示する範囲と一緒に移す。
            (Byte(from), Byte(to)) if from == to => {
                let at = Byte(ByteOffset(from.0 - self.range.start.0 + start.0));
                at..at
            }
            (Byte(from), Byte(to)) => {
                let shifted = splice.shift_range(from..to)?;
                Byte(shifted.start)..Byte(shifted.end)
            }
            (Byte(from), AfterFinalNewline) => Byte(splice.shift_after(from)?)..AfterFinalNewline,
            (AfterFinalNewline, _) => AfterFinalNewline..AfterFinalNewline,
        })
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
    value: Value,
}

impl PublishedDiagnostic {
    /// `buffer` での、指された範囲。
    fn source_in(&self, buffer: &TextBuffer) -> Range<SourcePosition> {
        let position = |(line, column)| match buffer.line_utf16_to_byte(line, column) {
            Some(at) => SourcePosition::Byte(at),
            None => SourcePosition::AfterFinalNewline,
        };
        let start = position(self.start);
        start..position(self.end).max(start)
    }
}

/// `source` を文書と書記素の境界にそろえた範囲。
fn aligned(source: &Range<SourcePosition>, buffer: &TextBuffer) -> Range<ByteOffset> {
    let offset = |position| match position {
        SourcePosition::Byte(at) => at,
        SourcePosition::AfterFinalNewline => buffer.byte_len(),
    };
    let start = buffer.clamp_to_grapheme_boundary(offset(source.start));
    // 書記素の途中で終わる範囲は、その書記素の全体を含める。
    let end = offset(source.end);
    let end = match buffer.clamp_to_grapheme_boundary(end) {
        floor if floor < end => buffer.next_grapheme_boundary(floor),
        floor => floor,
    };
    start..end.max(start)
}

/// `source` を表示する範囲。表示する幅がない範囲は1書記素に広げる。
fn displayed(source: Range<ByteOffset>, buffer: &TextBuffer) -> Range<ByteOffset> {
    let Range { start, end } = source;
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
        value: value.clone(),
    })
}
