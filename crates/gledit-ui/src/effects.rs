//! Workspaceが要求する外部処理の実行と、非同期の結果の反映（ADR-0009）。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use gledit_core::{
    LspCommand, LspEvent, Overlay, ProjectScope, RequestId, TaskSlot, Workspace, WorkspaceEffect,
    WorkspaceEvent, formatter_input, normalize_path,
};
use gpui::{ClipboardItem, Context, Task, Window};

use crate::command_env::{CommandEnv, CommandEnvSource, ShellGuard};
use crate::command_queue::{CommandQueue, runs_command};
use crate::formatter::{FormatterGuard, FormatterProcess};
use crate::history_save::report_history_failure;
use crate::lsp::LspHost;
use crate::project_env::ProjectResolver;
use crate::{GleditAppView, config_file, formatter, git};

/// 言語サーバーから届き、まだ反映していないイベントの上限。超える間は読み取りのスレッドが
/// 待つため、サーバーの出力もパイプで止まる。
const LSP_EVENT_CAPACITY: usize = 512;
/// 1回の更新で反映する言語サーバーのイベントの上限。
pub(crate) const LSP_EVENT_BATCH: usize = 64;
/// イベントが残っている場合に、次の反映までに入力と描画へ譲る時間。
pub(crate) const LSP_EVENT_YIELD: Duration = Duration::from_millis(1);
/// 検索欄への入力が続く間は、絞り込みや文書内検索を始めないための待ち時間（ADR-0009）。
const INPUT_DEBOUNCE: Duration = Duration::from_millis(25);
/// 連続する編集の間は、構文解析を始めないための待ち時間（ADR-0015）。
const SYNTAX_DEBOUNCE: Duration = Duration::from_millis(40);
/// 検索語の入力が続く間は、プロジェクト全体の走査を始めないための待ち時間（ADR-0019）。
const GREP_DEBOUNCE: Duration = Duration::from_millis(100);
/// 連続する編集の間は、言語サーバーへ変更を送らないための待ち時間（ADR-0022）。
pub(crate) const LSP_SYNC_DEBOUNCE: Duration = Duration::from_millis(80);
/// 言語サーバーへのリクエストの応答を待つ時間の上限（ADR-0024）。
pub(crate) const LSP_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
/// 検索語の入力が続く間は、ワークスペースシンボルを要求しないための待ち時間（ADR-0053）。
pub(crate) const WORKSPACE_SYMBOL_DEBOUNCE: Duration = Duration::from_millis(150);

impl GleditAppView {
    /// Workspaceが要求した外部処理をバックグラウンドで実行し、結果をUIスレッドで反映する
    /// （ADR-0009）。
    pub(crate) fn dispatch_effects(&mut self, window: &Window, cx: &mut Context<Self>) {
        let effects = self.workspace.take_effects();
        self.run_effects(effects, window, cx);
    }

    /// Workspaceから受け取った `effects` と、その実行で増えた要求を実行する。
    pub(crate) fn run_effects(
        &mut self,
        mut effects: Vec<WorkspaceEffect>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        loop {
            let mut cancelled = false;
            for effect in effects {
                cancelled |= self.dispatch_effect(effect, window, cx);
            }
            // 保留中のサーバーの起動を取り消すとWorkspaceの状態が変わり、新しい要求が出る。
            if !cancelled {
                break;
            }
            effects = self.workspace.take_effects();
        }
        // 閉じた文書の処理は、結果を反映する先がないためキャンセルする。
        self.tasks
            .retain(|slot, _| slot_is_wanted(&self.workspace, slot));
        self.formatters
            .retain(|document, _| self.workspace.is_open(*document));
        if let ExternalCommands::Waiting { queue, .. } = &mut self.external {
            queue.retain_slots(|slot| slot_is_wanted(&self.workspace, slot));
        }
    }

