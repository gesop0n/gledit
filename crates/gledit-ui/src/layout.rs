use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use gledit_core::{DisplayLine, EditorConfig, Focus, Overlay, PaneId, ViewId, Workspace};
use gpui::{Bounds, Font, Pixels, Point, ShapedLine, SharedString, point, px};

use crate::pane_layout::pane_at;
use crate::popup::PopupMotion;
use crate::scroll_thumb::ScrollThumb;

pub const TEXT_PADDING_LEFT_PX: f32 = 12.0;
/// ガターの左端にある、差分マーカーを描く帯の幅。
pub const DIFF_STRIP_WIDTH_PX: f32 = 3.0;
/// 削除があった位置を示すマーカーの幅。
pub const DELETED_MARKER_WIDTH_PX: f32 = 8.0;
pub const GUTTER_PADDING_RIGHT_PX: f32 = 14.0;
const GUTTER_PADDING_LEFT_PX: f32 = 8.0;
const MIN_LINE_NUMBER_DIGITS: u32 = 4;
/// フォントを実測する前に使う、Menlo 14pxの1セル幅。
const DEFAULT_CELL_WIDTH_PX: f32 = 8.43;

/// 本文に収まる行数と表示列数。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capacity {
    /// 欠けずに収まる行数。
    pub lines: usize,
    /// 下端で一部だけ見える行を含む行数。
    pub drawn_lines: usize,
    pub columns: usize,
}

/// 最初のフレームを描画するまで仮定する、本文の大きさ。
pub const DEFAULT_CAPACITY: Capacity = Capacity {
    lines: 24,
    drawn_lines: 24,
    columns: 80,
};

/// 選択がない位置でも、IMEの候補ウィンドウの位置を示せるようにする矩形の幅。
const MIN_CANDIDATE_WIDTH: Pixels = px(2.0);
pub const INPUT_CURSOR_WIDTH: Pixels = px(2.0);

/// 行番号とその左右の余白を含むガターの幅。5桁以上の行番号が欠けないように広げる。
pub fn gutter_width(line_count: usize, cell_width: f32) -> f32 {
    let digits = (line_count.max(1).ilog10() + 1).max(MIN_LINE_NUMBER_DIGITS);
    (GUTTER_PADDING_LEFT_PX + digits as f32 * cell_width + GUTTER_PADDING_RIGHT_PX).ceil()
}

/// Single-source coordinate bridge between logical document lines/bytes and GPUI pixels (ADR-0004).
///
/// Initial implementation assumes no soft wrapping (1 logical line = 1 visual line) and fixed
/// line height, isolating pixel math here so wrapping can be added later without changing core.
/// The logical scroll position lives in `gledit-core`.
pub struct EditorLayout {
    /// 直近に描画した、本文かGitビューの領域。
    pub last_viewport_bounds: Option<Bounds<Pixels>>,
    /// 本文の上端に接するペインの帯のうち、最も低い下端までの高さ。本文の配置のたびに更新する。
    pub headers_height: Pixels,
    /// ペインを配置する領域。Gitビューを表示している間は、直前の本文の領域を保つ。
    pub editor_area: Option<Bounds<Pixels>>,
    /// 直近に描画したファイルツリーのサイドバー。表示していない場合は `None`。
    pub file_tree_bounds: Option<Bounds<Pixels>>,
    /// 直近にステータスバーへ描画した、幅に合わせて省略したパス。
    pub status_path: Option<String>,
    /// `status_path` を描画できる領域と、描画した文字列の幅。
    pub status_path_area: Option<(Bounds<Pixels>, Pixels)>,
    /// ステータスバーに描画したブランチ。
    pub status_branch: Option<String>,
    /// ステータスバーの右端に描画した位置。表示していない場合は `None`。
    pub status_position: Option<String>,
    /// 直近に描画した読み取り専用ポップアップの範囲。表示していない場合は `None`。
    pub popup_bounds: Option<Bounds<Pixels>>,
    /// 閉じたポップアップのフェードアウト。描画内容を作る間はビューを借りるだけのため、`RefCell`
    /// に持つ。
    pub(crate) popup_motion: RefCell<PopupMotion>,
    /// 直近に描画した補完の候補一覧の範囲。表示していない場合は `None`。
    pub completion_bounds: Option<Bounds<Pixels>>,
    /// 補完の候補一覧で表示している先頭の候補。描画内容を作る間はビューを借りるだけのため、
    /// `Cell` に持つ。
    pub(crate) completion_top: Cell<usize>,
    /// 直近に描画したペイン。Gitビューの表示中は空。
    pub panes: Vec<PaneArea>,
    /// Painted command line, present while in Command mode.
    pub command_line: Option<InputLine>,
    /// 描画したピッカーの検索欄。ピッカーを開いている間だけ値を持つ。
    pub picker_query: Option<InputLine>,
    /// ピッカーで表示している先頭の行。
    pub picker_scroll_top: usize,
    /// 本文、ガター、入力欄のフォント。
    pub font: Font,
    /// 本文の文字の大きさ。
    pub font_size: Pixels,
    /// 本文の1行の高さ（ピクセル）。
    pub line_height_px: f32,
    /// 本文の表示列1つ分の幅。
    pub cell_width: f32,
    /// 1行、1列に満たないスクロール量。ペインごとに持ち、Gitビューは `None` にためる。
    pending_scroll: HashMap<Option<PaneId>, PendingScroll>,
    /// サイドバーの、1行に満たない縦のスクロール量。
    pending_tree_y: f32,
    /// 置換のプレビューの、1行に満たない縦のスクロール量。
    pending_preview_y: f32,
    /// 本文のスクロール位置のサム。
    pub(crate) pane_thumbs: HashMap<PaneId, ScrollThumb<ViewId>>,
}

