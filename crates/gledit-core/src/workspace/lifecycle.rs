//! タブを閉じる操作とアプリの終了（ADR-0008、ADR-0009）。

use super::Workspace;
use crate::{DocumentId, DocumentRevision, ViewId};

const QUITTING_AFTER_SAVE: &str = "Quitting after the save finishes (:qa! again to quit now)";
pub(super) const QUIT_CANCELED: &str = "Quit canceled";

/// `:wq` / `:x` で保存の完了を待っているタブ。
#[derive(Debug, Clone, Copy)]
pub(super) struct CloseIntent {
    view: ViewId,
    /// 要求した時点のバージョン。保存中に編集された場合は閉じない。
    revision: DocumentRevision,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum Quit {
    #[default]
    No,
    /// 実行中の保存が終わってから終了する。
    AfterSaves,
    Now,
}

impl Workspace {
    /// Returns whether the app may quit (`Cmd+Q`, closing the window). With unsaved changes or a
    /// running save it refuses and explains why in the status message.
    pub fn request_quit(&mut self) -> bool {
        let message = if !self.saves_in_flight.is_empty() {
            "Save in progress; quit after it finishes".to_string()
        } else if let Some(document) = self.first_dirty_document() {
            if self.tabs.len() == 1 {
                "Unsaved changes (:w to save, :q! to quit without saving)".to_string()
            } else {
                format!(
                    "Unsaved changes in {} (:wqa to save all, :qa! to quit without saving)",
                    self.label(document)
                )
            }
        } else {
            return true;
        };
        // The command line would hide the warning.
        self.vim.cancel_command_line();
        self.command_composition = None;
        self.status_message = Some(message);
        false
    }

    /// `:q`。タブが複数あればアクティブなタブを閉じ、最後のタブならアプリを終了する。
    pub(super) fn quit_tab(&mut self, force: bool) {
        if self.tabs.len() > 1 {
            self.close_tab(force);
        } else {
            self.quit_all(force);
        }
    }

    /// `:qa`。
    pub(super) fn quit_all(&mut self, force: bool) {
        if force || self.request_quit() {
            self.quit_when_saved();
        }
    }

    /// `:bd`。最後のタブを閉じた場合は、空の無名バッファを1つ残す。
    pub(super) fn close_tab(&mut self, force: bool) {
        if !force && let Some(reason) = self.reason_to_keep(self.active_view) {
            self.status_message = Some(reason.to_string());
            return;
        }
        self.close_view(self.active_view);
    }

    /// `view` を閉じると未保存の内容を失う、または保存の失敗に気付けない場合の理由。
    fn reason_to_keep(&self, view: ViewId) -> Option<&'static str> {
        let document = self.views[&view].document_id();
        let shown_elsewhere = self
            .views
            .iter()
            .any(|(&id, other)| id != view && other.document_id() == document);
        if shown_elsewhere {
            return None;
        }
        let entry = &self.documents[&document];
        if entry.is_saving() {
            Some("Save in progress (add ! to close now)")
        } else if entry.document.is_dirty() {
            Some("Unsaved changes (:w to save, add ! to discard)")
        } else {
            None
        }
    }

    fn close_view(&mut self, view: ViewId) {
        let Some(index) = self.tabs.iter().position(|&tab| tab == view) else {
            return;
        };
        let was_active = view == self.active_view;
        if was_active {
            self.leave_active_view();
        }
        if self.tabs.len() == 1 {
            let document = self.insert_document("", None);
            self.active_view = self.alloc_view(document);
            self.tabs[0] = self.active_view;
        } else {
            self.tabs.remove(index);
            if was_active {
                self.active_view = self
                    .previous_view
                    .filter(|previous| self.tabs.contains(previous))
                    .unwrap_or(self.tabs[index.min(self.tabs.len() - 1)]);
            }
        }
        if self.previous_view == Some(view) || self.previous_view == Some(self.active_view) {
            self.previous_view = None;
        }
        self.remove_view(view);
        if was_active {
            self.check_document(self.view().document_id());
        }
    }

    fn close_or_quit(&mut self, view: ViewId) {
        if !self.tabs.contains(&view) {
            return;
        }
        if self.tabs.len() > 1 {
            self.close_view(view);
        } else {
            self.quit_when_saved();
        }
    }