    /// 1件の要求を実行するか保留する。保留中のサーバーの起動を取り消した場合は `true` を返す。
    fn dispatch_effect(
        &mut self,
        effect: WorkspaceEffect,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        match effect {
            WorkspaceEffect::WriteClipboard(text) => {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }
            // 後に続く解決の要求より先に、キャッシュを破棄する。
            WorkspaceEffect::InvalidateProjectCache(cache) => {
                self.project.invalidate(cache);
            }
            effect if runs_command(&effect) && self.external.is_waiting() => {
                return self.defer_command(effect);
            }
            // 送る順を保つため、ここですぐに実行する。
            WorkspaceEffect::Lsp(command) => self.execute_lsp(command),
            effect @ WorkspaceEffect::SaveHistory { .. } => {
                self.spawn_history_save(effect, window, cx)
            }
            effect => self.spawn_effect(effect, window, cx),
        }
        false
    }

    /// 起動環境が決まるまで `effect` を保留する。保留中のサーバーの起動を取り消した場合は、
    /// 終了をWorkspaceへ反映して `true` を返す。
    pub(crate) fn defer_command(&mut self, effect: WorkspaceEffect) -> bool {
        let ExternalCommands::Waiting { queue, .. } = &mut self.external else {
            return false;
        };
        let Some(exited) = queue.push(effect) else {
            return false;
        };
        self.workspace.handle_event(WorkspaceEvent::Lsp(exited));
        true
    }

    /// 起動環境が決まったので、保留した要求を発行した順に実行する。
    fn start_queued_commands(&mut self, env: CommandEnv, window: &Window, cx: &mut Context<Self>) {
        let waiting = std::mem::replace(&mut self.external, ExternalCommands::Ready(env));
        self.report_command_environment();
        if let ExternalCommands::Waiting { queue, .. } = waiting {
            for effect in queue.into_effects() {
                self.dispatch_effect(effect, window, cx);
            }
        }
    }

    /// 起動環境が決まっていれば、その取得元をWorkspaceへ知らせる。
    pub(crate) fn report_command_environment(&mut self) {
        if let ExternalCommands::Ready(env) = &self.external {
            let source = env.source();
            self.workspace
                .handle_event(WorkspaceEvent::CommandEnvironmentReady { source });
        }
    }

    pub(crate) fn execute_lsp(&mut self, command: LspCommand) {
        let direnv = self.workspace.config().env.direnv;
        if let Some(lsp) = &mut self.lsp {
            let resolver = direnv.then_some(&self.project);
            lsp.host.execute(command, &self.external.env(), resolver);
        }
    }

    fn spawn_effect(&mut self, effect: WorkspaceEffect, window: &Window, cx: &mut Context<Self>) {
        let request = effect.request();
        let slot = effect.slot();
        let delay = match effect {
            // 一覧の選択を続けて動かす間は、通り過ぎるファイルの差分を取得しない。
            WorkspaceEffect::FilterFiles { .. }
            | WorkspaceEffect::SearchDocument { debounce: true, .. }
            | WorkspaceEffect::LoadGitDiff { .. } => Some(INPUT_DEBOUNCE),
            WorkspaceEffect::ParseSyntax { debounce: true, .. } => Some(SYNTAX_DEBOUNCE),
            WorkspaceEffect::GrepProject { .. } => Some(GREP_DEBOUNCE),
            WorkspaceEffect::ScheduleLspSync { .. } => Some(LSP_SYNC_DEBOUNCE),
            WorkspaceEffect::ScheduleLspRequestTimeout { .. } => Some(LSP_REQUEST_TIMEOUT),
            WorkspaceEffect::ScheduleWorkspaceSymbolSearch { .. } => {
                Some(WORKSPACE_SYMBOL_DEBOUNCE)
            }
            _ => None,
        };
        let formatter = match &effect {
            WorkspaceEffect::FormatDocument { document, .. } => {
                // 起動環境を待つ間に閉じた文書は、整形しない。
                if !self.workspace.is_open(*document) {
                    return;
                }
                let guard = FormatterGuard::default();
                let process = guard.process();
                // 同じ文書の前の整形は結果を使わないため、置き換えて打ち切る。
                self.formatters.insert(*document, guard);
                process
            }
            _ => Default::default(),
        };
        let env = self.external.env();
        let project = Project {
            resolver: self.project.clone(),
            direnv: self.workspace.config().env.direnv,
        };
        let executor = cx.background_executor().clone();
        // 待っている間に次の要求が来ると、タスクごと破棄されて実行されない。
        let work = cx.background_executor().spawn(async move {
            if let Some(delay) = delay {
                executor.timer(delay).await;
            }
            run_cancellable_effect(effect, &env, &project, &formatter)
        });
        let task = cx.spawn_in(window, async move |this, cx| {
            let Some(event) = work.await else {
                return;
            };
            // ウィンドウを閉じた後は反映先がないため、エラーは無視する。
            let _ = this.update_in(cx, |this, window, cx| {
                if let Some((slot, request)) = slot.zip(request) {
                    this.remove_finished_task(slot, request);
                }
                this.apply_event(event, window, cx);
            });
        });
        match slot.zip(request) {
            Some((slot, request)) => {
                self.tasks.insert(slot, (request, task));
            }
            // 保存は途中で破棄しない。
            None => task.detach(),
        }
    }

