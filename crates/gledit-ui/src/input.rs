//! キー入力・スクロール・IMEのテキスト入力を、コアの操作へ渡す（ADR-0006・0010）。

use std::ops::Range;

use gledit_core::{KeyCode, KeyEvent, KeyModifiers, PaneId, VimOutcome};
use gpui::{
    Bounds, ClipboardItem, Context, EntityInputHandler, KeyDownEvent, Pixels, ScrollEvent,
    UTF16Selection, Window,
};

use crate::GleditAppView;

impl GleditAppView {
    pub(crate) fn on_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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
        let outcome = if event.is_held {
            self.workspace.handle_repeated_key(core_key)
        } else {
            self.workspace.handle_key(core_key)
        };
        self.dispatch_effects(window, cx);
        if self.workspace.should_quit() {
            // 停止を待つ間に、このキーが文字として入力されないようにする。
            cx.stop_propagation();
            self.quit(window, cx);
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

    pub(crate) fn on_scroll(
        &mut self,
        event: &ScrollEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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
            } else if modifiers.ctrl && ks.key == "space" {
                // Spaceはキーの名前が1文字ではないため、`Ctrl+Space` は名前で読み替える。
                KeyCode::Char(' ')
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
