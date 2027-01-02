//! 左サイドバーのファイルツリーの描画（ADR-0026、ADR-0042）と、開閉のモーション（ADR-0040）。

use std::rc::Rc;
use std::time::Instant;

use gledit_core::{
    DisplayLine, FILE_TREE_ICON_GAP, FILE_TREE_ICON_SIZE, FILE_TREE_INDENT,
    FILE_TREE_MARKER_COLUMNS, FILE_TREE_PADDING, FILE_TREE_TAB_WIDTH, FileTreeGitStatus,
    FileTreeRow, FileTreeRowKind, FileTreeView, ThemeColor, ThemeConfig, fit_path,
};
use gpui::{
    App, Bounds, ContentMask, Element, ElementId, Entity, GlobalElementId, Hsla, LayoutId,
    PaintQuad, Pixels, Point, ShapedLine, Size, Style, Window, fill, point, px, size,
};

use crate::GleditAppView;
use crate::canvas::{LinePainter, paint_text};
use crate::contrast::{ROW_SURFACES, Surface, status_text};
use crate::git_view::{accent_color, printable, shape_chrome};
use crate::icons::{IconPack, PlacedIcon};
use crate::layout::EditorLayout;
use crate::motion::Reveal;
use crate::pane_layout::{header_height, titlebar_inset};
use crate::scroll_thumb::{ScrollThumb, ShownLines, Thumb};
use crate::theme::{Theme, tokens};

/// サイドバーの、フレームをまたいで持つ描画の状態。
#[derive(Default)]
pub struct Sidebar {
    reveal: Reveal,
    /// 直近に描画した、開いている間の幅と内容。閉じるモーションの間は、これを描く。
    last: Option<(f32, Rc<TreePrepaint>)>,
    /// 直近のフレームの、ウィンドウの大きさ。
    window_size: Option<Size<Pixels>>,
    /// このフレームの本文の幅の変化が、開閉のモーションだけによる。
    moves_editor: bool,
    /// 一覧のスクロール位置のサム。内容は、一覧の起点の名前で区別する。
    thumb: ScrollThumb<String>,
}

impl Sidebar {
    /// このフレームでサイドバーを表示する幅。表示しない場合は `None`。`open_width` は開いて
    /// いる場合の幅で、閉じていれば `None`。`instant` なら、モーションなしで開閉する。
    /// `window_size` はウィンドウの大きさ。
    pub fn advance(
        &mut self,
        open_width: Option<f32>,
        now: Instant,
        instant: bool,
        window_size: Size<Pixels>,
    ) -> Option<f32> {
        let was_moving = self.reveal.is_moving();
        let amount = self.reveal.advance(open_width.is_some(), now, instant);
        let resized = self
            .window_size
            .replace(window_size)
            .is_some_and(|last| last != window_size);
        // 動き終えるフレームも、前のフレームから幅が変わる。
        self.moves_editor = !resized && (was_moving || self.reveal.is_moving());
        if let Some(width) = open_width {
            return Some(scaled(width, amount));
        }
        // 開き直した位置を、閉じる前の位置からのスクロールとして扱わない。
        self.thumb = ScrollThumb::default();
        if amount <= 0.0 {
            self.last = None;
        }
        self.last.as_ref().map(|(width, _)| scaled(*width, amount))
    }

    /// 次のフレームも幅が変わる。
    pub fn is_moving(&self) -> bool {
        self.reveal.is_moving()
    }

    /// このフレームで本文の大きさが変わる原因は、開閉のモーションだけである。
    pub fn moves_editor(&self) -> bool {
        self.moves_editor
    }
}

/// `width` のうち、開いている度合い `amount` の分。本文の文字がにじまないように、途中は整数の
/// ピクセルにする。
fn scaled(width: f32, amount: f32) -> f32 {
    if amount >= 1.0 {
        width
    } else {
        (width * amount).round()
    }
}

pub struct FileTreeElement {
    pub view: Entity<GleditAppView>,
    /// このフレームで表示する幅。開閉のモーション中は、内容の幅より狭い。
    pub width: f32,
}

