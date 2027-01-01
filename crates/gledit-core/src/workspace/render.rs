//! 可視行の描画データの組み立て（ADR-0012）。

use std::ops::Range;

use super::{DocumentEntry, Focus, PaneFocus, Workspace};
use crate::buffer::TextBuffer;
use crate::composition::Composition;
use crate::display::DisplayLine;
use crate::pair;
use crate::position::ByteOffset;
use crate::render::{
    BackgroundHighlight, BackgroundKind, CursorDraw, CursorStyle, Decorations, DiagnosticUnderline,
    VisibleLine, normalize_style_spans,
};
use crate::selection::SelectionGranularity;
use crate::vim::VimMode;
use crate::{Document, EditorView, ViewId};

/// 描画する1つのビューと、その文書。
#[derive(Clone, Copy)]
struct Target<'a> {
    view: &'a EditorView,
    entry: &'a DocumentEntry,
    /// キー入力を受け取るビューか。
    active: bool,
}

/// 変換中の文字列を差し込んだ1行と、文書のバイト位置から表示位置への対応。
pub(super) struct ComposedLine {
    start: ByteOffset,
    end: ByteOffset,
    /// この行に差し込んだ変換中の文字列。
    splice: Option<Splice>,
    pub(super) display: DisplayLine,
}

/// 行内のバイト位置で表した、変換中の文字列の差し込み。
#[derive(Clone, Copy)]
struct Splice {
    start: usize,
    /// 置き換える範囲の終わり。
    replaced_end: usize,
    len: usize,
    /// 変換中の文字列内のカーソル位置。
    cursor: usize,
}

impl ComposedLine {
    pub(super) fn new(
        buffer: &TextBuffer,
        line: usize,
        composition: Option<&Composition>,
        tab_width: usize,
    ) -> Self {
        let start = buffer.line_start_byte(line).unwrap_or(buffer.byte_len());
        let end = buffer.line_end_byte(line).unwrap_or(start);
        let mut text = buffer.line_text(line).unwrap_or_default().into_owned();

        let splice = composition
            .filter(|c| (start..=end).contains(&c.replace_range.start))
            .map(|composition| {
                let from = composition.replace_range.start.0 - start.0;
                let to = composition
                    .replace_range
                    .end
                    .0
                    .saturating_sub(start.0)
                    .clamp(from, text.len());
                // 整形は改行を受け付けないため、バイト位置を保てる空白に置き換える。
                text.replace_range(from..to, &composition.text.replace(['\n', '\r'], " "));
                Splice {
                    start: from,
                    replaced_end: to,
                    len: composition.text.len(),
                    cursor: composition.selected_range.end.min(composition.text.len()),
                }
            });

        Self {
            start,
            end,
            splice,
            display: DisplayLine::expand(&text, tab_width),
        }
    }

    fn in_line(&self, offset: ByteOffset) -> usize {
        offset.0.clamp(self.start.0, self.end.0) - self.start.0
    }

    /// 範囲の始点の表示位置。置き換える範囲の中は、変換中の文字列の後ろになる。
    fn display_start(&self, offset: ByteOffset) -> usize {
        let at = self.in_line(offset);
        let composed = match self.splice {
            Some(s) if at >= s.replaced_end => at - s.replaced_end + s.start + s.len,
            Some(s) if at >= s.start => s.start + s.len,
            _ => at,
        };
        self.display.to_display(composed)
    }

    /// 範囲の終点の表示位置。置き換える範囲の中は、変換中の文字列の手前になる。
    fn display_end(&self, offset: ByteOffset) -> usize {
        let at = self.in_line(offset);
        let composed = match self.splice {
            Some(s) if at > s.replaced_end => at - s.replaced_end + s.start + s.len,
            Some(s) if at > s.start => s.start,
            _ => at,
        };
        self.display.to_display(composed)
    }

    /// `range` のうち、この行に重なる部分の表示位置。改行だけに重なる場合は行末の空の範囲になる。
    fn overlap(&self, range: &Range<ByteOffset>) -> Option<Range<usize>> {
        if range.is_empty() || range.start > self.end || range.end <= self.start {
            return None;
        }
        let start = self.display_start(range.start);
        Some(start..self.display_end(range.end).max(start))
    }

