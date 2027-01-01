//! Gitの変更一覧と差分の、2ペインの描画（ADR-0016、ADR-0042、ADR-0048）。

use std::ops::Range;
use std::path::PathBuf;

use gledit_core::{
    DiffLineKind, DiffRow, DiffRowKind, DisplayLine, FILE_TREE_ICON_GAP, FILE_TREE_ICON_SIZE,
    FileDiff, FileTreeRowKind, GitChange, GitConfirmation, GitIndexAction, GitSection,
    GitStatusEntry, GitViewState, PaneFocus, ThemeColor, ThemeConfig, fit_path,
};
use gpui::{
    App, Bounds, ContentMask, Element, ElementId, ElementInputHandler, Entity, GlobalElementId,
    Hsla, LayoutId, PaintQuad, Pixels, Point, Rgba, ShapedLine, SharedString, Style, Window, fill,
    point, px, size,
};

use crate::canvas::{LinePainter, paint_text};
use crate::contrast::{HEADER_SURFACES, ROW_SURFACES, status_text};
use crate::icons::{IconPack, PlacedIcon};
use crate::layout::{self, DIFF_STRIP_WIDTH_PX, EditorLayout};
use crate::pane_layout::{header_height, titlebar_inset};
use crate::scroll_thumb::{ScrollThumb, ShownLines, Thumb};
use crate::theme::{Theme, tokens};
use crate::tree_view::fit_framed;
use crate::{COMMAND_FONT_SIZE_PX, GleditAppView, plain_run};

const LIST_WIDTH_RATIO: f32 = 0.3;
const LIST_MIN_WIDTH_PX: f32 = 220.0;
const LIST_MAX_WIDTH_PX: f32 = 360.0;
/// 状態の2文字と、その後の空白。
const BADGE_COLUMNS: usize = 3;
const MIN_NUMBER_DIGITS: u32 = 3;

/// 見出しなどのクロームの文字を、システムサンセリフで整形する（ADR-0040）。`text` には改行を
/// 含めないこと。
pub(crate) fn shape_chrome(window: &Window, text: &str, color: Hsla) -> ShapedLine {
    let run = plain_run(text.len(), &layout::font(tokens::CHROME_FONT_FAMILY), color);
    window.text_system().shape_line(
        SharedString::from(text.to_string()),
        px(COMMAND_FONT_SIZE_PX),
        &[run],
        None,
    )
}

/// ペインの線の色。ウィンドウが非アクティブな間は、フォーカスのあるペインも非アクティブの色にする
/// （ADR-0040）。
pub(crate) fn accent_color(focused: bool, window: &Window) -> ThemeColor {
    if focused && window.is_window_active() {
        ThemeColor::PaneAccent
    } else {
        ThemeColor::PaneAccentInactive
    }
}

/// 変更一覧の、状態の2文字の色。利用者の指定の有無は、[`Theme::git_status_color`] が選ぶ色の
/// キーで調べる。
fn badge_color(theme: &Theme, config: &ThemeConfig, entry: &GitStatusEntry) -> Rgba {
    let key = if entry.is_unmerged() {
        ThemeColor::GitUnmerged
    } else if entry.is_deleted() {
        ThemeColor::GitDeleted
    } else if entry.is_added() {
        ThemeColor::GitAdded
    } else if entry.is_moved() {
        ThemeColor::GitRenamed
    } else {
        ThemeColor::GitModified
    };
    let color = theme.git_status_color(entry);
    status_text(theme, config, key, color, ROW_SURFACES)
}

/// この行の区分の状態だけを持つ項目。部分ステージのファイルは、区分ごとに色を分ける。
fn side(change: &GitChange) -> GitStatusEntry {
    let mut entry = change.entry.clone();
    if !entry.is_unmerged() && !entry.is_untracked() {
        match change.section {
            GitSection::Unstaged => entry.index = ' ',
            GitSection::Staged => entry.worktree = ' ',
        }
    }
    entry
}

const fn section_label(section: GitSection) -> &'static str {
    match section {
        GitSection::Unstaged => "Unstaged",
        GitSection::Staged => "Staged",
    }
}

