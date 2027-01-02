//! ウィンドウの下端に置くステータスバーの描画（ADR-0031、ADR-0040）。左から、モード、Gitの
//! ブランチ、残りの幅を使う中央の表示、入力途中のキーと位置と診断の件数の順に並べる。中央の
//! 正規表現の検索では、入力欄の左に `[re]`、右に検索できない理由を表示する（ADR-0054）。

use std::borrow::Cow;

use gledit_core::{
    DiagnosticCounts, LineEnding, PaneFocus, SubstitutePrompt, ThemeColor, VimMode, fit_end,
};
use gpui::{
    AnyElement, Canvas, ContentMask, Div, Entity, Rgba, ShapedLine, SharedString, Window, canvas,
    div, prelude::*, px, relative, rems, rgba,
};

use crate::contrast::{STATUS_SURFACES, status_text};
use crate::tab_bar::disk_flag;
use crate::theme::tokens::{
    CHROME_FONT_FAMILY, HAIRLINE_PX, RADIUS_SM_PX, SPACE_LG_PX, SPACE_MD_PX,
};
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
const STATUS_BAR_HEIGHT_PX: f32 = 26.0;
/// 置換後の文字列の入力中に表示する、検索語の表示列数の上限。
const REPLACE_PATTERN_COLUMNS: usize = 20;
/// 置換後の文字列の入力欄に確保する幅。検索語の表示は、残りの幅に合わせて省略する。
const REPLACEMENT_INPUT_MIN_WIDTH_PX: f32 = 140.0;
const STATUS_FONT_REMS: f32 = 0.75;
/// 右端の位置の表記を選ぶときに、入力途中のキーの幅として見込む文字列。キーの入力の途中で表記が
/// 切り替わらないように、入力していない間もこの幅を見込む。
const PENDING_KEYS_SAMPLE: &str = "Space h";
/// これより狭いウィンドウでは、置換と削除の確認の回答キーと件数や、置換後の文字列の入力欄が
/// 欠けないように、その間は右端の位置と診断の件数を表示しない。
const STATUS_END_MIN_WIDTH_PX: f32 = 640.0;

/// 中央に表示する場所。狭い幅では `path` の左側を省略して、前後の文字列を残す。
struct Location {
    prefix: &'static str,
    path: String,
    suffix: String,
}

