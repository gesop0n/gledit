//! 本文のフォーカスを保ったまま重ねる、読み取り専用ポップアップ（ADR-0032）。
//!
//! キー入力、スクロール、表示や本文の変化で閉じる。入力先は変えないため、閉じる操作は要らない。

use serde_json::Value;

use super::Workspace;
use super::lsp_request::Origin;
use crate::ByteOffset;
use crate::display::{POPUP_LINES, PopupLine, PopupLineKind, PopupRows};
use crate::lsp::{LspServerId, ServerGeneration, parse_hover};

/// ポップアップに表示する内容の種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PopupKind {
    /// `K` で要求した型と説明。
    Hover,
    /// `<Space>hp` で表示する、カーソル行のハンクの変更前の内容（ADR-0037）。
    GitHunk,
    /// `:lsp-info` で表示する、言語サーバーの状態（ADR-0061）。
    LspInfo,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadOnlyPopup {
    pub kind: PopupKind,
    /// 表示位置の基準にする、表示中の文書内の位置。
    pub anchor: ByteOffset,
    /// 表示する行。上限を超えた場合の最終行は、表示しない行数の案内。
    pub lines: Vec<PopupLine>,
    /// 上限を超えたため表示しない行数。
    pub truncated_lines: usize,
}

impl ReadOnlyPopup {
    /// 表示する行数の上限。省略した行数の案内も含む。
    pub const MAX_LINES: usize = POPUP_LINES;

    /// 表示しない行が `hidden` 行ある場合に、最終行にする案内。
    pub fn omission_note(hidden: usize) -> String {
        format!("… ({hidden} more lines)")
    }

    fn new(kind: PopupKind, anchor: ByteOffset, rows: PopupRows) -> Self {
        let count = rows.count();
        let mut lines = rows.into_kept();
        let mut truncated_lines = 0;
        if count > Self::MAX_LINES {
            truncated_lines = count - (Self::MAX_LINES - 1);
            lines.truncate(Self::MAX_LINES - 1);
            lines.push(PopupLine {
                kind: PopupLineKind::Omission,
                text: Self::omission_note(truncated_lines),
                warning: None,
            });
        }
        Self {
            kind,
            anchor,
            lines,
            truncated_lines,
        }
    }
}

/// 表示中のポップアップと、閉じる条件を判定するための、開いた時点の状態。
#[derive(Debug)]
pub(super) struct PopupState {
    popup: ReadOnlyPopup,
    origin: Origin,
    /// 内容を返した言語サーバーのプロセス。
    server: Option<(LspServerId, ServerGeneration)>,
}

impl Workspace {
    /// 表示中の読み取り専用ポップアップ。表示中も、[`Self::active_focus`] と
    /// [`Self::accepts_text_input`] は変わらない。
    pub fn popup(&self) -> Option<&ReadOnlyPopup> {
        self.popup.as_ref().map(|state| &state.popup)
    }

    /// ポップアップを閉じ、ホバーの応答を待っていれば取り消す。表示する領域の大きさの変化など、
    /// コアが知り得ない変化があった場合に呼び出し側が呼ぶ。
    pub fn dismiss_popup(&mut self) {
        self.popup = None;
        self.cancel_hover_request();
    }

    /// 開いた後に利用者が操作するか本文が変わった場合と、内容を返したサーバーが停止か再起動を
    /// した場合は閉じる。
    pub(super) fn dismiss_stale_popup(&mut self) {
        let stale = self.popup.as_ref().is_some_and(|state| {
            !self.is_idle()
                || self.origin() != state.origin
                || state.server.is_some_and(|(server, generation)| {
                    !self.is_serving(state.origin.document(), server, generation)
                })
        });
        if stale {
            self.dismiss_popup();
        }
    }

    pub(super) fn show_hunk_preview(&mut self, rows: PopupRows) {
        let origin = self.origin();
        self.popup = Some(PopupState {
            popup: ReadOnlyPopup::new(PopupKind::GitHunk, origin.head, rows),
            origin,
            server: None,
        });
    }

    /// ハンクプレビューを表示していれば閉じる。行差分を取得し直すと、内容が古くなる。
    pub(super) fn dismiss_hunk_preview(&mut self) {
        self.popup
            .take_if(|state| state.popup.kind == PopupKind::GitHunk);
    }

    /// `server` は、表示する状態の元になった、準備を終えたサーバー。停止か再起動をすると閉じる。
    pub(super) fn show_lsp_info_popup(
        &mut self,
        rows: PopupRows,
        server: Option<(LspServerId, ServerGeneration)>,
    ) {
        let origin = self.origin();
        self.popup = Some(PopupState {
            popup: ReadOnlyPopup::new(PopupKind::LspInfo, origin.head, rows),
            origin,
            server,
        });
    }

    pub(super) fn show_hover(
        &mut self,
        result: &Value,
        server: LspServerId,
        generation: ServerGeneration,
    ) {
        let rows = parse_hover(result, self.tab_width());
        if rows.count() == 0 {
            return self.report_lsp_request("No hover information".to_string());
        }
        let origin = self.origin();
        self.popup = Some(PopupState {
            popup: ReadOnlyPopup::new(PopupKind::Hover, origin.head, rows),
            origin,
            server: Some((server, generation)),
        });
    }
}