/// 確認で示す理由。狭い幅でも末尾が欠けないように、短くする。
fn confirmation_reasons(confirmation: &GitConfirmation) -> Vec<&'static str> {
    let (partial, unsaved) = match confirmation.action {
        GitIndexAction::Stage => (
            "Partially staged: staged copy is replaced",
            "Unsaved edits will not be staged",
        ),
        GitIndexAction::Unstage => (
            "Partially staged: staged copy is dropped",
            "The open buffer has unsaved edits",
        ),
    };
    [
        confirmation.partial.then_some(partial),
        confirmation.unsaved.then_some(unsaved),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// 変更一覧の、表示上の1行。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ListRow {
    /// 区分の見出しと、その区分の件数。
    Heading(GitSection, usize),
    /// [`GitViewState::changes`] の添字。
    Change(usize),
}

fn list_rows(changes: &[GitChange]) -> Vec<ListRow> {
    let mut rows = Vec::new();
    let mut first = 0;
    for group in changes.chunk_by(|a, b| a.section == b.section) {
        rows.push(ListRow::Heading(group[0].section, group.len()));
        rows.extend((first..first + group.len()).map(ListRow::Change));
        first += group.len();
    }
    rows
}

/// 前のフレームから引き継ぐ、Gitビューの表示位置。
#[derive(Default)]
pub struct GitViewLayout {
    /// 一覧の先頭に表示している行。
    list_scroll_top: usize,
    /// 一覧を追従させた、選択行、見出しを含めて表示したい行、表示行数。いずれかが変わったとき
    /// だけ追従する。
    followed: Option<(usize, usize, usize)>,
    /// 一覧と差分の境界のx座標。
    pub(crate) divider_x: Pixels,
    list_thumb: ScrollThumb<()>,
    /// 差分のサム。内容は、表示しているファイル、区分、未追跡かどうかで区別する。
    diff_thumb: ScrollThumb<Option<(PathBuf, GitSection, bool)>>,
}

impl GitViewLayout {
    /// サムを消し、次に記録する位置をスクロールとして扱わない。
    pub(crate) fn forget_scroll(&mut self) {
        self.list_thumb = ScrollThumb::default();
        self.diff_thumb = ScrollThumb::default();
    }

    /// 一覧の先頭の行を決める。ホイールで動かした位置は、選択が変わるまで保つ。`anchor` は
    /// `selected` 以下の行で、収まれば表示する（区分の先頭を選んだ場合の見出し）。
    fn scroll_list(&mut self, selected: usize, anchor: usize, rows: usize, total: usize) -> usize {
        if self.followed != Some((selected, anchor, rows)) {
            let lowest = (selected + 1).saturating_sub(rows);
            self.list_scroll_top = self.list_scroll_top.clamp(lowest, anchor.max(lowest));
            self.followed = Some((selected, anchor, rows));
        }
        self.list_scroll_top = self.list_scroll_top.min(total.saturating_sub(rows));
        self.list_scroll_top
    }
}

impl GleditAppView {
    /// `x` の位置にあるペインを、カーソルや選択を動かさずにスクロールする（ADR-0006）。
    pub(crate) fn scroll_git_view(&mut self, x: Pixels, lines: isize, columns: isize) {
        if x < self.git_layout.divider_x {
            let top = &mut self.git_layout.list_scroll_top;
            *top = top.saturating_add_signed(lines);
        } else {
            self.workspace.scroll_git_diff_by(lines, columns);
        }
    }

    /// Gitビューを表示している間の、ステータスバーの中央と右端の文言。
    pub(crate) fn git_status_labels(&self) -> Option<(String, String)> {
        let state = self.workspace.git_view()?;
        let selected = state
            .selected
            .and_then(|index| state.changes.get(index).map(|change| (index, change)));
        let center = selected.map_or_else(
            || {
                state
                    .repository
                    .map_or_else(String::new, |root| root.display().to_string())
            },
            |(_, change)| change.entry.display_path(),
        );
        let right = if state.focus == PaneFocus::DiffView {
            let rows = diff_rows(&state).len();
            format!("Row {}/{rows}", (state.cursor + 1).min(rows))
        } else {
            let position = selected.map_or(0, |(index, _)| index + 1);
            format!("{position}/{} changes", state.changes.len())
        };
        Some((center, right))
    }
}

pub struct GitViewElement {
    pub view: Entity<GleditAppView>,
}

