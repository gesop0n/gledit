//! ペインの分割、移動、閉鎖（ADR-0021）。

use std::path::Path;

use super::files::DiskStatusKind;
use super::lifecycle::Loss;
use super::{DiskState, TabSummary, Workspace};
use crate::jump::JumpList;
use crate::pane::{PaneDirection, PaneId, PaneTree, SplitAxis};
use crate::{DocumentId, ViewId};

/// 1つのペインが持つタブと移動履歴。
#[derive(Debug)]
pub(super) struct Pane {
    pub(super) tabs: Vec<ViewId>,
    pub(super) active_view: ViewId,
    /// 直前に表示していたタブ。
    pub(super) previous_view: Option<ViewId>,
    pub(super) jumps: JumpList,
}

impl Pane {
    pub(super) fn new(view: ViewId, jumps: JumpList) -> Self {
        Self {
            tabs: vec![view],
            active_view: view,
            previous_view: None,
            jumps,
        }
    }
}

impl Workspace {
    /// ペインの配置。
    pub fn pane_tree(&self) -> &PaneTree {
        &self.pane_tree
    }

    /// キー入力を受け取るペイン。[`Self::view`] や [`Self::tabs`] はこのペインを指す。
    pub fn active_pane(&self) -> PaneId {
        self.active_pane
    }

    /// `pane` のタブの並び順のビューID。閉じたペインでは `None`。
    pub fn pane_tabs(&self, pane: PaneId) -> Option<&[ViewId]> {
        self.panes.get(&pane).map(|pane| pane.tabs.as_slice())
    }

    /// `pane` が表示しているビュー。閉じたペインでは `None`。
    pub fn pane_active_view(&self, pane: PaneId) -> Option<ViewId> {
        self.panes.get(&pane).map(|pane| pane.active_view)
    }

    /// `pane` のタブ一覧。`active` は、そのペインが表示しているタブ。閉じたペインでは `None`。
    pub fn pane_tab_summaries(&self, pane: PaneId) -> Option<Vec<TabSummary>> {
        let pane = self.panes.get(&pane)?;
        let summaries = pane
            .tabs
            .iter()
            .map(|&view| {
                let document = self.views[&view].document_id();
                let entry = &self.documents[&document];
                TabSummary {
                    view,
                    title: self.title_of(document),
                    dirty: entry.document.is_dirty(),
                    external_conflict: entry.disk != DiskState::InSync,
                    deleted: entry.disk == DiskState::Deleted,
                    active: view == pane.active_view,
                }
            })
            .collect();
        Some(summaries)
    }

    pub(super) fn pane(&self) -> &Pane {
        &self.panes[&self.active_pane]
    }

    pub(super) fn pane_mut(&mut self) -> &mut Pane {
        self.panes
            .get_mut(&self.active_pane)
            .expect("the active pane exists")
    }

    /// `view` をタブに持つペイン。
    pub(super) fn pane_of(&self, view: ViewId) -> Option<PaneId> {
        self.panes
            .iter()
            .find(|(_, pane)| pane.tabs.contains(&view))
            .map(|(&id, _)| id)
    }

    /// アクティブペインを先頭に、残りを左上から順に並べる。
    pub(super) fn panes_from_active(&self) -> impl Iterator<Item = &Pane> {
        let others = self
            .pane_tree
            .panes()
            .into_iter()
            .filter(|&pane| pane != self.active_pane)
            .map(|pane| &self.panes[&pane]);
        std::iter::once(self.pane()).chain(others)
    }

    /// 開いているタブが1つだけか。この場合に限り、`:q` はアプリを終了する。
    pub(super) fn is_single_tab(&self) -> bool {
        self.panes.len() == 1 && self.pane().tabs.len() == 1
    }

    pub(super) fn move_to_pane(&mut self, direction: PaneDirection) {
        match self.pane_tree.neighbor(self.active_pane, direction) {
            Some(pane) => self.focus_pane(pane),
            // サイドバーは、ペインの配置の左端の外側にある（ADR-0026）。
            None if direction == PaneDirection::Left && self.is_file_tree_open() => {
                self.focus_file_tree();
            }
            None => {}
        }
    }

