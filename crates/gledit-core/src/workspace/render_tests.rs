//! 可視行の描画データと装飾の重ね順（ADR-0012）の振る舞い。

use std::collections::BTreeMap;
use std::ops::Range;

use super::Workspace;
use super::editing_tests::press;
use crate::{
    BackgroundKind, ByteOffset, CursorStyle, Decorations, DiagnosticUnderline, DiffLineKind,
    StyledSpan, TextStyleKind, TokenKind, VisibleLine,
};

fn bytes(range: Range<usize>) -> Range<ByteOffset> {
    ByteOffset(range.start)..ByteOffset(range.end)
}

fn line(ws: &Workspace, index: usize) -> VisibleLine {
    ws.visible_lines(index..index + 1).remove(0)
}

fn decorated(ws: &Workspace, decorations: &Decorations) -> VisibleLine {
    ws.visible_lines_with_decorations(0..1, decorations)
        .remove(0)
}

fn backgrounds(line: &VisibleLine) -> Vec<(BackgroundKind, Range<usize>)> {
    line.bg_highlights
        .iter()
        .map(|highlight| (highlight.kind, highlight.range.clone()))
        .collect()
}

fn selected(line: &VisibleLine) -> Option<Range<usize>> {
    line.bg_highlights
        .iter()
        .find(|highlight| highlight.kind == BackgroundKind::Selection)
        .map(|highlight| highlight.range.clone())
}

fn span(range: Range<usize>, style: TextStyleKind) -> StyledSpan {
    StyledSpan {
        range,
        style,
        underline: None,
    }
}

#[test]
fn only_the_requested_lines_of_the_document_are_built() {
    let ws = Workspace::from_text("a\n\tb\nc");

    let lines = ws.visible_lines(1..10);

    assert_eq!(
        lines
            .iter()
            .map(|line| (line.line_index, line.display.text()))
            .collect::<Vec<_>>(),
        [(1, "    b"), (2, "c")]
    );
    assert!(ws.visible_lines(5..9).is_empty());
}

#[test]
fn backgrounds_are_ordered_from_bottom_to_top() {
    let mut ws = Workspace::from_text("abcdefgh");
    press(&mut ws, "vl");
    let decorations = Decorations {
        line_diffs: BTreeMap::from([(0, DiffLineKind::Modified)]),
        search_matches: vec![bytes(4..6), bytes(0..2)],
        active_search_match: Some(bytes(4..6)),
        ..Decorations::default()
    };

    let line = decorated(&ws, &decorations);

    assert_eq!(line.line_diff, Some(DiffLineKind::Modified));
    assert_eq!(
        backgrounds(&line),
        [
            (BackgroundKind::DiffLine(DiffLineKind::Modified), 0..8),
            (BackgroundKind::CurrentLine, 0..8),
            (BackgroundKind::SearchMatch, 0..2),
            (BackgroundKind::SearchMatch, 4..6),
            (BackgroundKind::ActiveSearchMatch, 4..6),
            (BackgroundKind::Selection, 0..2),
        ]
    );
}

#[test]
fn a_reversed_visual_selection_spans_lines_and_includes_empty_ones() {
    let mut ws = Workspace::from_text("ab\n\n\t漢字");
    press(&mut ws, "jjf字vkkl");

    let lines = ws.visible_lines(0..3);

    assert_eq!(selected(&lines[0]), Some(1..2));
    assert_eq!(selected(&lines[1]), Some(0..0));
    assert_eq!(selected(&lines[2]), Some(0..4 + "漢字".len()));
}

#[test]
fn linewise_visual_selection_covers_whole_lines_only_while_in_visual_mode() {
    let mut ws = Workspace::from_text("abc\ndef\nghi");
    press(&mut ws, "lVj");

    let lines = ws.visible_lines(0..3);
    assert_eq!(selected(&lines[0]), Some(0..3));
    assert_eq!(selected(&lines[1]), Some(0..3));
    assert_eq!(selected(&lines[2]), None);

    press(&mut ws, "\x1b");
    assert_eq!(selected(&line(&ws, 0)), None);
}

#[test]
fn a_search_match_across_lines_is_split_and_a_line_break_match_marks_the_line_end() {
    let ws = Workspace::from_text("ab\ncd");
    let decorations = Decorations {
        search_matches: vec![bytes(1..4), bytes(5..5)],
        ..Decorations::default()
    };

    let lines = ws.visible_lines_with_decorations(0..2, &decorations);

    let matches = |line: &VisibleLine| {
        backgrounds(line)
            .into_iter()
            .filter(|(kind, _)| *kind == BackgroundKind::SearchMatch)
            .map(|(_, range)| range)
            .collect::<Vec<_>>()
    };
    assert_eq!(matches(&lines[0]), vec![1..2]);
    // 空の一致は、位置を示す空の範囲のまま残る。
    assert_eq!(matches(&lines[1]), vec![0..1, 2..2]);

    let line_break = Decorations {
        search_matches: vec![bytes(2..3)],
        ..Decorations::default()
    };
    assert_eq!(matches(&decorated(&ws, &line_break)), vec![2..2]);
}

#[test]
fn text_without_decorations_is_one_default_span_and_an_empty_line_has_none() {
    let ws = Workspace::from_text("\tab\n");

    assert_eq!(
        line(&ws, 0).style_spans,
        [span(0..6, TextStyleKind::Default)]
    );
    assert!(line(&ws, 1).style_spans.is_empty());
}

