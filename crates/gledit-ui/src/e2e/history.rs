use std::fs::File;
use std::path::Path;

use gledit_core::Workspace;
use gpui::{AppContext as _, Keystroke, Modifiers};

use super::harness::{E2eHarness, temp_dir};

pub(super) const SCENARIOS: &[(&str, fn())] = &[
    (
        "e2e_history_is_saved_on_quit_and_restored",
        e2e_history_is_saved_on_quit_and_restored,
    ),
    (
        "e2e_quitting_during_a_history_save_finishes_it_and_the_rest",
        e2e_quitting_during_a_history_save_finishes_it_and_the_rest,
    ),
    (
        "e2e_a_history_save_that_failed_on_quit_is_not_retried",
        e2e_a_history_save_that_failed_on_quit_is_not_retried,
    ),
];

/// 利用者の状態ディレクトリを書き換えないように、`path` を指定したシナリオだけが履歴を保存する。
fn open(path: &Path) -> E2eHarness {
    let mut workspace = Workspace::new();
    workspace.set_history_path(Some(path.to_path_buf()));
    E2eHarness::open(workspace, 640.0, 300.0)
}

/// `prompt` のコマンド欄で古い項目へ `steps` 回移った内容を返して閉じる。
fn recall(harness: &mut E2eHarness, prompt: &str, steps: usize) -> String {
    harness.press_key(prompt, Some(prompt), Modifiers::none());
    for _ in 0..steps {
        harness.press_key("up", None, Modifiers::none());
    }
    let line = harness
        .cx
        .read_entity(&harness.view, |view, _| view.workspace.command_line_text());
    harness.press_key("escape", None, Modifiers::none());
    line
}

/// 保存が終わる前に次の操作をするため、実行待ちのタスクを進めずに `command` を確定する。
fn command_without_settling(harness: &mut E2eHarness, command: &str) {
    let typed = |text: &str| Keystroke {
        modifiers: Modifiers::none(),
        key: text.to_string(),
        key_char: Some(text.to_string()),
    };
    let enter = Keystroke {
        modifiers: Modifiers::none(),
        key: "enter".to_string(),
        key_char: None,
    };
    let keystrokes = std::iter::once(':')
        .chain(command.chars())
        .map(|ch| typed(&ch.to_string()))
        .chain([enter]);
    for keystroke in keystrokes {
        harness
            .cx
            .update_window(harness.window.into(), |_, window, app| {
                window.dispatch_keystroke(keystroke, app);
            })
            .expect("type the command");
    }
}

fn e2e_history_is_saved_on_quit_and_restored() {
    let temp = temp_dir("history");
    let path = temp.join("gledit").join("history.toml");
    let saved = || std::fs::read_to_string(&path).unwrap_or_default();

    let mut harness = open(&path);
    harness.command("noh");
    harness.press_key("/", Some("/"), Modifiers::none());
    harness.type_text("needle");
    harness.press_key("enter", None, Modifiers::none());
    assert_eq!(saved(), "");
    harness.command("q");
    assert!(saved().contains(r#""noh""#), "{}", saved());
    assert!(saved().contains(r#"pattern = "needle""#), "{}", saved());
    drop(harness);

    let mut harness = open(&path);
    assert_eq!(recall(&mut harness, ":", 2), "noh");
    assert_eq!(recall(&mut harness, "/", 1), "needle");
    harness.command("clear-history");
    assert_eq!(harness.status(), "History cleared");
    assert!(
        !saved().contains("noh") && !saved().contains("needle"),
        "{}",
        saved()
    );

    // Dockの終了やログアウトは、終了の確認を通らずにアプリを終了する。
    harness.command("nohlsearch");
    harness.cx.update(|app| app.shutdown());
    assert!(saved().contains(r#""nohlsearch""#), "{}", saved());

    let _ = std::fs::remove_dir_all(&temp);
}

fn e2e_quitting_during_a_history_save_finishes_it_and_the_rest() {
    let temp = temp_dir("history_in_flight");
    let path = temp.join("gledit").join("history.toml");
    let saved = || std::fs::read_to_string(&path).unwrap_or_default();
    std::fs::create_dir_all(temp.join("gledit")).expect("create the directory");
    std::fs::write(&path, "version = 1\nex = [\"old\"]\n").expect("write the history");

    let mut harness = open(&path);
    command_without_settling(&mut harness, "clear-history");
    command_without_settling(&mut harness, "noh");
    assert!(saved().contains(r#""old""#), "{}", saved());

    harness.cx.update(|app| app.shutdown());

    assert!(
        !saved().contains(r#""old""#) && saved().contains(r#""noh""#),
        "{}",
        saved()
    );
    let _ = std::fs::remove_dir_all(&temp);
}

fn e2e_a_history_save_that_failed_on_quit_is_not_retried() {
    let temp = temp_dir("history_failed_quit");
    let directory = temp.join("gledit");
    let path = directory.join("history.toml");
    std::fs::create_dir_all(&directory).expect("create the directory");

    let mut harness = open(&path);
    harness.command("noh");
    let lock = File::create(directory.join("history.toml.lock")).expect("create the lock file");
    lock.lock().expect("lock as another process");
    harness.command("q");
    drop(lock);

    harness.cx.update(|app| app.shutdown());

    assert!(!path.exists());
    let _ = std::fs::remove_dir_all(&temp);
}
