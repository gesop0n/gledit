mod app_menu;
#[cfg(target_os = "macos")]
mod bundle;
mod canvas;
mod command_env;
mod command_queue;
mod config_file;
#[cfg(feature = "e2e")]
pub mod e2e;
mod formatter;
mod git;
mod git_view;
mod layout;
mod lsp;
mod open_dialog;
mod open_request;
mod pane_layout;
mod picker;
mod popup;
mod theme;
mod tree_view;

use std::borrow::Cow;
use std::collections::HashMap;
use std::ops::Range;
use std::path::PathBuf;
use std::time::Duration;

use gledit_core::{
    CommandLineKind, CursorStyle, DEFAULT_FONT_FAMILY, DiagnosticCounts, KeyCode, KeyEvent,
    KeyModifiers, LaunchTarget, LspCommand, LspEvent, Overlay, PaneId, ProjectScope, RequestId,
    SearchDirection, SubstitutePrompt, TabSummary, TaskSlot, TextStyleKind, ThemeColor,
    ThemeConfig, VimMode, VimOutcome, Workspace, WorkspaceEffect, WorkspaceEvent, fit_end,
    formatter_input, parse_launch_args,
};
use gpui::{
    AnyElement, App, AsyncApp, Bounds, Canvas, ClipboardItem, ContentMask, Context, Div, Entity,
    EntityInputHandler, FocusHandle, Focusable, Font, Hsla, KeyDownEvent, Pixels, QuitMode,
    ScrollEvent, ShapedLine, SharedString, Subscription, Task, TextRun, UTF16Selection,
    UnderlineStyle, Window, WindowBounds, WindowHandle, WindowOptions, actions, canvas, div, fill,
    point, prelude::*, px, size,
};
use gpui_platform::application;

use crate::canvas::EditorCanvasElement;
use crate::command_env::{CommandEnv, CommandEnvSource, ShellGuard};
use crate::command_queue::{CommandQueue, runs_command};
use crate::git_view::{GitViewElement, GitViewLayout};
use crate::layout::{
    Capacity, DEFAULT_CAPACITY, EditorLayout, INPUT_CURSOR_WIDTH, InputLine, input_scroll,
};
use crate::lsp::LspHost;
use crate::open_request::OpenRequest;
use crate::pane_layout::{TAB_BAR_HEIGHT_PX, below_tab_bar, pane_frames};
use crate::theme::Theme;
use crate::tree_view::{FileTreeElement, fit_framed};

// OS-level application shortcuts only (ADR-0006). All Vim grammar lives in `gledit-core`.
actions!(
    gledit,
    [
        Quit,
        Save,
        CopySelection,
        Paste,
        OpenFilePicker,
        OpenFileDialog,
        OpenFolderDialog
    ]
);

const COMMAND_FONT_SIZE_PX: f32 = 12.0;
const COMMAND_LINE_HEIGHT_PX: f32 = 18.0;
/// ステータスバーに表示するブランチ名の、表示列数の上限（ADR-0031）。
const BRANCH_COLUMNS: usize = 24;
/// ステータスバーで、ブランチ名のほかに確保する幅。左右の余白、モードと右端の表示、中央の表示に
/// 使う。
const STATUS_RESERVED_WIDTH_PX: f32 = 400.0;
/// ブランチ名の1表示列に見込む幅。
const BRANCH_COLUMN_PX: f32 = 8.0;
/// この表示列数も確保できない幅では、ブランチ名を表示しない。
const MIN_BRANCH_COLUMNS: usize = 8;
/// 検索欄への入力が続く間は、絞り込みや文書内検索を始めないための待ち時間（ADR-0009）。
/// 言語サーバーから届き、まだ反映していないイベントの上限。超える間は読み取りのスレッドが
/// 待つため、サーバーの出力もパイプで止まる。
const LSP_EVENT_CAPACITY: usize = 512;
/// 1回の更新で反映する言語サーバーのイベントの上限。
const LSP_EVENT_BATCH: usize = 64;
/// イベントが残っている場合に、次の反映までに入力と描画へ譲る時間。
const LSP_EVENT_YIELD: Duration = Duration::from_millis(1);
/// 終了を要求してから、言語サーバーの停止を待つ時間の上限。
const QUIT_TIMEOUT: Duration = Duration::from_secs(1);
const INPUT_DEBOUNCE: Duration = Duration::from_millis(25);
/// 連続する編集の間は、構文解析を始めないための待ち時間（ADR-0015）。
const SYNTAX_DEBOUNCE: Duration = Duration::from_millis(40);
/// 検索語の入力が続く間は、プロジェクト全体の走査を始めないための待ち時間（ADR-0019）。
const GREP_DEBOUNCE: Duration = Duration::from_millis(100);
/// 連続する編集の間は、言語サーバーへ変更を送らないための待ち時間（ADR-0022）。
const LSP_SYNC_DEBOUNCE: Duration = Duration::from_millis(80);
/// 言語サーバーへのリクエストの応答を待つ時間の上限（ADR-0024）。
const LSP_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

struct GleditAppView {
    focus_handle: FocusHandle,
    workspace: Workspace,
    layout: EditorLayout,
    git_layout: GitViewLayout,
    theme: Theme,
    /// `theme` と `layout` に反映した設定の番号。
    applied_config_revision: u64,
    /// 置き換え可能な外部処理の、実行中のタスク。破棄するとキャンセルされる。
    tasks: HashMap<TaskSlot, (RequestId, Task<()>)>,
    /// 言語サーバーを起動しない場合は `None`。
    lsp: Option<LspConnection>,
    external: ExternalCommands,
    /// 表示中の選択ダイアログと、選んだ対象の確認。
    open_dialog: Option<Task<()>>,
    /// 終了を要求し、言語サーバーの停止を待っている。
    closing: bool,
    _quit_sub: Subscription,
    _activation_sub: Subscription,
}