impl GleditAppView {
    /// ステータスバーを作る。`layout` のブランチ名は更新し、省略したパスは描画するまで空にする。
    pub(crate) fn status_bar(&mut self, window: &Window, view: Entity<Self>) -> Div {
        let mode = self.workspace.vim().mode();
        let git_focus = self.workspace.git_view().map(|state| state.focus);
        let disk_flag = disk_flag(
            self.workspace.has_external_conflict(),
            self.workspace.is_deleted_on_disk(),
        );
        let (location, positions) = self.status_labels(disk_flag);
        let tree = self.workspace.file_tree();
        let confirm_delete = tree.as_ref().and_then(|tree| tree.confirm_delete.clone());
        // 選択中のパスと、検索の対象から外れる理由の注記（ADR-0060）。注記は長い表記から順に持つ。
        let tree_path = tree.filter(|tree| tree.focused).and_then(|tree| {
            let notes = tree
                .selected
                .and_then(|index| tree.rows[index].search_exclusion)
                .map_or_else(Vec::new, |source| {
                    [&[source.note()][..], &source.short_notes()].concat()
                });
            Some((tree.selected_path?, notes))
        });
        self.layout.status_path = None;
        self.layout.status_path_area = None;
        self.layout.status_position = None;
        let substitute = self.workspace.substitute_prompt().map(|prompt| {
            let SubstitutePrompt {
                replacement,
                current,
                total,
            } = prompt;
            (
                replacement.into_owned(),
                format!("'? (y/n/a/q) [{current}/{total}]"),
            )
        });
        let confirming = substitute.is_some() || confirm_delete.is_some();
        let replacing = self.workspace.project_replacement_target().is_some();
        let window_width: f32 = window.viewport_size().width.into();
        // 入力欄、削除や置換の確認、保存の失敗などのメッセージは、ブランチ名より優先して中央の
        // 幅をすべて使う（ADR-0031）。
        let center_first =
            mode == VimMode::Command || confirming || self.workspace.status_message().is_some();
        self.layout.status_branch = self
            .workspace
            .git_branch_label()
            .filter(|_| !center_first)
            .zip(branch_columns(window_width))
            .map(|(branch, columns)| fit_end(&branch, columns));
        let (mode_label, mode_background) = git_focus
            .and_then(|focus| self.theme.pane_badge(focus))
            .unwrap_or_else(|| self.theme.mode_badge(mode));
        // 左右の余白と枠を含めた、モードの表示の幅。
        let mode_width = text_width(window, mode_label) + 2.0 * (SPACE_MD_PX + HAIRLINE_PX);
        // ブランチ名と、その左右の間隔を合わせた幅。
        let branch_width = self
            .layout
            .status_branch
            .as_deref()
            .map_or(0.0, |branch| text_width(window, branch) + 2.0 * SPACE_LG_PX);
        let narrow = window_width < STATUS_END_MIN_WIDTH_PX;
        let end = (!narrow || !(confirming || replacing)).then(|| {
            // 除外の規則が分かる注記とファイル名が中央に収まるように、その幅も除いて位置の表記を選ぶ。
            let note_width = tree_path
                .as_ref()
                .filter(|_| !center_first)
                .and_then(|(path, notes)| {
                    let text = format!("{} {}", shortest_path(path), notes.get(1)?);
                    Some(SPACE_LG_PX + text_width(window, &text))
                })
                .unwrap_or(0.0);
            // ステータスバーの左右の余白、モードの表示、右端の表示との間隔、ブランチ名を除いた幅。
            let width = window_width - 3.0 * SPACE_LG_PX - mode_width - branch_width - note_width;
            self.status_end(window, positions, git_focus, width)
        });
        let branch = self.layout.status_branch.clone().map(|branch| {
            div()
                // 右端の表示が長い場合は、重ねずに右側を欠けさせる。
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .child(SharedString::from(branch))
        });
        let center = if mode == VimMode::Command {
            self.command_line_center(view)
        } else if let Some((replacement, answers)) = substitute {
            // 削除の確認と同じく、非同期の通知より優先する。狭い幅では置換後の文字列を省略して、
            // 答えのキーと番号を残す。
            fitted_path_element(view, "Replace with '", replacement, answers).into_any_element()
        } else if let Some(path) = confirm_delete {
            // 非同期の通知が届いても、次のキーが確認への返答であることを示し続ける。
            fitted_path_element(view, "Delete ", path, "? (y/N)").into_any_element()
        } else if let Some(msg) = self.workspace.status_message() {
            single_line(msg.to_string())
        } else if let Some((path, notes)) = tree_path {
            fitted_element(view, move |fits| fit_annotated(&path, &notes, fits)).into_any_element()
        } else if let Some(msg) = self.workspace.diagnostic_message() {
            // ディスクとの食い違いの印は、長いメッセージで切れないように前に置く。
            single_line(match disk_flag.trim_start() {
                "" => msg.to_string(),
                flag => format!("{flag} {msg}"),
            })
        } else {
            fitted_path_element(view, location.prefix, location.path, location.suffix)
                .into_any_element()
        };

        div()
            .flex()
            .items_center()
            .h(px(STATUS_BAR_HEIGHT_PX))
            .px(px(SPACE_LG_PX))
            .gap(px(SPACE_LG_PX))
            .bg(self.theme.color(ThemeColor::StatusBackground))
            .font_family(CHROME_FONT_FAMILY)
            .text_size(rems(STATUS_FONT_REMS))
            .text_color(self.theme.color(ThemeColor::Text))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w(px(mode_width))
                    .items_center()
                    .gap(px(SPACE_LG_PX))
                    .child(self.mode_pill(mode_label, mode_background, window.is_window_active()))
                    .children(branch)
                    .child(center),
            )
            .children(end)
    }

    /// コマンドラインの入力欄と、正規表現の検索の状態。
    fn command_line_center(&self, view: Entity<Self>) -> AnyElement {
        // 置換後の文字列の入力中は、引き継いだ検索語を示す。
        let replacing = self.workspace.project_replacement_target();
        let target = replacing.map(|(pattern, _)| {
            div().min_w_0().truncate().child(SharedString::from(format!(
                "Replace '{}'",
                fit_end(pattern, REPLACE_PATTERN_COLUMNS)
            )))
        });
        // 長い検索語を横へスクロールしても隠れないように、`[re]` は入力欄の外に置く。
        let regex = replacing.map_or_else(
            || self.workspace.is_regex_search_input(),
            |(_, regex)| regex,
        );
        let badge = regex.then(|| div().flex_none().child("[re]"));
        // 直している検索語を隠さないように、理由は右側に表示して、長ければ省略する。
        let error = self.workspace.search_input_error().map(|error| {
            let key = ThemeColor::DiagnosticError;
            let color = status_text(
                &self.theme,
                &self.workspace.config().theme,
                key,
                self.theme.color(key),
                STATUS_SURFACES,
            );
            div()
                .min_w_0()
                .max_w(relative(0.6))
                .truncate()
                .text_color(color)
                .child(error)
        });
        div()
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(px(SPACE_LG_PX))
            .children(target)
            .children(badge)
            .child(
                input_line_element(view, InputField::CommandLine)
                    .flex_1()
                    .when(replacing.is_some(), |input| {
                        input.min_w(px(REPLACEMENT_INPUT_MIN_WIDTH_PX))
                    }),
            )
            .children(error)
            .into_any_element()
    }

    fn mode_pill(&self, label: &'static str, background: Rgba, window_active: bool) -> Div {
        div()
            .flex_none()
            .px(px(SPACE_MD_PX))
            .py(px(HAIRLINE_PX))
            .rounded(px(RADIUS_SM_PX))
            .border_1()
            .map(|pill| {
                if window_active {
                    // 枠は大きさをそろえるためだけに置く。塗ると、透過する色が二重に重なる。
                    pill.border_color(rgba(0x00000000))
                        .bg(background)
                        .text_color(self.theme.color(ThemeColor::ModeForeground))
                } else {
                    // 非アクティブなウィンドウでは、塗らずに枠線だけにする（ADR-0040）。
                    pill.border_color(self.theme.color(ThemeColor::PaneAccentInactive))
                        .text_color(self.theme.color(ThemeColor::Text))
                }
            })
            .child(label)
    }

    /// 中央に表示する場所と、右端に表示する位置の表記。位置の表記は長いものから順に並べる。
    fn status_labels(&self, disk_flag: &str) -> (Location, Vec<String>) {
        if let Some((center, position)) = self.git_status_labels() {
            let location = Location {
                prefix: "",
                path: center,
                suffix: String::new(),
            };
            return (location, vec![position]);
        }
        let (prefix, path) = match (self.workspace.file(), self.workspace.working_directory()) {
            (Some(file), _) => ("", file.path.display().to_string()),
            (None, Some(directory)) => ("[No Name] in ", directory.display().to_string()),
            (None, None) => ("[No Name]", String::new()),
        };
        let dirty_flag = if self.workspace.document().is_dirty() {
            " [+]"
        } else {
            ""
        };
        let eol_label = self
            .workspace
            .file_format()
            .map(|format| match format.line_ending {
                LineEnding::Lf => "LF",
                LineEnding::Crlf => "CRLF",
            })
            .unwrap_or("LF");

        let buf = self.workspace.document().buffer();
        let cursor = self.workspace.view().selection().head;
        let pt = buf.byte_to_point(cursor);
        let disp_col = buf.byte_to_display_column(cursor, self.workspace.tab_width());
        let line = pt.line + 1;
        let column = disp_col.0 + 1;

        (
            Location {
                prefix,
                path,
                suffix: format!("{dirty_flag}{disk_flag}"),
            },
            vec![
                format!("Ln {line}, Col {column}  |  {eol_label}"),
                format!("{line}:{column}  |  {eol_label}"),
                format!("{line}:{column}"),
            ],
        )
    }

    /// 右端の表示。入力途中のキー、位置、診断の件数の順に並べる。位置は `positions` のうち
    /// `width` に収まる最初の表記にし、どれも収まらなければ最後の表記にする。
    fn status_end(
        &mut self,
        window: &Window,
        positions: Vec<String>,
        git_focus: Option<PaneFocus>,
        width: f32,
    ) -> Div {
        // Gitの画面の右端には、診断の件数を表示しない。
        let counts = match git_focus {
            Some(_) => DiagnosticCounts::default(),
            None => self.workspace.diagnostic_counts(),
        };
        let counts: Vec<(String, ThemeColor)> = [
            (counts.errors, "E", ThemeColor::DiagnosticError),
            (counts.warnings, "W", ThemeColor::DiagnosticWarning),
        ]
        .into_iter()
        .filter(|&(count, ..)| count > 0)
        .map(|(count, label, color)| (format!("{label}:{count}"), color))
        .collect();
        let pending_keys = self.workspace.pending_keys();
        let pending_width = pending_keys
            .iter()
            .map(|keys| text_width(window, keys))
            .fold(text_width(window, PENDING_KEYS_SAMPLE), f32::max);
        let counts_width: f32 = counts
            .iter()
            .map(|(text, _)| SPACE_LG_PX + text_width(window, text))
            .sum();
        let others_width = pending_width + SPACE_LG_PX + counts_width;
        let position = positions
            .iter()
            .find(|text| others_width + text_width(window, text) <= width)
            .or(positions.last())
            .cloned()
            .unwrap_or_default();
        self.layout.status_position = Some(position.clone());
        div()
            .flex()
            // 最も短い表記でも収まらない場合は、モードの表示に重ねず、左側から欠けさせる。
            .min_w_0()
            .overflow_hidden()
            .justify_end()
            .whitespace_nowrap()
            .gap(px(SPACE_LG_PX))
            .children(pending_keys.map(|keys| {
                div()
                    .text_color(self.theme.color(ThemeColor::PendingKey))
                    .child(keys)
            }))
            .child(position)
            .children(
                counts
                    .into_iter()
                    .map(|(text, color)| div().text_color(self.theme.color(color)).child(text)),
            )
    }
}