/// 1フレーム分の描画内容。
#[derive(Default)]
pub struct GitPrepaint {
    quads: Vec<PaintQuad>,
    /// 見出し帯の文字。位置は帯の上端を指す。
    titles: Vec<(Point<Pixels>, ShapedLine)>,
    /// 見出し帯の高さ。タブ一覧とそろえる（ADR-0042）。
    header_height: Pixels,
    icons: Vec<PlacedIcon>,
    glyphs: Vec<(Point<Pixels>, ShapedLine)>,
    /// 差分の本文の領域。横スクロールした本文が行番号に重ならないように切り抜く。
    text_area: Bounds<Pixels>,
    text_glyphs: Vec<(Point<Pixels>, ShapedLine)>,
    /// 一覧と差分のスクロール位置のサム。文字の上に重ねる。
    thumbs: [Option<Thumb>; 2],
    /// 確認の帯。一覧と差分の文字より上に重ねる。
    overlay_quads: Vec<PaintQuad>,
    overlay_glyphs: Vec<(Point<Pixels>, ShapedLine)>,
    divider_x: Pixels,
    diff_rows: usize,
    diff_columns: usize,
}

impl Element for GitViewElement {
    type RequestLayoutState = ();
    type PrepaintState = GitPrepaint;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = gpui::relative(1.0).into();
        style.size.height = gpui::relative(1.0).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let layout = &self.view.read(cx).layout;
        // タブ一覧がなければ、見出し帯がウィンドウの上端の統合タイトルバー帯を兼ねる。
        let header_height = header_height(bounds.top());
        let line_height = layout.line_height();
        // 確認の帯は下端に置き、選択中の行が隠れないように、その分だけ本文の行数を減らす。
        let banner_height = self
            .view
            .read(cx)
            .workspace
            .git_view()
            .and_then(|state| state.confirmation)
            .map_or(px(0.0), |confirmation| {
                line_height * (1 + confirmation_reasons(&confirmation).len())
                    + px(tokens::SPACE_SM_PX * 2.0)
            });
        let body_height = f32::from(bounds.size.height - header_height - banner_height).max(0.0);
        let shown_rows = self
            .view
            .read(cx)
            .layout
            .visible_line_capacity(px(body_height));
        let list = self.view.update(cx, |view, _| {
            let state = view.workspace.git_view()?;
            let rows = list_rows(state.changes);
            let selected = state
                .selected
                .and_then(|index| rows.iter().position(|&row| row == ListRow::Change(index)))
                .unwrap_or(0);
            let anchor = match selected.checked_sub(1).map(|above| rows[above]) {
                Some(ListRow::Heading(..)) => selected - 1,
                Some(ListRow::Change(_)) | None => selected,
            };
            let top = view
                .git_layout
                .scroll_list(selected, anchor, shown_rows, rows.len());
            Some((rows, top))
        });

        let view = self.view.read(cx);
        let (Some(state), Some((rows, list_top))) = (view.workspace.git_view(), list) else {
            return GitPrepaint::default();
        };
        let list_rows = shown_rows;
        let width: f32 = bounds.size.width.into();
        let list_width = (width * LIST_WIDTH_RATIO)
            .clamp(LIST_MIN_WIDTH_PX, LIST_MAX_WIDTH_PX)
            .min(width);
        let divider_x = bounds.left() + px(list_width);
        let list_pane = Bounds::new(bounds.origin, size(px(list_width), bounds.size.height));
        let diff = Bounds::from_corners(
            point(
                (divider_x + px(tokens::HAIRLINE_PX)).min(bounds.right()),
                bounds.top(),
            ),
            bounds.bottom_right(),
        );