    /// 言語サーバーからのイベントを反映する。
    fn apply_lsp_events(&mut self, events: Vec<LspEvent>, window: &Window, cx: &mut Context<Self>) {
        self.apply_background(window, cx, |this| {
            for event in events {
                if let Some(lsp) = &mut this.lsp {
                    lsp.host.release_exited(&event);
                }
                this.workspace.handle_event(WorkspaceEvent::Lsp(event));
            }
        });
        if self.closing {
            self.finish_quit_if_ready(cx);
        }
    }

    /// 利用者の操作を待たずに届く結果を反映する。定義ジャンプやホバーの応答と診断、検索の結果を
    /// 除いて本文の表示は変わらないため、表示が変わった場合だけ更新する。IMEの変換を妨げないように、
    /// テキスト入力の通知は、入力先かカーソルが変わった場合だけにする。
    fn apply_background(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
        apply: impl FnOnce(&mut Self),
    ) {
        let place = |workspace: &Workspace| {
            (
                workspace.overlay(),
                workspace.active_view_id(),
                workspace.view().selection(),
                // `prepareRename` の応答は、モードを変えて名前の入力欄を開く。
                workspace.vim().mode(),
            )
        };
        let before = place(&self.workspace);
        let status = self.workspace.status_message().map(str::to_string);
        let diagnostics = self.workspace.diagnostics_revision();
        let popup = self.workspace.popup().cloned();
        // 補完の応答は候補一覧だけを、言語サーバーの終了は一覧の有無だけを変える。
        let completion = |workspace: &Workspace| {
            (
                workspace.completion_revision(),
                workspace.completion_menu().is_some(),
            )
        };
        let shown = completion(&self.workspace);
        // 検索の結果は、カーソルや表示中のビューを変えずにピッカーの一覧を変える。
        let picker = self.workspace.picker();
        apply(self);
        self.dispatch_effects(window, cx);
        if place(&self.workspace) != before {
            self.sync_scroll();
            window.notify_text_input_changed(&self.focus_handle);
            cx.notify();
        } else if self.workspace.status_message() != status.as_deref()
            || self.workspace.diagnostics_revision() != diagnostics
            || self.workspace.popup() != popup.as_ref()
            || completion(&self.workspace) != shown
            || self.workspace.picker() != picker
        {
            cx.notify();
        }
    }

    /// 完了したタスクを取り除く。同じスロットの新しい要求のタスクは残す。
    fn remove_finished_task(&mut self, slot: TaskSlot, request: RequestId) {
        if self
            .tasks
            .get(&slot)
            .is_some_and(|(current, _)| *current == request)
        {
            self.tasks.remove(&slot);
        }
    }

