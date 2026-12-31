//! 座標系を区別するジャンプ先と、ペインごとの移動履歴（ADR-0017）。

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::anchor::AnchorId;
use crate::editor::clamp_normal_cursor;
use crate::file_io::FileMeta;
use crate::position::{ByteOffset, DisplayColumn, Point};
use crate::{DocumentId, TextBuffer};

/// ジャンプ先の位置。本文がない間は指定された座標系のまま持ち、対象の文書を読み込んでから
/// [`Self::resolve`] でバイト位置へ変換する。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TargetPosition {
    /// 行（1始まり）の先頭の非空白文字。空白だけの行では行頭。
    Line { line: usize },
    /// 行（0始まり）と表示列。
    Display { line: usize, column: DisplayColumn },
    /// 行（0始まり）と、行内のUTF-8バイト位置。
    Byte { line: usize, byte_col: usize },
    /// 行（0始まり）と、行内のUTF-16コード単位の位置。
    Utf16 { line: usize, utf16_col: usize },
    /// 文書の先頭からのUTF-8バイト位置。
    Offset(ByteOffset),
}

impl TargetPosition {
    /// 1始まりの行と表示列の指定を変換する。行の指定がなければ `None`。列の指定がなければ、
    /// 行の先頭の非空白文字を指す。
    pub fn from_line_column(line: Option<usize>, column: Option<usize>) -> Option<Self> {
        let line = line?;
        Some(match column {
            Some(column) => Self::Display {
                line: line.saturating_sub(1),
                column: DisplayColumn(column.saturating_sub(1)),
            },
            None => Self::Line { line },
        })
    }

    /// `buffer` 上のNormalモードのカーソル位置を返す。範囲外の行と列は文書と行の端に収め、
    /// 書記素の途中は書記素の先頭にする。`tab_width` は [`Self::Display`] の変換に使う。
    pub fn resolve(self, buffer: &TextBuffer, tab_width: usize) -> ByteOffset {
        let last_line = buffer.line_count() - 1;
        let offset = match self {
            Self::Line { line } => buffer.first_non_blank(line.saturating_sub(1).min(last_line)),
            Self::Display { line, column } => {
                buffer.display_column_to_byte(line, column, tab_width)
            }
            Self::Byte { line, byte_col } => buffer.point_to_byte(Point::new(line, byte_col)),
            Self::Utf16 { line, utf16_col } => buffer
                .line_utf16_to_byte(line.min(last_line), utf16_col)
                .unwrap_or(buffer.byte_len()),
            Self::Offset(offset) => offset,
        };
        clamp_normal_cursor(buffer, offset)
    }
}

/// 移動履歴に保持する件数の上限。
const JUMP_LIST_LIMIT: usize = 100;

/// 移動履歴の1件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct JumpEntry {
    /// 開いている文書。閉じた後は `None` で、`path` から開き直す。
    pub(crate) document: Option<DocumentId>,
    /// 開き直しに使うパス。
    pub(crate) path: Option<PathBuf>,
    /// シンボリックリンクなどを解決したパス。同じファイルかの判定に使う。
    pub(crate) canonical_path: Option<PathBuf>,
    /// 0始まりの行。
    pub(crate) line: usize,
    /// 行内のUTF-8バイト位置。
    pub(crate) byte_col: usize,
    /// `document` の編集に `line` を追従させる位置。
    pub(crate) anchor: Option<AnchorId>,
}

impl JumpEntry {
    pub(crate) fn position(&self) -> TargetPosition {
        TargetPosition::Byte {
            line: self.line,
            byte_col: self.byte_col,
        }
    }

    /// 同じファイルの同じ行を指すか。
    pub(crate) fn is_same_line(&self, other: &Self) -> bool {
        let same_file = self.document.is_some() && self.document == other.document
            || self.canonical_path.is_some() && self.canonical_path == other.canonical_path;
        same_file && self.line == other.line
    }
}

/// 移動履歴をたどる向き。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum JumpDirection {
    /// `Ctrl+o`。
    Older,
    /// `Ctrl+i`。
    Newer,
}

#[derive(Debug, Clone)]
struct Slot {
    /// 件を追加や削除で位置がずれても指せる番号。
    id: u64,
    entry: JumpEntry,
}

