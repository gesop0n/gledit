//! ウィンドウの下端に置くステータスバーの描画（ADR-0031）。

use std::borrow::Cow;

use gledit_core::{
    DiagnosticCounts, LineEnding, PaneFocus, SubstitutePrompt, ThemeColor, VimMode, fit_end,
};
use gpui::{
    AnyElement, Canvas, Div, Entity, ShapedLine, SharedString, Window, canvas, div, prelude::*, px,
};

use crate::tab_bar::disk_flag;
use crate::tree_view::fit_framed;
use crate::{COMMAND_LINE_HEIGHT_PX, GleditAppView, InputField, input_line_element};

/// ステータスバーに表示するブランチ名の、表示列数の上限（ADR-0031）。
const BRANCH_COLUMNS: usize = 24;
/// ステータスバーで、ブランチ名のほかに確保する幅。左右の余白、モードと右端の表示、中央の表示に
/// 使う。
const STATUS_RESERVED_WIDTH_PX: f32 = 400.0;
/// ブランチ名の1表示列に見込む幅。
const BRANCH_COLUMN_PX: f32 = 8.0;
/// この表示列数も確保できない幅では、ブランチ名を表示しない。
const MIN_BRANCH_COLUMNS: usize = 8;

impl GleditAppView {
    /// ステータスバーを作る。`layout` のブランチ名は更新し、省略したパスは描画するまで空にする。
    pub(crate) fn status_bar(&mut self, window: &Window, view: Entity<Self>) -> Div {
        let mode = self.workspace.vim().mode();
        let git_focus = self.workspace.git_view().map(|state| state.focus);
        let disk_flag = disk_flag(
            self.workspace.has_external_conflict(),
            self.workspace.is_deleted_on_disk(),
        );
        let (location, position) = self.status_labels(disk_flag);
        let tree = self.workspace.file_tree();
        let confirm_delete = tree.as_ref().and_then(|tree| tree.confirm_delete.clone());
        let tree_path = tree
            .filter(|tree| tree.focused)
            .and_then(|tree| tree.selected_path);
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
        let center = if mode == VimMode::Command {
            input_line_element(view, InputField::CommandLine)
                .flex_1()
                .mr_3()
                .into_any_element()
        } else if let Some((replacement, answers)) = substitute {
            // 削除の確認と同じく、非同期の通知より優先する。狭い幅では置換後の文字列を省略して、
            // 答えのキーと番号を残す。
            fitted_path_element(view, "Replace with '", replacement, answers).into_any_element()
        } else if let Some(path) = confirm_delete {
            // 非同期の通知が届いても、次のキーが確認への返答であることを示し続ける。
            fitted_path_element(view, "Delete ", path, "? (y/N)").into_any_element()
        } else if let Some(msg) = self.workspace.status_message() {
            single_line(msg.to_string())
        } else if let Some(path) = tree_path {
            fitted_path_element(view, "", path, "").into_any_element()
        } else if let Some(msg) = self.workspace.diagnostic_message() {
            // ディスクとの食い違いの印は、長いメッセージで切れないように前に置く。
            single_line(match disk_flag.trim_start() {
                "" => msg.to_string(),
                flag => format!("{flag} {msg}"),
            })
        } else {
            single_line(location)
        };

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
                    .child(self.mode_pill(git_focus))
                    .children(branch)
                    .child(center),
            )
            .child(self.status_end(position, git_focus))
    }

    fn mode_pill(&self, git_focus: Option<PaneFocus>) -> Div {
        let (label, background) = git_focus
            .and_then(|focus| self.theme.pane_badge(focus))
            .unwrap_or_else(|| self.theme.mode_badge(self.workspace.vim().mode()));
        div()
            .px_2()
            .py(px(2.0))
            .rounded_sm()
            .bg(background)
            .text_color(self.theme.color(ThemeColor::ModeForeground))
            .child(label)
    }

    fn status_labels(&self, disk_flag: &str) -> (String, String) {
        self.git_status_labels().unwrap_or_else(|| {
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
            let eol_label = self
                .workspace
                .file()
                .map(|f| match f.format.line_ending {
                    LineEnding::Lf => "LF",
                    LineEnding::Crlf => "CRLF",
                })
                .unwrap_or("LF");

            let buf = self.workspace.document().buffer();
            let cursor = self.workspace.view().selection().head;
            let pt = buf.byte_to_point(cursor);
            let disp_col = buf.byte_to_display_column(cursor, self.workspace.tab_width());

            (
                format!("{file_label}{dirty_flag}{disk_flag}"),
                format!("Ln {}, Col {}  |  {eol_label}", pt.line + 1, disp_col.0 + 1),
            )
        })
    }

    fn status_end(&self, position: String, git_focus: Option<PaneFocus>) -> Div {
        // Gitの画面の右端には、診断の件数を表示しない。
        let counts = match git_focus {
            Some(_) => DiagnosticCounts::default(),
            None => self.workspace.diagnostic_counts(),
        };
        div().flex().flex_none().gap_3().child(position).children(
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
        )
    }
}

/// 幅 `window_width` のウィンドウで、ブランチ名に使える表示列数。狭いウィンドウでファイルパスや
/// 診断が読めなくならないように、幅に応じて減らす。表示しない場合は `None`。
fn branch_columns(window_width: f32) -> Option<usize> {
    let columns = ((window_width - STATUS_RESERVED_WIDTH_PX) / BRANCH_COLUMN_PX) as usize;
    (columns >= MIN_BRANCH_COLUMNS).then(|| columns.min(BRANCH_COLUMNS))
}

/// 長いパスや警告で折り返したり右端の表示が押し出されたりしないように、収まらない分は切る。
fn single_line(text: String) -> AnyElement {
    div()
        .min_w_0()
        .overflow_hidden()
        .whitespace_nowrap()
        .child(text)
        .into_any_element()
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
