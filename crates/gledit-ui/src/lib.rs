mod app_menu;
#[cfg(target_os = "macos")]
mod bundle;
mod canvas;
mod command_env;
mod command_queue;
mod completion_popup;
mod config_file;
mod contrast;
#[cfg(feature = "e2e")]
pub mod e2e;
mod effects;
mod formatter;
mod git;
mod git_view;
mod history_save;
mod icons;
mod input;
mod layout;
mod lsp;
mod motion;
mod multi_edit_preview;
mod open_dialog;
mod open_request;
mod pane_layout;
mod picker;
mod popup;
mod project_env;
mod replace_preview;
mod scroll_thumb;
mod status_bar;
mod tab_bar;
mod theme;
mod tree_view;

use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;

use gledit_core::{
    CommandLineKind, CursorStyle, DEFAULT_FONT_FAMILY, DocumentId, LaunchTarget, PaneId, RequestId,
    SearchDirection, TaskSlot, TextStyleKind, ThemeColor, ThemeConfig, Workspace, WorkspaceEffect,
    history_path, parse_launch_args,
};
use gpui::{
    AnyElement, App, AsyncApp, Bounds, Canvas, ContentMask, Context, Entity, FocusHandle,
    Focusable, Font, Hsla, Pixels, QuitMode, Rgba, ShapedLine, SharedString, Subscription, Task,
    TextRun, TitlebarOptions, UnderlineStyle, Window, WindowBounds, WindowHandle, WindowOptions,
    actions, canvas, div, fill, point, prelude::*, px, size,
};
use gpui_platform::application;

use crate::canvas::EditorCanvasElement;
use crate::command_env::CommandEnvSource;
use crate::effects::{ExternalCommands, LspConnection};
use crate::formatter::FormatterGuard;
// e2eのシナリオは、仮想時計を進める時間をクレート直下の名前で参照する。
#[cfg(feature = "e2e")]
use crate::effects::{
    LSP_EVENT_YIELD, LSP_REQUEST_TIMEOUT, LSP_SYNC_DEBOUNCE, WORKSPACE_SYMBOL_DEBOUNCE,
};
use crate::git_view::{GitViewElement, GitViewLayout};
use crate::history_save::{HistorySaving, report_history_timeout};
use crate::layout::{
    Capacity, DEFAULT_CAPACITY, EditorLayout, INPUT_CURSOR_WIDTH, InputLine, input_scroll,
};
use crate::open_request::OpenRequest;
use crate::pane_layout::{below_header, pane_frames};
use crate::project_env::ProjectResolver;
use crate::tab_bar::BadgeWidths;
use crate::theme::Theme;
use crate::theme::tokens::{TITLEBAR_HEIGHT_PX, TRAFFIC_LIGHT_X_PX, TRAFFIC_LIGHT_Y_PX};
use crate::tree_view::{FileTreeElement, Sidebar};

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
/// 終了を要求してから、言語サーバーの停止と履歴の保存を待つ時間の上限。
const QUIT_TIMEOUT: Duration = Duration::from_secs(1);
/// 終了を要求してから、履歴の保存を待つ時間の上限（ADR-0050）。[`QUIT_TIMEOUT`] 以下にする。
const HISTORY_SAVE_TIMEOUT: Duration = Duration::from_millis(500);
/// ウィンドウの大きさが変わった後に、全画面の切り替わりを調べる間隔と回数。
const FULLSCREEN_CHECK_INTERVAL: Duration = Duration::from_millis(100);
const FULLSCREEN_CHECKS: usize = 20;