/// 1つのペインの移動履歴。
#[derive(Debug, Clone, Default)]
pub(crate) struct JumpList {
    /// 古い順。
    slots: Vec<Slot>,
    /// たどっている件の位置。`slots.len()` は、たどっていない状態。
    cursor: usize,
    next_id: u64,
}

impl JumpList {
    /// 移動する前の位置 `from` を追加する。履歴をたどっている途中なら、現在の件より先を捨てる。
    pub(crate) fn record(&mut self, from: JumpEntry) {
        self.slots.truncate(self.cursor.saturating_add(1));
        self.append(from);
        self.cursor = self.slots.len();
    }

    /// `direction` にある件のうち、`current` と違う行を指す最も近いもの。
    pub(crate) fn target(
        &self,
        current: &JumpEntry,
        direction: JumpDirection,
    ) -> Option<(u64, JumpEntry)> {
        let elsewhere = |slot: &&Slot| !slot.entry.is_same_line(current);
        let found = match direction {
            JumpDirection::Older => self.slots[..self.cursor].iter().rev().find(elsewhere),
            JumpDirection::Newer => self.slots.iter().skip(self.cursor + 1).find(elsewhere),
        };
        found.map(|slot| (slot.id, slot.entry.clone()))
    }

    /// `id` の件へ移る。たどり始める場合は、戻れるように `current` を末尾に追加する。
    pub(crate) fn step(&mut self, id: u64, current: JumpEntry) {
        if self.cursor == self.slots.len() {
            self.append(current);
        }
        self.cursor = self
            .slots
            .iter()
            .position(|slot| slot.id == id)
            .unwrap_or(self.slots.len());
    }

    /// 開いている文書の件の行番号を、`line_of` が返す現在の行にする。
    pub(crate) fn refresh(&mut self, line_of: impl Fn(DocumentId, AnchorId) -> Option<usize>) {
        for Slot { entry, .. } in &mut self.slots {
            if let (Some(document), Some(anchor)) = (entry.document, entry.anchor)
                && let Some(line) = line_of(document, anchor)
            {
                entry.line = line;
            }
        }
    }

    /// `document` の件が使っている位置。
    pub(crate) fn anchors(&self, document: DocumentId) -> HashSet<AnchorId> {
        self.slots
            .iter()
            .filter(|slot| slot.entry.document == Some(document))
            .filter_map(|slot| slot.entry.anchor)
            .collect()
    }

    /// `document` が `file` と結び付いたときに呼ぶ。`document` の件のパスを `file` のものにし、
    /// 同じファイルを指す閉じた文書の件を `document` に結び直す。`is_same_spelling` は、件の
    /// パスが `file` のパスと同じ表記かを返す。
    pub(crate) fn attach(
        &mut self,
        document: DocumentId,
        file: &FileMeta,
        is_same_spelling: impl Fn(&Path) -> bool,
        mut add_anchor: impl FnMut(usize) -> AnchorId,
    ) {
        for Slot { entry, .. } in &mut self.slots {
            let reopened = entry.document.is_none()
                && (entry.canonical_path.as_ref() == Some(&file.canonical_path)
                    || entry.path.as_deref().is_some_and(&is_same_spelling));
            if reopened {
                entry.document = Some(document);
                entry.anchor = Some(add_anchor(entry.line));
            }
            if entry.document == Some(document) {
                entry.path = Some(file.path.clone());
                entry.canonical_path = Some(file.canonical_path.clone());
            }
        }
    }

    /// `document` を閉じる。件の行番号は、`saved_line` が返す保存済みの本文の行にする。
    /// ファイルのない文書の件には戻れないため削除する。
    pub(crate) fn detach(
        &mut self,
        document: DocumentId,
        saved_line: impl Fn(AnchorId) -> Option<usize>,
    ) {
        self.retain(|entry| entry.document != Some(document) || entry.path.is_some());
        for Slot { entry, .. } in &mut self.slots {
            if entry
                .document
                .take_if(|current| *current == document)
                .is_some()
                && let Some(line) = entry.anchor.take().and_then(&saved_line)
            {
                entry.line = line;
            }
        }
    }

