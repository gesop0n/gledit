//! Preparing a logical line for rendering.

use std::borrow::Cow;
use std::ops::Range;

use unicode_segmentation::UnicodeSegmentation;

use crate::buffer::grapheme_display_width;

/// 表示テキストの書記素1つ分の位置。タブは展開した空白ごとに1つになる。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayCell {
    /// [`DisplayLine::text`] 内のバイト範囲。
    pub range: Range<usize>,
    /// 左端の表示列。
    pub column: usize,
    /// 占める表示列数。
    pub width: usize,
}

/// A line with tabs expanded to spaces, using the same tab stops as
/// [`crate::TextBuffer::byte_to_display_column`], plus the byte mapping back to the source line.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DisplayLine {
    text: String,
    /// `(source byte offset of a tab, number of spaces it became)`, in source order.
    tabs: Vec<(usize, usize)>,
    cells: Vec<DisplayCell>,
}

impl DisplayLine {
    pub fn expand(source: &str, tab_width: usize) -> Self {
        let tab_width = tab_width.max(1);
        let mut text = String::with_capacity(source.len());
        let mut tabs = Vec::new();
        let mut cells = Vec::new();
        let mut source_byte = 0;
        for (grapheme, column, width) in grapheme_columns(source, tab_width) {
            let start = text.len();
            if grapheme == "\t" {
                tabs.push((source_byte, width));
                text.extend(std::iter::repeat_n(' ', width));
                cells.extend((0..width).map(|space| DisplayCell {
                    range: start + space..start + space + 1,
                    column: column + space,
                    width: 1,
                }));
            } else {
                text.push_str(grapheme);
                cells.push(DisplayCell {
                    range: start..text.len(),
                    column,
                    width,
                });
            }
            source_byte += grapheme.len();
        }
        Self { text, tabs, cells }
    }

    /// The text to shape and paint.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Byte offset in [`Self::text`] of a byte offset in the source line.
    pub fn to_display(&self, source_byte: usize) -> usize {
        let added: usize = self
            .tabs
            .iter()
            .take_while(|(position, _)| *position < source_byte)
            .map(|(_, spaces)| spaces - 1)
            .sum();
        (source_byte + added).min(self.text.len())
    }

    /// 表示順に並ぶ書記素の位置。
    pub fn cells(&self) -> &[DisplayCell] {
        &self.cells
    }

    /// 行全体の表示列数。
    pub fn width(&self) -> usize {
        self.cells.last().map_or(0, |cell| cell.column + cell.width)
    }

    /// 行を `columns` 表示列以下に分ける。書記素の途中では分けないため、`columns` より広い書記素は、
    /// それだけで1行になる。空の行は、空の1行になる。
    pub fn wrap(&self, columns: usize) -> Vec<&str> {
        let mut lines = Vec::new();
        let (mut start, mut start_column) = (0, 0);
        for cell in &self.cells {
            if cell.column + cell.width - start_column > columns && cell.range.start > start {
                lines.push(&self.text[start..cell.range.start]);
                (start, start_column) = (cell.range.start, cell.column);
            }
        }
        lines.push(&self.text[start..]);
        lines
    }

    /// `display_byte` を含む書記素の左端の表示列。末尾以降では行全体の表示列数。
    pub fn column_of(&self, display_byte: usize) -> usize {
        let index = self
            .cells
            .partition_point(|cell| cell.range.end <= display_byte);
        self.cells
            .get(index)
            .map_or_else(|| self.width(), |cell| cell.column)
    }
}

/// 読み取り専用ポップアップの最大幅（表示列数。ADR-0032）。
pub(crate) const POPUP_COLUMNS: usize = 72;
/// 読み取り専用ポップアップの最大行数。省略した行数の案内も含む（ADR-0032）。
pub(crate) const POPUP_LINES: usize = 16;

/// 読み取り専用ポップアップの行の意味（ADR-0041）。表示する側は、色と帯を種別ごとに決める。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PopupLineKind {
    /// ハンクの見出し。
    Header,
    /// 削除されて、本文にない行。
    Removed,
    /// 内容の代わりに表示する補足。
    Note,
    /// ホバーの本文。
    Body,
    /// 表示しない行数の案内。
    Omission,
}