    /// `:wq` / `:x`。保存が成功した後に、`:q` と同じ閉じ方をする。
    pub(super) fn write_and_close(&mut self, path: Option<&str>, force: bool) {
        let document = self.view().document_id();
        let view = self.active_view;
        let entry = self.entry_mut(document);
        // 書き込み先がなく、内容も失わないバッファはそのまま閉じる。
        if path.is_none()
            && entry.file.is_none()
            && !entry.is_saving()
            && !entry.document.is_dirty()
        {
            self.close_or_quit(view);
            return;
        }
        entry.close_after_save = Some(CloseIntent {
            view,
            revision: entry.document.revision(),
        });
        if !self.write_active(path, force) {
            self.entry_mut(document).close_after_save = None;
        }
    }

    /// `:wqa` / `:xa`。すべての保存が成功した後に終了する。
    pub(super) fn write_all_and_quit(&mut self, force: bool) {
        let revisions = self
            .document_ids()
            .into_iter()
            .map(|id| (id, self.documents[&id].document.revision()))
            .collect();
        if self.write_all(force) {
            self.quit_after_save = Some(revisions);
            self.quit_if_all_saved();
        }
    }

    /// `document` の保存が終わった後に、`:wq` の続きを実行する。
    pub(super) fn close_saved_document(&mut self, document: DocumentId) {
        // IMEの変換中の文字列は、閉じると失われる入力として扱う。
        let composing = self.is_composing(document);
        let entry = self.entry_mut(document);
        let Some(intent) = entry.close_after_save.take() else {
            return;
        };
        if composing || entry.document.revision() != intent.revision {
            if !self.showing_save_error {
                self.report(document, "Not closed: the buffer changed while saving");
            }
            return;
        }
        // `:wq <path>` で別のファイルへ書き出した場合は、元の文書が未保存のまま残る。
        if !entry.document.is_dirty() {
            self.close_or_quit(intent.view);
        }
    }

    /// 実行中の保存がなくなった後に、`:wqa` の続きを実行する。
    pub(super) fn quit_if_all_saved(&mut self) {
        if !self.saves_in_flight.is_empty() {
            return;
        }
        let Some(revisions) = self.quit_after_save.take() else {
            return;
        };
        let unsaved = self.document_ids().into_iter().find(|id| {
            let document = &self.documents[id].document;
            document.is_dirty()
                || self.is_composing(*id)
                || revisions
                    .get(id)
                    .is_some_and(|&revision| revision != document.revision())
        });
        match unsaved {
            Some(document) => {
                if !self.showing_save_error {
                    self.report(document, "Not quitting: the buffer changed while saving");
                }
            }
            None => self.quit_when_saved(),
        }
    }

    /// 保存に失敗したときは、その保存を待っていた終了を取り消す。
    pub(super) fn cancel_pending_quit(&mut self) {
        self.quit_after_save = None;
        if self.quit == Quit::AfterSaves {
            self.quit = Quit::No;
        }
    }

    /// `document` の保存の後に予定していた、タブを閉じる操作と終了を取り消す。
    pub(super) fn abandon_pending_close(&mut self, document: DocumentId) {
        self.entry_mut(document).close_after_save = None;
        self.cancel_pending_quit();
    }

    /// 強制終了が保存の完了を待っている間に利用者が別の操作を始めた場合は、その後の入力を
    /// 失わないように終了を取り消す。取り消した場合は `true` を返す。
    pub(super) fn cancel_waiting_quit(&mut self) -> bool {
        if self.quit != Quit::AfterSaves {
            return false;
        }
        self.quit = Quit::No;
        self.status_message = Some(QUIT_CANCELED.to_string());
        true
    }

    /// 終了する。実行中の保存がある場合は完了を待ち、待っている間にもう一度呼ばれると
    /// すぐに終了する。
    fn quit_when_saved(&mut self) {
        if self.quit == Quit::No && !self.saves_in_flight.is_empty() {
            self.status_message = Some(QUITTING_AFTER_SAVE.to_string());
            self.quit = Quit::AfterSaves;
        } else {
            self.quit = Quit::Now;
        }
    }

    fn first_dirty_document(&self) -> Option<DocumentId> {
        let dirty = |id: DocumentId| self.documents[&id].document.is_dirty();
        let active = self.view().document_id();
        if dirty(active) {
            return Some(active);
        }
        self.document_ids().into_iter().find(|&id| dirty(id))
    }
}