    /// `at` がこの行にあれば、その表示位置の空の範囲。
    fn position(&self, at: ByteOffset) -> Option<Range<usize>> {
        (self.start..=self.end).contains(&at).then(|| {
            let column = self.display_start(at);
            column..column
        })
    }

    fn preedit(&self) -> Option<Range<usize>> {
        self.splice
            .map(|s| self.display.to_display(s.start)..self.display.to_display(s.start + s.len))
    }
}

/// `lines` のうち文書にある行が占める範囲。該当する行がなければ `None`。
fn line_window(buffer: &TextBuffer, lines: &Range<usize>) -> Option<Range<ByteOffset>> {
    let end_line = lines.end.min(buffer.line_count());
    let start = buffer.line_start_byte(lines.start)?;
    let end = buffer.line_end_byte(end_line.checked_sub(1)?)?;
    Some(start..end)
}

/// `window` に重なる診断の下線。
fn diagnostic_underlines(
    document: &Document,
    window: &Range<ByteOffset>,
) -> Vec<(Range<ByteOffset>, DiagnosticUnderline)> {
    document
        .diagnostics()
        .into_iter()
        .flat_map(|diagnostics| &diagnostics.items)
        .filter(|item| item.range.start <= window.end && item.range.end > window.start)
        .filter_map(|item| Some((item.range.clone(), item.severity.underline()?)))
        .collect()
}

/// 外部から受け取った範囲を、文字の境界にそろえる。
fn cursor_line(buffer: &TextBuffer, view: &EditorView) -> usize {
    let at = view
        .composition()
        .map_or(view.selection().head, |c| c.replace_range.start);
    buffer.byte_to_point(at).line
}

/// `mode` で表示する場合の、`head` にあるカーソルの範囲と形。
fn cursor_in(
    buffer: &TextBuffer,
    head: ByteOffset,
    composed: &ComposedLine,
    mode: VimMode,
) -> CursorDraw {
    let style = if mode == VimMode::Insert {
        CursorStyle::Bar
    } else {
        CursorStyle::Block
    };
    let range = if let Some(splice) = composed.splice {
        let at = composed.display.to_display(splice.start + splice.cursor);
        at..at
    } else {
        let start = composed.display_start(head);
        let end = if style == CursorStyle::Block && head < composed.end {
            composed.display_end(buffer.next_grapheme_boundary(head))
        } else {
            start
        };
        start..end
    };
    CursorDraw { range, style }
}

fn snap(buffer: &TextBuffer, range: &Range<ByteOffset>) -> Range<ByteOffset> {
    buffer.floor_char_boundary(range.start)..buffer.floor_char_boundary(range.end)
}

impl Workspace {
    /// `lines` のうち、アクティブな文書にある行の描画データ。構文、検索、対応括弧の強調と、
    /// 診断の下線を含む。
    pub fn visible_lines(&self, lines: Range<usize>) -> Vec<VisibleLine> {
        self.visible_lines_for_view(self.active_view_id(), lines)
    }

    /// `lines` のうち、`view` の文書にある行の描画データ。フォーカスは変えない。閉じたビューでは
    /// 空になる。
    ///
    /// アクティブでないビューには、IMEの変換中の文字列、カーソル、現在行の強調、Visualモードの
    /// 選択範囲、対応括弧の強調、カーソル位置の検索の一致を含めない。構文、行の差分の印、診断の
    /// 下線に加えて、検索した文書を表示していれば検索の一致を含む。
    pub fn visible_lines_for_view(&self, view: ViewId, lines: Range<usize>) -> Vec<VisibleLine> {
        let Some(target) = self.render_target(view) else {
            return Vec::new();
        };
        // 置換の確認中は、置き換える候補と区別できるように検索の強調を重ねない。
        let mut decorations = self
            .substitute_decorations(target.view, target.active, &lines)
            .unwrap_or_else(|| self.search_decorations(target.view, target.active, &lines));
        decorations.line_diffs = target
            .entry
            .document
            .line_diffs()
            .range(lines.start..)
            .take_while(|&(&line, _)| line < lines.end)
            .map(|(&line, &kind)| (line, kind))
            .collect();
        if let Some(window) = line_window(target.entry.document.buffer(), &lines) {
            if target.active {
                decorations.matching_brackets = self.matching_brackets(window.clone());
            }
            decorations.diagnostics = diagnostic_underlines(&target.entry.document, &window);
            decorations.syntax = self.syntax_decorations(target.entry, window);
        }
        self.compose_lines(target, lines, &decorations)
    }