/// 幅 `window_width` のウィンドウで、ブランチ名に使える表示列数。狭いウィンドウでファイルパスや
/// 診断が読めなくならないように、幅に応じて減らす。表示しない場合は `None`。
fn branch_columns(window_width: f32) -> Option<usize> {
    let columns = ((window_width - STATUS_RESERVED_WIDTH_PX) / BRANCH_COLUMN_PX) as usize;
    (columns >= MIN_BRANCH_COLUMNS).then(|| columns.min(BRANCH_COLUMNS))
}

/// ステータスバーの書体で描画した `text` の幅。
fn text_width(window: &Window, text: &str) -> f32 {
    let mut style = window.text_style();
    style.font_family = CHROME_FONT_FAMILY.into();
    let font_size = rems(STATUS_FONT_REMS).to_pixels(window.rem_size());
    let run = style.to_run(text.len());
    let line = window.text_system().shape_line(
        SharedString::from(text.to_string()),
        font_size,
        &[run],
        None,
    );
    f32::from(line.width()).ceil()
}

/// 長いメッセージで折り返したり右端の表示に重なったりしないように、残りの幅に収まらない分は
/// 省略する。
fn single_line(text: String) -> AnyElement {
    div()
        .flex_1()
        .min_w_0()
        .truncate()
        .child(text)
        .into_any_element()
}