struct GleditAppView {
    focus_handle: FocusHandle,
    workspace: Workspace,
    layout: EditorLayout,
    git_layout: GitViewLayout,
    sidebar: Sidebar,
    theme: Theme,
    /// `theme` と `layout` に反映した設定の番号。
    applied_config_revision: u64,
    /// 置き換え可能な外部処理の、実行中のタスク。破棄するとキャンセルされる。
    tasks: HashMap<TaskSlot, (RequestId, Task<()>)>,
    /// 文書ごとに最後に起動したフォーマッタ。取り除くと打ち切る。
    formatters: HashMap<DocumentId, FormatterGuard>,
    /// 言語サーバーを起動しない場合は `None`。
    lsp: Option<LspConnection>,
    external: ExternalCommands,
    /// `direnv` の環境とCargoのワークスペースの解決。
    project: Arc<ProjectResolver>,
    /// 表示中の選択ダイアログと、選んだ対象の確認。
    open_dialog: Option<Task<()>>,
    /// 終了を要求し、言語サーバーの停止か履歴の保存を待っている。
    closing: bool,
    history_saving: HistorySaving,
    badge_widths: BadgeWidths,
    /// 直近の描画時点で全画面だった。スクロールの追従は、ウィンドウなしで帯の配置を求める。
    fullscreen: bool,
    /// 全画面の切り替わりを調べているタスク。
    fullscreen_watch: Option<Task<()>>,
    _quit_sub: Subscription,
    _activation_sub: Subscription,
    _bounds_sub: Subscription,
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
        cx.set_reduce_motion(motion::reduces_motion());
        let activation_sub = cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                // システム設定は、ほかのアプリへ移っている間に変わる。
                cx.set_reduce_motion(motion::reduces_motion());
                this.sync_clipboard(cx);
                this.workspace.check_external_changes();
                this.dispatch_effects(window, cx);
                window.notify_text_input_changed(&this.focus_handle);
            } else {
                this.workspace.on_focus_lost();
            }
            cx.notify();
        });

        let bounds_sub = cx.observe_window_bounds(window, Self::watch_fullscreen);

        // Closing the window drops the workspace, so it needs the same guard as `Cmd+Q`.
        let view = cx.entity().downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            view.update(cx, |this, cx| {
                // 停止を待つ間は終了を確認済みのため、もう一度閉じると待たずに閉じる。
                if this.closing {
                    // 閉じるとビューが破棄されて終了のフックが呼ばれないため、先に保存を終える。
                    this.finish_history_save(cx);
                    return true;
                }
                this.confirm_close(window, cx) && !this.defer_quit(window, cx)
            })
            .unwrap_or(true)
        });
        // 停止を待たずに終了する場合は、残っているプロセスを強制終了する。
        let quit_sub = cx.on_app_quit(|this, cx| {
            this.external.abandon();
            this.project.kill_all();
            this.formatters.clear();
            if let Some(lsp) = &mut this.lsp {
                lsp.host.kill_all();
            }
            // Dockの「終了」などは終了の前の待機を通らないため、ここでも保存を終える。
            this.finish_history_save(cx);
            async {}
        });
        let lsp = language_servers.then(|| LspConnection::new(window, cx));
        let external = ExternalCommands::new(command_env, window, cx);

        let mut view = Self {
            focus_handle,
            workspace,
            layout: EditorLayout::default(),
            git_layout: GitViewLayout::default(),
            sidebar: Sidebar::default(),
            theme: Theme::new(&ThemeConfig::default()),
            applied_config_revision: 0,
            tasks: HashMap::new(),
            formatters: HashMap::new(),
            lsp,
            external,
            project: Arc::default(),
            open_dialog: None,
            closing: false,
            history_saving: HistorySaving::default(),
            fullscreen: window.is_fullscreen(),
            fullscreen_watch: None,
            badge_widths: BadgeWidths::measure(window),
            _quit_sub: quit_sub,
            _activation_sub: activation_sub,
            _bounds_sub: bounds_sub,
        };
        view.apply_appearance(window);
        // 起動前の内容を、起動後の削除より後のコピーとして扱わないように、ここで一度読む。
        view.sync_clipboard(cx);
        view.report_command_environment();
        view.workspace.load_startup_git_status();
        view.workspace.load_history();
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

    /// AppKitは全画面の開始と終了のアニメーション中に本文の大きさを変えるため、
    /// `is_fullscreen` はその再描画の後に切り替わることがある。切り替わりは通知されないため、
    /// 大きさが変わった後はしばらく値を調べ、変わったら描き直す（ADR-0055）。
    fn watch_fullscreen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let fullscreen = window.is_fullscreen();
        self.fullscreen_watch = Some(cx.spawn_in(window, async move |this, cx| {
            for _ in 0..FULLSCREEN_CHECKS {
                cx.background_executor()
                    .timer(FULLSCREEN_CHECK_INTERVAL)
                    .await;
                match cx.update(|window, _| window.is_fullscreen()) {
                    Ok(current) if current == fullscreen => {}
                    Ok(_) => {
                        // ビューがなくなった場合は、描き直す先がない。
                        let _ = this.update(cx, |_, cx| cx.notify());
                        break;
                    }
                    // ウィンドウを閉じた後は調べない。
                    Err(_) => break,
                }
            }
        }));
    }

    /// 終了する。言語サーバーの停止と履歴の保存を待つ必要があれば、終えてから終了する。
    fn quit(&mut self, window: &Window, cx: &mut Context<Self>) {
        if !self.closing && !self.defer_quit(window, cx) {
            cx.quit();
        }
    }

    /// 言語サーバーへ終了を指示し、履歴の保存を始める。停止か保存を待つ必要があれば `true` を
    /// 返し、両方を終えるか [`QUIT_TIMEOUT`] が過ぎるとアプリを終了する。履歴の保存は
    /// [`HISTORY_SAVE_TIMEOUT`] より長く待たない。UIスレッドは止めない。
    fn defer_quit(&mut self, window: &Window, cx: &mut Context<Self>) -> bool {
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
        // `direnv` の評価を待っているサーバーも、すぐに停止できるようにする。
        self.project.kill_all();
        self.formatters.clear();
        self.workspace.save_history();
        self.dispatch_effects(window, cx);
        if !self.waits_for_language_servers() && !self.workspace.is_saving_history() {
            return false;
        }
        self.closing = true;
        let timeout = cx.background_executor().timer(QUIT_TIMEOUT);
        cx.spawn(async move |_, cx| {
            timeout.await;
            cx.update(|cx| cx.quit());
        })
        .detach();
        if self.workspace.is_saving_history() {
            self.history_deadline();
            let timeout = cx.background_executor().timer(HISTORY_SAVE_TIMEOUT);
            cx.spawn(async move |this, cx| {
                timeout.await;
                // 終了した後は反映先がないため、エラーは無視する。
                let _ = this.update(cx, |this, cx| this.give_up_history_save(cx));
            })
            .detach();
        }
        cx.notify();
        true
    }

    fn waits_for_language_servers(&self) -> bool {
        self.lsp.is_some() && self.workspace.has_running_language_servers()
    }

    /// 履歴の保存が期限までに終わらない場合は、待つのをやめる。
    fn give_up_history_save(&mut self, cx: &mut Context<Self>) {
        if !self.history_saving.settled && self.workspace.is_saving_history() {
            report_history_timeout();
            self.history_saving.settled = true;
            self.finish_quit_if_ready(cx);
        }
    }

    /// 終了の前に待つ処理がなくなっていれば終了する。
    fn finish_quit_if_ready(&self, cx: &mut Context<Self>) {
        let saving = !self.history_saving.settled && self.workspace.is_saving_history();
        if !saving && !self.waits_for_language_servers() {
            cx.quit();
        }
    }

    /// 言語サーバーの停止と履歴の保存を待つ間の画面。入力で内容が変わらないように、入力を
    /// 受け付ける要素を置かない。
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
            self.quit(window, cx);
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
        let tabs = self.workspace.pane_tab_summaries(pane).unwrap_or_default();
        let viewport = below_header(frame.bounds, self.header_layout_for(frame.bounds, &tabs));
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

