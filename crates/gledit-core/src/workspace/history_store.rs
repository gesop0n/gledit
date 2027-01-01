//! コマンドと検索の履歴ファイルの読み込みと保存（ADR-0050、ADR-0009）。
//!
//! 読み書きは [`WorkspaceEffect`] で呼び出し側に任せる。保存は同時に1件だけ要求し、`:clear-history`
//! より前の保存が後から完了して、消去した内容が戻らないようにする。

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::Workspace;
use crate::command_history::{HistoryChanges, HistoryData};
use crate::effect::{RequestId, WorkspaceEffect};
use crate::history_io::HistoryError;

const HISTORY_CLEARED: &str = "History cleared";

#[derive(Debug, Default)]
pub(super) struct HistoryStore {
    path: Option<PathBuf>,
    load: Load,
    /// 実行中の保存と、その内容。
    saving: Option<(RequestId, HistoryChanges)>,
    /// 実行中の保存の後に、残った変更を保存する。
    save_again: bool,
    /// 読み込みの失敗の警告。起動後の最初のファイルのメッセージで消さないようにする。
    notice: Option<String>,
    /// 要求した読み書きを中止するフラグ。保存を無効にすると立て、以後の要求には新しいものを渡す。
    cancel: Arc<AtomicBool>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum Load {
    /// 呼び出し側が読み込みを求めていない。
    #[default]
    NotWanted,
    /// 保存が無効なため、有効になってから読み込む。
    Waiting,
    Loading(RequestId),
    /// 読み込んだか、消去したため読み込む内容がない。
    Done,
}

impl HistoryStore {
    pub(super) fn forget_notice(&mut self) {
        self.notice = None;
    }
}

impl Workspace {
    /// 履歴を読み書きするファイル。指定しなければ、履歴は起動している間だけ保持する。
    pub fn set_history_path(&mut self, path: Option<PathBuf>) {
        self.history_store.path = path;
    }

    /// 履歴ファイルの読み込みを要求する。設定で保存が無効な場合は、有効になったときに要求する。
    pub fn load_history(&mut self) {
        if self.history_store.load == Load::NotWanted {
            self.history_store.load = Load::Waiting;
        }
        self.request_history_load();
    }

    /// 設定の保存の有効と無効を反映する。無効にすると、実行中の読み書きを中止させる。
    pub(super) fn set_history_persistent(&mut self, persistent: bool) {
        self.history.set_persistent(persistent);
        if !persistent {
            std::mem::take(&mut self.history_store.cancel).store(true, Ordering::Relaxed);
            // 反映前の読み込みの結果は、有効に戻した後も使わず、改めて読み込む。
            if matches!(self.history_store.load, Load::Loading(_)) {
                self.history_store.load = Load::Waiting;
            }
        }
        self.request_history_load();
    }

    fn request_history_load(&mut self) {
        if self.history_store.load != Load::Waiting || !self.history.is_persistent() {
            return;
        }
        let Some(path) = self.history_store.path.clone() else {
            return;
        };
        let request = self.alloc_request_id();
        self.history_store.load = Load::Loading(request);
        self.effects.push(WorkspaceEffect::LoadHistory {
            request,
            path,
            cancel: self.history_store.cancel.clone(),
        });
    }

    /// 保存していない変更があれば、保存を要求する。実行中の保存がある場合は、その後に要求する。
    /// 呼び出し側は終了する前に呼び、[`Self::is_saving_history`] が `false` になるまで待つ。
    pub fn save_history(&mut self) {
        if self.history_store.saving.is_some() {
            // 新しい変更がなければ、実行中の保存が失敗してもやり直さない。
            self.history_store.save_again |= self.history.has_unsaved();
            return;
        }
        let Some(path) = self.history_store.path.clone() else {
            return;
        };
        let Some(changes) = self.history.take_unsaved() else {
            return;
        };
        let request = self.alloc_request_id();
        self.history_store.saving = Some((request, changes.clone()));
        self.effects.push(WorkspaceEffect::SaveHistory {
            request,
            path,
            changes,
            cancel: self.history_store.cancel.clone(),
        });
    }

    /// 要求した履歴の保存が終わっていないか。
    pub fn is_saving_history(&self) -> bool {
        self.history_store.saving.is_some()
    }

    /// `:clear-history`。
    pub(super) fn clear_history(&mut self) {
        self.history.clear();
        // 読み込み中の内容は、消去する前のもの。
        if self.history.is_persistent() {
            self.history_store.load = Load::Done;
        }
        self.status_message = Some(HISTORY_CLEARED.to_string());
        self.save_history();
    }

    pub(super) fn on_history_loaded(
        &mut self,
        request: RequestId,
        result: Result<HistoryData, HistoryError>,
    ) {
        if self.history_store.load != Load::Loading(request) {
            return;
        }
        self.history_store.load = Load::Done;
        match result {
            Ok(data) => self.history.load(data),
            Err(err) => {
                let warning = format!("History not loaded: {err}");
                self.history_store.notice = Some(warning.clone());
                self.report_history_warning(warning);
            }
        }
    }

    pub(super) fn on_history_saved(
        &mut self,
        request: RequestId,
        result: Result<(), HistoryError>,
    ) {
        let Some((_, changes)) = self
            .history_store
            .saving
            .take_if(|(current, _)| *current == request)
        else {
            return;
        };
        let again = std::mem::take(&mut self.history_store.save_again);
        match result {
            // 保存を無効にして中止した場合は、内容を戻さない。
            Ok(()) | Err(HistoryError::Canceled) => {}
            Err(err) => {
                let cleared = changes.cleared;
                // 消去は、利用者が改めて指示するまでやり直さない。後でやり直すと、ほかのプロセスが
                // その後に追加した履歴まで消す。
                self.history.restore_unsaved(HistoryChanges {
                    cleared: false,
                    ..changes
                });
                if cleared {
                    self.report_history_warning(format!("History file not cleared: {err}"));
                } else if !again {
                    // もう一度保存する場合は、その結果を知らせる。
                    self.report_history_warning(format!("History not saved: {err}"));
                }
            }
        }
        if again {
            self.save_history();
        }
    }

    /// 起動後に最初に開くファイルのメッセージで、読み込みの警告が消えないようにする。
    pub(super) fn keep_history_notice(&mut self) {
        if let Some(notice) = self.history_store.notice.take() {
            self.report_history_warning(notice);
        }
    }

    /// 履歴の読み書きの失敗を知らせる。文書の保存の失敗の表示は置き換えず、ほかのメッセージは
    /// 残して後ろに並べる。
    fn report_history_warning(&mut self, warning: String) {
        if self.showing_save_error {
            return;
        }
        self.status_message = Some(match self.status_message.take() {
            Some(shown) if shown.contains(&warning) => shown,
            // 消去に失敗した場合は、成功の表示を残さない。
            Some(shown) if shown != HISTORY_CLEARED => format!("{shown}  |  {warning}"),
            _ => warning,
        });
    }
}