        let mut painter = Painter {
            layout: &view.layout,
            theme: &view.theme,
            config: &view.workspace.config().theme,
            window,
            prepaint: GitPrepaint {
                divider_x,
                diff_rows: list_rows,
                header_height,
                ..GitPrepaint::default()
            },
        };
        painter.fill(list_pane, painter.theme.color(ThemeColor::PanelBackground));
        painter.fill(
            Bounds::new(
                point(divider_x, bounds.top()),
                size(px(tokens::HAIRLINE_PX), bounds.size.height),
            ),
            painter.theme.color(ThemeColor::PanelBorder),
        );
        painter.list(list_pane, &state, &rows, list_top, list_rows);
        painter.diff(diff, &state, list_rows);
        if let Some(confirmation) = state.confirmation {
            let band = Bounds::from_corners(
                point(bounds.left(), bounds.bottom() - banner_height),
                bounds.bottom_right(),
            );
            painter.confirmation(band, &confirmation);
        }
        let mut prepaint = painter.prepaint;
        let list_lines = ShownLines {
            top: list_top,
            visible: list_rows,
            total: rows.len(),
        };
        let diff_lines = ShownLines {
            top: state.scroll_top,
            visible: list_rows,
            total: diff_rows(&state).len(),
        };
        let shown = state
            .selected
            .and_then(|index| state.changes.get(index))
            .map(|change| {
                let entry = &change.entry;
                (entry.path.clone(), change.section, entry.is_untracked())
            });
        let color = view.theme.color(ThemeColor::ScrollbarThumb);
        // サムは内容の上に描くため、確認の帯に重ならない範囲にする。
        let below_header = |pane: Bounds<Pixels>| {
            Bounds::from_corners(
                point(pane.left(), pane.top() + header_height),
                point(pane.right(), pane.bottom() - banner_height),
            )
        };
        self.view.update(cx, |view, cx| {
            let thumbs = &mut view.git_layout;
            prepaint.thumbs = [
                thumbs
                    .list_thumb
                    .frame((), list_lines, below_header(list_pane), color, cx),
                thumbs
                    .diff_thumb
                    .frame(shown, diff_lines, below_header(diff), color, cx),
            ];
        });
        prepaint
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        // ピッカーを重ねて開くため、本文を描画しない間もIMEの入力先を登録する。
        let focus_handle = self.view.read(cx).focus_handle.clone();
        window.handle_input(
            &focus_handle,
            ElementInputHandler::new(bounds, self.view.clone()),
            cx,
        );

        let line_height = self.view.read(cx).layout.line_height();
        // 差分ペインの背景はルートの要素が塗る。重ねて塗ると、透過する色が濃くなる。
        for quad in prepaint.quads.drain(..) {
            window.paint_quad(quad);
        }
        for (origin, glyphs) in &prepaint.titles {
            paint_text(glyphs, *origin, prepaint.header_height, window, cx);
        }
        for icon in &prepaint.icons {
            icon.paint(window, cx);
        }
        for (origin, glyphs) in &prepaint.glyphs {
            paint_text(glyphs, *origin, line_height, window, cx);
        }
        let mask = ContentMask {
            bounds: prepaint.text_area,
        };
        window.with_content_mask(Some(mask), |window| {
            for (origin, glyphs) in &prepaint.text_glyphs {
                paint_text(glyphs, *origin, line_height, window, cx);
            }
        });
        for thumb in prepaint.thumbs.iter_mut().filter_map(Option::take) {
            thumb.paint(window);
        }
        for quad in prepaint.overlay_quads.drain(..) {
            window.paint_quad(quad);
        }
        for (origin, glyphs) in &prepaint.overlay_glyphs {
            paint_text(glyphs, *origin, line_height, window, cx);
        }

        let (divider_x, rows, columns) = (
            prepaint.divider_x,
            prepaint.diff_rows,
            prepaint.diff_columns,
        );
        self.view.update(cx, |view, _| {
            view.layout.last_viewport_bounds = Some(bounds);
            view.layout.set_panes(Vec::new());
            view.layout.command_line = None;
            view.layout.picker_query = None;
            view.git_layout.divider_x = divider_x;
            view.workspace.set_git_viewport(rows, columns);
        });
    }
}

struct Painter<'a> {
    layout: &'a EditorLayout,
    theme: &'a Theme,
    config: &'a ThemeConfig,
    window: &'a mut Window,
    prepaint: GitPrepaint,
}