    fn render_target(&self, id: ViewId) -> Option<Target<'_>> {
        let view = self.views.get(&id)?;
        Some(Target {
            view,
            entry: &self.documents[&view.document_id()],
            active: id == self.active_view_id(),
        })
    }

    /// 本文にフォーカスがある場合に、カーソル位置の括弧と相手の範囲を返す。毎フレーム文書全体を
    /// 走査しないように、`window` の中に組がそろうときだけ返す。
    fn matching_brackets(&self, window: Range<ByteOffset>) -> Vec<Range<ByteOffset>> {
        if self.active_focus() != Focus::Pane(PaneFocus::Editor) {
            return Vec::new();
        }
        let buffer = self.document().buffer();

        let head = self.view().selection().head;
        // Insertモードのカーソルは文字の間にあるため、打ったばかりの手前の括弧を優先する。
        let before = (self.vim.mode() == VimMode::Insert
            && buffer.byte_to_point(head).byte_col > 0)
            .then(|| buffer.prev_grapheme_boundary(head));
        let Some(at) = before
            .into_iter()
            .chain([head])
            .find(|&at| window.contains(&at) && pair::is_bracket(buffer, at))
        else {
            return Vec::new();
        };
        let syntax = self.active_entry().syntax();
        match pair::matching_bracket(buffer, syntax, at, window) {
            Some(other) => [at, other]
                .into_iter()
                .map(|at| at..ByteOffset(at.0 + 1))
                .collect(),
            None => Vec::new(),
        }
    }

    /// `decorations` だけを重ねた描画データ。
    pub fn visible_lines_with_decorations(
        &self,
        lines: Range<usize>,
        decorations: &Decorations,
    ) -> Vec<VisibleLine> {
        let target = self
            .render_target(self.active_view_id())
            .expect("the active view exists");
        self.compose_lines(target, lines, decorations)
    }

    fn compose_lines(
        &self,
        target: Target<'_>,
        lines: Range<usize>,
        decorations: &Decorations,
    ) -> Vec<VisibleLine> {
        let buffer = target.entry.document.buffer();
        let cursor_line = cursor_line(buffer, target.view);
        let selection = if target.active {
            self.visual_selection()
        } else {
            None
        };
        (lines.start..lines.end.min(buffer.line_count()))
            .map(|line| {
                let is_current_line = target.active && line == cursor_line;
                self.visible_line(
                    target,
                    line,
                    is_current_line,
                    selection.as_ref(),
                    decorations,
                )
            })
            .collect()
    }

    fn visible_line(
        &self,
        target: Target<'_>,
        line: usize,
        is_current_line: bool,
        selection: Option<&Range<ByteOffset>>,
        decorations: &Decorations,
    ) -> VisibleLine {
        let buffer = target.entry.document.buffer();
        let composed = ComposedLine::new(
            buffer,
            line,
            target.view.composition(),
            target.entry.indent.width(),
        );
        let len = composed.display.text().len();
        let line_diff = decorations.line_diffs.get(&line).copied();

        let whole_line = line_diff
            .map(BackgroundKind::DiffLine)
            .into_iter()
            .chain(is_current_line.then_some(BackgroundKind::CurrentLine))
            .map(|kind| BackgroundHighlight {
                range: 0..len,
                kind,
            });
        let ranged = decorations
            .matching_brackets
            .iter()
            .map(|range| (snap(buffer, range), BackgroundKind::MatchingBracket))
            .chain(
                decorations
                    .search_matches
                    .iter()
                    .map(|range| (snap(buffer, range), BackgroundKind::SearchMatch)),
            )
            .chain(
                decorations
                    .active_search_match
                    .iter()
                    .map(|range| (snap(buffer, range), BackgroundKind::ActiveSearchMatch)),
            )
            .chain(
                selection
                    .into_iter()
                    .map(|range| (range.clone(), BackgroundKind::Selection)),
            )
            .filter_map(|(range, kind)| {
                let range = match kind {
                    // `^` や `$` などの空の一致も位置が分かるように、空の範囲のまま渡す。
                    BackgroundKind::SearchMatch | BackgroundKind::ActiveSearchMatch
                        if range.is_empty() =>
                    {
                        composed.position(range.start)?
                    }
                    _ => composed.overlap(&range)?,
                };
                Some(BackgroundHighlight { range, kind })
            });
        let mut bg_highlights: Vec<_> = whole_line.chain(ranged).collect();
        bg_highlights.sort_by_key(|highlight| (highlight.kind, highlight.range.start));

        // 装飾は可視範囲の全行分を持つため、行に重ならないものは文字の境界にそろえる前に除く。
        let syntax: Vec<_> = decorations
            .syntax
            .iter()
            .filter(|(range, _)| range.start < composed.end && range.end > composed.start)
            .filter_map(|(range, token)| Some((composed.overlap(&snap(buffer, range))?, *token)))
            .collect();
        let diagnostics: Vec<_> = decorations
            .diagnostics
            .iter()
            .filter_map(|(range, kind)| Some((composed.overlap(&snap(buffer, range))?, *kind)))
            .collect();
        let style_spans = normalize_style_spans(len, &syntax, composed.preedit(), &diagnostics);

        let cursor = (is_current_line && self.active_focus() == Focus::Pane(PaneFocus::Editor))
            .then(|| {
                cursor_in(
                    buffer,
                    target.view.selection().head,
                    &composed,
                    self.vim.mode(),
                )
            });

        VisibleLine {
            line_index: line,
            is_current_line,
            display: composed.display,
            line_diff,
            bg_highlights,
            style_spans,
            cursor,
        }
    }

    /// アクティブなビューのカーソルの `(行, 左端の表示列, 表示列数)`。
    pub(super) fn cursor_columns(&self) -> (usize, usize, usize) {
        self.cursor_columns_of(self.active_view_id())
    }

    /// `id` のビューのカーソルの `(行, 左端の表示列, 表示列数)`。変換中は、変換中の文字列内の
    /// カーソル。
    pub(super) fn cursor_columns_of(&self, id: ViewId) -> (usize, usize, usize) {
        let view = &self.views[&id];
        let entry = &self.documents[&view.document_id()];
        let buffer = entry.document.buffer();
        let head = view.selection().head;
        let line = cursor_line(buffer, view);
        let composed = ComposedLine::new(buffer, line, view.composition(), entry.indent.width());
        // 表示していないビューは、表示に戻るときにはNormalモードになる。
        let mode = if id == self.active_view_id() {
            self.vim.mode()
        } else {
            VimMode::Normal
        };
        let range = cursor_in(buffer, head, &composed, mode).range;
        let column = composed.display.column_of(range.start);
        let width = (composed.display.column_of(range.end) - column).max(1);
        (line, column, width)
    }

    /// Visualモードで強調する文書の範囲。行末や空の行を含む場合は、改行の分も含める。
    fn visual_selection(&self) -> Option<Range<ByteOffset>> {
        if !matches!(self.vim.mode(), VimMode::Visual { .. }) {
            return None;
        }
        let buffer = self.document().buffer();
        let selection = self.view().selection();
        let line_of = |at| buffer.byte_to_point(at).line;
        let line_end = |line| buffer.line_end_byte(line).unwrap_or(buffer.byte_len());
        let (start, end) = (selection.start(), selection.end());
        Some(match self.view().granularity() {
            SelectionGranularity::Line => {
                let first = buffer.line_start_byte(line_of(start)).unwrap_or(start);
                first..ByteOffset(line_end(line_of(end)).0 + 1)
            }
            SelectionGranularity::Char => {
                let after = if end < line_end(line_of(end)) {
                    buffer.next_grapheme_boundary(end)
                } else {
                    ByteOffset(end.0 + 1)
                };
                start..after
            }
        })
    }
}