/// 読み取り専用ポップアップの、表示上の1行。折り返した行は、元の行の種別を引き継ぐ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PopupLine {
    pub kind: PopupLineKind,
    pub text: String,
    /// 見出しに添える注意書き。`text` には含まない。
    pub warning: Option<&'static str>,
}

/// 読み取り専用ポップアップに表示する行。先頭の [`POPUP_LINES`] 行だけを保持し、後の行は文字列を
/// 作らずに数える。削除した行は、圧縮したJSONのように1行がきわめて長い場合がある。
#[derive(Debug, Default)]
pub(crate) struct PopupRows {
    kept: Vec<PopupLine>,
    count: usize,
}

impl PopupRows {
    /// `line` を [`POPUP_COLUMNS`] 表示列以下に折り返して追加する。タブ以外の制御文字は置き換え、
    /// タブは `line` の先頭を基準に展開する。`prefix` は最初の行の先頭に付ける。
    pub(crate) fn push(&mut self, kind: PopupLineKind, prefix: &str, line: &str, tab_width: usize) {
        let replaced = |ch: char| ch.is_control() && ch != '\t';
        let line = if line.contains(replaced) {
            Cow::Owned(line.replace(replaced, "\u{fffd}"))
        } else {
            Cow::Borrowed(line)
        };
        let mut row = self.open_row(kind, prefix);
        let mut columns = display_width(prefix, 1);
        for (grapheme, _, width) in grapheme_columns(&line, tab_width) {
            // タブは空白にするため、行の境目で分けられる。
            let (cell, cell_width, cells) = if grapheme == "\t" {
                (" ", 1, width)
            } else {
                (grapheme, width, 1)
            };
            for _ in 0..cells {
                if columns > 0 && columns + cell_width > POPUP_COLUMNS {
                    self.close_row(row);
                    row = self.open_row(kind, "");
                    columns = 0;
                }
                if let Some(row) = &mut row {
                    row.text.push_str(cell);
                }
                columns += cell_width;
            }
        }
        self.close_row(row);
    }

    /// 見出しを追加する。`warning` は、折り返した見出しの最後の行に添える。
    pub(crate) fn push_header(
        &mut self,
        title: &str,
        warning: Option<&'static str>,
        tab_width: usize,
    ) {
        self.push(PopupLineKind::Header, "", title, tab_width);
        // 保持した行が総数と同じなら、末尾は今追加した見出しの行。
        if self.kept.len() == self.count
            && let Some(last) = self.kept.last_mut()
        {
            last.warning = warning;
        }
    }

    /// 追加した行の総数。保持していない行も含む。
    pub(crate) fn count(&self) -> usize {
        self.count
    }

    /// 保持している先頭の行。
    pub(crate) fn into_kept(self) -> Vec<PopupLine> {
        self.kept
    }

    /// 次の行を保持する場合は、`prefix` で始まる行を返す。
    fn open_row(&self, kind: PopupLineKind, prefix: &str) -> Option<PopupLine> {
        (self.kept.len() < POPUP_LINES).then(|| PopupLine {
            kind,
            text: prefix.to_string(),
            warning: None,
        })
    }

    fn close_row(&mut self, row: Option<PopupLine>) {
        self.count += 1;
        self.kept.extend(row);
    }
}

/// `source` の書記素と、タブを展開したときの左端の表示列、占める表示列数。
fn grapheme_columns(source: &str, tab_width: usize) -> impl Iterator<Item = (&str, usize, usize)> {
    let tab_width = tab_width.max(1);
    source.graphemes(true).scan(0, move |next, grapheme| {
        let column = *next;
        let width = grapheme_display_width(grapheme, column, tab_width);
        *next += width;
        Some((grapheme, column, width))
    })
}

/// [`DisplayLine::expand`] した行の表示列数を、行の内容を複製せずに求める。
pub(crate) fn display_width(source: &str, tab_width: usize) -> usize {
    grapheme_columns(source, tab_width)
        .last()
        .map_or(0, |(_, column, width)| column + width)
}

