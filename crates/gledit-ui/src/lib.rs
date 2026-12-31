mod canvas;
#[cfg(feature = "e2e")]
pub mod e2e;
mod formatter;
mod git;
mod git_view;
mod layout;
mod picker;
mod theme;

use std::collections::HashMap;
use std::ops::Range;
use std::time::Duration;

use gledit_core::{
    CommandLineKind, CursorStyle, KeyCode, KeyEvent, KeyModifiers, LaunchTarget, RequestId,
    SearchDirection, TaskSlot, TextStyleKind, VimMode, VimOutcome, Workspace, WorkspaceEffect,
    WorkspaceEvent, formatter_input, parse_launch_args,
};
use gpui::{
    App, Bounds, Canvas, ClipboardItem, Context, Entity, EntityInputHandler, FocusHandle,
    Focusable, Font, Hsla, KeyBinding, KeyDownEvent, Pixels, QuitMode, ScrollEvent, ShapedLine,
    SharedString, Subscription, Task, TextRun, UTF16Selection, UnderlineStyle, Window,
    WindowBounds, WindowOptions, actions, canvas, div, fill, point, prelude::*, px, rgb, size,
};
use gpui_platform::application;

use crate::canvas::EditorCanvasElement;
use crate::git_view::{GitViewElement, GitViewLayout};
use crate::layout::{EditorLayout, FONT_SIZE_PX, InputLine, LINE_HEIGHT_PX};
use crate::theme::{
    BG_COLOR, GUTTER_FG_COLOR, MODE_LABEL_FG_COLOR, STATUS_BG_COLOR, TEXT_COLOR, mono_font,
};

// OS-level application shortcuts only (ADR-0006). All Vim grammar lives in `gledit-core`.
actions!(gledit, [Quit, Save, CopySelection, Paste, OpenFilePicker]);

const TAB_BAR_HEIGHT_PX: f32 = 24.0;
const COMMAND_FONT_SIZE_PX: f32 = 12.0;
const COMMAND_LINE_HEIGHT_PX: f32 = 18.0;
/// 検索欄への入力が続く間は、絞り込みや文書内検索を始めないための待ち時間（ADR-0009）。
const INPUT_DEBOUNCE: Duration = Duration::from_millis(25);
/// 連続する編集の間は、構文解析を始めないための待ち時間（ADR-0015）。
const SYNTAX_DEBOUNCE: Duration = Duration::from_millis(40);

struct GleditAppView {
    focus_handle: FocusHandle,
    workspace: Workspace,
    layout: EditorLayout,
    git_layout: GitViewLayout,
    /// 置き換え可能な外部処理の、実行中のタスク。破棄するとキャンセルされる。
    tasks: HashMap<TaskSlot, (RequestId, Task<()>)>,
    _activation_sub: Subscription,
}

