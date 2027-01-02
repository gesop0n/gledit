//! ユーザー設定の反映と `:reload-config`（ADR-0018、ADR-0009）。

use std::collections::HashSet;
use std::path::PathBuf;

use super::{Workspace, indent_for};
use crate::ViewId;
use crate::config::{Config, ConfigLoadOutcome, parse_config};
use crate::effect::{ConfigFileResult, ProjectCache, RequestId, WorkspaceEffect};
use crate::lsp::EnvironmentUpdate;

/// 反映中の設定と、読み込みの状態。
#[derive(Debug, Default)]
pub(super) struct Settings {
    config: Config,
    path: Option<PathBuf>,
    /// 最新の読み込み要求。これより古い結果は破棄する。
    request: Option<RequestId>,
    /// 設定を反映した回数。
    revision: u64,
    /// 最後に読み込んだ設定の警告か、エラー。
    notice: Option<String>,
    /// 起動時の `notice` を、最初に開くファイルのメッセージで消さないようにする。
    pub(super) keep_notice: bool,
    /// 直近の反映の前に、カーソルが表示範囲にあったビュー。
    shown_cursors: Vec<ViewId>,
}

impl Settings {
    pub(super) fn config(&self) -> &Config {
        &self.config
    }
}

impl Workspace {
    /// 反映中の設定。
    pub fn config(&self) -> &Config {
        self.settings.config()
    }

    /// 設定を反映するたびに増える番号。呼び出し側は、変わったときに見た目を作り直す。
    pub fn config_revision(&self) -> u64 {
        self.settings.revision
    }

    /// `:reload-config` で読み込むファイル。
    pub fn set_config_path(&mut self, path: Option<PathBuf>) {
        self.settings.path = path;
    }

    /// 起動時に読み込んだ設定ファイルを反映する。読み込めない場合は既定値を使い、理由を
    /// ステータスメッセージにする。
    pub fn load_startup_config(&mut self, result: ConfigFileResult) {
        self.apply_config_file(result, "using defaults");
        if let Some(notice) = &self.settings.notice {
            self.status_message = Some(notice.clone());
        }
        // 呼び出し側が反映のときに追加する警告も、同じように残す。
        self.settings.keep_notice = true;
    }

    /// 呼び出し側が設定を反映するときに見つけた問題を、設定の警告へ追加して表示する。
    pub fn add_config_warning(&mut self, warning: &str) {
        let notice = match self.settings.notice.take() {
            Some(notice) => format!("{notice}; {warning}"),
            None => format!("Config: {warning}"),
        };
        if !self.showing_save_error {
            self.status_message = Some(notice.clone());
        }
        self.settings.notice = Some(notice);
    }

    /// `:reload-config`。
    pub(super) fn reload_config(&mut self) {
        let Some(path) = self.settings.path.clone() else {
            self.status_message =
                Some("No config file path (set HOME or GLEDIT_CONFIG)".to_string());
            return;
        };
        let request = self.alloc_request_id();
        self.settings.request = Some(request);
        self.effects
            .push(WorkspaceEffect::LoadConfig { request, path });
    }

    pub(super) fn on_config_loaded(&mut self, request: RequestId, result: ConfigFileResult) {
        if self
            .settings
            .request
            .take_if(|current| *current == request)
            .is_none()
        {
            return;
        }
        let success = if matches!(result, Ok(None)) {
            "Config reloaded (no config file; using defaults)"
        } else {
            "Config reloaded"
        };
        self.apply_config_file(result, "keeping previous settings");
        self.invalidate_project_cache(ProjectCache::All);
        if !self.showing_save_error {
            let notice = self.settings.notice.clone();
            self.status_message = Some(notice.unwrap_or_else(|| success.to_string()));
        }
    }

    /// 読み込んだ内容を反映する。読み込めない場合と解析できない場合は直前の設定を保ち、
    /// 代わりに使う設定を `fallback` として知らせる。
    fn apply_config_file(&mut self, result: ConfigFileResult, fallback: &str) {
        let outcome = match result {
            Ok(Some(text)) => parse_config(&text),
            Ok(None) => ConfigLoadOutcome::Loaded {
                config: Box::default(),
                warnings: Vec::new(),
            },
            Err(message) => ConfigLoadOutcome::Invalid { message },
        };
        self.settings.notice = match outcome {
            ConfigLoadOutcome::Loaded { config, warnings } => {
                self.apply_config(*config);
                (!warnings.is_empty()).then(|| format!("Config: {}", warnings.join("; ")))
            }
            ConfigLoadOutcome::Invalid { message } => {
                Some(format!("Config error: {message} ({fallback})"))
            }
        };
    }

