//! タブを閉じる操作とアプリの終了（ADR-0008、ADR-0009）。

use std::collections::HashMap;

use super::files::DiskStatusKind;
use super::{DiskState, Workspace};
use crate::{DocumentId, DocumentRevision, ViewId};

const QUITTING_AFTER_SAVE: &str = "Quitting after the save finishes (:qa! again to quit now)";
const QUITTING_AFTER_FILE_OPERATION: &str =
    "Quitting after the file operation finishes (:qa! again to quit now)";
pub(super) const QUIT_CANCELED: &str = "Quit canceled";
const DELETED_CLOSE_REFUSAL: &str = "File deleted on disk (:w! to recreate, add ! to close)";

/// `:wqa` / `:xa` で保存の完了を待っている終了。
#[derive(Debug)]
pub(super) struct QuitAfterSave {
    force: bool,
    /// 要求した時点の各文書のバージョン。
    revisions: HashMap<DocumentId, DocumentRevision>,
}

/// `:wq` / `:x` で保存の完了を待っているタブ。
#[derive(Debug, Clone, Copy)]
pub(super) struct CloseIntent {
    view: ViewId,
    /// 要求した時点のバージョン。保存中に編集された場合は閉じない。
    revision: DocumentRevision,
}

/// 文書の最後のビューを閉じると、内容を失うか保存の失敗に気付けなくなる理由。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Loss {
    Saving,
    Deleted,
    Unsaved,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum Quit {
    #[default]
    No,
    /// 実行中の保存とファイル操作が終わってから終了する。
    AfterWrites,
    Now,
}