/// 1フレーム分の描画内容。
#[derive(Default)]
pub struct TreePrepaint {
    /// 背景、見出し帯、選択行。
    quads: Vec<PaintQuad>,
    /// 見出しの文字。位置は帯の上端を指す。
    header: Vec<(Point<Pixels>, ShapedLine)>,
    header_height: Pixels,
    /// 一覧の領域。横スクロールした名前がサイドバーの外に出ないように切り抜く。
    list_area: Bounds<Pixels>,
    guides: Vec<PaintQuad>,
    icons: Vec<PlacedIcon>,
    rows: Vec<(Point<Pixels>, ShapedLine)>,
}

impl Element for FileTreeElement {
    type RequestLayoutState = ();
    /// 一覧の描画内容と、その上に重ねるサム。
    type PrepaintState = Option<(Rc<TreePrepaint>, Option<Thumb>)>;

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
        style.size.width = px(self.width).into();
        style.size.height = gpui::relative(1.0).into();
        style.flex_shrink = 0.0;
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
        let view = self.view.read(cx);
        let Some(width) = view.workspace.file_tree().map(|tree| tree.width) else {
            // 閉じるモーションの間は、開いていたときの内容を描く。
            return view
                .sidebar
                .last
                .as_ref()
                .map(|(_, content)| (content.clone(), None));
        };
        let header_height = header_height(bounds.top());
        let list_height = f32::from(bounds.size.height - header_height).max(0.0);
        let capacity = view.layout.visible_line_capacity(px(list_height));
        self.view.update(cx, |view, _| {
            view.workspace
                .set_file_tree_viewport(capacity, view.layout.cell_width);
        });

        let view = self.view.read(cx);
        let tree = view.workspace.file_tree()?;
        let mut painter = Painter {
            layout: &view.layout,
            theme: &view.theme,
            config: &view.workspace.config().theme,
            window,
            prepaint: TreePrepaint {
                header_height,
                ..TreePrepaint::default()
            },
        };
        // 開閉の途中でも内容は開き切った幅で配置し、表示する幅で切り抜く。
        let full = Bounds::new(bounds.origin, size(px(width), bounds.size.height));
        painter.paint_tree(full, &tree, capacity);
        let content = Rc::new(painter.prepaint);
        let lines = ShownLines {
            top: tree.scroll_top,
            visible: capacity,
            total: tree.rows.len(),
        };
        let header = tree.header;
        let color = view.theme.color(ThemeColor::ScrollbarThumb);
        let thumb = self.view.update(cx, |view, cx| {
            view.sidebar.last = Some((width, content.clone()));
            view.sidebar
                .thumb
                .frame(header, lines, content.list_area, color, cx)
        });
        Some((content, thumb))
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
        let Some((content, thumb)) = prepaint.take() else {
            return;
        };
        let view = self.view.read(cx);
        let line_height = view.layout.line_height();
        let divider_color = view.theme.color(ThemeColor::PanelBorder);
        let open = view.workspace.file_tree().is_some();
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            for quad in &content.quads {
                window.paint_quad(quad.clone());
            }
            for (origin, glyphs) in &content.header {
                paint_text(glyphs, *origin, content.header_height, window, cx);
            }
            let mask = ContentMask {
                bounds: content.list_area,
            };
            window.with_content_mask(Some(mask), |window| {
                for quad in &content.guides {
                    window.paint_quad(quad.clone());
                }
                for icon in &content.icons {
                    icon.paint(window, cx);
                }
                for (origin, glyphs) in &content.rows {
                    paint_text(glyphs, *origin, line_height, window, cx);
                }
                if let Some(thumb) = thumb {
                    thumb.paint(window);
                }
            });
            // 区切り線は、内容の幅ではなく、表示している右端に引く。
            let hairline = px(tokens::HAIRLINE_PX);
            window.paint_quad(fill(
                Bounds::new(
                    point(bounds.right() - hairline, bounds.top()),
                    size(hairline, bounds.size.height),
                ),
                divider_color,
            ));
        });
        if open {
            self.view.update(cx, |view, _| {
                view.layout.file_tree_bounds = Some(bounds);
            });
        }
    }
}