impl Painter<'_> {
    fn fill(&mut self, bounds: Bounds<Pixels>, color: gpui::Rgba) {
        self.prepaint.quads.push(fill(bounds, color));
    }

    fn line_painter(&self, body: Bounds<Pixels>, columns: Range<usize>) -> LinePainter<'_> {
        LinePainter {
            layout: self.layout,
            theme: self.theme,
            body,
            columns,
        }
    }

    /// `width` に収まる表示列数。
    fn columns_in(&self, width: Pixels) -> usize {
        (f32::from(width).max(0.0) / self.layout.cell_width).floor() as usize
    }

    /// `origin` から右端 `right` までに収まる分の文字を置く。
    fn text(&mut self, text: &str, origin: Point<Pixels>, right: Pixels, color: Hsla) {
        let columns = self.columns_in(right - origin.x);
        let display = DisplayLine::expand(&printable(text), 4);
        let mut glyphs = Vec::new();
        self.line_painter(Bounds::default(), 0..columns)
            .push_glyphs(&display, origin, |_| color, &mut glyphs, self.window);
        self.prepaint.glyphs.append(&mut glyphs);
    }

    /// ペインの見出し帯。`trailing` は右端にそろえる。フォーカスの有無は、上端の線の色で示す。
    fn header(
        &mut self,
        pane: Bounds<Pixels>,
        focused: bool,
        title: &str,
        trailing: &[(String, Hsla)],
    ) {
        let height = self.prepaint.header_height;
        let hairline = px(tokens::HAIRLINE_PX);
        let band = Bounds::new(pane.origin, size(pane.size.width, height));
        self.fill(band, self.theme.color(ThemeColor::PopupHeaderBackground));
        self.fill(
            Bounds::new(
                point(pane.left(), band.bottom() - hairline),
                size(pane.size.width, hairline),
            ),
            self.theme.color(ThemeColor::PanelBorder),
        );
        self.fill(
            Bounds::new(
                pane.origin,
                size(pane.size.width, px(tokens::ACCENT_WIDTH_PX)),
            ),
            self.theme.color(accent_color(focused, self.window)),
        );

        let inset = titlebar_inset(pane.top(), pane.left(), self.window.is_fullscreen());
        let left = pane.left() + inset + px(tokens::SPACE_MD_PX);
        let mut right = pane.right() - px(tokens::SPACE_MD_PX);
        for (text, color) in trailing.iter().rev() {
            let glyphs = shape_chrome(self.window, text, *color);
            let x = right - glyphs.width;
            // 左の余白には信号ボタンがあるため、右端からそろえて収まらない表示は省く。
            if x < left {
                break;
            }
            self.prepaint.titles.push((point(x, pane.top()), glyphs));
            right = x - px(tokens::SPACE_MD_PX);
        }
        let color = Hsla::from(self.theme.color(ThemeColor::Text));
        let window = &*self.window;
        let title = fit_framed("", &printable(title), "", |text| {
            shape_chrome(window, text, color).width <= right - left
        });
        let glyphs = shape_chrome(window, &title, color);
        self.prepaint.titles.push((point(left, pane.top()), glyphs));
    }

    fn list(
        &mut self,
        pane: Bounds<Pixels>,
        state: &GitViewState,
        rows: &[ListRow],
        top: usize,
        visible_rows: usize,
    ) {
        let focused = state.focus == PaneFocus::GitChanges;
        let muted = Hsla::from(self.theme.color(ThemeColor::GutterForeground));
        let progress = if state.updating {
            "Updating…"
        } else if state.loading {
            "Loading…"
        } else {
            ""
        };
        let title = format!("Changes ({})", state.changes.len());
        let text = Hsla::from(self.theme.color(ThemeColor::Text));
        self.header(pane, focused, &title, &[(progress.to_string(), text)]);

        let left = pane.left() + px(tokens::SPACE_MD_PX);
        let right = pane.right() - px(tokens::SPACE_MD_PX);
        let body_top = pane.top() + self.prepaint.header_height;
        if state.changes.is_empty() && !state.loading && state.error.is_none() {
            let origin = point(left, body_top + px(tokens::SPACE_SM_PX));
            self.text("No changes", origin, right, muted);
        }
        let heading = Hsla::from(status_text(
            self.theme,
            self.config,
            ThemeColor::GutterForeground,
            self.theme.color(ThemeColor::GutterForeground),
            ROW_SURFACES,
        ));
        // 下端で一部だけ見える行も描画する。
        let visible = rows.iter().skip(top).take(visible_rows + 1);
        for (row, &shown) in visible.enumerate() {
            let y = body_top + self.layout.line_height() * row;
            let index = match shown {
                ListRow::Heading(section, count) => {
                    let label = format!("{} ({count})", section_label(section));
                    self.text(&label, point(left, y), right, heading);
                    continue;
                }
                ListRow::Change(index) => index,
            };
            if state.selected == Some(index) {
                let background = if focused {
                    ThemeColor::SelectedRow
                } else {
                    ThemeColor::InactiveSelectedRow
                };
                let accent = accent_color(focused, self.window);
                let height = self.layout.line_height();
                self.fill(
                    Bounds::new(point(pane.left(), y), size(pane.size.width, height)),
                    self.theme.color(background),
                );
                self.fill(
                    Bounds::new(
                        point(pane.left(), y),
                        size(px(tokens::ACCENT_WIDTH_PX), height),
                    ),
                    self.theme.color(accent),
                );
            }
            self.entry(&state.changes[index], point(left, y), right);
        }
    }

    fn entry(&mut self, change: &GitChange, origin: Point<Pixels>, right: Pixels) {
        let entry = &change.entry;
        let badge = format!("{}{}", entry.index, entry.worktree);
        let color = Hsla::from(badge_color(self.theme, self.config, &side(change)));
        self.text(&badge, origin, right, color);

        let kind = if entry.directory {
            FileTreeRowKind::Directory { expanded: false }
        } else {
            FileTreeRowKind::File
        };
        let name = entry.path.file_name().unwrap_or_default();
        let icon = IconPack::default().icon(&name.to_string_lossy(), kind);
        let icon_origin = point(origin.x + self.layout.column_x(BADGE_COLUMNS), origin.y);
        let line_height = self.layout.line_height();
        self.prepaint
            .icons
            .push(PlacedIcon::new(icon, icon_origin, line_height, self.theme));

        let x = icon_origin.x + px(FILE_TREE_ICON_SIZE + FILE_TREE_ICON_GAP);
        let path = fit_path(&entry.display_path(), self.columns_in(right - x));
        let color = Hsla::from(self.theme.color(ThemeColor::Text));
        self.text(&path, point(x, origin.y), right, color);
    }

    /// `s` / `u` の実行前の確認。1行目に対象と回答のキー、続く行に理由を示す。
    fn confirmation(&mut self, band: Bounds<Pixels>, confirmation: &GitConfirmation) {
        let overlay = |color| fill(band, color);
        self.prepaint
            .overlay_quads
            .push(overlay(self.theme.color(ThemeColor::Background)));
        self.prepaint
            .overlay_quads
            .push(overlay(self.theme.color(ThemeColor::PopupHeaderBackground)));
        self.prepaint.overlay_quads.push(fill(
            Bounds::new(
                band.origin,
                size(band.size.width, px(tokens::ACCENT_WIDTH_PX)),
            ),
            self.theme.color(ThemeColor::StatusConflict),
        ));

        let left = band.left() + px(tokens::SPACE_MD_PX);
        let width = band.size.width - px(tokens::SPACE_MD_PX * 2.0);
        let text = Hsla::from(self.theme.color(ThemeColor::Text));
        let warning = Hsla::from(status_text(
            self.theme,
            self.config,
            ThemeColor::StatusConflict,
            self.theme.color(ThemeColor::StatusConflict),
            HEADER_SURFACES,
        ));
        let verb = match confirmation.action {
            GitIndexAction::Stage => "Stage ",
            GitIndexAction::Unstage => "Unstage ",
        };
        let path = printable(&confirmation.path.to_string_lossy());
        let window = &*self.window;
        let question = fit_framed(verb, &path, "? (y/N)", |line| {
            shape_chrome(window, line, text).width <= width
        });
        let lines = std::iter::once((question, text)).chain(
            confirmation_reasons(confirmation)
                .into_iter()
                .map(|reason| (reason.to_string(), warning)),
        );
        let mut y = band.top() + px(tokens::SPACE_SM_PX);
        for (line, color) in lines {
            let glyphs = shape_chrome(self.window, &line, color);
            self.prepaint.overlay_glyphs.push((point(left, y), glyphs));
            y += self.layout.line_height();
        }
    }

    fn diff(&mut self, pane: Bounds<Pixels>, state: &GitViewState, rows: usize) {
        let focused = state.focus == PaneFocus::DiffView;
        let change = state.selected.and_then(|index| state.changes.get(index));
        let diff = diff_rows(state);
        let header_color = |key, color| {
            Hsla::from(status_text(
                self.theme,
                self.config,
                key,
                color,
                HEADER_SURFACES,
            ))
        };
        // 幅が足りない場合は、左の区分の名前から省く。
        let mut trailing = Vec::new();
        if let Some(change) = change {
            let muted = self.theme.color(ThemeColor::GutterForeground);
            trailing.push((
                section_label(change.section).to_string(),
                header_color(ThemeColor::GutterForeground, muted),
            ));
        }
        if !diff.is_empty() {
            let count = |kind| diff.iter().filter(|row| row.kind == kind).count();
            let color = |key, marker| header_color(key, self.theme.diff_marker(marker));
            trailing.push((
                format!("+{}", count(DiffRowKind::Added)),
                color(ThemeColor::DiffAdded, DiffLineKind::Added),
            ));
            trailing.push((
                format!("-{}", count(DiffRowKind::Removed)),
                color(ThemeColor::DiffDeleted, DiffLineKind::DeletedBelow),
            ));
        }
        let title = change.map_or_else(String::new, |change| {
            let path = change.entry.display_path();
            match change.orig_path() {
                Some(orig) => format!("{} → {path}", orig.to_string_lossy()),
                None => path,
            }
        });
        self.header(pane, focused, &title, &trailing);

        let body_top = pane.top() + self.prepaint.header_height;
        if let Some(message) = placeholder(state) {
            let origin = point(
                pane.left() + px(tokens::SPACE_MD_PX * 2.0),
                body_top + px(tokens::SPACE_SM_PX),
            );
            let color = Hsla::from(self.theme.color(ThemeColor::GutterForeground));
            self.text(&message, origin, pane.right(), color);
        }

        let largest = diff
            .iter()
            .filter_map(|row| row.old_line.max(row.new_line))
            .max()
            .unwrap_or(1);
        let digits = (largest.max(1).ilog10() + 1).max(MIN_NUMBER_DIGITS) as usize;
        let cell = |columns: usize| self.layout.column_x(columns);
        let gutter_left = pane.left() + px(DIFF_STRIP_WIDTH_PX + tokens::SPACE_MD_PX);
        let columns = Gutter {
            old_right: gutter_left + cell(digits),
            new_right: gutter_left + cell(digits * 2 + 1),
            sign: gutter_left + cell(digits * 2 + 2),
            text: gutter_left + cell(digits * 2 + 4),
        };
        let text_area = Bounds::from_corners(
            point(columns.text.min(pane.right()), body_top),
            pane.bottom_right(),
        );
        self.prepaint.text_area = text_area;
        self.prepaint.diff_columns = self.columns_in(text_area.size.width);

        let visible = diff
            .iter()
            .enumerate()
            .skip(state.scroll_top)
            .take(rows + 1);
        for (row, (index, line)) in visible.enumerate() {
            let y = body_top + self.layout.line_height() * row;
            let cursor = (index == state.cursor).then_some(focused);
            self.diff_row(pane, state, line, y, &columns, cursor);
        }
    }

    /// 差分の1行。`cursor` はカーソル行の場合に、差分ビューのフォーカスの有無を持つ。
    fn diff_row(
        &mut self,
        pane: Bounds<Pixels>,
        state: &GitViewState,
        line: &DiffRow,
        y: Pixels,
        gutter: &Gutter,
        cursor: Option<bool>,
    ) {
        let line_height = self.layout.line_height();
        let row = Bounds::new(point(pane.left(), y), size(pane.size.width, line_height));
        if let Some(color) = self.theme.diff_row_background(line.kind) {
            self.fill(row, color);
        }
        let (sign, marker) = match line.kind {
            DiffRowKind::Added => ("+", Some(DiffLineKind::Added)),
            DiffRowKind::Removed => ("-", Some(DiffLineKind::DeletedBelow)),
            DiffRowKind::Context | DiffRowKind::HunkHeader | DiffRowKind::NoNewline => ("", None),
        };
        if let Some(marker) = marker {
            let color = self.theme.diff_marker(marker);
            self.fill(
                Bounds::new(row.origin, size(px(DIFF_STRIP_WIDTH_PX), line_height)),
                color,
            );
            self.text(sign, point(gutter.sign, y), pane.right(), Hsla::from(color));
        }
        if let Some(focused) = cursor {
            self.fill(row, self.theme.diff_cursor_color(focused));
        }

        let number_color = Hsla::from(self.theme.color(if cursor.is_some() {
            ThemeColor::ActiveLineNumber
        } else {
            ThemeColor::GutterForeground
        }));
        for (number, right) in [
            (line.old_line, gutter.old_right),
            (line.new_line, gutter.new_right),
        ] {
            if let Some(number) = number {
                let number = number.to_string();
                let x = right - self.layout.column_x(number.len());
                self.text(&number, point(x, y), pane.right(), number_color);
            }
        }

        // 見出しと改行の注記は、横にスクロールしても読めるように固定する。
        let (scroll_left, color) = match line.kind {
            DiffRowKind::HunkHeader => (0, ThemeColor::DiffHunkHeader),
            DiffRowKind::NoNewline => (0, ThemeColor::GutterForeground),
            DiffRowKind::Context | DiffRowKind::Added | DiffRowKind::Removed => {
                (state.scroll_left, ThemeColor::Text)
            }
        };
        let area = self.prepaint.text_area;
        let origin = point(gutter.text - self.layout.column_x(scroll_left), y);
        let display = DisplayLine::expand(&line.text, state.tab_width);
        let columns = scroll_left..scroll_left + self.prepaint.diff_columns + 1;
        let color = Hsla::from(self.theme.color(color));
        let mut glyphs = Vec::new();
        self.line_painter(area, columns).push_glyphs(
            &display,
            origin,
            |_| color,
            &mut glyphs,
            self.window,
        );
        self.prepaint.text_glyphs.append(&mut glyphs);
    }
}

