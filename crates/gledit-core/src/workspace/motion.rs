//! 本文の半画面移動と、カーソル行の画面位置の調整（ADR-0043）。

use super::Workspace;
use crate::editor::clamp_normal_cursor;
use crate::selection::Selection;
use crate::vim::{LineAlignment, VimMode};

impl Workspace {
    /// アクティブペインの本文に収まる行数。表示範囲の大きさをまだ受け取っていなければ0。
    fn body_lines(&self) -> usize {
        self.view().seen_viewport.map_or(0, |(lines, _)| lines)
    }

    /// `Ctrl+d` / `Ctrl+u`。カーソルと表示位置を同じ向きへ移し、それぞれ文書の端で止める。
    pub(super) fn scroll_half_page(&mut self, down: bool, count: Option<usize>) {
        let height = self.body_lines();
        let step = count.unwrap_or((height / 2).max(1));
        let buffer = self.document().buffer();
        let last_line = buffer.line_count() - 1;
        let max_top = buffer.line_count().saturating_sub(height.max(1));
        let selection = self.view().selection();
        let line = buffer.byte_to_point(selection.head).line;
        let target = if down {
            line.saturating_add(step).min(last_line)
        } else {
            line.saturating_sub(step)
        };
        let head = clamp_normal_cursor(buffer, buffer.first_non_blank(target));
        let anchor = match self.vim.mode() {
            VimMode::Visual { .. } => selection.anchor,
            _ => head,
        };

        let view = self.active_view_mut();
        let top = view.scroll_top_line;
        view.scroll_top_line = if down {
            // ホイールで `max_top` より下まで送った表示は、上へ戻さない。
            top.saturating_add(step).min(max_top).max(top)
        } else {
            top.saturating_sub(step)
        };
        view.set_selection(Selection::new(anchor, head));
        view.set_goal_column(None);
        // 次の追従で、移った先の列を含めてカーソルを表示範囲に入れる。
        view.seen_cursor = None;
    }

    /// `zt` / `zz` / `zb`。カーソル行が表示範囲の上端、中央、下端に来るように表示位置を移す。
    /// 表示範囲の大きさをまだ受け取っていなければ何もしない。
    pub(super) fn align_cursor_line(&mut self, alignment: LineAlignment) {
        let height = self.body_lines();
        if height == 0 {
            return;
        }
        let rows_above = match alignment {
            LineAlignment::Top => 0,
            LineAlignment::Center => (height - 1) / 2,
            LineAlignment::Bottom => height - 1,
        };
        let cursor = self.cursor_columns();
        let view = self.active_view_mut();
        view.scroll_top_line = cursor.0.saturating_sub(rows_above);
        // 次の追従で、移した表示位置と横スクロール位置を戻さない。
        view.seen_cursor = Some(cursor);
    }
}