/// `fits` を満たすまで `path` の左側を省略して、`prefix` と `suffix` で挟む。狭い幅でも、ファイル名の
/// 末尾と `suffix` が見えるようにする。
pub(crate) fn fit_framed(
    prefix: &str,
    path: &str,
    suffix: &str,
    fits: impl Fn(&str) -> bool,
) -> String {
    let framed = |columns| format!("{prefix}{}{suffix}", fit_path(path, columns));
    // 表示列数はバイト数を超えないため、`path.len()` 列あれば省略しない。
    let whole = framed(path.len());
    if fits(&whole) {
        return whole;
    }
    let (mut fitting, mut overflowing) = (0, path.len());
    while overflowing - fitting > 1 {
        let middle = fitting.midpoint(overflowing);
        if fits(&framed(middle)) {
            fitting = middle;
        } else {
            overflowing = middle;
        }
    }
    framed(fitting)
}

/// 変更のある行の、名前と末尾の印の色（ADR-0033）。
fn git_color(status: FileTreeGitStatus) -> ThemeColor {
    match status {
        FileTreeGitStatus::Conflict => ThemeColor::DiagnosticError,
        FileTreeGitStatus::Deleted => ThemeColor::DiffDeleted,
        FileTreeGitStatus::Modified => ThemeColor::DiffModified,
        FileTreeGitStatus::Added | FileTreeGitStatus::Untracked => ThemeColor::DiffAdded,
    }
}

struct Painter<'a> {
    layout: &'a EditorLayout,
    theme: &'a Theme,
    config: &'a ThemeConfig,
    window: &'a mut Window,
    prepaint: TreePrepaint,
}

