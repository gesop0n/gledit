use std::path::PathBuf;

use gledit_core::{Workspace, file_uri};
use gpui::{
    Action, AppContext as _, Keystroke, Modifiers, OwnedMenuItem, PathPromptOptions,
    TestAppContext, TestDispatcher, WindowHandle, px, size,
};

use super::harness::{E2eHarness, file_tree_project, temp_dir};
use crate::command_env::{CommandEnv, CommandEnvSource};
use crate::open_dialog::Chosen;
use crate::{GleditAppView, OpenFileDialog, OpenFolderDialog, app_menu, open_received_urls};

pub(super) const URL_SCENARIOS: &[(&str, fn())] = &[(
    "e2e_received_urls_open_in_order",
    e2e_received_urls_open_in_order,
)];

pub(super) const DIALOG_SCENARIOS: &[(&str, fn())] = &[
    (
        "e2e_menu_bar_and_open_dialogs",
        e2e_menu_bar_and_open_dialogs,
    ),
    (
        "e2e_opened_folder_replaces_the_file_tree",
        e2e_opened_folder_replaces_the_file_tree,
    ),
    (
        "e2e_open_file_dialog_leaves_directories_out",
        e2e_open_file_dialog_leaves_directories_out,
    ),
];

fn e2e_received_urls_open_in_order() {
    let temp = temp_dir("urls");
    let [first, second, later] = ["a.txt", "日本語 の b.txt", "c.txt"].map(|name| {
        std::fs::write(temp.join(name), name).expect("write file");
        file_uri(&temp.join(name))
    });
    let mut harness = E2eHarness::open(Workspace::new(), 760.0, 420.0);
    harness.press_key("i", Some("i"), Modifiers::none());
    harness.type_text("draft");
    harness.press_key("escape", None, Modifiers::none());

    // 受信を始める前に届いていた2件と、始めた後に届く1件を、届いた順に開く。
    let (sender, receiver) = async_channel::unbounded();
    sender.try_send(vec![first]).expect("queue the first url");
    sender.try_send(vec![second]).expect("queue the second url");
    let window = harness.window;
    harness.cx.update(|app| {
        app.spawn(async move |cx| open_received_urls(receiver, window, cx).await)
            .detach();
    });
    sender.try_send(vec![later]).expect("send a later url");
    harness.settle();

    let tabs = harness
        .cx
        .read_entity(&harness.view, |view, _| view.workspace.tab_summaries());
    let shown: Vec<_> = tabs
        .iter()
        .map(|tab| (tab.title.as_str(), tab.dirty, tab.active))
        .collect();
    assert_eq!(
        shown,
        [
            ("[No Name]", true, false),
            ("a.txt", false, false),
            ("日本語 の b.txt", false, false),
            ("c.txt", false, true),
        ]
    );
    assert_eq!(harness.text(), "c.txt");
    harness.capture("19_opened_urls");

    let _ = std::fs::remove_dir_all(&temp);
}

/// 選択ダイアログに応答するためのハーネス。応答を返せるのはGPUIの [`TestAppContext`] だけで、
/// 画面は撮影できない。
struct DialogHarness {
    cx: TestAppContext,
    window: WindowHandle<GleditAppView>,
}

impl DialogHarness {
    fn open(workspace: Workspace) -> Self {
        let text_system = gpui_platform::current_platform(true).text_system();
        let mut cx =
            TestAppContext::build_with_text_system(TestDispatcher::new(0), None, text_system);
        cx.update(app_menu::install);
        let command_env = CommandEnvSource::Ready(CommandEnv::inherit());
        let window = cx.open_window(size(px(760.0), px(420.0)), |window, cx| {
            GleditAppView::new(workspace, false, command_env, window, cx)
        });
        let mut harness = Self { cx, window };
        harness.settle();
        harness
    }

    fn settle(&mut self) {
        self.cx.run_until_parked();
        self.cx
            .update_window(self.window.into(), |_, window, app| {
                let _ = window.draw(app);
            })
            .expect("draw window");
    }