impl GleditAppView {
    /// `language_servers` が `false` なら、言語サーバーのプロセスを起動しない。
    fn new(
        workspace: Workspace,
        language_servers: bool,
        command_env: CommandEnvSource,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle, cx);
        let activation_sub = cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.sync_clipboard(cx);
                this.workspace.check_external_changes();
                this.dispatch_effects(window, cx);
                window.notify_text_input_changed(&this.focus_handle);
            } else {
                this.workspace.on_focus_lost();
            }
            cx.notify();
        });

        // Closing the window drops the workspace, so it needs the same guard as `Cmd+Q`.
        let view = cx.entity().downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            view.update(cx, |this, cx| {
                // 停止を待つ間は終了を確認済みのため、もう一度閉じると待たずに閉じる。
                this.closing || (this.confirm_close(window, cx) && !this.defer_quit(cx))
            })
            .unwrap_or(true)
        });
        // 停止を待たずに終了する場合は、残っているプロセスを強制終了する。
        let quit_sub = cx.on_app_quit(|this, _| {
            this.external.abandon();
            if let Some(lsp) = &mut this.lsp {
                lsp.host.kill_all();
            }
            async {}
        });
        let lsp = language_servers.then(|| LspConnection::new(window, cx));
        let external = ExternalCommands::new(command_env, window, cx);

        let mut view = Self {
            focus_handle,
            workspace,
            layout: EditorLayout::default(),
            git_layout: GitViewLayout::default(),
            theme: Theme::new(&ThemeConfig::default()),
            applied_config_revision: 0,
            tasks: HashMap::new(),
            lsp,
            external,
            open_dialog: None,
            closing: false,
            _quit_sub: quit_sub,
            _activation_sub: activation_sub,
        };
        view.apply_appearance(window);
        // 起動前の内容を、起動後の削除より後のコピーとして扱わないように、ここで一度読む。
        view.sync_clipboard(cx);
        view.workspace.load_startup_git_status();
        // 起動引数で指定したファイルを読み込む。
        view.dispatch_effects(window, cx);
        view.sync_scroll();
        view
    }

    /// 設定のテーマとフォントを描画へ反映し、1セルの幅をフォントから測り直す（ADR-0018）。
    /// フォントか寸法が変わった場合は `true` を返す。
    fn apply_appearance(&mut self, window: &Window) -> bool {
        self.applied_config_revision = self.workspace.config_revision();
        let config = self.workspace.config();
        self.theme = Theme::new(&config.theme);
        let (font_size, line_height) = (config.editor.font_size, config.editor.line_height);
        let requested = config.editor.font_family.clone();
        let family =
            usable_font_family(window, &requested, px(font_size)).unwrap_or_else(|problem| {
                self.workspace.add_config_warning(&format!(
                    "font \"{requested}\" {problem}; using {DEFAULT_FONT_FAMILY}"
                ));
                DEFAULT_FONT_FAMILY.to_string()
            });
        let font = layout::font(family);
        // 横スクロールの位置と描画の位置をそろえるため、1セルの幅はフォントから実測する。
        let font_id = window.text_system().resolve_font(&font);
        let cell_width = match window.text_system().em_advance(font_id, px(font_size)) {
            Ok(advance) => advance.into(),
            Err(err) => {
                eprintln!("gle: failed to measure the font: {err:#}");
                self.layout.cell_width
            }
        };
        self.layout
            .set_metrics(font, font_size, line_height, cell_width)
    }

    /// 新しい設定が反映されていれば見た目を作り直す。フォントか寸法が変わった場合は、表示して
    /// いたカーソルを表示し続け、横スクロール位置を内容の幅に収める。配色だけの変更では、
    /// スクロール位置を動かさない。
    fn sync_appearance(&mut self, window: &Window) {
        if self.applied_config_revision == self.workspace.config_revision() {
            return;
        }
        if self.apply_appearance(window) {
            self.workspace.refit_views();
        }
    }

    /// Workspaceが要求した外部処理をバックグラウンドで実行し、結果をUIスレッドで反映する
    /// （ADR-0009）。
    fn dispatch_effects(&mut self, window: &Window, cx: &mut Context<Self>) {
        let effects = self.workspace.take_effects();
        self.run_effects(effects, window, cx);
    }

    /// Workspaceから受け取った `effects` と、その実行で増えた要求を実行する。
    fn run_effects(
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
            effect if runs_command(&effect) && self.external.is_waiting() => {
                return self.defer_command(effect);
            }
            // 送る順を保つため、ここですぐに実行する。
            WorkspaceEffect::Lsp(command) => self.execute_lsp(command),
            effect => self.spawn_effect(effect, window, cx),
        }
        false
    }

    /// 起動環境が決まるまで `effect` を保留する。保留中のサーバーの起動を取り消した場合は、
    /// 終了をWorkspaceへ反映して `true` を返す。
    fn defer_command(&mut self, effect: WorkspaceEffect) -> bool {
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
        if let ExternalCommands::Waiting { queue, .. } = waiting {
            for effect in queue.into_effects() {
                self.dispatch_effect(effect, window, cx);
            }
        }
    }

    fn execute_lsp(&mut self, command: LspCommand) {
        if let Some(lsp) = &mut self.lsp {
            lsp.host.execute(command, &self.external.env());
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
            _ => None,
        };
        let env = self.external.env();
        let executor = cx.background_executor().clone();
        // 待っている間に次の要求が来ると、タスクごと破棄されて実行されない。
        let work = cx.background_executor().spawn(async move {
            if let Some(delay) = delay {
                executor.timer(delay).await;
            }
            run_effect(effect, &env)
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
        if self.closing && !self.workspace.has_running_language_servers() {
            cx.quit();
        }
    }

    /// 利用者の操作を待たずに届く結果を反映する。定義ジャンプやホバーの応答と診断を除いて本文の
    /// 表示は変わらないため、表示が変わった場合だけ更新する。IMEの変換を妨げないように、テキスト
    /// 入力の通知は、入力先かカーソルが変わった場合だけにする。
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
            )
        };
        let before = place(&self.workspace);
        let status = self.workspace.status_message().map(str::to_string);
        let diagnostics = self.workspace.diagnostics_revision();
        let popup = self.workspace.popup().cloned();
        apply(self);
        self.dispatch_effects(window, cx);
        if place(&self.workspace) != before {
            self.sync_scroll();
            window.notify_text_input_changed(&self.focus_handle);
            cx.notify();
        } else if self.workspace.status_message() != status.as_deref()
            || self.workspace.diagnostics_revision() != diagnostics
            || self.workspace.popup() != popup.as_ref()
        {
            cx.notify();
        }
    }

    /// 終了する。言語サーバーが動いていれば、停止を待ってから終了する。
    fn quit(&mut self, cx: &mut Context<Self>) {
        if !self.closing && !self.defer_quit(cx) {
            cx.quit();
        }
    }

    /// 言語サーバーへ終了を指示する。停止を待つ必要があれば `true` を返し、停止を終えるか
    /// [`QUIT_TIMEOUT`] が過ぎるとアプリを終了する。UIスレッドは止めない。
    fn defer_quit(&mut self, cx: &mut Context<Self>) -> bool {
        if self.lsp.is_some() {
            for command in self.workspace.shutdown_language_servers() {
                if self.external.is_waiting() {
                    self.defer_command(WorkspaceEffect::Lsp(command));
                } else {
                    self.execute_lsp(command);
                }
            }
        }
        self.external.abandon();
        if self.lsp.is_none() || !self.workspace.has_running_language_servers() {
            return false;
        }
        self.closing = true;
        let timeout = cx.background_executor().timer(QUIT_TIMEOUT);
        cx.spawn(async move |_, cx| {
            timeout.await;
            cx.update(|cx| cx.quit());
        })
        .detach();
        cx.notify();
        true
    }

    /// 言語サーバーの停止を待つ間の画面。入力で内容が変わらないように、入力を受け付ける要素を
    /// 置かない。
    fn closing_view(&self) -> AnyElement {
        div()
            .flex()
            .size_full()
            .items_center()
            .justify_center()
            .bg(self.theme.color(ThemeColor::Background))
            .text_color(self.theme.color(ThemeColor::Text))
            .child("Closing…")
            .into_any_element()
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

    fn apply_event(&mut self, event: WorkspaceEvent, window: &mut Window, cx: &mut Context<Self>) {
        // 言語サーバーへ送るだけで表示は変わらない。IMEの変換を妨げないように、テキスト入力の
        // 通知もしない。
        if matches!(
            event,
            WorkspaceEvent::LspSyncDue { .. } | WorkspaceEvent::LspRequestTimedOut { .. }
        ) {
            self.apply_background(window, cx, |this| this.workspace.handle_event(event));
            return;
        }
        // サイドバーの一覧か、Gitビューを閉じている間のステータスバーだけが変わる。本文でのIMEの
        // 変換を妨げないように、テキスト入力の通知はしない。
        let background_only = match event {
            WorkspaceEvent::DirectoryLoaded { .. } => true,
            WorkspaceEvent::GitStatusLoaded { .. } => self.workspace.git_view().is_none(),
            _ => false,
        };
        if background_only {
            self.workspace.handle_event(event);
            self.dispatch_effects(window, cx);
            cx.notify();
            return;
        }
        self.workspace.handle_event(event);
        self.sync_appearance(window);
        self.dispatch_effects(window, cx);
        if self.workspace.should_quit() {
            self.quit(cx);
            return;
        }
        self.sync_scroll();
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    /// 画面を分割しているか、`pane` のタブが2つ以上あるときに、ペインの上部にタブ一覧を
    /// 表示する。
    fn shows_tab_bar(&self, pane: PaneId) -> bool {
        self.workspace.pane_tree().panes().len() > 1
            || self
                .workspace
                .pane_tabs(pane)
                .is_some_and(|tabs| tabs.len() > 1)
    }

    fn tab_bar(&self, tabs: Vec<TabSummary>) -> Div {
        div()
            .flex()
            .h(px(TAB_BAR_HEIGHT_PX))
            .overflow_hidden()
            .bg(self.theme.color(ThemeColor::StatusBackground))
            .text_xs()
            .children(tabs.into_iter().map(|tab| {
                let dirty_flag = if tab.dirty { " [+]" } else { "" };
                let disk_flag = disk_flag(tab.external_conflict, tab.deleted);
                let fg = if tab.active {
                    ThemeColor::Text
                } else {
                    ThemeColor::GutterForeground
                };
                div()
                    .flex()
                    .items_center()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .px_3()
                    // 非アクティブなタブはタブ一覧の背景のままにする。重ねて塗ると、透過する色が
                    // 濃くなる。
                    .when(tab.active, |this| {
                        this.bg(self.theme.color(ThemeColor::Background))
                    })
                    .text_color(self.theme.color(fg))
                    .child(format!("{}{dirty_flag}{disk_flag}", tab.title))
            }))
    }

    fn confirm_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let may_close = self.workspace.request_quit();
        if !may_close {
            // 終了を断るとコマンドラインを閉じるため、テキスト入力を受け付けるかが変わる。
            // 検索欄を閉じた場合は、直前の検索の強調を作り直す。
            self.after_text_input(window, cx);
        }
        may_close
    }

    fn on_quit(&mut self, _: &Quit, window: &mut Window, cx: &mut Context<Self>) {
        if self.confirm_close(window, cx) {
            self.quit(cx);
        }
    }

    fn on_save(&mut self, _: &Save, window: &mut Window, cx: &mut Context<Self>) {
        self.workspace.save(false);
        self.dispatch_effects(window, cx);
        cx.notify();
    }

    fn on_copy_selection(
        &mut self,
        _: &CopySelection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.workspace.copy_selection();
        self.after_text_input(window, cx);
    }

    fn sync_clipboard(&mut self, cx: &App) {
        let text = cx.read_from_clipboard().and_then(|item| item.text());
        self.workspace.sync_system_clipboard(text.as_deref());
    }

    fn on_paste(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        if self.workspace.accepts_text_input()
            && let Some(item) = cx.read_from_clipboard()
            && let Some(text) = item.text()
        {
            // ここで読んだ内容を、後の削除より新しいコピーとして扱わないように記録する。
            self.workspace.sync_system_clipboard(Some(&text));
            self.workspace.paste_text(&text);
            self.after_text_input(window, cx);
        }
    }

    fn on_open_file_picker(
        &mut self,
        _: &OpenFilePicker,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.workspace.open_file_picker();
        self.dispatch_effects(window, cx);
        // 変換中の文字列を破棄した場合は、横スクロールを本文のカーソルへ戻す。
        self.sync_scroll();
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    /// `open` コマンドや Finder から届いた対象を開き、ウィンドウを前面に出す。
    fn open_requested(
        &mut self,
        request: OpenRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        request.open_in(&mut self.workspace);
        self.after_text_input(window, cx);
        window.activate_window();
        cx.activate(true);
    }

    fn after_text_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dispatch_effects(window, cx);
        self.sync_scroll();
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // Let OS shortcuts (Cmd+Q / Cmd+S / Cmd+V, etc.) pass through to GPUI actions.
        if event.keystroke.modifiers.platform {
            return;
        }

        let Some(core_key) = gpui_key_to_core(event) else {
            return;
        };

        // クリップボードに画像などの大きな内容があると読み出しに時間がかかるため、キーリピート
        // のたびには読まず、貼り付ける可能性があるキーの前だけ読む。
        if !self.workspace.accepts_text_input()
            && matches!(core_key.code, KeyCode::Char('p' | 'P' | '.'))
        {
            self.sync_clipboard(cx);
        }
        let outcome = self.workspace.handle_key(core_key);
        self.dispatch_effects(window, cx);
        if self.workspace.should_quit() {
            // 停止を待つ間に、このキーが文字として入力されないようにする。
            cx.stop_propagation();
            self.quit(cx);
            return;
        }

        match outcome {
            VimOutcome::PassToIme | VimOutcome::ExpectTextInput => {
                // Do not intercept; allow GPUI / macOS IME to deliver text via EntityInputHandler.
            }
            VimOutcome::Command(_)
            | VimOutcome::Pending
            | VimOutcome::Ignored
            | VimOutcome::Consumed => {
                cx.stop_propagation();
                self.sync_scroll();
                window.notify_text_input_changed(&self.focus_handle);
                cx.notify();
            }
        }
    }

    fn on_scroll(&mut self, event: &ScrollEvent, _window: &mut Window, cx: &mut Context<Self>) {
        if self.workspace.overlay().is_some() {
            return;
        }
        if self
            .layout
            .file_tree_bounds
            .is_some_and(|bounds| bounds.contains(&event.position))
        {
            self.scroll_file_tree(event, cx);
            return;
        }
        // Gitビューは全画面のため、ペインを選ぶのは本文を表示している場合だけ。
        let target = if self.workspace.git_view().is_some() {
            None
        } else {
            let Some(pane) = self.layout.pane_at(event.position) else {
                return;
            };
            Some(pane)
        };
        // Mouse wheel scrolls the viewport for reading without moving the Vim cursor (ADR-0006).
        let delta = event.delta.pixel_delta(self.layout.line_height());
        let (x, y): (f32, f32) = (delta.x.into(), delta.y.into());
        // トラックパッドの縦の操作に混じる横の移動で本文がずれないように、大きい方の軸だけを使う。
        let (lines, columns) = if x.abs() > y.abs() {
            (0, self.layout.consume_scroll_x_px(target, -x))
        } else {
            (self.layout.consume_scroll_px(target, -y), 0)
        };
        if lines == 0 && columns == 0 {
            return;
        }
        match target {
            Some(pane) => self.scroll_pane(pane, lines, columns),
            None => self.scroll_git_view(event.position.x, lines, columns),
        }
        cx.notify();
    }

    /// サイドバーを、フォーカスと選択を変えずにスクロールする（ADR-0006）。
    fn scroll_file_tree(&mut self, event: &ScrollEvent, cx: &mut Context<Self>) {
        let delta = event.delta.pixel_delta(self.layout.line_height());
        let (x, y): (f32, f32) = (delta.x.into(), delta.y.into());
        // 本文と同じく、大きい方の軸だけを使う。
        if x.abs() > y.abs() {
            self.workspace.scroll_file_tree_by(0, -x);
        } else {
            let rows = self.layout.consume_tree_scroll_px(-y);
            self.workspace.scroll_file_tree_by(rows, 0.0);
        }
        cx.notify();
    }

    /// `pane` が表示しているビューを、フォーカスとカーソルを変えずにスクロールする。
    fn scroll_pane(&mut self, pane: PaneId, lines: isize, columns: isize) {
        let Some(view) = self.workspace.pane_active_view(pane) else {
            return;
        };
        if columns != 0 {
            let capacity = self.pane_capacity(pane);
            // 下端で一部だけ見える行の長さも、右端の上限に含める。
            self.workspace.scroll_view_by_columns(
                view,
                columns,
                capacity.drawn_lines,
                capacity.columns,
            );
        } else {
            self.workspace.scroll_view_by_lines(view, lines);
        }
    }

    /// `pane` の本文に収まる行数と表示列数。描画したフレームではなく現在の配置から求めるため、
    /// 分割した直後も分割後の大きさになる。
    fn pane_capacity(&self, pane: PaneId) -> Capacity {
        let Some(area) = self.layout.editor_area else {
            return DEFAULT_CAPACITY;
        };
        let frame = pane_frames(area, self.workspace.pane_tree())
            .into_iter()
            .find(|frame| frame.pane == pane);
        let document = self
            .workspace
            .pane_active_view(pane)
            .and_then(|view| self.workspace.view_by_id(view))
            .and_then(|view| self.workspace.document_by_id(view.document_id()));
        let (Some(frame), Some(document)) = (frame, document) else {
            return DEFAULT_CAPACITY;
        };
        let viewport = below_tab_bar(frame.bounds, self.shows_tab_bar(pane));
        // ガターの幅は文書の行数で変わる。
        self.layout
            .capacity(viewport, document.buffer().line_count())
    }

    /// 操作の後にアクティブペインのカーソルを追従し、ほかのペインの横スクロール位置を内容の
    /// 幅に収める。位置を保つかはコアが判断する。
    fn sync_scroll(&mut self) {
        let active = self.workspace.active_pane();
        let capacity = self.pane_capacity(active);
        self.workspace.follow_cursor_with_drawn_lines(
            capacity.lines,
            capacity.drawn_lines,
            capacity.columns,
        );
        // 非アクティブペインが表示する行の長さも、同じ文書の編集や再読み込みで変わる。
        for pane in self.workspace.pane_tree().panes() {
            if pane == active {
                continue;
            }
            if let Some(view) = self.workspace.pane_active_view(pane) {
                let capacity = self.pane_capacity(pane);
                self.workspace
                    .clamp_view_scroll_left(view, capacity.drawn_lines, capacity.columns);
            }
        }
    }
}