    pub(crate) fn apply_event(
        &mut self,
        event: WorkspaceEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // 言語サーバーへ送るだけで表示は変わらない。IMEの変換を妨げないように、テキスト入力の
        // 通知もしない。
        if matches!(
            event,
            WorkspaceEvent::LspSyncDue { .. }
                | WorkspaceEvent::LspRequestTimedOut { .. }
                | WorkspaceEvent::WorkspaceSymbolSearchDue { .. }
        ) {
            self.apply_background(window, cx, |this| this.workspace.handle_event(event));
            return;
        }
        // サイドバーの一覧、履歴の読み書き、Gitビューを閉じている間のステータスバーとインデックス
        // の書き込みは、本文を変えない。本文でのIMEの変換を妨げないように、テキスト入力の通知はしない。
        let background_only = match event {
            WorkspaceEvent::DirectoryLoaded { .. }
            | WorkspaceEvent::HistoryLoaded { .. }
            | WorkspaceEvent::HistorySaved { .. } => true,
            WorkspaceEvent::GitStatusLoaded { .. } | WorkspaceEvent::GitIndexWritten { .. } => {
                self.workspace.git_view().is_none()
            }
            _ => false,
        };
        if background_only {
            if self.closing {
                report_history_failure(&event);
            }
            self.workspace.handle_event(event);
            self.dispatch_effects(window, cx);
            cx.notify();
            if self.closing {
                // 失敗した場合も、終了の前の保存は終えたものとして、終了のフックで保存し直さない。
                if !self.workspace.is_saving_history() {
                    self.history_saving.settled = true;
                }
                self.finish_quit_if_ready(cx);
            }
            return;
        }
        self.workspace.handle_event(event);
        self.sync_appearance(window);
        self.dispatch_effects(window, cx);
        if self.workspace.should_quit() {
            self.quit(window, cx);
            return;
        }
        self.sync_scroll();
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }
}

/// 外部コマンドを起動できるか。
pub(crate) enum ExternalCommands {
    Ready(CommandEnv),
    /// 起動環境を取得する間は、外部コマンドの要求を保留する。
    Waiting {
        queue: CommandQueue,
        /// 破棄すると、環境の取得を打ち切る。
        shell: ShellGuard,
    },
}

impl ExternalCommands {
    pub(crate) fn new(
        source: CommandEnvSource,
        window: &Window,
        cx: &mut Context<GleditAppView>,
    ) -> Self {
        match source {
            CommandEnvSource::Ready(env) => Self::Ready(env),
            CommandEnvSource::Resolving {
                env: resolved,
                shell,
            } => {
                cx.spawn_in(window, async move |this, cx| {
                    // 取得するスレッドが結果を送れずに終わった場合は、親の環境で実行する。
                    let env = resolved.recv().await.unwrap_or_default();
                    // ウィンドウを閉じた後は実行する対象がないため、エラーは無視する。
                    let _ = this.update_in(cx, |this, window, cx| {
                        this.start_queued_commands(env, window, cx);
                    });
                })
                .detach();
                Self::Waiting {
                    queue: CommandQueue::default(),
                    shell,
                }
            }
        }
    }

    pub(crate) fn is_waiting(&self) -> bool {
        matches!(self, Self::Waiting { .. })
    }

    /// アプリが終了に向かうため、保留した要求を取り消して、環境の取得を打ち切る。
    pub(crate) fn abandon(&mut self) {
        if let Self::Waiting { queue, shell } = self {
            queue.close();
            shell.cancel();
        }
    }

    /// 保留せずに実行する要求へ渡す環境。待っている間は、外部コマンドを起動しない要求だけを
    /// 実行する。
    fn env(&self) -> CommandEnv {
        match self {
            Self::Ready(env) => env.clone(),
            Self::Waiting { .. } => CommandEnv::inherit(),
        }
    }
}

