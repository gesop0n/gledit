//! タブの追加と切り替え（ADR-0008）。

use std::path::{Component, Path, PathBuf};

use super::{Workspace, absolute};
use crate::editor::clamp_normal_cursor;
use crate::file_io::FileMeta;
use crate::selection::Selection;
use crate::{DisplayColumn, DocumentId, ViewId};

impl Workspace {
    /// `document` を表示するタブを追加して移る。1つの文書は複数のビューから表示できる。
    pub fn add_view(&mut self, document: DocumentId) -> Option<ViewId> {
        if !self.documents.contains_key(&document) {
            return None;
        }
        let view = self.alloc_view(document);
        self.tabs.push(view);
        self.activate_view(view);
        Some(view)
    }

    /// `view` のタブへ移る。ファイルのある文書は、移った時点で外部変更を確認する。
    pub fn activate_view(&mut self, view: ViewId) {
        if view == self.active_view || !self.views.contains_key(&view) {
            return;
        }
        self.switch_to(view);
        self.check_document(self.view().document_id());
        self.show_disk_guidance();
    }

    /// タブの並び順の表示名。同じファイル名のタブには、区別できる最小の親ディレクトリを付ける。
    pub(super) fn tab_titles(&self) -> Vec<String> {
        let paths: Vec<Option<PathBuf>> = self
            .tabs
            .iter()
            .map(|view| {
                let entry = &self.documents[&self.views[view].document_id()];
                entry.file.as_ref().map(|file| absolute(&file.path))
            })
            .collect();
        paths
            .iter()
            .map(|path| match path {
                Some(path) => distinguishing_suffix(path, paths.iter().flatten()),
                None => "[No Name]".to_string(),
            })
            .collect()
    }

    pub(super) fn switch_to_previous_tab(&mut self) {
        match self
            .previous_view
            .filter(|previous| self.tabs.contains(previous))
        {
            Some(view) => self.activate_view(view),
            None => self.status_message = Some("No previous tab".to_string()),
        }
    }

    fn switch_to(&mut self, view: ViewId) {
        self.leave_active_view();
        self.previous_view = Some(self.active_view);
        self.active_view = view;
    }

    /// 表示を離れる前に、入力途中の状態を確定または破棄してNormalモードへ戻る。
    pub(super) fn leave_active_view(&mut self) {
        // 読み込み中のファイルは、利用者が移った先の表示を奪わずに開く。
        if let Some(open) = &mut self.pending_open {
            open.left_view = true;
        }
        self.pending_goto = None;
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
        let current = self
            .tabs
            .iter()
            .position(|&view| view == self.active_view)
            .expect("the active view is a tab");
        let index = (current as isize + offset).rem_euclid(self.tabs.len() as isize);
        self.activate_view(self.tabs[index as usize]);
    }

    /// `{count}gt`。`number` は1始まり。
    pub(super) fn go_to_tab(&mut self, number: usize) {
        if let Some(&view) = number.checked_sub(1).and_then(|i| self.tabs.get(i)) {
            self.activate_view(view);
        }
    }

    /// 開いている文書のタブへ移り、行の指定があればカーソルを動かす。
    pub(super) fn show_document(
        &mut self,
        document: DocumentId,
        line: Option<usize>,
        column: Option<usize>,
    ) {
        if self.view().document_id() != document {
            if let Some(view) = self.view_of(document) {
                self.activate_view(view);
            }
        } else if line.is_some() {
            self.leave_active_view();
        }
        self.jump_to(self.active_view, line, column);
        // 開き直す操作では、行の指定がなくてもカーソルの位置を表示する。
        self.active_view_mut().seen_cursor = None;
    }

    /// 読み込んだ文書を新しいタブで表示する。未編集の空の無名バッファだけが開いている場合は、
    /// そのタブを置き換える。
    pub(super) fn present_new_document(&mut self, text: &str, file: FileMeta) {
        self.leave_active_view();
        let replaces_empty_buffer = self.tabs.len() == 1 && {
            let entry = self.active_entry();
            entry.file.is_none()
                && !entry.is_saving()
                && !entry.document.is_dirty()
                && entry.document.buffer().is_empty()
        };
        let document = self.insert_document(text, Some(file));
        let view = self.alloc_view(document);
        if replaces_empty_buffer {
            let replaced = self.active_view;
            self.tabs[0] = view;
            self.active_view = view;
            self.previous_view = None;
            self.remove_view(replaced);
        } else {
            self.tabs.push(view);
            self.switch_to(view);
        }
        self.request_document_diff(document);
    }

    /// 表示を切り替えずに、読み込んだ文書のタブを追加する。
    pub(super) fn open_in_background(&mut self, text: &str, file: FileMeta) -> ViewId {
        let document = self.insert_document(text, Some(file));
        let view = self.alloc_view(document);
        self.tabs.push(view);
        self.request_document_diff(document);
        view
    }

    /// ビューを破棄する。表示するビューがなくなった文書も破棄する。
    pub(super) fn remove_view(&mut self, view: ViewId) {
        if let Some(removed) = self.views.remove(&view)
            && !self
                .views
                .values()
                .any(|view| view.document_id() == removed.document_id())
        {
            self.documents.remove(&removed.document_id());
        }
    }

    /// `view` のカーソルを、1始まりの行と表示列へ動かす。
    pub(super) fn jump_to(&mut self, view: ViewId, line: Option<usize>, column: Option<usize>) {
        let Some(line) = line else {
            return;
        };
        let view = self.views.get_mut(&view).expect("the view exists");
        let entry = &self.documents[&view.document_id()];
        let buffer = entry.document.buffer();
        let target = buffer.display_column_to_byte(
            line.saturating_sub(1),
            DisplayColumn(column.unwrap_or(1).saturating_sub(1)),
            entry.indent.width(),
        );
        let head = clamp_normal_cursor(buffer, target);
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