#[derive(Default)]
struct PendingScroll {
    x_px: f32,
    y_px: f32,
}

/// 描画した1つのペイン。
pub struct PaneArea {
    pub pane: PaneId,
    /// 区切り線を除いた、タブバーを含むペインの領域。
    pub bounds: Bounds<Pixels>,
    /// タブバーを除いた、ガターと本文の領域。
    pub viewport: Bounds<Pixels>,
    /// ガターを除いた本文の領域。
    pub body: Bounds<Pixels>,
    pub lines: Vec<RenderedLine>,
}

impl Default for EditorLayout {
    fn default() -> Self {
        let editor = EditorConfig::default();
        Self {
            last_viewport_bounds: None,
            headers_height: px(0.0),
            editor_area: None,
            file_tree_bounds: None,
            status_path: None,
            status_path_area: None,
            status_branch: None,
            status_position: None,
            popup_bounds: None,
            popup_motion: RefCell::default(),
            completion_bounds: None,
            completion_top: Cell::default(),
            panes: Vec::new(),
            command_line: None,
            picker_query: None,
            picker_scroll_top: 0,
            font: font(editor.font_family),
            font_size: px(editor.font_size),
            line_height_px: editor.line_height,
            cell_width: DEFAULT_CELL_WIDTH_PX,
            pending_scroll: HashMap::new(),
            pending_tree_y: 0.0,
            pending_preview_y: 0.0,
            pane_thumbs: HashMap::new(),
        }
    }
}

/// `top` から始まるペインの領域で、上端に接するペインの帯のうち、最も低い下端。帯がタブ一覧や
/// 信号ボタンを避ける高さで変わるため、上に重ねる表示はこれより下に置く（ADR-0032、ADR-0055）。
pub fn headers_bottom<'a>(panes: impl IntoIterator<Item = &'a PaneArea>, top: Pixels) -> Pixels {
    panes
        .into_iter()
        .filter(|pane| pane.bounds.top() == top)
        .map(|pane| pane.viewport.top())
        .fold(top, Pixels::max)
}

pub struct RenderedLine {
    pub line_index: usize,
    /// 表示列0の左上。横スクロールした分だけ、本文の左端より左になる。
    pub text_origin: Point<Pixels>,
    pub display: DisplayLine,
}

pub struct InputLine {
    /// 入力欄の範囲。
    pub bounds: Bounds<Pixels>,
    /// 先頭の文字の左上。横スクロールした分だけ、入力欄の左端より左になる。
    pub text_origin: Point<Pixels>,
    pub line_height: Pixels,
    pub shaped: ShapedLine,
    /// 入力した文字列の前に表示するプロンプトのバイト数。
    pub prompt_len: usize,
}

