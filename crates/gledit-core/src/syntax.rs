//! tree-sitterによる構文解析と、構文木への編集の反映、可視範囲のハイライト（ADR-0015）。

use std::cmp::Reverse;
use std::ops::{ControlFlow, Range};
use std::sync::atomic::{AtomicBool, Ordering};

use tree_sitter::{
    InputEdit, Node, ParseOptions, ParseState, Parser, Point, QueryCursor, StreamingIterator, Tree,
};

use crate::buffer::{TextBuffer, TextSnapshot};
use crate::language::{HighlightQuery, LanguageDefinition};
use crate::position::ByteOffset;
use crate::render::TokenKind;

/// `snapshot` を解析する。`old_tree` は `snapshot` まで [`Tree::edit`] を適用済みの構文木。
/// `cancel` が `true` になった場合と、文法を読み込めない場合は `None`。
pub(crate) fn parse(
    language: &LanguageDefinition,
    snapshot: &TextSnapshot,
    old_tree: Option<&Tree>,
    cancel: &AtomicBool,
) -> Option<Tree> {
    let mut parser = Parser::new();
    parser.set_language(language.grammar()).ok()?;
    // 描画中のスレッドでクエリをコンパイルしないように、解析と一緒に済ませる。
    let _ = language.query();

    let mut end = 0;
    let chunks: Vec<(usize, &[u8])> = snapshot
        .chunks()
        .map(|chunk| {
            let start = end;
            end += chunk.len();
            (start, chunk.as_bytes())
        })
        .collect();
    let mut read = |at: usize, _: Point| {
        chunks
            .partition_point(|&(start, _)| start <= at)
            .checked_sub(1)
            .and_then(|index| {
                let (start, chunk) = chunks[index];
                chunk.get(at - start..)
            })
            .unwrap_or_default()
    };
    let mut progress = |_: &ParseState| {
        if cancel.load(Ordering::Relaxed) {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    };
    parser.parse_with_options(
        &mut read,
        old_tree,
        Some(ParseOptions::new().progress_callback(&mut progress)),
    )
}

/// tree-sitterの行は `\n` で区切り、列は行頭からのバイト数で数える。
fn point_at(buffer: &TextBuffer, offset: ByteOffset) -> Point {
    let point = buffer.byte_to_point(offset);
    Point::new(point.line, point.byte_col)
}

/// 本文を置き換える前に測っておく、[`InputEdit`] の変更前の位置。
pub(crate) struct EditStart {
    start: ByteOffset,
    old_end: ByteOffset,
    start_position: Point,
    old_end_position: Point,
}

impl EditStart {
    /// `range` は、`before` の文字の境界にそろえた置き換え範囲。
    pub(crate) fn measure(before: &TextBuffer, range: &Range<ByteOffset>) -> Self {
        Self {
            start: range.start,
            old_end: range.end,
            start_position: point_at(before, range.start),
            old_end_position: point_at(before, range.end),
        }
    }

    /// 置き換えた後の本文 `after` で、`new_len` バイトを挿入した編集を構文木へ反映する。
    pub(crate) fn apply(self, tree: &mut Tree, after: &TextBuffer, new_len: usize) {
        let new_end = ByteOffset(self.start.0 + new_len);
        tree.edit(&InputEdit {
            start_byte: self.start.0,
            old_end_byte: self.old_end.0,
            new_end_byte: new_end.0,
            start_position: self.start_position,
            old_end_position: self.old_end_position,
            new_end_position: point_at(after, new_end),
        });
    }
}

/// `window` に重なるトークン。重なる範囲は後ろの要素を優先する順に並べる。
///
/// `tree` は、再解析の前で本文とずれていてもよい。
pub(crate) fn highlight(
    highlight: &HighlightQuery,
    tree: &Tree,
    buffer: &TextBuffer,
    window: Range<ByteOffset>,
) -> Vec<(Range<ByteOffset>, TokenKind)> {
    // tree-sitterは終端0を「末尾まで」と解釈する。
    if window.is_empty() {
        return Vec::new();
    }
    let mut cursor = QueryCursor::new();
    cursor.set_byte_range(window.start.0..window.end.0);
    let text = |node: Node<'_>| {
        buffer
            .chunks_in(node.byte_range())
            .map(|chunk| chunk.as_bytes())
    };
    let mut captures = cursor.captures(&highlight.query, tree.root_node(), text);

    let mut spans = Vec::new();
    while let Some((matched, index)) = captures.next() {
        let capture = matched.captures()[*index];
        if let Some((kind, precedence)) = highlight.captures[capture.index as usize] {
            let rank = (precedence, matched.pattern_index);
            spans.push((capture.node.byte_range(), kind, rank));
        }
    }
    // 外側の範囲を先に塗り、同じ範囲では、順位の大きいキャプチャを、順位が同じならクエリの
    // 後ろのパターンを後に塗る。
    spans.sort_by_key(|(range, _, rank)| (range.start, Reverse(range.end), *rank));
    spans
        .into_iter()
        .map(|(range, kind, _)| (ByteOffset(range.start)..ByteOffset(range.end), kind))
        .collect()
}
