//! 左サイドバーのファイルツリーの描画（ADR-0026）。

use gledit_core::{
    DisplayLine, FILE_TREE_INDENT, FILE_TREE_MARKER_COLUMNS, FILE_TREE_PADDING, FileTreeGitStatus,
    FileTreeRow, FileTreeRowKind, FileTreeView, ThemeColor, fit_path,
};
use gpui::{
    App, Bounds, ContentMask, Element, ElementId, Entity, GlobalElementId, Hsla, LayoutId,
    PaintQuad, Pixels, Point, ShapedLine, Style, Window, fill, point, px, size,
};

use crate::GleditAppView;
use crate::canvas::{LinePainter, paint_text};
use crate::git_view::{header_height, printable};
use crate::layout::EditorLayout;
use crate::theme::Theme;

const DIVIDER_WIDTH_PX: f32 = 1.0;

pub struct FileTreeElement {
    pub view: Entity<GleditAppView>,
    pub width: f32,
}

/// 1フレーム分の描画内容。
#[derive(Default)]
pub struct TreePrepaint {
    quads: Vec<PaintQuad>,
    header: Vec<(Point<Pixels>, ShapedLine)>,
    /// 一覧の領域。横スクロールした名前がサイドバーの外に出ないように切り抜く。
    list_area: Bounds<Pixels>,
    rows: Vec<(Point<Pixels>, ShapedLine)>,
}

impl Element for FileTreeElement {
    type RequestLayoutState = ();
    type PrepaintState = TreePrepaint;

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
        let layout = &self.view.read(cx).layout;
        let list_height = (f32::from(bounds.size.height) - header_height(layout)).max(0.0);
        let capacity = layout.visible_line_capacity(px(list_height));
        self.view.update(cx, |view, _| {
            view.workspace
                .set_file_tree_viewport(capacity, view.layout.cell_width);
        });

        let view = self.view.read(cx);
        let Some(tree) = view.workspace.file_tree() else {
            return TreePrepaint::default();
        };
        let mut painter = Painter {
            layout: &view.layout,
            theme: &view.theme,
            window,
            prepaint: TreePrepaint::default(),
        };
        painter.paint_tree(bounds, &tree, capacity);
        painter.prepaint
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
        let line_height = self.view.read(cx).layout.line_height();
        for quad in prepaint.quads.drain(..) {
            window.paint_quad(quad);
        }
        for (origin, glyphs) in &prepaint.header {
            paint_text(glyphs, *origin, line_height, window, cx);
        }
        let mask = ContentMask {
            bounds: prepaint.list_area,
        };
        window.with_content_mask(Some(mask), |window| {
            for (origin, glyphs) in &prepaint.rows {
                paint_text(glyphs, *origin, line_height, window, cx);
            }
        });
        self.view.update(cx, |view, _| {
            view.layout.file_tree_bounds = Some(bounds);
        });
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
    window: &'a mut Window,
    prepaint: TreePrepaint,
}

impl Painter<'_> {
    fn paint_tree(&mut self, bounds: Bounds<Pixels>, tree: &FileTreeView, capacity: usize) {
        let line_height = self.layout.line_height();
        let header = px(header_height(self.layout));
        let right = bounds.right() - px(DIVIDER_WIDTH_PX);
        self.fill(bounds, ThemeColor::PanelBackground);
        self.fill(
            Bounds::new(
                point(right, bounds.top()),
                size(px(DIVIDER_WIDTH_PX), bounds.size.height),
            ),
            ThemeColor::PanelBorder,
        );

        let width = (right - bounds.left()).max(px(0.));
        self.fill(
            Bounds::new(bounds.origin, size(width, header)),
            if tree.focused {
                ThemeColor::SelectedRow
            } else {
                ThemeColor::StatusBackground
            },
        );
        let title_left = bounds.left() + px(FILE_TREE_PADDING);
        let title_right = right - px(FILE_TREE_PADDING);
        let columns = self.columns_in(title_right - title_left);
        let color = self.text_color(if tree.focused {
            ThemeColor::Text
        } else {
            ThemeColor::GutterForeground
        });
        let title_origin = point(title_left, bounds.top() + (header - line_height) / 2.0);
        let title = self.shape(
            &fit_path(&tree.header, columns),
            title_origin,
            title_right,
            color,
        );
        self.prepaint.header = title;

        let list_top = (bounds.top() + header).min(bounds.bottom());
        self.prepaint.list_area = Bounds::from_corners(
            point(bounds.left(), list_top),
            point(right, bounds.bottom()),
        );
        if tree.rows.is_empty() && tree.loading {
            let color = self.text_color(ThemeColor::GutterForeground);
            let origin = point(title_left, list_top);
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
            if tree.selected == Some(index) {
                let height = line_height.min(bounds.bottom() - y);
                self.fill(
                    Bounds::new(point(bounds.left(), y), size(width, height)),
                    if tree.focused {
                        ThemeColor::SelectedRow
                    } else {
                        ThemeColor::InactiveSelectedRow
                    },
                );
            }
            let x = bounds.left() + px(FILE_TREE_PADDING + row.depth as f32 * FILE_TREE_INDENT)
                - px(tree.scroll_left);
            self.row(row, point(x, y), right);
        }
    }

    fn row(&mut self, row: &FileTreeRow, origin: Point<Pixels>, right: Pixels) {
        let marker = match row.kind {
            FileTreeRowKind::Directory { expanded: true } => "▾",
            FileTreeRowKind::Directory { expanded: false } => "▸",
            FileTreeRowKind::File => "",
        };
        let muted = self.text_color(ThemeColor::GutterForeground);
        let glyphs = self.shape(marker, origin, right, muted);
        self.prepaint.rows.extend(glyphs);
        let name_origin = point(
            origin.x + self.layout.column_x(FILE_TREE_MARKER_COLUMNS),
            origin.y,
        );
        let color = self.text_color(row.git.map_or(ThemeColor::Text, git_color));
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

    /// `width` に収まる表示列数。
    fn columns_in(&self, width: Pixels) -> usize {
        (f32::from(width).max(0.0) / self.layout.cell_width).floor() as usize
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
        let display = DisplayLine::expand(&printable(text), 4);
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
                .filter_map(|effect| crate::run_effect(effect, &CommandEnv::inherit()))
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