    /// 開き直せなかった `path` の件を削除する。
    pub(crate) fn forget(&mut self, path: &Path) {
        self.retain(|entry| entry.document.is_some() || entry.path.as_deref() != Some(path));
    }

    fn retain(&mut self, keep: impl Fn(&JumpEntry) -> bool) {
        let removed_before = self.slots[..self.cursor]
            .iter()
            .filter(|slot| !keep(&slot.entry))
            .count();
        self.slots.retain(|slot| keep(&slot.entry));
        self.cursor -= removed_before;
    }

    /// 末尾に追加する。末尾と同じ行の場合は、末尾の件の位置を置き換える。
    fn append(&mut self, entry: JumpEntry) {
        match self.slots.last_mut() {
            Some(last) if last.entry.is_same_line(&entry) => last.entry = entry,
            _ => {
                self.next_id += 1;
                self.slots.push(Slot {
                    id: self.next_id,
                    entry,
                });
            }
        }
        if self.slots.len() > JUMP_LIST_LIMIT {
            self.slots.remove(0);
            self.cursor = self.cursor.saturating_sub(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resolved(text: &str, position: TargetPosition) -> usize {
        position.resolve(&TextBuffer::from_text(text), 4).0
    }

    /// 行0は `ab`、行1はタブと全角と絵文字、行2は空白だけ、行3は空。
    const TEXT: &str = "ab\n\t日👨‍👩‍👧x\n  \n";

    #[test]
    fn a_line_target_lands_on_the_first_non_blank_of_a_one_based_line() {
        for (line, expected) in [(0, 0), (1, 0), (2, 4), (3, 27), (4, 30), (99, 30)] {
            assert_eq!(
                resolved(TEXT, TargetPosition::Line { line }),
                expected,
                "line {line}"
            );
        }
        assert_eq!(resolved("    ", TargetPosition::Line { line: 1 }), 0);
    }

    #[test]
    fn a_display_target_counts_tabs_and_wide_characters() {
        // タブは表示列0から3、`日` は4と5、家族の絵文字は6と7。
        for (column, expected) in [(0, 3), (3, 3), (4, 4), (5, 4), (6, 7), (8, 25), (99, 25)] {
            let position = TargetPosition::Display {
                line: 1,
                column: DisplayColumn(column),
            };
            assert_eq!(resolved(TEXT, position), expected, "column {column}");
        }
    }

    #[test]
    fn a_byte_target_snaps_to_the_start_of_its_grapheme() {
        // バイト位置1から4は `日`、4から22は結合した絵文字。
        for (byte_col, expected) in [(0, 3), (2, 4), (4, 7), (8, 7), (999, 25)] {
            let position = TargetPosition::Byte { line: 1, byte_col };
            assert_eq!(resolved(TEXT, position), expected, "byte {byte_col}");
        }
        let beyond = TargetPosition::Byte {
            line: 99,
            byte_col: 9,
        };
        assert_eq!(resolved(TEXT, beyond), 30);
    }

    #[test]
    fn a_utf16_target_counts_surrogate_pairs() {
        // 絵文字の人物はそれぞれUTF-16の2単位、結合に使う文字は1単位。位置3と6は絵文字の途中。
        for (utf16_col, expected) in [(1, 4), (2, 7), (3, 7), (6, 7), (10, 25), (99, 25)] {
            let position = TargetPosition::Utf16 { line: 1, utf16_col };
            assert_eq!(resolved(TEXT, position), expected, "utf16 {utf16_col}");
        }
    }

    #[test]
    fn an_offset_target_stays_on_a_cursor_position() {
        for (offset, expected) in [(2, 1), (5, 4), (999, 30)] {
            let position = TargetPosition::Offset(ByteOffset(offset));
            assert_eq!(resolved(TEXT, position), expected, "offset {offset}");
        }
    }

    #[test]
    fn line_and_column_arguments_are_one_based() {
        assert_eq!(TargetPosition::from_line_column(None, Some(3)), None);
        assert_eq!(
            TargetPosition::from_line_column(Some(2), None),
            Some(TargetPosition::Line { line: 2 })
        );
        assert_eq!(
            TargetPosition::from_line_column(Some(2), Some(5)),
            Some(TargetPosition::Display {
                line: 1,
                column: DisplayColumn(4),
            })
        );
    }
}