#[test]
fn later_syntax_ranges_win_and_errors_outrank_warnings() {
    let ws = Workspace::from_text("\"a\\n\" x");
    let decorations = Decorations {
        syntax: vec![
            (bytes(0..5), TokenKind::String),
            (bytes(2..4), TokenKind::Constant),
        ],
        diagnostics: vec![
            (bytes(3..7), DiagnosticUnderline::Error),
            (bytes(1..7), DiagnosticUnderline::Warning),
        ],
        ..Decorations::default()
    };

    let spans = decorated(&ws, &decorations).style_spans;

    let string = TextStyleKind::Syntax(TokenKind::String);
    let constant = TextStyleKind::Syntax(TokenKind::Constant);
    let underlined = |range, style, underline| StyledSpan {
        range,
        style,
        underline: Some(underline),
    };
    assert_eq!(
        spans,
        [
            span(0..1, string),
            underlined(1..2, string, DiagnosticUnderline::Warning),
            underlined(2..3, constant, DiagnosticUnderline::Warning),
            underlined(3..4, constant, DiagnosticUnderline::Error),
            underlined(4..5, string, DiagnosticUnderline::Error),
            underlined(5..7, TextStyleKind::Default, DiagnosticUnderline::Error),
        ]
    );
}

#[test]
fn the_preedit_overrides_syntax_and_shifts_the_decorations_after_it() {
    let mut ws = Workspace::from_text("\tfunc x");
    press(&mut ws, "fnli");
    ws.ime_replace_and_mark_text(None, "にほ", None);
    let decorations = Decorations {
        syntax: vec![
            (bytes(1..5), TokenKind::Keyword),
            (bytes(6..7), TokenKind::Variable),
        ],
        diagnostics: vec![(bytes(3..5), DiagnosticUnderline::Error)],
        search_matches: vec![bytes(4..5)],
        ..Decorations::default()
    };

    let line = decorated(&ws, &decorations);

    // "    fun" + "にほ" + "c x"。構文の範囲は変換中の文字列をまたぐ。
    assert_eq!(line.display.text(), "    funにほc x");
    let keyword = TextStyleKind::Syntax(TokenKind::Keyword);
    assert_eq!(
        line.style_spans,
        [
            span(0..4, TextStyleKind::Default),
            span(4..6, keyword),
            StyledSpan {
                range: 6..7,
                style: keyword,
                underline: Some(DiagnosticUnderline::Error),
            },
            StyledSpan {
                range: 7..13,
                style: TextStyleKind::Composition,
                underline: Some(DiagnosticUnderline::Error),
            },
            StyledSpan {
                range: 13..14,
                style: keyword,
                underline: Some(DiagnosticUnderline::Error),
            },
            span(14..15, TextStyleKind::Default),
            span(15..16, TextStyleKind::Syntax(TokenKind::Variable)),
        ]
    );
    assert!(backgrounds(&line).contains(&(BackgroundKind::SearchMatch, 13..14)));
}

#[test]
fn decoration_offsets_inside_a_character_are_snapped_to_its_start() {
    let ws = Workspace::from_text("日本語");
    let decorations = Decorations {
        syntax: vec![(bytes(1..4), TokenKind::Comment)],
        ..Decorations::default()
    };

    assert_eq!(
        decorated(&ws, &decorations).style_spans,
        [
            span(0..3, TextStyleKind::Syntax(TokenKind::Comment)),
            span(3..9, TextStyleKind::Default),
        ]
    );
}

#[test]
fn the_cursor_is_a_block_over_the_grapheme_and_a_bar_while_inserting() {
    let cursor = |ws: &Workspace, index| {
        line(ws, index)
            .cursor
            .map(|cursor| (cursor.style, cursor.range))
    };
    let mut ws = Workspace::from_text("a\t👨‍👩‍👧\n");
    assert_eq!(cursor(&ws, 0), Some((CursorStyle::Block, 0..1)));
    assert_eq!(cursor(&ws, 1), None);

    press(&mut ws, "l");
    assert_eq!(cursor(&ws, 0), Some((CursorStyle::Block, 1..4)));

    press(&mut ws, "l");
    let emoji = 4..4 + "👨‍👩‍👧".len();
    assert_eq!(cursor(&ws, 0), Some((CursorStyle::Block, emoji)));

    press(&mut ws, "i");
    assert_eq!(cursor(&ws, 0), Some((CursorStyle::Bar, 4..4)));

    press(&mut ws, "\x1bj");
    assert_eq!(cursor(&ws, 1), Some((CursorStyle::Block, 0..0)));
}

#[test]
fn the_document_cursor_is_hidden_while_the_command_line_has_focus() {
    let mut ws = Workspace::from_text("abc");
    press(&mut ws, ":");

    let line = line(&ws, 0);

    assert!(line.cursor.is_none());
    assert!(line.is_current_line);
}

#[test]
fn the_cursor_follows_the_selected_position_inside_the_preedit() {
    let mut ws = Workspace::from_text("ab");
    press(&mut ws, "a");
    ws.ime_replace_and_mark_text(None, "にほ", Some(1..1));

    let cursor = line(&ws, 0).cursor.unwrap();

    assert_eq!(cursor.style, CursorStyle::Bar);
    assert_eq!(cursor.range, 4..4);
}