impl Focusable for GleditAppView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EntityInputHandler for GleditAppView {
    fn accepts_text_input(&self, _window: &mut Window, _cx: &mut Context<Self>) -> bool {
        self.workspace.accepts_text_input()
    }

    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let (text, actual) = self.workspace.ime_text_for_range(range_utf16)?;
        actual_range.replace(actual);
        Some(text)
    }

    fn selected_text_range(
        &mut self,
        ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        if !ignore_disabled_input && !self.workspace.accepts_text_input() {
            return None;
        }
        let (range, reversed) = self.workspace.ime_selected_range();
        Some(UTF16Selection { range, reversed })
    }

    fn text_length_utf16(
        &mut self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.workspace.ime_text_len_utf16())
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.workspace.ime_marked_range()
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.workspace.cancel_composition();
        // 変換中の文字列に合わせて横スクロールしていた場合は、カーソルの位置へ戻す。
        self.after_text_input(window, cx);
    }

    fn paste(&mut self, item: ClipboardItem, window: &mut Window, cx: &mut Context<Self>) {
        if self.workspace.accepts_text_input()
            && let Some(text) = item.text()
        {
            self.workspace.paste_text(&text);
            self.after_text_input(window, cx);
        }
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.workspace.accepts_text_input() {
            return;
        }
        self.workspace.ime_replace_text(range, text);
        self.after_text_input(window, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.workspace.accepts_text_input() {
            return;
        }
        self.workspace
            .ime_replace_and_mark_text(range, new_text, new_selected_range_utf16);
        self.after_text_input(window, cx);
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        _element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        self.layout
            .bounds_for_utf16_range(&self.workspace, range_utf16)
    }

    fn character_index_for_point(
        &mut self,
        _point: gpui::Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        // Mouse hit-testing into document positions is intentionally disabled (ADR-0006).
        None
    }
}