/// `slot` の処理の結果を反映する先があるか。
fn slot_is_wanted(workspace: &Workspace, slot: &TaskSlot) -> bool {
    match slot {
        // ファイルの列挙は、Workspaceが立てる打ち切りフラグで停止する。
        TaskSlot::OpenFile | TaskSlot::FileIndex => true,
        // 文書内検索と置換の照合と走査も、Workspaceが打ち切りフラグで停止する。
        TaskSlot::DocumentSearch | TaskSlot::Substitute | TaskSlot::ProjectReplace => true,
        TaskSlot::FileFilter => workspace.overlay().is_some(),
        TaskSlot::ProjectGrep => workspace.overlay() == Some(Overlay::GrepPicker),
        // Gitビューを閉じている間の結果も、ステータスバーと次に開いたときの表示に使う。
        TaskSlot::GitStatus | TaskSlot::GitDiff => true,
        TaskSlot::LoadConfig => true,
        // 古い結果は、Workspaceが無視する。
        TaskSlot::ReadDirectory(_) => true,
        // 取り消した要求の知らせは、Workspaceが無視する。
        TaskSlot::LspRequestTimeout(_) => true,
        TaskSlot::WorkspaceSymbolSearch => {
            workspace.overlay() == Some(Overlay::WorkspaceSymbolPicker)
        }
        TaskSlot::DocumentDiff(document)
        | TaskSlot::HunkRevert(document)
        | TaskSlot::LspRoot(document)
        | TaskSlot::LspSync(document)
        | TaskSlot::Reload(document)
        | TaskSlot::ExternalCheck(document)
        | TaskSlot::Format(document)
        | TaskSlot::SyntaxParse(document) => workspace.is_open(*document),
    }
}

/// 言語サーバーのプロセスと、そのイベントの受け取り。
pub(crate) struct LspConnection {
    pub(crate) host: LspHost,
    /// イベントをUIスレッドで反映する。
    _apply: Task<()>,
}

impl LspConnection {
    pub(crate) fn new(window: &Window, cx: &mut Context<GleditAppView>) -> Self {
        let (sender, events) = async_channel::bounded(LSP_EVENT_CAPACITY);
        let host = LspHost::new(move |event| {
            // サーバーごとのスレッドから呼ばれるため、空きを待ってもUIは止まらない。
            // ウィンドウを閉じた後は受け取る側がないため、エラーは無視する。
            let _ = sender.send_blocking(event);
        });
        let apply = cx.spawn_in(window, async move |this, cx| {
            while let Ok(first) = events.recv().await {
                let batch = event_batch(first, &events);
                let applied = this.update_in(cx, |this, window, cx| {
                    this.apply_lsp_events(batch, window, cx);
                });
                if applied.is_err() {
                    break;
                }
                if !events.is_empty() {
                    cx.background_executor().timer(LSP_EVENT_YIELD).await;
                }
            }
        });
        Self {
            host,
            _apply: apply,
        }
    }
}

/// `first` に続けて届いているイベントを、合わせて [`LSP_EVENT_BATCH`] 件まで取り出す。
pub(crate) fn event_batch(
    first: LspEvent,
    events: &async_channel::Receiver<LspEvent>,
) -> Vec<LspEvent> {
    let rest = std::iter::from_fn(|| events.try_recv().ok()).take(LSP_EVENT_BATCH - 1);
    std::iter::once(first).chain(rest).collect()
}

/// プロジェクトごとに解決する内容。
#[derive(Clone, Default)]
pub(crate) struct Project {
    pub(crate) resolver: Arc<ProjectResolver>,
    /// `[env].direnv` の指定。
    pub(crate) direnv: bool,
}

impl Project {
    /// `path` へ保存する本文に使う環境。リンク先が別のプロジェクトにある場合は、リンク先の
    /// 環境にする。
    fn environment(&self, base: &CommandEnv, path: &Path) -> CommandEnv {
        // 保存で書き込むファイルがあるプロジェクトを選ぶため、保存と同じ規則でリンクを解決する。
        let path = normalize_path(path);
        let directory = path.parent().unwrap_or(&path);
        self.resolver.environment(base, directory, self.direnv)
    }
}

/// テストが、UIと同じ外部処理を打ち切らずに実行する。
#[cfg(test)]
pub(crate) fn run_effect(effect: WorkspaceEffect, env: &CommandEnv) -> Option<WorkspaceEvent> {
    run_project_effect(effect, env, &Project::default())
}