    fn apply_config(&mut self, config: Config) {
        // タブ幅が変わると表示列がずれるため、反映の前のカーソルの位置を調べる。
        let before: Vec<(ViewId, (usize, usize, usize))> = self
            .views
            .keys()
            .map(|&id| (id, self.cursor_columns_of(id)))
            .collect();
        let shown: Vec<ViewId> = before
            .iter()
            .filter(|&&(id, cursor)| self.views[&id].shows(cursor))
            .map(|&(id, _)| id)
            .collect();

        let diff_tab_width = self.diff_tab_width();
        let mut resized = HashSet::new();
        for (&id, entry) in &mut self.documents {
            let indent = indent_for(&config, entry.file.as_ref());
            if indent.width() != entry.indent.width() {
                resized.insert(id);
            }
            entry.indent = indent;
        }
        for (id, cursor) in before {
            if !resized.contains(&self.views[&id].document_id()) {
                continue;
            }
            let moved = self.cursor_columns_of(id);
            let view = self.views.get_mut(&id).expect("the view exists");
            // 縦の移動で保つ表示列がずれ、行の幅も変わる。
            view.set_goal_column(None);
            view.clamped_for = None;
            if shown.contains(&id) {
                view.seen_cursor = None;
            } else if view.seen_cursor == Some(cursor) {
                // 利用者がカーソルから離れた位置を読んでいる場合は、表示列が変わっても戻さない。
                view.seen_cursor = Some(moved);
            }
        }

        self.set_history_persistent(config.history.enabled);
        let previous = &self.settings.config;
        let exclusions_changed = previous.files != config.files
            || previous.file_tree != config.file_tree
            || previous.search != config.search;
        let show_ignored_changed = previous.file_tree.show_ignored != config.file_tree.show_ignored;
        let environment = if previous.env != config.env {
            EnvironmentUpdate::Toggled
        } else if config.env.direnv {
            EnvironmentUpdate::Reevaluate
        } else {
            EnvironmentUpdate::Unchanged
        };
        self.settings.shown_cursors = shown;
        self.settings.config = config;
        self.settings.revision += 1;
        if exclusions_changed {
            self.apply_file_tree_exclusions(show_ignored_changed);
        }
        self.lsp
            .manager
            .reconfigure(&self.settings.config, environment);
        if self.diff_tab_width() != diff_tab_width {
            self.clamp_diff_scroll_left();
        }
    }

    /// 起動時の設定の警告がある場合は、ファイルを開いた結果のメッセージより前に並べる。
    pub(super) fn keep_startup_config_notice(&mut self) {
        if !std::mem::take(&mut self.settings.keep_notice) {
            return;
        }
        let Some(notice) = &self.settings.notice else {
            return;
        };
        self.status_message = Some(match self.status_message.take() {
            Some(other) if other != *notice => format!("{notice}  |  {other}"),
            _ => notice.clone(),
        });
    }

    /// 利用者の操作を待たずに届いた `message` を表示する。設定の警告を表示している間は、読まれる
    /// 前に消えないように、警告の後に並べる。
    pub(super) fn report_after_config_notice(&mut self, message: String) {
        let shown = self.status_message.as_deref();
        self.status_message = Some(match &self.settings.notice {
            Some(notice) if shown.is_some_and(|shown| shown.starts_with(notice.as_str())) => {
                format!("{notice}  |  {message}")
            }
            _ => message,
        });
    }

    /// フォント、行の高さ、1セルの幅を変更した場合に呼ぶ。次に [`Self::follow_cursor`] を
    /// 呼んだときに、直近の設定の反映の前にカーソルが表示範囲にあったビューはカーソルの位置へ
    /// スクロールし、どのビューも横スクロール位置を内容の幅に収める。表示していないビューには、
    /// 表示に戻ったときに反映する。
    pub fn refit_views(&mut self) {
        for view in self.views.values_mut() {
            view.clamped_for = None;
        }
        for id in std::mem::take(&mut self.settings.shown_cursors) {
            if let Some(view) = self.views.get_mut(&id) {
                view.seen_cursor = None;
            }
        }
    }
}