/// 差分の行で、行番号・記号・本文を置くx座標。
struct Gutter {
    old_right: Pixels,
    new_right: Pixels,
    sign: Pixels,
    text: Pixels,
}

fn diff_rows<'a>(state: &GitViewState<'a>) -> &'a [DiffRow] {
    match state.diff {
        Some(Ok(diff)) => diff.rows(),
        Some(Err(_)) | None => &[],
    }
}

/// 差分の行を表示できない場合の説明。
fn placeholder(state: &GitViewState) -> Option<String> {
    if let Some(error) = state.error {
        return Some(error.to_string());
    }
    state.selected?;
    let message = match state.diff {
        None => "Loading…",
        Some(Err(message)) => message,
        Some(Ok(FileDiff::Binary)) => "Binary file; diff is not shown",
        Some(Ok(FileDiff::TooLarge)) => "Diff is too large to show",
        Some(Ok(FileDiff::Empty)) => "No content changes",
        Some(Ok(FileDiff::Text(_))) => return None,
    };
    Some(message.to_string())
}

/// ファイル名に含まれうる改行などの制御文字は、整形できないため置き換える。
pub(crate) fn printable(text: &str) -> String {
    text.replace(|ch: char| ch.is_control() && ch != '\t', "\u{fffd}")
}