impl GleditAppView {
    fn new(workspace: Workspace, window: &mut Window, cx: &mut Context<Self>) -> Self {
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
            view.update(cx, |this, cx| this.confirm_close(window, cx))
                .unwrap_or(true)
        });

        let mut layout = EditorLayout::default();
        // 横スクロールの位置と描画の位置をそろえるため、1セルの幅はフォントから実測する。
        let font_id = window.text_system().resolve_font(&mono_font());
        match window.text_system().em_advance(font_id, px(FONT_SIZE_PX)) {
            Ok(advance) => layout.cell_width = advance.into(),
            Err(err) => eprintln!("gle: failed to measure the font: {err:#}"),
        }

        let mut view = Self {
            focus_handle,
            workspace,
            layout,
            git_layout: GitViewLayout::default(),
            tasks: HashMap::new(),
            _activation_sub: activation_sub,
        };
        // 起動前の内容を、起動後の削除より後のコピーとして扱わないように、ここで一度読む。
        view.sync_clipboard(cx);
        // 起動引数で指定したファイルを読み込む。
        view.dispatch_effects(window, cx);
        view.sync_scroll();
        view
    }

    /// Workspaceが要求した外部処理をバックグラウンドで実行し、結果をUIスレッドで反映する
    /// （ADR-0009）。
    fn dispatch_effects(&mut self, window: &Window, cx: &mut Context<Self>) {
        for effect in self.workspace.take_effects() {
            let effect = match effect {
                WorkspaceEffect::WriteClipboard(text) => {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                    continue;
                }
                effect => effect,
            };
            let request = effect.request();
            let slot = effect.slot();
            let delay = match effect {
                // 一覧の選択を続けて動かす間は、通り過ぎるファイルの差分を取得しない。
                WorkspaceEffect::FilterFiles { .. }
                | WorkspaceEffect::SearchDocument { debounce: true, .. }
                | WorkspaceEffect::LoadGitDiff { .. } => Some(INPUT_DEBOUNCE),
                WorkspaceEffect::ParseSyntax { debounce: true, .. } => Some(SYNTAX_DEBOUNCE),
                _ => None,
            };
            let executor = cx.background_executor().clone();
            // 待っている間に次の要求が来ると、タスクごと破棄されて実行されない。
            let work = cx.background_executor().spawn(async move {
                if let Some(delay) = delay {
                    executor.timer(delay).await;
                }
                run_effect(effect)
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
        // 閉じた文書の処理は、結果を反映する先がないためキャンセルする。
        self.tasks.retain(|slot, _| match slot {
            // ファイルの列挙は、Workspaceが立てる打ち切りフラグで停止する。
            TaskSlot::OpenFile | TaskSlot::FileIndex => true,
            // 文書内検索も、Workspaceが打ち切りフラグで停止する。
            TaskSlot::DocumentSearch => true,
            TaskSlot::FileFilter => self.workspace.overlay().is_some(),
            // Gitビューを閉じた後の結果は、次に開いたときの表示に使う。
            TaskSlot::GitStatus | TaskSlot::GitDiff => true,
            TaskSlot::DocumentDiff(document)
            | TaskSlot::Reload(document)
            | TaskSlot::ExternalCheck(document)
            | TaskSlot::Format(document)
            | TaskSlot::SyntaxParse(document) => self.workspace.is_open(*document),
        });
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
        self.workspace.handle_event(event);
        self.dispatch_effects(window, cx);
        if self.workspace.should_quit() {
            cx.quit();
            return;
        }
        self.sync_scroll();
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    /// タブが2つ以上あるときに表示するタブ一覧。
    fn tab_bar(&self) -> Option<impl IntoElement + use<>> {
        let tabs = self.workspace.tab_summaries();
        (tabs.len() > 1).then(|| {
            div()
                .flex()
                .h(px(TAB_BAR_HEIGHT_PX))
                .overflow_hidden()
                .bg(rgb(STATUS_BG_COLOR))
                .text_xs()
                .children(tabs.into_iter().map(|tab| {
                    let dirty_flag = if tab.dirty { " [+]" } else { "" };
                    let disk_flag = disk_flag(tab.external_conflict, tab.deleted);
                    let (bg, fg) = if tab.active {
                        (BG_COLOR, TEXT_COLOR)
                    } else {
                        (STATUS_BG_COLOR, GUTTER_FG_COLOR)
                    };
                    div()
                        .flex()
                        .items_center()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .px_3()
                        .bg(rgb(bg))
                        .text_color(rgb(fg))
                        .child(format!("{}{dirty_flag}{disk_flag}", tab.title))
                }))
        })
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
            cx.quit();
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
            cx.quit();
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
        // Mouse wheel scrolls the viewport for reading without moving the Vim cursor (ADR-0006).
        let delta = event.delta.pixel_delta(px(LINE_HEIGHT_PX));
        let (x, y): (f32, f32) = (delta.x.into(), delta.y.into());
        // トラックパッドの縦の操作に混じる横の移動で本文がずれないように、大きい方の軸だけを使う。
        let (lines, columns) = if x.abs() > y.abs() {
            (0, self.layout.consume_scroll_x_px(-x))
        } else {
            (self.layout.consume_scroll_px(-y), 0)
        };
        if lines == 0 && columns == 0 {
            return;
        }
        if self.workspace.git_view().is_some() {
            self.scroll_git_view(event.position.x, lines, columns);
        } else if columns != 0 {
            // 下端で一部だけ見える行の長さも、右端の上限に含める。
            let viewport_lines = self.layout.viewport_line_capacity() + 1;
            let viewport_columns = self.viewport_column_capacity();
            self.workspace
                .scroll_horizontally_by(columns, viewport_lines, viewport_columns);
        } else {
            self.workspace.scroll_by_lines(lines);
        }
        cx.notify();
    }

    /// ガターの幅は文書の行数で変わるため、表示列数はアクティブな文書から求める。
    fn viewport_column_capacity(&self) -> usize {
        self.layout
            .viewport_column_capacity(self.workspace.document().buffer().line_count())
    }

    /// 操作の後にカーソルを追従する。位置を保つかはコアが判断する。
    fn sync_scroll(&mut self) {
        let columns = self.viewport_column_capacity();
        self.workspace
            .follow_cursor(self.layout.viewport_line_capacity(), columns);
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
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mode = self.workspace.vim().mode();
        let git_focus = self.workspace.git_view().map(|state| state.focus);
        let (mode_label, mode_bg) = git_focus
            .and_then(theme::pane_badge)
            .unwrap_or_else(|| theme::mode_badge(mode));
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
        let center = if mode == VimMode::Command {
            input_line_element(cx.entity(), InputField::CommandLine)
                .flex_1()
                .into_any_element()
        } else if let Some(msg) = self.workspace.status_message() {
            msg.to_string().into_any_element()
        } else {
            // 長いパスで右端の表示が押し出されないように、収まらない分は切る。
            div()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .child(location)
                .into_any_element()
        };
        let content = if git_focus.is_some() {
            GitViewElement { view: cx.entity() }.into_any_element()
        } else {
            EditorCanvasElement { view: cx.entity() }.into_any_element()
        };

        let picker = self.picker_overlay(cx.entity());

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(rgb(BG_COLOR))
            .key_context("Gledit")
            .track_focus(&self.focus_handle(cx))
            .on_action(cx.listener(Self::on_quit))
            .on_action(cx.listener(Self::on_save))
            .on_action(cx.listener(Self::on_copy_selection))
            .on_action(cx.listener(Self::on_paste))
            .on_action(cx.listener(Self::on_open_file_picker))
            .on_key_down(cx.listener(Self::on_key_down))
            .on_scroll(cx.listener(Self::on_scroll))
            .children(self.tab_bar())
            .child(
                div()
                    .relative()
                    .flex_1()
                    .size_full()
                    .overflow_hidden()
                    .child(content)
                    .children(picker),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .h(px(26.0))
                    .px_3()
                    .bg(rgb(STATUS_BG_COLOR))
                    .text_xs()
                    .text_color(rgb(TEXT_COLOR))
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
                                    .text_color(rgb(MODE_LABEL_FG_COLOR))
                                    .child(mode_label),
                            )
                            .child(center),
                    )
                    .child(position),
            )
    }
}

/// Text runs for a line of `len` bytes with the `preedit` bytes underlined.
fn text_runs(len: usize, preedit: Option<Range<usize>>, font: &Font) -> Vec<TextRun> {
    let base_color = Hsla::from(theme::text_color(TextStyleKind::Default));
    let preedit = preedit.unwrap_or(len..len);
    let marked_color = Hsla::from(theme::text_color(TextStyleKind::Composition));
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
            },
            Self::PickerQuery => "> ",
        }
    }
}