impl Render for GleditAppView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.closing {
            return self.closing_view();
        }
        let mode = self.workspace.vim().mode();
        let git_focus = self.workspace.git_view().map(|state| state.focus);
        let (mode_label, mode_bg) = git_focus
            .and_then(|focus| self.theme.pane_badge(focus))
            .unwrap_or_else(|| self.theme.mode_badge(mode));
        let git_labels = self.git_status_labels();

        let file_label = match (self.workspace.file(), self.workspace.working_directory()) {
            (Some(file), _) => file.path.display().to_string(),
            (None, Some(directory)) => format!("[No Name] in {}", directory.display()),
            (None, None) => "[No Name]".to_string(),
        };
        let dirty_flag = if self.workspace.document().is_dirty() {
            " [+]"
        } else {
            ""
        };
        let disk_flag = disk_flag(
            self.workspace.has_external_conflict(),
            self.workspace.is_deleted_on_disk(),
        );
        let eol_label = self
            .workspace
            .file()
            .map(|f| match f.format.line_ending {
                gledit_core::LineEnding::Lf => "LF",
                gledit_core::LineEnding::Crlf => "CRLF",
            })
            .unwrap_or("LF");

        let buf = self.workspace.document().buffer();
        let cursor = self.workspace.view().selection().head;
        let pt = buf.byte_to_point(cursor);
        let disp_col = buf.byte_to_display_column(cursor, self.workspace.tab_width());

        let (location, position) = git_labels.unwrap_or_else(|| {
            (
                format!("{file_label}{dirty_flag}{disk_flag}"),
                format!("Ln {}, Col {}  |  {eol_label}", pt.line + 1, disp_col.0 + 1),
            )
        });
        if self.workspace.file_tree().is_some() {
            let viewport_width: f32 = window.viewport_size().width.into();
            self.workspace.set_file_tree_max_width(viewport_width / 2.0);
        }
        let tree = self.workspace.file_tree();
        let tree_width = tree.as_ref().map(|tree| tree.width);
        let confirm_delete = tree.as_ref().and_then(|tree| tree.confirm_delete.clone());
        let tree_path = tree
            .filter(|tree| tree.focused)
            .and_then(|tree| tree.selected_path);
        if tree_width.is_none() {
            self.layout.file_tree_bounds = None;
        }
        // 長いパスや警告で折り返したり右端の表示が押し出されたりしないように、収まらない分は
        // 切る。
        let single_line = |text: String| {
            div()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .child(text)
                .into_any_element()
        };
        self.layout.status_path = None;
        let substitute = self.workspace.substitute_prompt().map(|prompt| {
            let SubstitutePrompt {
                replacement,
                current,
                total,
            } = prompt;
            (
                replacement.to_string(),
                format!("'? (y/n/a/q) [{current}/{total}]"),
            )
        });
        // 入力欄、削除や置換の確認、保存の失敗などのメッセージは、ブランチ名より優先して中央の
        // 幅をすべて使う（ADR-0031）。
        let center_first = mode == VimMode::Command
            || substitute.is_some()
            || confirm_delete.is_some()
            || self.workspace.status_message().is_some();
        self.layout.status_branch = self
            .workspace
            .git_branch_label()
            .filter(|_| !center_first)
            .zip(branch_columns(window.viewport_size().width.into()))
            .map(|(branch, columns)| fit_end(&branch, columns));
        let branch = self.layout.status_branch.clone().map(|branch| {
            div()
                .flex_none()
                .whitespace_nowrap()
                .child(SharedString::from(branch))
        });
        self.layout.popup_bounds = None;
        let center = if mode == VimMode::Command {
            input_line_element(cx.entity(), InputField::CommandLine)
                .flex_1()
                .mr_3()
                .into_any_element()
        } else if let Some((replacement, answers)) = substitute {
            // 削除の確認と同じく、非同期の通知より優先する。狭い幅では置換後の文字列を省略して、
            // 答えのキーと番号を残す。
            fitted_path_element(cx.entity(), "Replace with '", replacement, answers)
                .into_any_element()
        } else if let Some(path) = confirm_delete {
            // 非同期の通知が届いても、次のキーが確認への返答であることを示し続ける。
            fitted_path_element(cx.entity(), "Delete ", path, "? (y/N)").into_any_element()
        } else if let Some(msg) = self.workspace.status_message() {
            single_line(msg.to_string())
        } else if let Some(path) = tree_path {
            fitted_path_element(cx.entity(), "", path, "").into_any_element()
        } else if let Some(msg) = self.workspace.diagnostic_message() {
            // ディスクとの食い違いの印は、長いメッセージで切れないように前に置く。
            single_line(match disk_flag.trim_start() {
                "" => msg.to_string(),
                flag => format!("{flag} {msg}"),
            })
        } else {
            single_line(location)
        };
        // Gitの画面の右端には、診断の件数を表示しない。
        let counts = match git_focus {
            Some(_) => DiagnosticCounts::default(),
            None => self.workspace.diagnostic_counts(),
        };
        let status_end = div().flex().flex_none().gap_3().child(position).children(
            [
                (counts.errors, "E", ThemeColor::DiagnosticError),
                (counts.warnings, "W", ThemeColor::DiagnosticWarning),
            ]
            .into_iter()
            .filter(|&(count, ..)| count > 0)
            .map(|(count, label, color)| {
                div()
                    .text_color(self.theme.color(color))
                    .child(format!("{label}:{count}"))
            }),
        );
        // 本文を表示している間は、ペインごとのタブ一覧を本文の要素が描画する。
        let git_tab_bar = (git_focus.is_some() && self.workspace.tabs().len() > 1)
            .then(|| self.tab_bar(self.workspace.tab_summaries()));
        let content = if git_focus.is_some() {
            GitViewElement { view: cx.entity() }.into_any_element()
        } else {
            EditorCanvasElement { view: cx.entity() }.into_any_element()
        };

        let sidebar = tree_width.map(|width| FileTreeElement {
            view: cx.entity(),
            width,
        });
        let picker = self.picker_overlay(window, cx.entity());

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(self.theme.color(ThemeColor::Background))
            .key_context("Gledit")
            .track_focus(&self.focus_handle(cx))
            .on_action(cx.listener(Self::on_quit))
            .on_action(cx.listener(Self::on_save))
            .on_action(cx.listener(Self::on_copy_selection))
            .on_action(cx.listener(Self::on_paste))
            .on_action(cx.listener(Self::on_open_file_picker))
            .on_action(cx.listener(Self::on_open_file_dialog))
            .on_action(cx.listener(Self::on_open_folder_dialog))
            .on_key_down(cx.listener(Self::on_key_down))
            .on_scroll(cx.listener(Self::on_scroll))
            .children(git_tab_bar)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .size_full()
                    .overflow_hidden()
                    .child(
                        div()
                            .flex()
                            .size_full()
                            .children(sidebar)
                            .child(div().flex_1().min_w_0().h_full().child(content)),
                    )
                    .children(picker),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .h(px(26.0))
                    .px_3()
                    .bg(self.theme.color(ThemeColor::StatusBackground))
                    .text_xs()
                    .text_color(self.theme.color(ThemeColor::Text))
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap_3()
                            .child(
                                div()
                                    .px_2()
                                    .py(px(2.0))
                                    .rounded_sm()
                                    .bg(mode_bg)
                                    .text_color(self.theme.color(ThemeColor::ModeForeground))
                                    .child(mode_label),
                            )
                            .children(branch)
                            .child(center),
                    )
                    .child(status_end),
            )
            .into_any_element()
    }
}