    fn press(&mut self, keystroke: &'static str) {
        let keystroke = Keystroke::parse(keystroke).expect("valid keystroke");
        self.cx.dispatch_keystroke(self.window.into(), keystroke);
        self.settle();
    }

    /// メニューの項目を選んだときと同じように、アクションを送る。
    fn choose_menu_item(&mut self, action: impl Action) {
        self.cx.dispatch_action(self.window.into(), action);
        self.settle();
    }

    /// 表示中のダイアログに `paths` を返す。`None` はキャンセル。ダイアログの設定を返す。
    fn answer(&mut self, paths: Option<Vec<PathBuf>>) -> PathPromptOptions {
        let mut shown = None;
        self.cx.simulate_path_prompt_response(|options| {
            shown = Some(options.clone());
            paths
        });
        self.settle();
        shown.expect("a dialog was shown")
    }

    fn read<R>(&mut self, read: impl FnOnce(&GleditAppView) -> R) -> R {
        self.window
            .update(&mut self.cx, |view, _, _| read(view))
            .expect("read the window")
    }

    /// `(タイトル, 未保存, 表示中)`。
    fn tabs(&mut self) -> Vec<(String, bool, bool)> {
        self.read(|view| {
            view.workspace
                .tab_summaries()
                .into_iter()
                .map(|tab| (tab.title, tab.dirty, tab.active))
                .collect()
        })
    }

    fn working_directory(&mut self) -> Option<PathBuf> {
        self.read(|view| view.workspace.working_directory().map(PathBuf::from))
    }

    fn status(&mut self) -> String {
        self.read(|view| {
            view.workspace
                .status_message()
                .unwrap_or_default()
                .to_string()
        })
    }
}

fn e2e_menu_bar_and_open_dialogs() {
    let project = file_tree_project("menu_open", &["src/lib.rs", "a.txt", "b.txt"]);
    let project = project.canonicalize().expect("canonical project");
    let mut workspace = Workspace::new();
    for ch in "idraft".chars() {
        let key = gledit_core::KeyEvent::new(gledit_core::KeyCode::Char(ch), Default::default());
        if workspace.handle_key(key) == gledit_core::VimOutcome::ExpectTextInput {
            workspace.commit_text_input(&ch.to_string());
        }
    }
    workspace.handle_key(gledit_core::KeyEvent::escape());
    let mut harness = DialogHarness::open(workspace);

    let menus = harness.cx.update(|app| app.get_menus()).expect("menus");
    let menus: Vec<_> = menus
        .iter()
        .map(|menu| {
            let items: Vec<_> = menu
                .items
                .iter()
                .map(|item| match item {
                    OwnedMenuItem::Action { name, action, .. } => (name.as_str(), action.name()),
                    _ => panic!("unexpected menu item"),
                })
                .collect();
            (menu.name.as_ref(), items)
        })
        .collect();
    assert_eq!(
        menus,
        [
            ("Gledit", vec![("Quit Gledit", "gledit::Quit")]),
            (
                "File",
                vec![
                    ("Open File…", "gledit::OpenFileDialog"),
                    ("Open Folder…", "gledit::OpenFolderDialog"),
                    ("Save", "gledit::Save"),
                ]
            ),
        ]
    );

    // 表示中に重ねて呼んでも、ダイアログは1つだけ。キャンセルでは何も変わらない。
    let before = (harness.tabs(), harness.status());
    harness.press("cmd-o");
    harness.press("cmd-o");
    harness.press("cmd-shift-o");
    harness.choose_menu_item(OpenFolderDialog);
    let options = harness.answer(None);
    assert!(options.files && !options.directories && options.multiple);
    assert!(!harness.cx.did_prompt_for_paths());
    assert_eq!((harness.tabs(), harness.status()), before);
    assert_eq!(harness.working_directory(), None);

    // 空の選択も、何も変えない。
    harness.choose_menu_item(OpenFileDialog);
    harness.answer(Some(Vec::new()));
    assert_eq!((harness.tabs(), harness.status()), before);

    harness.press("cmd-o");
    harness.answer(Some(vec![project.join("a.txt"), project.join("b.txt")]));
    assert_eq!(
        harness.tabs(),
        [
            ("[No Name]".to_string(), true, false),
            ("a.txt".to_string(), false, false),
            ("b.txt".to_string(), false, true),
        ]
    );

    harness.press("cmd-shift-o");
    let options = harness.answer(Some(vec![project.join("src")]));
    assert!(!options.files && options.directories && !options.multiple);
    assert_eq!(harness.working_directory(), Some(project.join("src")));
    assert!(harness.status().starts_with("[Directory] "));
    assert_eq!(harness.tabs().len(), 3);
    assert!(harness.tabs()[0].1, "the unsaved buffer is kept");

    harness.choose_menu_item(OpenFolderDialog);
    harness.answer(Some(vec![project.join("a.txt")]));
    assert!(
        harness.status().starts_with("Not a folder: "),
        "{}",
        harness.status()
    );
    assert_eq!(harness.working_directory(), Some(project.join("src")));

    // 終了の処理を始めた後は、結果を反映せず、新しいダイアログも開かない。
    harness.press("cmd-shift-o");
    harness
        .window
        .update(&mut harness.cx, |view, _, _| view.closing = true)
        .expect("start closing");
    harness.answer(Some(vec![project.clone()]));
    assert_eq!(harness.working_directory(), Some(project.join("src")));
    harness
        .window
        .update(&mut harness.cx, |view, window, cx| {
            view.on_open_folder_dialog(&OpenFolderDialog, window, cx);
        })
        .expect("choose the menu item while closing");
    assert!(!harness.cx.did_prompt_for_paths());

    harness.cx.quit();
    let _ = std::fs::remove_dir_all(&project);
}