/// 設定のフォント名から作るフォント。
pub fn font(family: impl Into<SharedString>) -> Font {
    Font {
        family: family.into(),
        ..Default::default()
    }
}

impl EditorLayout {
    pub fn line_height(&self) -> Pixels {
        px(self.line_height_px)
    }

    /// 直近に描画した、上端に接するペインの帯の高さのうち、最も大きい値。
    pub fn headers_height(&self) -> Pixels {
        self.editor_area.map_or(px(0.0), |area| {
            headers_bottom(&self.panes, area.top()) - area.top()
        })
    }

    /// フォントと寸法を置き換える。変わった場合は、ためていた1行、1列に満たないスクロール量を
    /// 捨てて `true` を返す。
    pub fn set_metrics(
        &mut self,
        font: Font,
        font_size: f32,
        line_height: f32,
        cell_width: f32,
    ) -> bool {
        let font_size = px(font_size);
        if self.font == font
            && self.font_size == font_size
            && self.line_height_px == line_height
            && self.cell_width == cell_width
        {
            return false;
        }
        self.font = font;
        self.font_size = font_size;
        self.line_height_px = line_height;
        self.cell_width = cell_width;
        self.pending_scroll.clear();
        self.pending_tree_y = 0.0;
        true
    }

    /// 描画したペインを記録し、閉じたペインにためたスクロール量とサムの状態を捨てる。
    pub fn set_panes(&mut self, panes: Vec<PaneArea>) {
        self.pending_scroll.retain(|target, _| {
            target.is_none_or(|pane| panes.iter().any(|area| area.pane == pane))
        });
        self.pane_thumbs
            .retain(|&pane, _| panes.iter().any(|area| area.pane == pane));
        self.panes = panes;
    }

    /// 直近に描画した `pane`。
    pub fn pane(&self, pane: PaneId) -> Option<&PaneArea> {
        self.panes.iter().find(|area| area.pane == pane)
    }

    /// `position` にある、直近に描画したペイン。
    pub fn pane_at(&self, position: Point<Pixels>) -> Option<PaneId> {
        pane_at(
            self.panes.iter().map(|area| (area.pane, area.bounds)),
            position,
        )
    }

    /// ガターを除いた本文の表示領域。
    pub fn body_bounds(&self, viewport: Bounds<Pixels>, line_count: usize) -> Bounds<Pixels> {
        let left = viewport.left() + px(gutter_width(line_count, self.cell_width));
        Bounds::from_corners(
            point(left.min(viewport.right()), viewport.top()),
            viewport.bottom_right(),
        )
    }

    /// 表示列 `column` の左端の、表示列0からの距離。
    pub fn column_x(&self, column: usize) -> Pixels {
        px(column as f32 * self.cell_width)
    }

    /// 左端に表示列 `scroll_left` が来るときの、表示列0のx座標。
    pub fn text_origin_x(&self, body_left: Pixels, scroll_left: usize) -> Pixels {
        body_left + px(TEXT_PADDING_LEFT_PX) - self.column_x(scroll_left)
    }

    pub fn visible_line_capacity(&self, viewport_height: Pixels) -> usize {
        let h: f32 = viewport_height.into();
        ((h / self.line_height_px).floor() as usize).max(1)
    }

    /// `viewport_height` の本文に、一部でも見える行数。
    fn drawn_line_count(&self, viewport_height: Pixels) -> usize {
        // 行の高さが小数の場合は、割り切れる高さでも除算の結果が整数をわずかに超えるため、
        // 1行の1000分の1までの余りは数えない。
        let lines = f32::from(viewport_height) / self.line_height_px;
        ((lines - 0.001).ceil() as usize).max(1)
    }

    /// ガターと本文の領域 `viewport` の本文に収まる行数と表示列数。
    pub fn capacity(&self, viewport: Bounds<Pixels>, line_count: usize) -> Capacity {
        let width: f32 = self.body_bounds(viewport, line_count).size.width.into();
        let columns = (width - TEXT_PADDING_LEFT_PX) / self.cell_width;
        let lines = self.visible_line_capacity(viewport.size.height);
        Capacity {
            lines,
            drawn_lines: self.drawn_line_count(viewport.size.height),
            columns: (columns.floor() as usize).max(1),
        }
    }