    pub(super) fn cycle_panes(&mut self) {
        self.focus_pane(self.pane_tree.next(self.active_pane));
    }

    fn focus_pane(&mut self, pane: PaneId) {
        if pane == self.active_pane {
            return;
        }
        self.leave_active_view();
        self.active_pane = pane;
        self.check_document(self.view().document_id());
        self.show_disk_guidance();
    }

    /// `:split` / `:vsplit [path]`。表示中のビューを複製したペインを作って移る。`path` の指定が
    /// あれば、新しいペインで開く。
    pub(super) fn split_pane(&mut self, axis: SplitAxis, path: Option<&Path>) {
        self.leave_active_view();
        let source = self.active_pane;
        let original = self.active_view_id();
        let view = self.copy_view(original);
        // 追従済みの状態も引き継ぎ、ホイールで読んでいた位置を追従で失わないようにする。表示範囲
        // の大きさも引き継ぐため、分割で狭くなった範囲の外へ出るカーソルには追従する。ファイルを
        // 開くときの複製には引き継がず、カーソルの位置を表示する。
        let source_view = &self.views[&original];
        let (seen_cursor, seen_viewport) = (source_view.seen_cursor, source_view.seen_viewport);
        let copied = self.views.get_mut(&view).expect("the view exists");
        copied.seen_cursor = seen_cursor;
        copied.seen_viewport = seen_viewport;
        // Vimと同じく、分割元の移動履歴を引き継ぐ。
        let jumps = self.panes[&source].jumps.clone();
        let pane = PaneId(self.next_pane_id);
        self.next_pane_id += 1;
        self.panes.insert(pane, Pane::new(view, jumps));
        self.pane_tree.split(source, axis, pane);
        self.active_pane = pane;
        if let Some(path) = path {
            self.open_in_split(path, view);
        }
    }

    /// `pane` のタブをすべて閉じて、ペインを取り除く。唯一のペインは取り除かない。
    pub(super) fn close_pane(&mut self, pane: PaneId) {
        // ほかのペインを閉じてもカーソルは動かないため、ここで閉じる。
        self.dismiss_popup();
        let was_active = pane == self.active_pane;
        if was_active {
            self.leave_active_view();
        }
        let Some(next) = self.pane_tree.remove(pane) else {
            return;
        };
        if was_active {
            self.active_pane = next;
        }
        self.drop_pending_open(pane);
        let closed = self.panes.remove(&pane).expect("a pane in the tree exists");
        for view in closed.tabs {
            self.remove_view(view);
        }
        if was_active {
            self.check_document(self.view().document_id());
            self.show_disk_guidance();
        }
    }

    /// `:only` / `:only!`。
    pub(super) fn close_other_panes(&mut self, force: bool) {
        if !force && let Some((document, loss)) = self.lost_by_closing_other_panes() {
            let name = self.title_of(document);
            self.status_message = Some(match loss {
                Loss::Saving => format!("Save in progress in {name} (:only! to close now)"),
                Loss::Deleted => format!("{name} was deleted on disk (:only! to close)"),
                Loss::Unsaved => format!("Unsaved changes in {name} (:only! to discard)"),
            });
            if loss == Loss::Deleted {
                self.track_disk_status(DiskStatusKind::Refused(document));
            }
            return;
        }
        for pane in self.pane_tree.panes() {
            if pane != self.active_pane {
                self.close_pane(pane);
            }
        }
    }

    /// ほかのペインを閉じると最後のビューがなくなり、内容を失う最初の文書。
    fn lost_by_closing_other_panes(&self) -> Option<(DocumentId, Loss)> {
        let kept: Vec<DocumentId> = self
            .pane()
            .tabs
            .iter()
            .map(|view| self.views[view].document_id())
            .collect();
        self.panes_from_active()
            .skip(1)
            .flat_map(|pane| &pane.tabs)
            .map(|view| self.views[view].document_id())
            .filter(|document| !kept.contains(document))
            .find_map(|document| Some((document, self.loss_of(document)?)))
    }
}
