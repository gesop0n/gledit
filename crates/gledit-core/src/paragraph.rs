//! 段落移動（`{` / `}`）の移動先（ADR-0043）。長さ0の行と、スペースとタブだけの行を空行とする。

use crate::buffer::TextBuffer;
use crate::position::ByteOffset;

fn is_blank(buf: &TextBuffer, line: usize) -> bool {
    buf.line_text(line)
        .is_none_or(|text| text.chars().all(|ch| ch == ' ' || ch == '\t'))
}

/// `}` の移動先を返す。`from` より後にある空行の並びの先頭を `count` 回たどり、その行頭を
/// 移動先にする。空行がないまま最終行に着いた場合と、最終行からさらに進む場合は、最終行の
/// 末尾（最後の文字の直後）にする。移動先は `from` より前にならない。
pub(crate) fn forward(buf: &TextBuffer, from: ByteOffset, count: usize) -> ByteOffset {
    let last = buf.line_count() - 1;
    let mut line = buf.byte_to_point(from).line;
    for _ in 0..count {
        if line == last {
            // 空行でも行頭を返すと、行の途中からは逆向きの移動になる。
            return buf.line_end_byte(last).unwrap_or(from);
        }
        while line < last && is_blank(buf, line) {
            line += 1;
        }
        while line < last && !is_blank(buf, line) {
            line += 1;
        }
    }
    let target = if is_blank(buf, line) {
        buf.line_start_byte(line)
    } else {
        buf.line_end_byte(line)
    };
    target.unwrap_or(from)
}

/// `{` の移動先を返す。`from` より前にある空行の並びの先頭を `count` 回たどり、その行頭を
/// 移動先にする。空行がなければ先頭行の行頭にする。
pub(crate) fn backward(buf: &TextBuffer, from: ByteOffset, count: usize) -> ByteOffset {
    let mut line = buf.byte_to_point(from).line;
    for _ in 0..count {
        if line == 0 {
            break;
        }
        while line > 0 && is_blank(buf, line) {
            line -= 1;
        }
        while line > 0 && !is_blank(buf, line) {
            line -= 1;
        }
        while line > 0 && is_blank(buf, line - 1) {
            line -= 1;
        }
    }
    buf.line_start_byte(line).unwrap_or(from)
}
