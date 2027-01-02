use crate::effect::LspRequestSlot;
use crate::lsp::{Cancellation, LspRequestKind};
use crate::pane::PaneId;
use crate::vim::VimMode;
use crate::workspace::lsp::LSP_NOT_READY;
use crate::workspace::{Focus, Overlay, PaneFocus, Workspace};
use crate::{ByteOffset, DocumentId, DocumentRevision, ViewId};

/// 要求が尋ねる対象と、要求した時点の表示。応答を使える条件を決める。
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
    /// ワークスペースシンボルのピッカーの検索語。同じピッカーを同じ検索語で開いている間だけ
    /// 応答を使う。
    WorkspaceSearch { picker_generation: u64 },
    /// Insertモードの補完と、候補の解決。IMEの未確定文字がない間だけ応答を使う。
    Completion(Origin),
    /// 文書を書き換える操作（リネーム、コードアクション）。位置を送るが、カーソルが動いても
    /// 書き換える対象は変わらないため、応答を使う。
    Edit(Origin),
}

impl RequestScope {
    pub(super) fn position(self) -> Option<ByteOffset> {
        match self {
            Self::Cursor(origin) | Self::Completion(origin) | Self::Edit(origin) => {
                Some(origin.head)
            }
            Self::Document { .. } | Self::WorkspaceSearch { .. } => None,
        }
    }

    pub(super) fn slot(self) -> LspRequestSlot {
        match self {
            Self::Cursor(_) | Self::Document { .. } => LspRequestSlot::Normal,
            Self::Edit(_) => LspRequestSlot::Edit,
            Self::WorkspaceSearch { .. } => LspRequestSlot::WorkspaceSearch,
            Self::Completion(_) => LspRequestSlot::Completion,
        }
    }

    /// カーソル位置と文書全体の要求は、ADR-0028のとおりクライアントで応答を捨てるだけにする。
    pub(super) fn cancellation(self) -> Cancellation {
        match self {
            Self::Cursor(_) | Self::Document { .. } => Cancellation::Local,
            Self::WorkspaceSearch { .. } | Self::Completion(_) | Self::Edit(_) => {
                Cancellation::Notify
            }
        }
    }
}

/// ある時点の表示とカーソル位置。後で変わった場合は、この時点を基準にした内容を使わない。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::workspace) struct Origin {
    shown: ShownDocument,
    pub(in crate::workspace) head: ByteOffset,
}

impl Origin {
    pub(in crate::workspace) fn document(self) -> DocumentId {
        self.shown.document
    }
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

    /// `origin` を作った時点の文書を、本文を変えずに同じペインで表示しているか。
    pub(in crate::workspace) fn shows(&self, origin: Origin) -> bool {
        self.shown_document() == origin.shown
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
            LspRequestKind::WorkspaceSymbol => RequestScope::WorkspaceSearch {
                picker_generation: self.picker_generation,
            },
            LspRequestKind::Completion | LspRequestKind::CompletionResolve => {
                RequestScope::Completion(self.origin())
            }
            LspRequestKind::PrepareRename
            | LspRequestKind::Rename
            | LspRequestKind::CodeAction
            | LspRequestKind::CodeActionResolve => RequestScope::Edit(self.origin()),
        }
    }

    /// カーソル位置について尋ねた要求だけを待つのをやめる。表示の比較では分からない移動の前に
    /// 呼ぶ。
    pub(in crate::workspace) fn cancel_cursor_lsp_request(&mut self) {
        if self
            .lsp_requests
            .get(&LspRequestSlot::Normal)
            .is_some_and(|pending| matches!(pending.scope, RequestScope::Cursor(_)))
        {
            self.cancel_lsp_slot(LspRequestSlot::Normal);
        }
    }

    /// ホバーの応答だけを待つのをやめる。応答は表示中の位置に重ねるため、表示位置が変わると
    /// 使えない。移動先を返すほかの要求は、待ち続ける。
    pub(in crate::workspace) fn cancel_hover_request(&mut self) {
        if self
            .lsp_requests
            .get(&LspRequestSlot::Normal)
            .is_some_and(|pending| pending.kind == LspRequestKind::Hover)
        {
            self.cancel_lsp_slot(LspRequestSlot::Normal);
        }
    }

    /// 要求した後にスコープの条件を満たさなくなった場合と、文書を担当するサーバーが変わった場合は、
    /// 要求を取り消す。
    pub(in crate::workspace) fn cancel_stale_lsp_requests(&mut self) {
        let slots: Vec<LspRequestSlot> = self.lsp_requests.keys().copied().collect();
        for slot in slots {
            let pending = &self.lsp_requests[&slot];
            if !self.is_current_scope(&pending.scope) {
                self.cancel_lsp_slot(slot);
            } else if !self.is_serving(pending.document, pending.server, pending.generation) {
                self.cancel_lsp_slot(slot);
                // サーバーの失敗を知らせるメッセージがあれば残す。
                self.status_message
                    .get_or_insert_with(|| LSP_NOT_READY.to_string());
                if slot == LspRequestSlot::WorkspaceSearch {
                    self.fail_symbol_search(LSP_NOT_READY);
                }
            }
        }
    }

    /// `scope` の要求の応答を、今の表示に反映できるか。
    pub(super) fn is_current_scope(&self, scope: &RequestScope) -> bool {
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
            RequestScope::WorkspaceSearch { picker_generation } => {
                self.overlay() == Some(Overlay::WorkspaceSymbolPicker)
                    && self.picker_generation == picker_generation
            }
            RequestScope::Completion(origin) => {
                self.vim.mode() == VimMode::Insert
                    && self.active_focus() == Focus::Pane(PaneFocus::Editor)
                    && self.composition().is_none()
                    && self.origin() == origin
            }
            // 保存の途中で本文を書き換えると、保存する内容と食い違うため、保存中は使わない。
            RequestScope::Edit(origin) => {
                self.shown_document() == origin.shown
                    && self.active_focus() == Focus::Pane(PaneFocus::Editor)
                    && self.vim.mode() == VimMode::Normal
                    && self.composition().is_none()
                    && !self.documents[&origin.shown.document].is_saving()
            }
        }
    }
}