fn e2e_opened_folder_replaces_the_file_tree() {
    let old = file_tree_project("open_folder_old", &["old.rs"]);
    let new = file_tree_project("open_folder_new", &["docs/guide.md", "new.rs"]);
    let mut harness = E2eHarness::open(Workspace::new_in_directory(&old), 760.0, 420.0);
    harness.toggle_tree();
    assert_eq!(harness.tree_rows(), ["old.rs"]);

    harness
        .cx
        .update_window(harness.window.into(), |_, window, app| {
            harness.view.update(app, |view, cx| {
                view.open_chosen(Chosen::Folder(new.clone()), window, cx);
            });
        })
        .expect("open the folder");
    harness.settle();

    assert_eq!(harness.tree_rows(), ["docs", "new.rs"]);
    assert!(harness.status().starts_with("[Directory] "));
    harness.capture("54_opened_folder_file_tree");

    let _ = std::fs::remove_dir_all(&old);
    let _ = std::fs::remove_dir_all(&new);
}

fn e2e_open_file_dialog_leaves_directories_out() {
    let project = file_tree_project("open_package", &["Sample.app/Info.plist", "a.txt"]);
    let project = project.canonicalize().expect("canonical project");
    let package = project.join("Sample.app");
    // 空の無名バッファだけの状態では、`open` コマンドならディレクトリを作業ディレクトリにする。
    let mut harness = DialogHarness::open(Workspace::new());

    harness.choose_menu_item(OpenFileDialog);
    harness.answer(Some(vec![package.clone()]));
    let status = harness.status();
    assert!(status.starts_with("Not a file: "), "{status}");
    assert!(status.ends_with("Sample.app"), "{status}");
    assert_eq!(harness.working_directory(), None);
    assert_eq!(harness.tabs(), [("[No Name]".to_string(), false, true)]);

    harness.choose_menu_item(OpenFileDialog);
    harness.answer(Some(vec![package, project.join("a.txt")]));
    assert_eq!(harness.working_directory(), None);
    assert_eq!(harness.tabs(), [("a.txt".to_string(), false, true)]);

    harness.cx.quit();
    let _ = std::fs::remove_dir_all(&project);
}