/// Text runs for a line of `len` bytes with the `preedit` bytes underlined.
fn text_runs(
    len: usize,
    preedit: Option<Range<usize>>,
    font: &Font,
    theme: &Theme,
) -> Vec<TextRun> {
    let base_color = Hsla::from(theme.text_color(TextStyleKind::Default));
    let preedit = preedit.unwrap_or(len..len);
    let marked_color = Hsla::from(theme.text_color(TextStyleKind::Composition));
    let marked = TextRun {
        underline: Some(UnderlineStyle {
            color: Some(marked_color),
            thickness: px(1.0),
            wavy: false,
        }),
        ..plain_run(preedit.len(), font, marked_color)
    };
    [
        plain_run(preedit.start, font, base_color),
        marked,
        plain_run(len - preedit.end, font, base_color),
    ]
    .into_iter()
    .filter(|run| run.len > 0)
    .collect()
}

/// 1行の入力欄。変換中の文字列に下線を引き、IMEの候補ウィンドウを隣に出すために自前で描画する。
#[derive(Debug, Clone, Copy)]
enum InputField {
    CommandLine,
    PickerQuery,
}

impl InputField {
    fn prompt(self, workspace: &Workspace) -> &'static str {
        match self {
            Self::CommandLine => match workspace.vim().command_line_kind() {
                CommandLineKind::Ex => ":",
                CommandLineKind::Search(SearchDirection::Forward) => "/",
                CommandLineKind::Search(SearchDirection::Backward) => "?",
                CommandLineKind::NewEntry => "New: ",
                CommandLineKind::Rename => "Rename: ",
            },
            Self::PickerQuery => "> ",
        }
    }
}