/// [`run_effect`] と同じだが、プロジェクトごとの解決に `project` を使う。
#[cfg(test)]
pub(crate) fn run_project_effect(
    effect: WorkspaceEffect,
    env: &CommandEnv,
    project: &Project,
) -> Option<WorkspaceEvent> {
    run_cancellable_effect(effect, env, project, &FormatterProcess::default())
}

/// 外部処理を実行する。子プロセスを起動する整形と `git`、設定ファイルの読み込み、LSP
/// プロジェクトルートの解決はここで、それ以外はコアが実行する。言語サーバーは常駐するため、
/// [`LspHost`] が実行する。整形は `formatter` を使って打ち切れる。
fn run_cancellable_effect(
    effect: WorkspaceEffect,
    env: &CommandEnv,
    project: &Project,
    formatter: &FormatterProcess,
) -> Option<WorkspaceEvent> {
    match effect {
        WorkspaceEffect::FormatDocument {
            request,
            document,
            revision,
            snapshot,
            formatter: spec,
            path,
            ..
        } => Some(WorkspaceEvent::DocumentFormatted {
            request,
            document,
            revision,
            result: formatter::run(
                &project.environment(env, &path),
                &spec,
                &formatter_input(&snapshot),
                formatter,
            ),
        }),
        WorkspaceEffect::LoadGitStatus {
            request,
            root,
            fallback,
        } => Some(WorkspaceEvent::GitStatusLoaded {
            request,
            result: git::load_status(env, &root, fallback.as_deref()),
        }),
        WorkspaceEffect::LoadGitDiff {
            request,
            root,
            path,
            kind,
        } => Some(WorkspaceEvent::GitDiffLoaded {
            request,
            result: git::load_diff(env, &root, &path, &kind),
        }),
        WorkspaceEffect::WriteGitIndex {
            request,
            root,
            write,
        } => Some(WorkspaceEvent::GitIndexWritten {
            request,
            result: git::write_index(env, &root, &write),
        }),
        WorkspaceEffect::LoadDocumentDiff {
            request,
            document,
            root,
            path,
        } => {
            // 差分の取得中に `HEAD` が移った場合は、差し戻しを中止できるように、移る前を返す。
            let head = git::head_commit(env, &root);
            Some(WorkspaceEvent::DocumentDiffLoaded {
                request,
                document,
                result: git::load_document_diff(env, &root, &path),
                path,
                head,
            })
        }
        WorkspaceEffect::LoadHunkRevert {
            request,
            document,
            root,
            path,
            hunk,
        } => Some(WorkspaceEvent::HunkRevertLoaded {
            request,
            document,
            result: git::load_hunk_revert(env, &root, &path, hunk.as_ref()),
            path,
        }),
        WorkspaceEffect::LoadConfig { request, path } => Some(WorkspaceEvent::ConfigLoaded {
            request,
            result: config_file::read(&path),
        }),
        WorkspaceEffect::ResolveLspRoot {
            request,
            document,
            language,
            path,
            workspace_root,
        } => {
            // ルートはサーバーを分ける単位のため、同じディレクトリは同じ表記にそろえる。
            let canonical = |path: PathBuf| std::fs::canonicalize(&path).unwrap_or(path);
            let cargo_root = (language.as_str() == "rust")
                .then(|| path.parent())
                .flatten()
                .and_then(|directory| {
                    let directory = canonical(directory.to_path_buf());
                    let resolution = project.resolver.begin();
                    let env = resolution.environment(env, &directory, project.direnv);
                    resolution.workspace_root(&env, &directory)
                });
            let root = cargo_root.unwrap_or_else(|| {
                let scope = ProjectScope {
                    workspace_root: canonical(workspace_root),
                    git_root: None,
                };
                canonical(scope.lsp_root(&path, Some(&language), |marker| marker.exists()))
            });
            Some(WorkspaceEvent::LspRootResolved {
                request,
                document,
                root,
            })
        }
        effect => effect.run(),
    }
}
