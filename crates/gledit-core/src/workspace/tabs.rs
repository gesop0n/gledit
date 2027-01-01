//! タブの追加と切り替え（ADR-0008）。

use std::path::{Component, Path, PathBuf};

use super::{ActiveSave, Workspace, absolute};
use crate::file_io::FileMeta;
use crate::jump::TargetPosition;
use crate::pane::PaneId;
use crate::selection::Selection;
use crate::{DocumentId, ViewId};

impl Workspace {
    /// `document` を表示するタブをアクティブペインに追加して移る。1つの文書は複数のビューから
    /// 表示できる。
    pub fn add_view(&mut self, document: DocumentId) -> Option<ViewId> {
        if !self.documents.contains_key(&document) {
            return None;
        }
        let view = self.alloc_view(document);
        self.pane_mut().tabs.push(view);
        self.activate_view(view);
        Some(view)
    }

    /// `view` のタブへ移る。別のペインのタブであれば、そのペインへ移る。ファイルのある文書は、
    /// 移った時点で外部変更を確認する。
    pub fn activate_view(&mut self, view: ViewId) {
        if view == self.active_view_id() {
            return;
        }
        let Some(pane) = self.pane_of(view) else {
            return;
        };
        self.leave_active_view();
        self.active_pane = pane;
        self.switch_to(view);
        self.check_document(self.view().document_id());
        self.show_disk_guidance();
    }

    /// `document` を表示するタブの名前。同じファイル名の文書がある場合は、区別できる最小の
    /// 親ディレクトリを付ける。
    pub(super) fn title_of(&self, document: DocumentId) -> String {
        let path_of = |id: &DocumentId| {
            let entry = self.documents.get(id)?;
            entry.file.as_ref().map(|file| absolute(&file.path))
        };
        let Some(path) = path_of(&document) else {
            return "[No Name]".to_string();
        };
        let others: Vec<PathBuf> = self.documents.keys().filter_map(path_of).collect();
        distinguishing_suffix(&path, others.iter())
    }

    pub(super) fn switch_to_previous_tab(&mut self) {
        let pane = self.pane();
        match pane
            .previous_view
            .filter(|previous| pane.tabs.contains(previous))
        {
            Some(view) => self.activate_view(view),
            None => self.status_message = Some("No previous tab".to_string()),
        }
    }

    /// アクティブペインの表示を `view` にする。
    fn switch_to(&mut self, view: ViewId) {
        let pane = self.pane_mut();
        if pane.active_view != view {
            pane.previous_view = Some(pane.active_view);
            pane.active_view = view;
        }
    }

    /// 表示を離れる前に、入力途中の状態を確定または破棄してNormalモードへ戻る。
    pub(super) fn leave_active_view(&mut self) {
        self.interrupt_pending_open();
        self.pending_goto = None;
        self.cancel_substitute_confirmation();
        // ピッカーの検索欄の未確定文字は、表示の切り替えでは破棄しない。
        self.active_view_mut().clear_composition();
        self.cancel_command_line();
        self.vim.on_focus_lost();
        if self.vim.leave_insert() {
            self.editor().exit_insert();
        } else if self.vim.leave_visual() {
            self.editor().exit_visual();
        }
        // 戻るまでにカーソルが動かなければ、ホイールで読んでいた位置を保つ。
        if self.view().seen_cursor.is_some() {
            let cursor = self.cursor_columns();
            self.active_view_mut().seen_cursor = Some(cursor);
        }
    }

    pub(super) fn cycle_tabs(&mut self, offset: isize) {
        let pane = self.pane();
        let current = pane
            .tabs
            .iter()
            .position(|&view| view == pane.active_view)
            .expect("the active view is a tab");
        let index = (current as isize + offset).rem_euclid(pane.tabs.len() as isize);
        self.activate_view(pane.tabs[index as usize]);
    }

    /// `{count}gt`。`number` は1始まり。
    pub(super) fn go_to_tab(&mut self, number: usize) {
        if let Some(&view) = number.checked_sub(1).and_then(|i| self.tabs().get(i)) {
            self.activate_view(view);
        }
    }

    /// `view` と同じ文書の新しいビュー。カーソルと表示位置を引き継ぐ。タブには追加しない。
    pub(super) fn copy_view(&mut self, view: ViewId) -> ViewId {
        let source = &self.views[&view];
        let document = source.document_id();
        let head = source.selection().head;
        let goal_column = source.goal_column();
        let (top, left) = (source.scroll_top_line, source.scroll_left_column);
        let copy = self.alloc_view(document);
        let view = self.views.get_mut(&copy).expect("the view exists");
        view.set_selection(Selection::cursor(head));
        view.set_goal_column(goal_column);
        view.scroll_top_line = top;
        view.scroll_left_column = left;
        copy
    }