fn input_line_element(
    view: Entity<GleditAppView>,
    field: InputField,
) -> Canvas<(ShapedLine, usize, usize, usize)> {
    let prepaint_view = view.clone();
    canvas(
        move |_bounds, window, cx| {
            let view = prepaint_view.read(cx);
            let workspace = &view.workspace;
            let prompt = field.prompt(workspace);
            let (content, preedit, cursor) = match field {
                InputField::CommandLine => {
                    let content = workspace.command_line_text();
                    let composition = workspace.composition();
                    let preedit = composition.map(|c| {
                        let start = c.replace_range.start.0;
                        start..start + c.text.len()
                    });
                    let cursor = composition.map_or(content.len(), |c| {
                        c.replace_range.start.0 + c.selected_range.end
                    });
                    (content, preedit, cursor)
                }
                InputField::PickerQuery => workspace.picker().map_or_else(
                    || (String::new(), None, 0),
                    |picker| (picker.query, picker.preedit, picker.cursor),
                ),
            };
            let text = format!("{prompt}{content}");
            let preedit = preedit.map(|r| prompt.len() + r.start..prompt.len() + r.end);
            let cursor = prompt.len() + cursor;
            let preedit_end = preedit.as_ref().map_or(cursor, |range| range.end);
            let runs = text_runs(text.len(), preedit, &view.layout.font, &view.theme);
            let shaped = window.text_system().shape_line(
                SharedString::from(text),
                px(COMMAND_FONT_SIZE_PX),
                &runs,
                None,
            );
            (shaped, prompt.len(), cursor, preedit_end)
        },
        move |bounds, (shaped, prompt_len, cursor, preedit_end), window, cx| {
            let line_height = px(COMMAND_LINE_HEIGHT_PX);
            let cursor_x = shaped.x_for_index(cursor);
            let scroll = input_scroll(bounds.size.width, cursor_x, shaped.x_for_index(preedit_end));
            let text_origin = point(bounds.left() - scroll, bounds.top());
            let cursor_color = view.read(cx).theme.cursor_color(CursorStyle::Bar);
            window.with_content_mask(Some(ContentMask { bounds }), |window| {
                if let Err(err) = shaped.paint(
                    text_origin,
                    line_height,
                    gpui::TextAlign::Left,
                    None,
                    window,
                    cx,
                ) {
                    eprintln!("gle: input line paint error: {err:#}");
                }
                window.paint_quad(fill(
                    Bounds::new(
                        point(text_origin.x + cursor_x, bounds.top()),
                        size(INPUT_CURSOR_WIDTH, line_height),
                    ),
                    cursor_color,
                ));
            });
            view.update(cx, |view, _| {
                let line = InputLine {
                    bounds,
                    text_origin,
                    line_height,
                    shaped,
                    prompt_len,
                };
                match field {
                    InputField::CommandLine => view.layout.command_line = Some(line),
                    InputField::PickerQuery => view.layout.picker_query = Some(line),
                }
            });
        },
    )
    .h(px(COMMAND_LINE_HEIGHT_PX))
}

