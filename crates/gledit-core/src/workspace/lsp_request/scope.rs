use crate::lsp::LspRequestKind;
use crate::pane::PaneId;
use crate::vim::VimMode;
use crate::workspace::lsp::LSP_NOT_READY;
use crate::workspace::{PaneFocus, Workspace};
use crate::{ByteOffset, DocumentId, DocumentRevision, ViewId};

/// 要求が尋ねる対象と、要求した時点の表示。
#[derive(Debug, Clone, Copy)]
pub(super) enum RequestScope {
    /// カーソル位置のシンボル。位置を送り、カーソルが動いた場合は応答を使わない。
    Cursor(Origin),
    /// 文書全体。位置を送らず、カーソルが動いても応答を使う。
    Document {
        shown: ShownDocument,
        /// ファイルツリーとGitビューからも要求するため、本文に限らない。
        focus: PaneFocus,
    },
}

impl RequestScope {
    pub(super) fn position(self) -> Option<ByteOffset> {
        match self {
            Self::Cursor(origin) => Some(origin.head),
            Self::Document { .. } => None,
        }
    }
}

/// ある時点の表示とカーソル位置。後で変わった場合は、この時点を基準にした内容を使わない。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::workspace) struct Origin {
    shown: ShownDocument,
    pub(in crate::workspace) head: ByteOffset,
}

/// ある時点にアクティブペインが表示していた文書と、その本文のバージョン。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ShownDocument {
    pane: PaneId,
    view: ViewId,
    document: DocumentId,
    revision: DocumentRevision,
}

impl Workspace {
    pub(in crate::workspace) fn origin(&self) -> Origin {
        Origin {
            shown: self.shown_document(),
            head: self.view().selection().head,
        }
    }

    fn shown_document(&self) -> ShownDocument {
        ShownDocument {
            pane: self.active_pane,
            view: self.active_view_id(),
            document: self.view().document_id(),
            revision: self.document().revision(),
        }
    }

    pub(super) fn request_scope(&self, kind: LspRequestKind) -> RequestScope {
        match kind {
            LspRequestKind::Definition
            | LspRequestKind::References
            | LspRequestKind::TypeDefinition
            | LspRequestKind::Implementation
            | LspRequestKind::Hover => RequestScope::Cursor(self.origin()),
            LspRequestKind::DocumentSymbol => RequestScope::Document {
                shown: self.shown_document(),
                focus: self.pane_focus,
            },
        }
    }

    /// カーソル位置について尋ねた要求だけを待つのをやめる。表示の比較では分からない移動の前に
    /// 呼ぶ。
    pub(in crate::workspace) fn cancel_cursor_lsp_request(&mut self) {
        if self
            .lsp_request
            .as_ref()
            .is_some_and(|pending| matches!(pending.scope, RequestScope::Cursor(_)))
        {
            self.cancel_lsp_request();
        }
    }

    /// ホバーの応答だけを待つのをやめる。応答は表示中の位置に重ねるため、表示位置が変わると
    /// 使えない。移動先を返すほかの要求は、待ち続ける。
    pub(in crate::workspace) fn cancel_hover_request(&mut self) {
        if self
            .lsp_request
            .as_ref()
            .is_some_and(|pending| pending.kind == LspRequestKind::Hover)
        {
            self.cancel_lsp_request();
        }
    }

    /// 要求した後に、利用者が操作するか本文が変わった場合と、サーバーが入れ替わった場合は、
    /// 要求を取り消す。
    pub(in crate::workspace) fn cancel_stale_lsp_request(&mut self) {
        let Some(pending) = &self.lsp_request else {
            return;
        };
        if !self.is_current_scope(&pending.scope) {
            self.cancel_lsp_request();
        } else if self
            .lsp
            .manager
            .sync_options(pending.server, pending.generation)
            .is_none()
        {
            self.cancel_lsp_request();
            // サーバーの失敗を知らせるメッセージがあれば残す。
            self.status_message
                .get_or_insert_with(|| LSP_NOT_READY.to_string());
        }
    }

    fn is_current_scope(&self, scope: &RequestScope) -> bool {
        match *scope {
            RequestScope::Cursor(origin) => self.is_idle() && self.origin() == origin,
            // 回数や `g` を伴うカーソル移動で取り消さないように、入力途中のキー列は調べない。
            RequestScope::Document { shown, focus } => {
                self.shown_document() == shown
                    && self.pane_focus == focus
                    && self.vim.mode() == VimMode::Normal
                    && self.overlay().is_none()
                    && self.composition().is_none()
                    && !self.is_confirming_substitute()
            }
        }
    }
}