    /// 開いている文書をアクティブペインで表示し、位置の指定があればカーソルを動かす。ペインに
    /// その文書のタブがなければ、追加する。
    pub(super) fn show_document(&mut self, document: DocumentId, position: Option<TargetPosition>) {
        if self.view().document_id() != document {
            if let Some(view) = self.view_of(document) {
                if self.tabs().contains(&view) {
                    self.activate_view(view);
                } else {
                    let view = self.copy_view(view);
                    self.pane_mut().tabs.push(view);
                    self.activate_view(view);
                }
            }
        } else if position.is_some() {
            self.leave_active_view();
        }
        self.jump_to(self.active_view_id(), position);
        // 開き直す操作では、位置の指定がなくてもカーソルの位置を表示する。
        self.active_view_mut().seen_cursor = None;
    }

    /// 読み込んだ文書をアクティブペインの新しいタブで表示する。分割で仮に表示していて破棄しても
    /// 内容を失わない `placeholder` か、未編集の空の無名バッファだけがペインにある場合は、その
    /// タブを置き換える。
    pub(super) fn present_new_document(
        &mut self,
        text: &str,
        file: FileMeta,
        placeholder: Option<ViewId>,
    ) {
        self.leave_active_view();
        let replaced = self
            .replaceable_placeholder(self.active_pane, placeholder)
            .or_else(|| {
                let entry = self.active_entry();
                let empty_buffer = self.tabs().len() == 1
                    && entry.file.is_none()
                    && !entry.is_saving()
                    && !entry.document.is_dirty()
                    && entry.document.buffer().is_empty();
                empty_buffer.then(|| self.active_view_id())
            });
        let view = self.insert_loaded(text, file);
        match replaced {
            Some(replaced) => self.replace_tab(self.active_pane, replaced, view),
            None => {
                self.pane_mut().tabs.push(view);
                self.switch_to(view);
            }
        }
    }

    /// 読み込んだ文書と、それを表示するビューを作る。ビューはまだタブに加えない。
    pub(super) fn insert_loaded(&mut self, text: &str, file: FileMeta) -> ViewId {
        let document = self.insert_document(text, Some(file));
        self.request_document_diff(document);
        self.alloc_view(document)
    }

    pub(super) fn add_tab(&mut self, pane: PaneId, view: ViewId) {
        self.panes
            .get_mut(&pane)
            .expect("the pane exists")
            .tabs
            .push(view);
    }

    /// `pane` のタブ `old` を `new` に置き換えて、`old` を破棄する。
    pub(super) fn replace_tab(&mut self, pane: PaneId, old: ViewId, new: ViewId) {
        let pane = self.panes.get_mut(&pane).expect("the pane exists");
        if let Some(tab) = pane.tabs.iter_mut().find(|tab| **tab == old) {
            *tab = new;
        }
        if pane.active_view == old {
            pane.active_view = new;
        }
        pane.previous_view.take_if(|previous| *previous == old);
        self.remove_view(old);
    }

    /// ビューを破棄する。表示するビューがなくなった文書も破棄する。
    pub(super) fn remove_view(&mut self, view: ViewId) {
        if let Some(removed) = self.views.remove(&view)
            && !self
                .views
                .values()
                .any(|view| view.document_id() == removed.document_id())
            && let Some(entry) = self.documents.remove(&removed.document_id())
        {
            // 保存していない編集は文書と一緒に破棄されるため、保存済みの本文の行を残す。
            for pane in self.panes.values_mut() {
                pane.jumps.detach(removed.document_id(), |anchor| {
                    entry.document.anchored_saved_line(anchor)
                });
            }
            if let Some(ActiveSave::Formatting(save)) = entry.save {
                self.cancel_save_of_closed_document(save);
            }
        }
    }

    /// `position` の指定があれば、`view` のカーソルを動かす。
    pub(super) fn jump_to(&mut self, view: ViewId, position: Option<TargetPosition>) {
        let Some(position) = position else {
            return;
        };
        let view = self.views.get_mut(&view).expect("the view exists");
        let entry = &self.documents[&view.document_id()];
        let head = position.resolve(entry.document.buffer(), entry.indent.width());
        view.set_selection(Selection::cursor(head));
        view.set_goal_column(None);
        view.seen_cursor = None;
    }
}

/// `path` の末尾の要素を、`others` のうち別のパスと区別できる数だけつなげる。
fn distinguishing_suffix<'a>(path: &Path, others: impl Iterator<Item = &'a PathBuf>) -> String {
    let name = path.file_name();
    let rivals: Vec<&PathBuf> = others
        .filter(|other| other.file_name() == name && other.as_path() != path)
        .collect();
    let components: Vec<Component<'_>> = path.components().collect();
    let suffix = (1..=components.len())
        .map(|len| {
            components[components.len() - len..]
                .iter()
                .collect::<PathBuf>()
        })
        .find(|suffix| !rivals.iter().any(|rival| rival.ends_with(suffix)))
        .unwrap_or_else(|| path.to_path_buf());
    suffix.display().to_string()
}