impl Render for GleditAppView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.closing {
            return self.closing_view();
        }
        self.fullscreen = window.is_fullscreen();
        if self.workspace.file_tree().is_some() {
            let viewport_width: f32 = window.viewport_size().width.into();
            self.workspace.set_file_tree_max_width(viewport_width / 2.0);
        }
        let tree_width = self.workspace.file_tree().map(|tree| tree.width);
        if tree_width.is_none() {
            self.layout.file_tree_bounds = None;
        }
        let git_view_open = self.workspace.git_view().is_some();
        if !git_view_open {
            // 開き直した位置を、閉じる前の位置からのスクロールとして扱わない。
            self.git_layout.forget_scroll();
        }
        let status_bar = self.status_bar(window, cx.entity());
        self.layout.popup_bounds = None;
        self.layout.completion_bounds = None;
        // 本文を表示している間は、ペインごとのタブ一覧を本文の要素が描画する。
        // Gitビューのタブ一覧は、ウィンドウの上端に置くため統合タイトルバー帯になる。
        let git_tab_bar = (git_view_open && self.workspace.tabs().len() > 1).then(|| {
            let tabs = self.workspace.tab_summaries();
            let window_area = Bounds::new(point(px(0.0), px(0.0)), window.viewport_size());
            let header = self.header_layout_for(window_area, &tabs);
            self.tab_bar(tabs, header, window.is_window_active())
        });
        let content = if git_view_open {
            GitViewElement { view: cx.entity() }.into_any_element()
        } else {
            EditorCanvasElement { view: cx.entity() }.into_any_element()
        };

        // Gitビューは全画面で表示するためサイドバーを隠し、見えない間のモーションは直ちに
        // 終えて、再描画を要求し続けないようにする。
        let now = cx.background_executor().now();
        let instant = git_view_open || cx.reduce_motion();
        let shown_width = self
            .sidebar
            .advance(tree_width, now, instant, window.viewport_size());
        if self.sidebar.is_moving() {
            window.request_animation_frame();
        }
        let sidebar = shown_width
            .filter(|_| !git_view_open)
            .map(|width| FileTreeElement {
                view: cx.entity(),
                width,
            });
        let picker = self.picker_overlay(window, cx.entity());
        let replace_preview = self.replace_preview_overlay(cx.entity());
        let edit_preview = self.edit_preview_overlay(window);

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
                    .children(picker)
                    .children(replace_preview)
                    .children(edit_preview),
            )
            .child(status_bar)
            .into_any_element()
    }
}