fn input_line_element(
    view: Entity<GleditAppView>,
    field: InputField,
) -> Canvas<(ShapedLine, usize, usize)> {
    let prepaint_view = view.clone();
    canvas(
        move |_bounds, window, cx| {
            let workspace = &prepaint_view.read(cx).workspace;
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
            let runs = text_runs(text.len(), preedit, &mono_font());
            let shaped = window.text_system().shape_line(
                SharedString::from(text),
                px(COMMAND_FONT_SIZE_PX),
                &runs,
                None,
            );
            (shaped, prompt.len(), prompt.len() + cursor)
        },
        move |bounds, (shaped, prompt_len, cursor), window, cx| {
            let line_height = px(COMMAND_LINE_HEIGHT_PX);
            if let Err(err) = shaped.paint(
                bounds.origin,
                line_height,
                gpui::TextAlign::Left,
                None,
                window,
                cx,
            ) {
                eprintln!("gle: input line paint error: {err:#}");
            }
            let x = bounds.left() + shaped.x_for_index(cursor);
            window.paint_quad(fill(
                Bounds::new(point(x, bounds.top()), size(px(2.0), line_height)),
                theme::cursor_color(CursorStyle::Bar),
            ));
            view.update(cx, |view, _| {
                let line = InputLine {
                    text_origin: bounds.origin,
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

/// タブ名とステータスバーに付ける、ディスクとの食い違いの表示。
/// 外部処理を実行する。子プロセスを起動する整形と `git` はここで、それ以外はコアが実行する。
fn run_effect(effect: WorkspaceEffect) -> Option<WorkspaceEvent> {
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
            result: formatter::run(spec, &formatter_input(&snapshot)),
        }),
        WorkspaceEffect::LoadGitStatus {
            request,
            root,
            fallback,
        } => Some(WorkspaceEvent::GitStatusLoaded {
            request,
            result: git::load_status(&root, fallback.as_deref()),
        }),
        WorkspaceEffect::LoadGitDiff {
            request,
            root,
            path,
            kind,
        } => Some(WorkspaceEvent::GitDiffLoaded {
            request,
            result: git::load_diff(&root, &path, &kind),
        }),
        WorkspaceEffect::LoadDocumentDiff {
            request,
            document,
            root,
            path,
        } => Some(WorkspaceEvent::DocumentDiffLoaded {
            request,
            document,
            result: git::load_line_marks(&root, &path),
            path,
        }),
        effect => effect.run(),
    }
}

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
        // Opening a directory lands on an empty scratch buffer until a file tree exists.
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

pub fn run() {
    let mut workspace = initial_workspace_from_cli();
    // 起動後の描画やキー処理でファイルシステムを参照しないように、ここで取得する。
    if let Ok(directory) = std::env::current_dir() {
        workspace.set_initial_directory(directory);
    }

    // Each process has one window (ADR-0007), so closing it ends the process. macOS keeps an app
    // running without windows unless it is told otherwise.
    let app = application().with_quit_mode(QuitMode::LastWindowClosed);
    app.run(move |cx: &mut App| {
        cx.bind_keys([
            KeyBinding::new("cmd-q", Quit, None),
            KeyBinding::new("cmd-s", Save, Some("Gledit")),
            KeyBinding::new("cmd-c", CopySelection, Some("Gledit")),
            KeyBinding::new("cmd-v", Paste, Some("Gledit")),
            KeyBinding::new("cmd-p", OpenFilePicker, Some("Gledit")),
        ]);

        let bounds = Bounds::centered(None, size(px(960.0), px(680.0)), cx);
        let open_task = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            move |window, cx| cx.new(|cx| GleditAppView::new(workspace, window, cx)),
        );
        cx.spawn(async move |_| {
            if let Err(err) = open_task.await {
                eprintln!("gle: open_window failed: {err:#}");
            }
        })
        .detach();
        cx.activate(true);
    });
}