impl Painter<'_> {
    fn paint_tree(&mut self, bounds: Bounds<Pixels>, tree: &FileTreeView, capacity: usize) {
        let line_height = self.layout.line_height();
        let header = self.prepaint.header_height;
        let right = bounds.right() - px(tokens::HAIRLINE_PX);
        let width = (right - bounds.left()).max(px(0.));
        self.fill(bounds, ThemeColor::PanelBackground);
        self.header(bounds.origin, width, tree);

        let list_top = (bounds.top() + header).min(bounds.bottom());
        self.prepaint.list_area = Bounds::from_corners(
            point(bounds.left(), list_top),
            point(right, bounds.bottom()),
        );
        let text_left = bounds.left() + px(FILE_TREE_PADDING);
        if tree.rows.is_empty() && tree.loading {
            let color = self.text_color(ThemeColor::GutterForeground);
            let origin = point(text_left, list_top);
            let glyphs = self.shape("Loading…", origin, right, color);
            self.prepaint.rows.extend(glyphs);
        }
        // 下端で一部だけ見える行も描画する。
        let visible = tree
            .rows
            .iter()
            .enumerate()
            .skip(tree.scroll_top)
            .take(capacity + 1);
        for (line, (index, row)) in visible.enumerate() {
            let y = list_top + line_height * line;
            if y >= bounds.bottom() {
                break;
            }
            let selected = tree.selected == Some(index);
            if selected {
                let height = line_height.min(bounds.bottom() - y);
                let background = if tree.focused {
                    ThemeColor::SelectedRow
                } else {
                    ThemeColor::InactiveSelectedRow
                };
                let accent = accent_color(tree.focused, self.window);
                let origin = point(bounds.left(), y);
                self.fill(Bounds::new(origin, size(width, height)), background);
                let bar = size(px(tokens::ACCENT_WIDTH_PX), height);
                self.fill(Bounds::new(origin, bar), accent);
            }
            let origin = point(text_left - px(tree.scroll_left), y);
            self.indent_guides(row.depth, origin);
            let indent = px(row.depth as f32 * FILE_TREE_INDENT);
            let surface = match (selected, tree.focused) {
                (false, _) => &ROW_SURFACES[..1],
                (true, true) => &ROW_SURFACES[1..2],
                (true, false) => &ROW_SURFACES[2..],
            };
            self.row(row, point(origin.x + indent, y), right, surface);
        }
    }

    /// 見出し帯。一覧の起点の名前と、下端の線を置く。フォーカスの有無は、上端の線の色で示す。
    /// ウィンドウの上端では統合タイトルバー帯を兼ねるため、名前は信号ボタンの右に置く。
    fn header(&mut self, origin: Point<Pixels>, width: Pixels, tree: &FileTreeView) {
        let height = self.prepaint.header_height;
        let hairline = px(tokens::HAIRLINE_PX);
        self.fill(
            Bounds::new(origin, size(width, height)),
            ThemeColor::TabInactiveBackground,
        );
        self.fill(
            Bounds::new(
                point(origin.x, origin.y + height - hairline),
                size(width, hairline),
            ),
            ThemeColor::PanelBorder,
        );
        self.fill(
            Bounds::new(origin, size(width, px(tokens::ACCENT_WIDTH_PX))),
            accent_color(tree.focused, self.window),
        );
        let color = self.text_color(ThemeColor::Text);
        let inset = titlebar_inset(origin.y, origin.x, self.window.is_fullscreen());
        let available = (width - inset - px(FILE_TREE_PADDING * 2.0)).max(px(0.0));
        let window = &*self.window;
        let title = fit_framed("", &printable(&tree.header), "", |text| {
            shape_chrome(window, text, color).width <= available
        });
        let glyphs = shape_chrome(window, &title, color);
        let left = origin.x + inset + px(FILE_TREE_PADDING);
        self.prepaint.header.push((point(left, origin.y), glyphs));
    }

    /// `depth` 段目の行の、祖先の階層を示す縦線。祖先の展開の記号の下にそろえる。
    fn indent_guides(&mut self, depth: usize, origin: Point<Pixels>) {
        let line_height = self.layout.line_height();
        for level in 0..depth {
            let x = origin.x
                + px(level as f32 * FILE_TREE_INDENT)
                + px((self.layout.cell_width / 2.0).floor());
            let line = Bounds::new(
                point(x.floor(), origin.y),
                size(px(tokens::HAIRLINE_PX), line_height),
            );
            self.prepaint
                .guides
                .push(fill(line, self.theme.color(ThemeColor::IndentGuide)));
        }
    }

    /// `surface` は、この行の背景。
    fn row(
        &mut self,
        row: &FileTreeRow,
        origin: Point<Pixels>,
        right: Pixels,
        surface: &[Surface],
    ) {
        let marker = match row.kind {
            FileTreeRowKind::Directory { expanded: true } => "▾",
            FileTreeRowKind::Directory { expanded: false } => "▸",
            FileTreeRowKind::File => "",
        };
        let muted = self.text_color(ThemeColor::GutterForeground);
        let glyphs = self.shape(marker, origin, right, muted);
        self.prepaint.rows.extend(glyphs);

        let icon_origin = point(
            origin.x + self.layout.column_x(FILE_TREE_MARKER_COLUMNS),
            origin.y,
        );
        let icon = IconPack::default().icon(&row.name, row.kind);
        let line_height = self.layout.line_height();
        self.prepaint
            .icons
            .push(PlacedIcon::new(icon, icon_origin, line_height, self.theme));

        let name_origin = point(
            icon_origin.x + px(FILE_TREE_ICON_SIZE + FILE_TREE_ICON_GAP),
            origin.y,
        );
        let color = match row.git {
            Some(status) => self.readable_color(git_color(status), ROW_SURFACES),
            // 選択行に合わせて濃くすると通常の行と見分けにくくなるため、行の背景ごとに調整する。
            None if row.ignored => self.readable_color(ThemeColor::IgnoredFile, surface),
            None => self.text_color(ThemeColor::Text),
        };
        let glyphs = self.shape(&row.label(), name_origin, right, color);
        self.prepaint.rows.extend(glyphs);
    }

    fn fill(&mut self, bounds: Bounds<Pixels>, color: ThemeColor) {
        self.prepaint
            .quads
            .push(fill(bounds, self.theme.color(color)));
    }

    fn text_color(&self, color: ThemeColor) -> Hsla {
        Hsla::from(self.theme.color(color))
    }

    /// `surfaces` の上で読める明暗差にした `key` の色。
    fn readable_color(&self, key: ThemeColor, surfaces: &[Surface]) -> Hsla {
        let color = self.theme.color(key);
        Hsla::from(status_text(self.theme, self.config, key, color, surfaces))
    }

    /// `origin` から `right` までに一部でも見える分の文字を配置する。
    fn shape(
        &mut self,
        text: &str,
        origin: Point<Pixels>,
        right: Pixels,
        color: Hsla,
    ) -> Vec<(Point<Pixels>, ShapedLine)> {
        let width = f32::from(right - origin.x).max(0.0);
        let columns = (width / self.layout.cell_width).ceil() as usize;
        let display = DisplayLine::expand(&printable(text), FILE_TREE_TAB_WIDTH);
        let mut glyphs = Vec::new();
        LinePainter {
            layout: self.layout,
            theme: self.theme,
            body: Bounds::default(),
            columns: 0..columns,
        }
        .push_glyphs(&display, origin, |_| color, &mut glyphs, self.window);
        glyphs
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use gledit_core::{KeyEvent, VimOutcome, Workspace};

    use super::fit_framed;
    use crate::command_env::CommandEnv;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            static COUNTER: AtomicUsize = AtomicUsize::new(0);
            let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir()
                .join(format!("gledit-tree-test-{}-{unique}", std::process::id()));
            fs::create_dir_all(&path).unwrap();
            Self(path.canonicalize().unwrap())
        }

        fn write(&self, name: &str) {
            let path = self.0.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "").unwrap();
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn keys(ws: &mut Workspace, keys: &str) {
        for ch in keys.chars() {
            let key = match ch {
                '\n' => KeyEvent::enter(),
                '\x08' => KeyEvent::backspace(),
                ch => KeyEvent::char(ch),
            };
            if ws.handle_key(key) == VimOutcome::ExpectTextInput {
                ws.commit_text_input(&ch.to_string());
            }
        }
    }

    /// UIと同じ `run_effect` で、要求がなくなるまで実行して反映する。
    fn settle(ws: &mut Workspace) {
        loop {
            let effects = ws.take_effects();
            if effects.is_empty() {
                break;
            }
            for event in effects
                .into_iter()
                .filter_map(|effect| crate::effects::run_effect(effect, &CommandEnv::inherit()))
            {
                ws.handle_event(event);
            }
        }
    }

    fn names(ws: &Workspace) -> Vec<String> {
        let view = ws.file_tree().expect("the sidebar is shown");
        view.rows.iter().map(|row| row.name.clone()).collect()
    }

    #[test]
    fn a_narrow_width_keeps_the_file_name_and_the_answer_keys() {
        let path = "app/src/features/editor/panes/notes.md";
        let within = |columns: usize| move |text: &str| text.chars().count() <= columns;

        assert_eq!(
            fit_framed("Delete ", path, "? (y/N)", within(80)),
            "Delete app/src/features/editor/panes/notes.md? (y/N)"
        );
        assert_eq!(
            fit_framed("Delete ", path, "? (y/N)", within(28)),
            "Delete …anes/notes.md? (y/N)"
        );
        assert_eq!(fit_framed("", path, "", within(10)), "…/notes.md");
    }

    #[test]
    fn folders_appear_after_the_background_reads_finish() {
        let dir = TempDir::new();
        dir.write("a/b/c.txt");
        let mut ws = Workspace::new_in_directory(&dir.0);

        keys(&mut ws, " e");
        assert!(ws.file_tree().unwrap().loading);
        assert!(names(&ws).is_empty());

        settle(&mut ws);
        assert!(!ws.file_tree().unwrap().loading);
        assert_eq!(names(&ws), ["a"]);

        keys(&mut ws, "l");
        settle(&mut ws);
        assert_eq!(names(&ws), ["a/b", "c.txt"]);
    }

    #[test]
    fn files_are_created_renamed_and_deleted_in_the_background() {
        let dir = TempDir::new();
        dir.write("keep.txt");
        let mut ws = Workspace::new_in_directory(&dir.0);
        keys(&mut ws, " e");
        settle(&mut ws);

        keys(&mut ws, "anew.txt\n");
        settle(&mut ws);
        assert!(dir.0.join("new.txt").is_file());
        assert_eq!(names(&ws), ["keep.txt", "new.txt"]);

        keys(&mut ws, "R\x08\x08\x08md\n");
        settle(&mut ws);
        assert!(!dir.0.join("new.txt").exists());
        assert!(dir.0.join("new.md").is_file());
        assert_eq!(names(&ws), ["keep.txt", "new.md"]);

        keys(&mut ws, "dy");
        settle(&mut ws);
        assert!(!dir.0.join("new.md").exists());
        assert_eq!(names(&ws), ["keep.txt"]);
    }
}