/// タブ以外の制御文字は整形できないため置き換え、タブは空白1つにした、1行の表示用の形。
fn single_line(text: &str) -> DisplayLine {
    let text = text.replace(|ch: char| ch.is_control() && ch != '\t', "\u{fffd}");
    DisplayLine::expand(&text, 1)
}

/// `text` を `columns` 表示列に収める。収まらない場合は、後ろを `…` で省略する。改行などの
/// 制御文字は置き換える。
pub fn fit_end(text: &str, columns: usize) -> String {
    let display = single_line(text);
    if display.width() <= columns {
        return display.text().to_string();
    }
    let Some(kept) = columns.checked_sub(1) else {
        return String::new();
    };
    let end = display
        .cells()
        .iter()
        .take_while(|cell| cell.column + cell.width <= kept)
        .last()
        .map_or(0, |cell| cell.range.end);
    format!("{}…", &display.text()[..end])
}

/// `path` を `columns` 表示列に収める。収まらない場合は、ファイル名が残るように前を `…` で
/// 省略する。改行などの制御文字は置き換える。
pub fn fit_path(path: &str, columns: usize) -> String {
    let display = single_line(path);
    if display.width() <= columns {
        return display.text().to_string();
    }
    let cut = display.width() - columns.saturating_sub(1);
    let start = display
        .cells()
        .iter()
        .find(|cell| cell.column >= cut)
        .map_or(display.text().len(), |cell| cell.range.start);
    format!("…{}", &display.text()[start..])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ByteOffset, TextBuffer};

    #[test]
    fn tabs_expand_to_the_same_stops_as_display_columns() {
        let source = "\ta\t日\tb";
        let line = DisplayLine::expand(source, 4);
        assert_eq!(line.text(), "    a   日  b");

        let buf = TextBuffer::from_text(source);
        for (byte, _) in source.char_indices() {
            let column = buf.byte_to_display_column(ByteOffset(byte), 4).0;
            assert_eq!(
                line.column_of(line.to_display(byte)),
                column,
                "source byte {byte}"
            );
        }
        assert_eq!(line.to_display(source.len()), line.text().len());
        assert_eq!(line.width(), 13);
    }

    #[test]
    fn a_long_path_keeps_its_end_within_the_columns() {
        assert_eq!(fit_path("src/main.rs", 20), "src/main.rs");
        assert_eq!(fit_path("crates/core/src/main.rs", 10), "…c/main.rs");
        // 全角の文字は、途中で分けずに省略する。
        assert_eq!(fit_path("日本語/ファイル.txt", 10), "…イル.txt");
        assert_eq!(fit_path("a\nb", 5), "a\u{fffd}b");
    }

    #[test]
    fn a_long_name_keeps_its_start_within_the_columns() {
        let exact = "feature/abcdefghijklmnop";
        assert_eq!(fit_end(exact, 24), exact);
        assert_eq!(
            fit_end("feature/abcdefghijklmnopq", 24),
            "feature/abcdefghijklmno…"
        );
        // 全角の文字と絵文字は、途中で分けずに省略する。
        assert_eq!(
            fit_end("日本語のブランチ名です", 24),
            "日本語のブランチ名です"
        );
        assert_eq!(
            fit_end("日本語のとても長いブランチ名です", 24),
            "日本語のとても長いブラ…"
        );
        assert_eq!(fit_end("ab🚀🚀", 5), "ab🚀…");
        assert_eq!(fit_end("ab🚀🚀", 4), "ab…");
        assert_eq!(fit_end("a\nb", 5), "a\u{fffd}b");
        assert_eq!(fit_end("abc", 0), "");
    }

    #[test]
    fn display_width_matches_the_expanded_line() {
        // タブ、全角、結合文字、ZWJや異体字セレクタを含む絵文字、制御文字。
        for source in [
            "",
            "abc",
            "\ta\t日本\tb",
            "e\u{301}\t👨\u{200d}👩\u{200d}👧\t❤\u{fe0f}🇯🇵x",
            "a\r\u{1}\tb",
        ] {
            for tab_width in [0, 1, 4, 8] {
                assert_eq!(
                    display_width(source, tab_width),
                    DisplayLine::expand(source, tab_width).width(),
                    "{source:?} with tab width {tab_width}"
                );
            }
        }
        assert_eq!(display_width("\t日a", 4), 7);
    }
}