/// 幅 `window_width` のウィンドウで、ブランチ名に使える表示列数。狭いウィンドウでファイルパスや
/// 診断が読めなくならないように、幅に応じて減らす。表示しない場合は `None`。
fn branch_columns(window_width: f32) -> Option<usize> {
    let columns = ((window_width - STATUS_RESERVED_WIDTH_PX) / BRANCH_COLUMN_PX) as usize;
    (columns >= MIN_BRANCH_COLUMNS).then(|| columns.min(BRANCH_COLUMNS))
}

/// 残りの幅に収まるようにパスの左側を省略して、ステータスバーに1行で描画する。
fn fitted_path_element(
    view: Entity<GleditAppView>,
    prefix: &'static str,
    path: String,
    suffix: impl Into<Cow<'static, str>>,
) -> Canvas<ShapedLine> {
    let suffix = suffix.into();
    canvas(
        move |bounds, window, _cx| {
            let style = window.text_style();
            let font_size = style.font_size.to_pixels(window.rem_size());
            let shape = |text: String| {
                let run = style.to_run(text.len());
                window
                    .text_system()
                    .shape_line(SharedString::from(text), font_size, &[run], None)
            };
            let text = fit_framed(prefix, &path, &suffix, |text| {
                shape(text.to_string()).width() <= bounds.size.width
            });
            shape(text)
        },
        move |bounds, shaped, window, cx| {
            if let Err(err) = shaped.paint(
                bounds.origin,
                px(COMMAND_LINE_HEIGHT_PX),
                gpui::TextAlign::Left,
                None,
                window,
                cx,
            ) {
                eprintln!("gle: status path paint error: {err:#}");
            }
            view.update(cx, |view, _| {
                view.layout.status_path = Some(shaped.text.to_string());
            });
        },
    )
    .flex_1()
    // 省略が必要な幅でも、右端の行と列の表示に接しないようにする。
    .mr_3()
    .h(px(COMMAND_LINE_HEIGHT_PX))
}

/// 外部コマンドを起動できるか。
enum ExternalCommands {
    Ready(CommandEnv),
    /// 起動環境を取得する間は、外部コマンドの要求を保留する。
    Waiting {
        queue: CommandQueue,
        /// 破棄すると、環境の取得を打ち切る。
        shell: ShellGuard,
    },
}

