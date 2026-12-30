use gledit_core::{Document, DocumentId, EditorView, VimState};
use gpui::{
    App, Bounds, Context, Window, WindowBounds, WindowOptions, div, prelude::*, px, rgb, size,
};
use gpui_platform::application;

struct GleditAppView {
    _document: Document,
    _view: EditorView,
    _vim: VimState,
}

impl GleditAppView {
    fn new() -> Self {
        let document = Document::new(DocumentId(1));
        let view = EditorView::new(document.id());
        Self {
            _document: document,
            _view: view,
            _vim: VimState::new(),
        }
    }
}

impl Render for GleditAppView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .size_full()
            .items_center()
            .justify_center()
            .bg(rgb(0x1e1e2e))
            .text_xl()
            .text_color(rgb(0xcdd6f4))
            .child("Gledit")
    }
}

fn main() {
    application().run(|cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(800.0), px(600.0)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            |_, cx| cx.new(|_| GleditAppView::new()),
        )
        .detach_and_log_err(cx);
        cx.activate(true);
    });
}