impl Workspace {
    /// Returns whether the app may quit (`Cmd+Q`, closing the window). With unsaved changes, a
    /// running save, a running file operation or temporary files still being removed it refuses
    /// and explains why in the status message.
    pub fn request_quit(&mut self) -> bool {
        let mut refused_for = None;
        let message = if !self.saves_in_flight.is_empty() {
            "Save in progress; quit after it finishes".to_string()
        } else if !self.file_operations.is_empty() {
            "File operation in progress; quit after it finishes".to_string()
        } else if self.multi_edit.is_cleaning_up() {
            "Removing temporary files; quit after it finishes".to_string()
        } else if let Some(document) = self.first_deleted_document() {
            // 削除されたファイルの内容はバッファにしか残っていないため、未編集でも終了しない。
            refused_for = Some(document);
            self.deleted_quit_warning(document)
        } else if let Some(document) = self.first_dirty_document() {
            if self.is_single_tab() {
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
        self.cancel_command_line();
        // 置換の確認の表示も警告を隠す。照合の結果も、後から確認の開始や件数の表示で警告を
        // 置き換えるため、待たない。
        self.cancel_substitute();
        // 置換のプレビューも警告を隠し、走査の結果は後から警告を置き換える。
        self.abandon_project_replace();
        self.status_message = Some(message);
        if let Some(document) = refused_for {
            self.track_disk_status(DiskStatusKind::Refused(document));
        }
        false
    }

    /// `:q`。ペインにタブが複数あればアクティブなタブを閉じる。最後のタブで他のペインがあれば
    /// ペインを閉じ、最後のペインならアプリを終了する（ADR-0021）。
    pub(super) fn quit_tab(&mut self, force: bool) {
        if self.tabs().len() > 1 {
            self.close_tab(force);
        } else if self.panes.len() > 1 {
            if !force && self.refuse_closing(self.active_view_id()) {
                return;
            }
            self.close_pane(self.active_pane);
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

    /// `:bd`。ペインの最後のタブを閉じた場合は、空の無名バッファを1つ残す。
    pub(super) fn close_tab(&mut self, force: bool) {
        if !force && self.refuse_closing(self.active_view_id()) {
            return;
        }
        self.close_view(self.active_view_id());
    }

    /// `view` を閉じると内容を失う場合は、理由を表示して `true` を返す。
    fn refuse_closing(&mut self, view: ViewId) -> bool {
        let Some(loss) = self.loss_by_closing(view) else {
            return false;
        };
        let document = self.views[&view].document_id();
        let reason = match loss {
            Loss::Saving => "Save in progress (add ! to close now)",
            Loss::Deleted => DELETED_CLOSE_REFUSAL,
            Loss::Unsaved => "Unsaved changes (:w to save, add ! to discard)",
        };
        self.status_message = Some(reason.to_string());
        if loss == Loss::Deleted {
            self.track_disk_status(DiskStatusKind::Refused(document));
        }
        true
    }

    /// `view` を閉じると内容を失う場合の理由。同じ文書を他のビューが表示していれば `None`。
    pub(super) fn loss_by_closing(&self, view: ViewId) -> Option<Loss> {
        let document = self.views[&view].document_id();
        let shown_elsewhere = self
            .views
            .iter()
            .any(|(&id, other)| id != view && other.document_id() == document);
        if shown_elsewhere {
            None
        } else {
            self.loss_of(document)
        }
    }

    /// `document` の最後のビューを閉じると未保存の内容を失う、または保存の失敗に気付けない
    /// 場合の理由。
    pub(super) fn loss_of(&self, document: DocumentId) -> Option<Loss> {
        let entry = &self.documents[&document];
        if entry.is_saving() {
            Some(Loss::Saving)
        } else if entry.disk == DiskState::Deleted {
            Some(Loss::Deleted)
        } else if entry.document.is_dirty() {
            Some(Loss::Unsaved)
        } else {
            None
        }
    }

    fn close_view(&mut self, view: ViewId) {
        let Some(pane_id) = self.pane_of(view) else {
            return;
        };
        let was_active = view == self.active_view_id();
        if was_active {
            self.leave_active_view();
        }
        let index = self.panes[&pane_id]
            .tabs
            .iter()
            .position(|&tab| tab == view)
            .expect("the pane has the tab");
        if self.panes[&pane_id].tabs.len() == 1 {
            let document = self.insert_document("", None);
            let empty = self.alloc_view(document);
            self.replace_tab(pane_id, view, empty);
        } else {
            let pane = self.panes.get_mut(&pane_id).expect("the pane exists");
            pane.tabs.remove(index);
            if pane.active_view == view {
                pane.active_view = pane
                    .previous_view
                    .filter(|previous| pane.tabs.contains(previous))
                    .unwrap_or(pane.tabs[index.min(pane.tabs.len() - 1)]);
            }
            if pane.previous_view == Some(view) || pane.previous_view == Some(pane.active_view) {
                pane.previous_view = None;
            }
            self.remove_view(view);
        }
        if was_active {
            self.check_document(self.view().document_id());
            self.show_disk_guidance();
        }
    }

    /// `:wq` で保存した `view` を、`:q` と同じ段階で閉じる。
    fn close_or_quit(&mut self, view: ViewId) {
        let Some(pane) = self.pane_of(view) else {
            return;
        };
        if self.panes[&pane].tabs.len() > 1 {
            self.close_view(view);
        } else if self.panes.len() > 1 {
            self.close_pane(pane);
        } else {
            self.quit_when_saved();
        }
    }

    /// `:wq` / `:x`。保存が成功した後に、`:q` と同じ閉じ方をする。
    pub(super) fn write_and_close(&mut self, path: Option<&str>, force: bool, skip_format: bool) {
        let document = self.view().document_id();
        let view = self.active_view_id();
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
        if !self.write_active(path, force, skip_format) {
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
        if self.write_all(force, false) {
            self.quit_after_save = Some(QuitAfterSave { force, revisions });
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

    /// 保存前の整形で `document` のバージョンが `before` から変わった場合に、`:wq` と `:wqa` の
    /// 終了の判定を整形後のバージョンに合わせる（ADR-0049）。
    pub(super) fn follow_formatting(&mut self, document: DocumentId, before: DocumentRevision) {
        let after = self.documents[&document].document.revision();
        // 整形の前に利用者が編集していた場合は、終了しない判定を保つ。
        let follow = |revision: &mut DocumentRevision| {
            if *revision == before {
                *revision = after;
            }
        };
        if let Some(intent) = &mut self.entry_mut(document).close_after_save {
            follow(&mut intent.revision);
        }
        if let Some(revision) = self
            .quit_after_save
            .as_mut()
            .and_then(|quit| quit.revisions.get_mut(&document))
        {
            follow(revision);
        }
    }

    /// 実行中の保存がなくなった後に、`:wqa` の続きを実行する。
    pub(super) fn quit_if_all_saved(&mut self) {
        if !self.saves_in_flight.is_empty() {
            return;
        }
        let Some(QuitAfterSave { force, revisions }) = self.quit_after_save.take() else {
            return;
        };
        if !force && let Some(document) = self.first_deleted_document() {
            if !self.showing_save_error {
                let warning = self.deleted_quit_warning(document);
                self.status_message = Some(format!("Not quitting: {warning}"));
                self.track_disk_status(DiskStatusKind::Refused(document));
            }
            return;
        }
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

    /// 保存かファイル操作に失敗したときは、その完了を待っていた終了を取り消す。
    pub(super) fn cancel_pending_quit(&mut self) {
        self.quit_after_save = None;
        if self.quit == Quit::AfterWrites {
            self.quit = Quit::No;
        }
    }

    /// `:wq` と `:wqa` などで予約した、タブを閉じる操作と終了をすべて取り消す。取り消すものが
    /// あった場合は `true` を返す。
    pub(super) fn cancel_pending_closes(&mut self) -> bool {
        let mut canceled = self.quit_after_save.is_some() || self.quit == Quit::AfterWrites;
        self.cancel_pending_quit();
        for entry in self.documents.values_mut() {
            canceled |= entry.close_after_save.take().is_some();
        }
        canceled
    }

    /// `document` の保存の後に予定していた、タブを閉じる操作と終了を取り消す。
    pub(super) fn abandon_pending_close(&mut self, document: DocumentId) {
        self.entry_mut(document).close_after_save = None;
        self.cancel_pending_quit();
    }

    /// 強制終了が保存やファイル操作の完了を待っている間に利用者が別の操作を始めた場合は、その後の入力を
    /// 失わないように終了を取り消す。取り消した場合は `true` を返す。
    pub(super) fn cancel_waiting_quit(&mut self) -> bool {
        if self.quit != Quit::AfterWrites {
            return false;
        }
        self.quit = Quit::No;
        self.status_message = Some(QUIT_CANCELED.to_string());
        true
    }

    /// 途中で終了すると、ファイルが半端な状態で残る処理を実行しているか。
    pub(super) fn is_writing(&self) -> bool {
        !self.saves_in_flight.is_empty()
            || !self.file_operations.is_empty()
            || self.multi_edit.is_cleaning_up()
    }

    /// 終了する。実行中の保存やファイル操作がある場合は完了を待ち、待っている間にもう一度
    /// 呼ばれるとすぐに終了する。
    fn quit_when_saved(&mut self) {
        if self.quit == Quit::No && self.is_writing() {
            let message = if self.saves_in_flight.is_empty() {
                QUITTING_AFTER_FILE_OPERATION
            } else {
                QUITTING_AFTER_SAVE
            };
            self.status_message = Some(message.to_string());
            self.quit = Quit::AfterWrites;
        } else {
            self.quit = Quit::Now;
        }
    }

    /// 削除されたファイルがあるため終了できないことを知らせる文。`:w!` は表示中のタブを
    /// 保存するため、表示していないタブについては先に切り替えるように案内する。ほかに未保存の
    /// タブがあれば、強制終了でそれも失うことを示す。
    fn deleted_quit_warning(&self, deleted: DocumentId) -> String {
        let name = self.title_of(deleted);
        let recreate = if deleted == self.view().document_id() {
            ":w! to recreate"
        } else {
            "switch to that tab to recreate it"
        };
        let quit = if self.is_single_tab() { ":q!" } else { ":qa!" };
        let unsaved = self
            .document_ids()
            .into_iter()
            .find(|&id| id != deleted && self.documents[&id].document.is_dirty());
        match unsaved {
            Some(other) => format!(
                "{name} was deleted on disk ({recreate}); unsaved changes in {} ({quit} discards all)",
                self.title_of(other)
            ),
            None => {
                format!("{name} was deleted on disk ({recreate}, {quit} to quit without saving)")
            }
        }
    }

    fn first_deleted_document(&self) -> Option<DocumentId> {
        let deleted = |id: DocumentId| self.documents[&id].disk == DiskState::Deleted;
        let active = self.view().document_id();
        if deleted(active) {
            return Some(active);
        }
        self.document_ids().into_iter().find(|&id| deleted(id))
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