/// Text runs for a line of `len` bytes with the `preedit` bytes underlined.
fn text_runs(
    len: usize,
    preedit: Option<Range<usize>>,
    font: &Font,
    theme: &Theme,
    preedit_color: Rgba,
) -> Vec<TextRun> {
    let base_color = Hsla::from(theme.text_color(TextStyleKind::Default));
    let preedit = preedit.unwrap_or(len..len);
    let marked_color = Hsla::from(preedit_color);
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
                CommandLineKind::ProjectReplacement => "with: ",
                CommandLineKind::RenameSymbol => "Rename symbol: ",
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
            let preedit_color = contrast::preedit_text(&view.theme, &workspace.config().theme);
            let runs = text_runs(
                text.len(),
                preedit,
                &view.layout.font,
                &view.theme,
                preedit_color,
            );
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
    workspace.set_history_path(history_path(|name| std::env::var_os(name)));

    // Each process has one window (ADR-0007), so closing it ends the process. macOS keeps an app
    // running without windows unless it is told otherwise.
    let app = application()
        .with_assets(icons::Assets)
        .with_quit_mode(QuitMode::LastWindowClosed);
    let (url_sender, urls) = async_channel::unbounded();
    app.on_open_urls(move |opened| {
        // 受信側がなくなるのは終了するときだけのため、エラーは無視する。
        let _ = url_sender.try_send(opened);
    });
    app.run(move |cx: &mut App| {
        app_menu::install(cx);

        // 統合タイトルバー帯はウィンドウの内容に含まれるため、その分だけ高くする。
        let height = px(680.0 + TITLEBAR_HEIGHT_PX);
        let bounds = Bounds::centered(None, size(px(960.0), height), cx);
        let open_task = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                // ウィンドウの移動はOSの標準のタイトルバー領域に任せ、本文やタブ一覧には
                // マウスの操作を置かない（ADR-0006、ADR-0055）。
                titlebar: Some(TitlebarOptions {
                    title: None,
                    // Windowsではこの指定で標準の枠が消えるため、macOSだけにする。
                    appears_transparent: cfg!(target_os = "macos"),
                    traffic_light_position: Some(point(
                        px(TRAFFIC_LIGHT_X_PX),
                        px(TRAFFIC_LIGHT_Y_PX),
                    )),
                }),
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