/// ファイル名を残して、上位のディレクトリを `…` にした `path`。ディレクトリがなければそのまま。
fn shortest_path(path: &str) -> String {
    // ディレクトリの末尾の `/` は、名前に含める。
    let name_start = path.strip_suffix('/').unwrap_or(path).rfind('/');
    name_start.map_or_else(|| path.to_string(), |at| format!("…{}", &path[at..]))
}

/// `path` の後に `notes`（長い表記から順）の1つを添えて、`fits` を満たすように収める。ファイル名を
/// 省略せずに添えられる最初の注記を選び、どれも添えられなければ最後の注記にする。
fn fit_annotated(path: &str, notes: &[&str], fits: impl Fn(&str) -> bool) -> String {
    let shortest = shortest_path(path);
    let suffix = notes
        .iter()
        .find(|note| fits(&format!("{shortest} {note}")))
        .or(notes.last())
        .map_or_else(String::new, |note| format!(" {note}"));
    fit_framed("", path, &suffix, fits)
}

/// 残りの幅に収まるようにパスの左側を省略して、ステータスバーに1行で描画する。
fn fitted_path_element(
    view: Entity<GleditAppView>,
    prefix: &'static str,
    path: String,
    suffix: impl Into<Cow<'static, str>>,
) -> Canvas<ShapedLine> {
    let suffix = suffix.into();
    fitted_element(view, move |fits| fit_framed(prefix, &path, &suffix, fits))
}

/// ステータスバーの残りの幅を調べる関数を `fit` に渡して、返った文字列を1行で描画する。
fn fitted_element(
    view: Entity<GleditAppView>,
    fit: impl FnOnce(&dyn Fn(&str) -> bool) -> String + 'static,
) -> Canvas<ShapedLine> {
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
            let text = fit(&|text| shape(text.to_string()).width() <= bounds.size.width);
            shape(text)
        },
        move |bounds, shaped, window, cx| {
            // 前後の文字列だけで幅を超える場合も、右端の表示に重ねない。
            window.with_content_mask(Some(ContentMask { bounds }), |window| {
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
            });
            view.update(cx, |view, _| {
                view.layout.status_path = Some(shaped.text.to_string());
                view.layout.status_path_area = Some((bounds, shaped.width()));
            });
        },
    )
    .flex_1()
    .h(px(COMMAND_LINE_HEIGHT_PX))
}

#[cfg(test)]
mod tests {
    use gledit_core::ExclusionSource;

    use super::fit_annotated;

    #[test]
    fn a_narrow_status_bar_shortens_the_exclusion_note_before_the_file_name() {
        let source = ExclusionSource::GitExclude;
        let notes = [&[source.note()][..], &source.short_notes()].concat();
        let within = |columns: usize| move |text: &str| text.chars().count() <= columns;
        let fit = |columns| fit_annotated("config/local/secret.key", &notes, within(columns));

        assert_eq!(
            fit(52),
            "config/local/secret.key [ignored: .git/info/exclude]"
        );
        assert_eq!(fit(41), "…/secret.key [ignored: .git/info/exclude]");
        assert_eq!(fit(40), "config/local/secret.key [git exclude]");
        assert_eq!(fit(26), "…/secret.key [git exclude]");
        assert_eq!(fit(22), "…/secret.key [ignored]");
        // どの注記もファイル名と並ばない幅では、最も短い注記を残してファイル名を省略する。
        assert_eq!(fit(16), "…t.key [ignored]");
    }
}