    /// `selected` 行目が、`capacity` 行の表示範囲に入る最小の移動をする。`matched` 件の末尾より
    /// 下に空きができる位置へは移動しない。
    pub fn scroll_picker_to(&mut self, selected: usize, capacity: usize, matched: usize) {
        let lowest_top = (selected + 1).saturating_sub(capacity);
        let highest_top = selected.min(matched.saturating_sub(capacity));
        self.picker_scroll_top = self.picker_scroll_top.clamp(lowest_top, highest_top);
    }

    /// `delta_px`（正の値は末尾へ進む）を蓄積し、スクロールする行数を返す。トラックパッドの
    /// 小さい移動量が失われないように、1行に満たない端数は残す。`target` はスクロールする
    /// ペインで、Gitビューは `None`。
    pub fn consume_scroll_px(&mut self, target: Option<PaneId>, delta_px: f32) -> isize {
        let pending = self.pending_scroll.entry(target).or_default();
        consume_steps(&mut pending.y_px, delta_px, self.line_height_px)
    }

    /// [`Self::consume_scroll_px`] の横方向版。正の値は右へ進み、表示列数を返す。
    pub fn consume_scroll_x_px(&mut self, target: Option<PaneId>, delta_px: f32) -> isize {
        let pending = self.pending_scroll.entry(target).or_default();
        consume_steps(&mut pending.x_px, delta_px, self.cell_width)
    }

    /// [`Self::consume_scroll_px`] のファイルツリー版。
    pub fn consume_tree_scroll_px(&mut self, delta_px: f32) -> isize {
        consume_steps(&mut self.pending_tree_y, delta_px, self.line_height_px)
    }

    /// [`Self::consume_scroll_px`] の置換のプレビュー版。`row_height` はプレビューの行の高さ。
    pub fn consume_preview_scroll_px(&mut self, delta_px: f32, row_height: f32) -> isize {
        consume_steps(&mut self.pending_preview_y, delta_px, row_height)
    }

    /// Computes screen pixel bounds for a UTF-16 range (used to position the OS IME candidate popup).
    pub fn bounds_for_utf16_range(
        &self,
        workspace: &Workspace,
        range_utf16: std::ops::Range<usize>,
    ) -> Option<Bounds<Pixels>> {
        let (line, start_column) = workspace.ime_line_column(range_utf16.start);
        let (end_line, end_column) = workspace.ime_line_column(range_utf16.end);

        let input_line = match workspace.active_focus() {
            Focus::Overlay(Overlay::EditPreview) => None,
            Focus::Overlay(_) => Some(&self.picker_query),
            Focus::CommandLine => Some(&self.command_line),
            Focus::ConfirmSubstitute | Focus::Pane(_) => None,
        };
        if let Some(input_line) = input_line {
            let input = input_line.as_ref()?;
            let x = |column: usize| {
                input.text_origin.x + input.shaped.x_for_index(input.prompt_len + column)
            };
            return Some(input_candidate_bounds(
                input.bounds,
                x(start_column),
                x(end_column),
                input.line_height,
            ));
        }

        let area = self.pane(workspace.active_pane())?;
        let body = area.body;
        let offscreen;
        let (origin, display) = match area.lines.iter().find(|l| l.line_index == line) {
            Some(rendered) => (rendered.text_origin, &rendered.display),
            // ホイールで表示範囲の外へ出た行は、近い側の端に出す。
            None => {
                offscreen = workspace.visible_lines(line..line + 1).pop()?.display;
                let view = workspace.view();
                let y = if line < view.scroll_top_line() {
                    body.top()
                } else {
                    body.bottom()
                };
                let x = self.text_origin_x(body.left(), view.scroll_left_column().0);
                (point(x, y), &offscreen)
            }
        };
        let start = display.to_display(start_column);
        let end = if end_line == line {
            display.to_display(end_column).max(start)
        } else {
            display.text().len()
        };
        let x = |index: usize| origin.x + self.column_x(display.column_of(index));
        // 本文の外にある位置でも、候補ウィンドウはアクティブペインの本文内に出す。本文が1行や
        // 最小の幅より小さい場合は、本文の大きさまで縮める。
        let width = MIN_CANDIDATE_WIDTH.min(body.size.width);
        let height = self.line_height().min(body.size.height);
        let left = x(start).min(body.right() - width).max(body.left());
        let right = x(end).min(body.right()).max(left + width);
        let top = origin.y.min(body.bottom() - height).max(body.top());
        Some(Bounds::from_corners(
            point(left, top),
            point(right, top + height),
        ))
    }
}