#[cfg(test)]
mod tests {
    use gledit_core::ThemePreset;

    use super::*;

    #[test]
    fn a_badge_keeps_the_color_the_user_set_for_its_kind() {
        // 読みにくい色を指定し、調整されずに指定どおりになることを確かめる。
        let config = ThemeConfig {
            preset: ThemePreset::CatppuccinLatte,
            colors: [
                (ThemeColor::GitUnmerged, 0xeeee_01ff),
                (ThemeColor::GitDeleted, 0xeeee_02ff),
                (ThemeColor::GitAdded, 0xeeee_03ff),
                (ThemeColor::GitRenamed, 0xeeee_04ff),
                (ThemeColor::GitModified, 0xeeee_05ff),
            ]
            .into(),
        };
        let theme = Theme::new(&config);

        for (index, worktree) in [
            ('U', 'U'),
            (' ', 'D'),
            ('?', '?'),
            ('A', ' '),
            ('R', ' '),
            (' ', 'M'),
        ] {
            let entry = GitStatusEntry {
                path: "a.txt".into(),
                orig_path: None,
                index,
                worktree,
                directory: false,
                index_object: None,
                worktree_mode: None,
                submodule: None,
            };
            assert_eq!(
                badge_color(&theme, &config, &entry),
                theme.git_status_color(&entry),
                "{index}{worktree}"
            );
        }
    }

    #[test]
    fn the_list_follows_the_selection_only_when_it_moves() {
        let mut layout = GitViewLayout::default();
        assert_eq!(layout.scroll_list(9, 9, 5, 20), 5);
        // ホイールで動かした位置は保つ。
        layout.list_scroll_top = 12;
        assert_eq!(layout.scroll_list(9, 9, 5, 20), 12);
        assert_eq!(layout.scroll_list(8, 8, 5, 20), 8);
        layout.list_scroll_top = 99;
        assert_eq!(layout.scroll_list(8, 8, 5, 20), 15);
        assert_eq!(layout.scroll_list(0, 0, 5, 1), 0);
    }

    #[test]
    fn the_first_change_of_a_section_brings_its_heading_into_view() {
        let mut layout = GitViewLayout {
            list_scroll_top: 10,
            ..GitViewLayout::default()
        };
        assert_eq!(layout.scroll_list(8, 7, 5, 20), 7);
        // 見出しと選択行が収まらない高さでは、選択行を残す。
        assert_eq!(layout.scroll_list(8, 7, 1, 20), 8);
    }
}
