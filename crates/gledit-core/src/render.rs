//! 可視行の描画データ（ADR-0012）。色とGPUIの型は含まない。

use std::collections::BTreeMap;
use std::ops::Range;

use crate::display::DisplayLine;
use crate::position::ByteOffset;

/// 行単位の差分の種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DiffLineKind {
    Added,
    Modified,
    /// この行の下で行が削除された。
    DeletedBelow,
}

/// 背景の種類。後ろに並ぶ種類ほど上に塗る。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BackgroundKind {
    DiffLine(DiffLineKind),
    CurrentLine,
    /// カーソル位置の括弧と、その相手。
    MatchingBracket,
    SearchMatch,
    ActiveSearchMatch,
    Selection,
}

/// 構文ハイライトのトークンの種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TokenKind {
    Keyword,
    Type,
    Function,
    String,
    Number,
    Comment,
    Operator,
    Variable,
    Constant,
    Punctuation,
}

/// 文字の見た目の種類。後ろに並ぶ種類ほど優先する。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum TextStyleKind {
    #[default]
    Default,
    Syntax(TokenKind),
    /// IMEの変換中の文字列。
    Composition,
}

/// 診断の下線。文字の色とは独立して重ねる。重なる場合は、後ろに並ぶ種類を優先する。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DiagnosticUnderline {
    Warning,
    Error,
}

/// 背景を塗る範囲。[`BackgroundKind::DiffLine`] と [`BackgroundKind::CurrentLine`] は行全体に塗る。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackgroundHighlight {
    /// [`DisplayLine::text`] 内のバイト範囲。空の行や改行だけを含む場合と、検索の空の一致では
    /// 空になる。空の範囲も、位置が分かるように1セル分を塗る。
    pub range: Range<usize>,
    pub kind: BackgroundKind,
}

/// 同じ見た目で描画する区間。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StyledSpan {
    /// [`DisplayLine::text`] 内のバイト範囲。
    pub range: Range<usize>,
    pub style: TextStyleKind,
    pub underline: Option<DiagnosticUnderline>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorStyle {
    /// Normal、Visualモードの、書記素を覆うカーソル。
    Block,
    /// Insertモードの、文字の左に引くカーソル。
    Bar,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CursorDraw {
    /// [`DisplayLine::text`] 内のバイト範囲。[`CursorStyle::Bar`] と行末のカーソルは空になる。
    pub range: Range<usize>,
    pub style: CursorStyle,
}

/// 1論理行の描画データ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VisibleLine {
    pub line_index: usize,
    /// キー入力を受け取るビューの、カーソルのある行。
    pub is_current_line: bool,
    /// IMEの変換中の文字列を差し込み、タブを展開した行。
    pub display: DisplayLine,
    pub line_diff: Option<DiffLineKind>,
    /// 下から上へ塗る順に並ぶ。
    pub bg_highlights: Vec<BackgroundHighlight>,
    /// `display` のテキスト全体を、昇順で隙間も重なりもなく分割する。
    pub style_spans: Vec<StyledSpan>,
    /// 本文がキー入力を受け取る間の、カーソルのある行だけが持つ。
    pub cursor: Option<CursorDraw>,
}

/// 可視行に重ねる装飾。範囲は文書のUTF-8バイト位置で、複数の行にまたがってよい。
/// 可視行に重なる範囲だけを渡せばよい。
#[derive(Debug, Clone, Default)]
pub struct Decorations {
    /// 論理行番号ごとの差分。
    pub line_diffs: BTreeMap<usize, DiffLineKind>,
    pub matching_brackets: Vec<Range<ByteOffset>>,
    pub search_matches: Vec<Range<ByteOffset>>,
    pub active_search_match: Option<Range<ByteOffset>>,
    /// 重なる場合は、後ろの要素を優先する。
    pub syntax: Vec<(Range<ByteOffset>, TokenKind)>,
    pub diagnostics: Vec<(Range<ByteOffset>, DiagnosticUnderline)>,
}

/// `0..len` を、昇順で隙間も重なりもない区間へ分割する。GPUIの `TextRun` は区間の重なりを
/// 表せない。入力の範囲は、表示テキストの文字境界でなければならない。
pub(crate) fn normalize_style_spans(
    len: usize,
    syntax: &[(Range<usize>, TokenKind)],
    composition: Option<Range<usize>>,
    diagnostics: &[(Range<usize>, DiagnosticUnderline)],
) -> Vec<StyledSpan> {
    let mut bounds = vec![0, len];
    bounds.extend(
        syntax
            .iter()
            .map(|(range, _)| range)
            .chain(composition.iter())
            .chain(diagnostics.iter().map(|(range, _)| range))
            .flat_map(|range| [range.start.min(len), range.end.min(len)]),
    );
    bounds.sort_unstable();
    bounds.dedup();

    let mut styles = vec![(TextStyleKind::Default, None); bounds.len() - 1];
    let segments = |range: &Range<usize>| {
        let index = |at: usize| bounds.partition_point(|&bound| bound < at.min(len));
        let start = index(range.start);
        start..index(range.end).max(start)
    };
    for (range, token) in syntax {
        for style in &mut styles[segments(range)] {
            style.0 = TextStyleKind::Syntax(*token);
        }
    }
    if let Some(range) = &composition {
        for style in &mut styles[segments(range)] {
            style.0 = TextStyleKind::Composition;
        }
    }
    for (range, underline) in diagnostics {
        for style in &mut styles[segments(range)] {
            style.1 = style.1.max(Some(*underline));
        }
    }

    let mut spans: Vec<StyledSpan> = Vec::new();
    for (bound, (style, underline)) in bounds.windows(2).zip(styles) {
        match spans.last_mut() {
            Some(last) if last.style == style && last.underline == underline => {
                last.range.end = bound[1];
            }
            _ => spans.push(StyledSpan {
                range: bound[0]..bound[1],
                style,
                underline,
            }),
        }
    }
    spans
}