/// `pending` に `delta_px` を加え、`step_px` 単位で進む数を返して残りを保つ。
fn consume_steps(pending: &mut f32, delta_px: f32, step_px: f32) -> isize {
    *pending += delta_px;
    let steps = (*pending / step_px).trunc();
    *pending -= steps * step_px;
    steps as isize
}

/// 幅が `width` の入力欄で、文字列を左へ送る量。`cursor` と `preedit_end` は、文字列の先頭から
/// カーソルと変換中の文字列の末尾までの距離。変換中の文字列が欄より長い場合は、カーソルを欄の
/// 中に残す。
pub fn input_scroll(width: Pixels, cursor: Pixels, preedit_end: Pixels) -> Pixels {
    let needed = (cursor + INPUT_CURSOR_WIDTH).max(preedit_end) - width;
    needed.max(px(0.0)).min(cursor)
}

/// 入力欄 `field` の外へ出る位置の候補ウィンドウは、欄の端に寄せる。
fn input_candidate_bounds(
    field: Bounds<Pixels>,
    x1: Pixels,
    x2: Pixels,
    height: Pixels,
) -> Bounds<Pixels> {
    let width = MIN_CANDIDATE_WIDTH.min(field.size.width);
    let left = x1.min(field.right() - width).max(field.left());
    let right = x2.min(field.right()).max(left + width);
    Bounds::from_corners(point(left, field.top()), point(right, field.top() + height))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gledit_core::KeyEvent;
    use gpui::size;

    const PANE: Option<PaneId> = Some(PaneId(1));

    /// アクティブペインの本文だけを `body` に置き、1行目から `lines` を描画した状態にする。
    fn show(layout: &mut EditorLayout, body: Bounds<Pixels>, lines: Vec<RenderedLine>) {
        layout.set_panes(vec![PaneArea {
            pane: PaneId(1),
            bounds: body,
            viewport: body,
            body,
            lines,
        }]);
    }

    #[test]
    fn a_long_input_scrolls_to_keep_the_cursor_and_the_composition_visible() {
        let width = px(100.0);
        // 収まる場合は送らない。
        assert_eq!(input_scroll(width, px(40.0), px(60.0)), px(0.0));
        // 末尾のカーソルが欄の右端に収まる分だけ送る。
        assert_eq!(input_scroll(width, px(250.0), px(250.0)), px(152.0));
        // 変換中の文字列は、末尾まで欄に収める。
        assert_eq!(input_scroll(width, px(250.0), px(280.0)), px(180.0));
        // 変換中の文字列が欄より長ければ、カーソルを欄の左端に置く。
        assert_eq!(input_scroll(width, px(250.0), px(500.0)), px(250.0));
    }

    #[test]
    fn ime_candidates_for_an_input_stay_inside_its_field() {
        let field = Bounds::new(point(px(10.0), px(50.0)), size(px(100.0), px(20.0)));
        for (x1, x2) in [(-80.0, -40.0), (40.0, 60.0), (90.0, 400.0), (500.0, 600.0)] {
            let candidate = input_candidate_bounds(field, px(x1), px(x2), px(20.0));
            assert!(
                candidate.left() >= field.left()
                    && candidate.right() <= field.right()
                    && candidate.size.width > px(0.0),
                "{x1}..{x2}: {candidate:?}"
            );
        }
    }

    #[test]
    fn small_scroll_deltas_accumulate_into_lines() {
        let mut layout = EditorLayout::default();
        assert_eq!(layout.consume_scroll_px(PANE, 10.0), 0);
        assert_eq!(layout.consume_scroll_px(PANE, 10.0), 0);
        assert_eq!(layout.consume_scroll_px(PANE, 10.0), 1);
        // 8px remain; reversing direction has to cancel them first.
        assert_eq!(layout.consume_scroll_px(PANE, -20.0), 0);
        assert_eq!(layout.consume_scroll_px(PANE, -10.0), -1);
        assert_eq!(
            layout.consume_scroll_px(PANE, layout.line_height_px * 3.0),
            3
        );
    }

    #[test]
    fn small_horizontal_deltas_accumulate_into_columns_apart_from_lines() {
        let mut layout = EditorLayout {
            cell_width: 10.0,
            ..EditorLayout::default()
        };
        assert_eq!(layout.consume_scroll_x_px(PANE, 6.0), 0);
        assert_eq!(layout.consume_scroll_px(PANE, 6.0), 0);
        assert_eq!(layout.consume_scroll_x_px(PANE, 6.0), 1);
        assert_eq!(layout.consume_scroll_x_px(PANE, -12.0), -1);
        assert_eq!(layout.consume_scroll_x_px(PANE, 35.0), 3);
    }

    #[test]
    fn each_pane_accumulates_its_own_scroll_deltas() {
        let mut layout = EditorLayout::default();
        let other = Some(PaneId(2));
        assert_eq!(layout.consume_scroll_px(PANE, 20.0), 0);
        assert_eq!(layout.consume_scroll_px(other, 20.0), 0);
        assert_eq!(layout.consume_scroll_px(None, 20.0), 0);
        assert_eq!(layout.consume_scroll_px(PANE, 2.0), 1);
    }

    #[test]
    fn the_gutter_keeps_four_digits_and_widens_for_longer_line_numbers() {
        assert_eq!(gutter_width(1, 10.0), gutter_width(9999, 10.0));
        assert_eq!(gutter_width(10_000, 10.0), gutter_width(9999, 10.0) + 10.0);
        assert_eq!(
            gutter_width(1_000_000, 10.0),
            gutter_width(9999, 10.0) + 30.0
        );
    }

    #[test]
    fn a_wider_gutter_leaves_fewer_columns_for_the_body() {
        let layout = EditorLayout {
            cell_width: 10.0,
            ..EditorLayout::default()
        };
        let viewport = Bounds::new(point(px(0.), px(0.)), size(px(500.), px(100.)));
        let narrow = layout.capacity(viewport, 10_000).columns;
        assert_eq!(narrow + 1, layout.capacity(viewport, 10).columns);
    }

    #[test]
    fn a_partly_visible_line_is_counted_only_when_the_height_has_a_remainder() {
        let drawn = |line_height_px: f32, height: f32| {
            let layout = EditorLayout {
                line_height_px,
                ..EditorLayout::default()
            };
            let viewport = Bounds::new(point(px(0.), px(0.)), size(px(500.), px(height)));
            let capacity = layout.capacity(viewport, 1);
            (capacity.lines, capacity.drawn_lines)
        };

        assert_eq!(drawn(22.0, 440.0), (20, 20));
        assert_eq!(drawn(22.0, 441.0), (20, 21));
        assert_eq!(drawn(22.0, 439.0), (19, 20));
        // 割り切れる高さでも、`f32` の除算の結果が整数をわずかに超える。
        assert_eq!(drawn(8.4, 126.0), (15, 15));
        assert_eq!(drawn(22.0, 10.0), (1, 1));
    }

    #[test]
    fn the_ime_candidate_window_stays_inside_the_body_when_scrolled() {
        let viewport = Bounds::new(point(px(100.), px(0.)), size(px(300.), px(100.)));
        let mut workspace = Workspace::from_text(&"a".repeat(100));
        workspace.handle_key(KeyEvent::char('A'));
        let mut layout = EditorLayout {
            cell_width: 10.0,
            ..EditorLayout::default()
        };
        let body = layout.body_bounds(viewport, 1);
        let candidate_x = |layout: &mut EditorLayout, scroll_left: usize, offset: usize| {
            let line = RenderedLine {
                line_index: 0,
                text_origin: point(layout.text_origin_x(body.left(), scroll_left), px(0.)),
                display: DisplayLine::expand(&"a".repeat(100), 4),
            };
            show(layout, body, vec![line]);
            let bounds = layout
                .bounds_for_utf16_range(&workspace, offset..offset)
                .unwrap();
            (bounds.left(), bounds.right())
        };

        let (left, _) = candidate_x(&mut layout, 40, 50);
        assert_eq!(left, body.left() + px(TEXT_PADDING_LEFT_PX + 100.0));

        let (left, right) = candidate_x(&mut layout, 40, 0);
        assert_eq!((left, right), (body.left(), body.left() + px(2.0)));

        let (left, right) = candidate_x(&mut layout, 0, 100);
        assert_eq!((left, right), (body.right() - px(2.0), body.right()));
    }

    #[test]
    fn the_ime_candidate_window_is_offset_to_the_body_of_the_active_pane() {
        // 右下のペインの本文。
        let body = Bounds::new(point(px(500.), px(300.)), size(px(300.), px(100.)));
        let text = (0..50).map(|n| format!("line {n}\n")).collect::<String>();
        let mut workspace = Workspace::from_text(&text);
        for key in "30Gi".chars() {
            workspace.handle_key(KeyEvent::char(key));
        }
        let mut layout = EditorLayout {
            cell_width: 10.0,
            ..EditorLayout::default()
        };
        let row = |layout: &EditorLayout, line: usize| RenderedLine {
            line_index: line,
            text_origin: point(
                layout.text_origin_x(body.left(), 0),
                body.top() + layout.line_height() * (line - 28),
            ),
            display: DisplayLine::expand(&format!("line {line}"), 4),
        };
        let origin = |layout: &EditorLayout| {
            layout
                .bounds_for_utf16_range(&workspace, {
                    let at = workspace.ime_selected_range().0.start;
                    at..at
                })
                .unwrap()
                .origin
        };
        let x = body.left() + px(TEXT_PADDING_LEFT_PX);

        let lines = vec![row(&layout, 28), row(&layout, 29)];
        show(&mut layout, body, lines);
        assert_eq!(origin(&layout), point(x, body.top() + layout.line_height()));

        // 下端で一部だけ見える行は、本文の中に収める。
        let mut partial = row(&layout, 29);
        partial.text_origin.y = body.bottom() - px(5.0);
        show(&mut layout, body, vec![partial]);
        assert_eq!(
            origin(&layout),
            point(x, body.bottom() - layout.line_height())
        );

        // カーソルの行が表示範囲の外にある場合は、近い側の端に出す。
        show(&mut layout, body, Vec::new());
        assert_eq!(
            origin(&layout),
            point(x, body.bottom() - layout.line_height())
        );
        workspace.scroll_by_lines(40);
        assert_eq!(
            layout
                .bounds_for_utf16_range(&workspace, {
                    let at = workspace.ime_selected_range().0.start;
                    at..at
                })
                .unwrap()
                .origin,
            point(x, body.top())
        );
    }

    #[test]
    fn the_ime_candidate_window_fits_in_a_body_smaller_than_a_line() {
        let mut workspace = Workspace::from_text("abc");
        workspace.handle_key(KeyEvent::char('A'));
        let mut layout = EditorLayout {
            cell_width: 10.0,
            ..EditorLayout::default()
        };
        let at = workspace.ime_selected_range().0.start;
        // 1行の高さにも、候補ウィンドウの最小の幅にも満たない本文と、大きさのない本文。
        for (width, height) in [(1.0, 10.0), (0.0, 0.0)] {
            let body = Bounds::new(point(px(100.), px(200.)), size(px(width), px(height)));
            let line = RenderedLine {
                line_index: 0,
                text_origin: point(layout.text_origin_x(body.left(), 0), body.top()),
                display: DisplayLine::expand("abc", 4),
            };
            for lines in [vec![line], Vec::new()] {
                show(&mut layout, body, lines);
                let bounds = layout.bounds_for_utf16_range(&workspace, at..at);
                assert_eq!(bounds, Some(body));
            }
        }
    }

    #[test]
    fn picker_scroll_keeps_the_selection_visible_without_leaving_rows_empty() {
        let mut layout = EditorLayout::default();
        layout.scroll_picker_to(19, 12, 20);
        assert_eq!(layout.picker_scroll_top, 8);
        // 表示範囲内で選択を移しても、スクロールしない。
        layout.scroll_picker_to(10, 12, 20);
        assert_eq!(layout.picker_scroll_top, 8);
        layout.scroll_picker_to(3, 12, 20);
        assert_eq!(layout.picker_scroll_top, 3);

        // 前のピッカーの位置が残っていても、収まる候補は先頭から表示する。
        layout.scroll_picker_to(19, 12, 20);
        layout.scroll_picker_to(1, 12, 2);
        assert_eq!(layout.picker_scroll_top, 0);
    }
}