impl ExternalCommands {
    fn new(source: CommandEnvSource, window: &Window, cx: &mut Context<GleditAppView>) -> Self {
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

    fn is_waiting(&self) -> bool {
        matches!(self, Self::Waiting { .. })
    }

    /// アプリが終了に向かうため、保留した要求を取り消して、環境の取得を打ち切る。
    fn abandon(&mut self) {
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
        // 文書内検索と置換の照合も、Workspaceが打ち切りフラグで停止する。
        TaskSlot::DocumentSearch | TaskSlot::Substitute => true,
        TaskSlot::FileFilter => workspace.overlay().is_some(),
        TaskSlot::ProjectGrep => workspace.overlay() == Some(Overlay::GrepPicker),
        // Gitビューを閉じている間の結果も、ステータスバーと次に開いたときの表示に使う。
        TaskSlot::GitStatus | TaskSlot::GitDiff => true,
        TaskSlot::LoadConfig => true,
        // 古い結果は、Workspaceが無視する。
        TaskSlot::ReadDirectory(_) => true,
        // 取り消した要求の知らせは、Workspaceが無視する。
        TaskSlot::LspRequestTimeout => true,
        TaskSlot::DocumentDiff(document)
        | TaskSlot::LspRoot(document)
        | TaskSlot::LspSync(document)
        | TaskSlot::Reload(document)
        | TaskSlot::ExternalCheck(document)
        | TaskSlot::Format(document)
        | TaskSlot::SyntaxParse(document) => workspace.is_open(*document),
    }
}

/// 言語サーバーのプロセスと、そのイベントの受け取り。
struct LspConnection {
    host: LspHost,
    /// イベントをUIスレッドで反映する。
    _apply: Task<()>,
}

impl LspConnection {
    fn new(window: &Window, cx: &mut Context<GleditAppView>) -> Self {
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
fn event_batch(first: LspEvent, events: &async_channel::Receiver<LspEvent>) -> Vec<LspEvent> {
    let rest = std::iter::from_fn(|| events.try_recv().ok()).take(LSP_EVENT_BATCH - 1);
    std::iter::once(first).chain(rest).collect()
}

/// `family` を、本文に使えるフォントの名前にする。使えない場合は理由を返す。
fn usable_font_family(
    window: &Window,
    family: &str,
    font_size: Pixels,
) -> Result<String, &'static str> {
    let name = installed_font_family(window, family).ok_or("is not installed")?;
    // 本文は固定幅のセルに描画するため（ADR-0012）、送り幅がそろわないフォントは使えない。
    if name != DEFAULT_FONT_FAMILY && !is_monospace(window, &layout::font(name.clone()), font_size)
    {
        return Err("is not monospace");
    }
    Ok(name)
}

/// 幅の広い文字、狭い文字、空白の送り幅がそろうか。
fn is_monospace(window: &Window, font: &Font, font_size: Pixels) -> bool {
    let text_system = window.text_system();
    let font_id = text_system.resolve_font(font);
    let advance = |ch| {
        text_system
            .advance(font_id, font_size, ch)
            .map(|advance| f32::from(advance.width))
    };
    let (Ok(wide), Ok(narrow), Ok(space)) = (advance('m'), advance('i'), advance(' ')) else {
        return false;
    };
    // 丸めによる差は許す。
    (wide - narrow).abs() < 0.5 && (wide - space).abs() < 0.5
}

/// `family` を、インストールされているフォントの名前にする。大文字と小文字の違いは許す。
/// ない場合は `None`。
fn installed_font_family(window: &Window, family: &str) -> Option<String> {
    // 一覧の取得には時間がかかるため、既定のフォントと、GPUIが別名として扱う名前は調べない。
    if family == DEFAULT_FONT_FAMILY || family.starts_with('.') {
        return Some(family.to_string());
    }
    window
        .text_system()
        .all_font_names()
        .into_iter()
        .find(|name| name.eq_ignore_ascii_case(family))
}

/// 外部処理を実行する。子プロセスを起動する整形と `git`、設定ファイルの読み込み、LSP
/// プロジェクトルートの解決はここで、それ以外はコアが実行する。言語サーバーは常駐するため、
/// [`LspHost`] が実行する。
fn run_effect(effect: WorkspaceEffect, env: &CommandEnv) -> Option<WorkspaceEvent> {
    match effect {
        WorkspaceEffect::FormatDocument {
            request,
            document,
            revision,
            snapshot,
            formatter: spec,
        } => Some(WorkspaceEvent::DocumentFormatted {
            request,
            document,
            revision,
            result: formatter::run(env, &spec, &formatter_input(&snapshot)),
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
        WorkspaceEffect::LoadDocumentDiff {
            request,
            document,
            root,
            path,
        } => Some(WorkspaceEvent::DocumentDiffLoaded {
            request,
            document,
            result: git::load_document_diff(env, &root, &path),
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
            let scope = ProjectScope {
                workspace_root: canonical(workspace_root),
                git_root: None,
            };
            let root = scope.lsp_root(&path, Some(&language), |marker| marker.exists());
            Some(WorkspaceEvent::LspRootResolved {
                request,
                document,
                root: canonical(root),
            })
        }
        effect => effect.run(),
    }
}

/// タブ名とステータスバーに付ける、ディスクとの食い違いの表示。
fn disk_flag(external_conflict: bool, deleted: bool) -> &'static str {
    if deleted {
        " [DELETED]"
    } else if external_conflict {
        " [CONFLICT]"
    } else {
        ""
    }
}

fn plain_run(len: usize, font: &Font, color: Hsla) -> TextRun {
    TextRun {
        len,
        font: font.clone(),
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    }
}

fn gpui_key_to_core(event: &KeyDownEvent) -> Option<KeyEvent> {
    let ks = &event.keystroke;
    let modifiers = KeyModifiers {
        ctrl: ks.modifiers.control,
        alt: ks.modifiers.alt,
        shift: ks.modifiers.shift,
        meta: ks.modifiers.platform,
    };

    let code = match ks.key.as_str() {
        "escape" => KeyCode::Escape,
        "enter" => KeyCode::Enter,
        "backspace" => KeyCode::Backspace,
        "tab" => KeyCode::Tab,
        "left" => KeyCode::Left,
        "right" => KeyCode::Right,
        "up" => KeyCode::Up,
        "down" => KeyCode::Down,
        _ => {
            // Prefer shifted/layout-resolved single char when no ctrl modifier is held.
            if !modifiers.ctrl
                && let Some(kc) = &ks.key_char
                && kc.chars().count() == 1
                && let Some(ch) = kc.chars().next()
            {
                KeyCode::Char(ch)
            } else if ks.key.chars().count() == 1 {
                let mut ch = ks.key.chars().next()?;
                if modifiers.shift && ch.is_ascii_lowercase() {
                    ch = ch.to_ascii_uppercase();
                }
                KeyCode::Char(ch)
            } else {
                return None;
            }
        }
    };

    Some(KeyEvent::new(code, modifiers))
}

fn initial_workspace_from_cli() -> Workspace {
    match parse_launch_args(std::env::args().skip(1)) {
        LaunchTarget::Empty => Workspace::new(),
        // ディレクトリを指定した場合は、空の無名バッファを表示する。
        LaunchTarget::Directory(dir) => {
            Workspace::new_in_directory(&std::fs::canonicalize(&dir).unwrap_or(dir))
        }
        LaunchTarget::File { path, line, column } => {
            let mut workspace = Workspace::new();
            workspace.open_launch_file(&path, line, column);
            workspace
        }
    }
}

/// `open` コマンドや Finder から届く URL を、届いた順に開く。起動と同時に開く URL は起動の
/// 完了より先にチャネルへ入るため、起動後の分より先に開かれる。
async fn open_received_urls(
    urls: async_channel::Receiver<Vec<String>>,
    window: WindowHandle<GleditAppView>,
    cx: &mut AsyncApp,
) {
    while let Ok(urls) = urls.recv().await {
        // 応答の遅いマウント先の判定で、UIスレッドを止めない。
        let request = cx
            .background_executor()
            .spawn(async move { OpenRequest::from_urls(&urls) })
            .await;
        let opened = window.update(cx, |view, window, cx| {
            view.open_requested(request, window, cx);
        });
        // ウィンドウを閉じた後は開く先がない。
        if opened.is_err() {
            break;
        }
    }
}

pub fn run() {
    #[cfg(target_os = "macos")]
    bundle::relaunch_from_bundle();

    // ウィンドウの表示を待たせないように、ログインシェルの環境の取得は並行して進める。
    let command_env = command_env::prepare();
    let mut workspace = initial_workspace_from_cli();
    // 起動後の描画やキー処理でファイルシステムを参照しないように、ここで取得する。
    if let Ok(directory) = std::env::current_dir() {
        workspace.set_initial_directory(directory);
    }
    // 既定の見た目で一度描画しないように、ウィンドウを開く前に読み込む。
    config_file::load_at_startup(&mut workspace, config_file::path_from_env());

    // Each process has one window (ADR-0007), so closing it ends the process. macOS keeps an app
    // running without windows unless it is told otherwise.
    let app = application().with_quit_mode(QuitMode::LastWindowClosed);
    let (url_sender, urls) = async_channel::unbounded();
    app.on_open_urls(move |opened| {
        // 受信側がなくなるのは終了するときだけのため、エラーは無視する。
        let _ = url_sender.try_send(opened);
    });
    app.run(move |cx: &mut App| {
        app_menu::install(cx);

        let bounds = Bounds::centered(None, size(px(960.0), px(680.0)), cx);
        let open_task = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            move |window, cx| {
                cx.new(|cx| GleditAppView::new(workspace, true, command_env, window, cx))
            },
        );
        cx.spawn(async move |cx| match open_task.await {
            Ok(window) => open_received_urls(urls, window, cx).await,
            Err(err) => eprintln!("gle: open_window failed: {err:#}"),
        })
        .detach();
        cx.activate(true);
    });
}
