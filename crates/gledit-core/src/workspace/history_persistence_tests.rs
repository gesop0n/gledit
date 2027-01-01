//! コマンドと検索の履歴の永続化（ADR-0050）の振る舞い。

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use super::Workspace;
use super::editing_tests::{TempDir, press, run_effects, type_keys};
use super::history_tests::walk_back;
use super::lifecycle_tests::{status, text};
use crate::search::CaseSensitivity;
use crate::vim::{KeyCode, KeyEvent, KeyModifiers};
use crate::{
    HistoryChanges, HistoryData, RequestId, SearchKind, SearchMode, WorkspaceEffect,
    WorkspaceEvent, history_path,
};

const UP: KeyEvent = KeyEvent::new(KeyCode::Up, KeyModifiers::NONE);
const DOWN: KeyEvent = KeyEvent::new(KeyCode::Down, KeyModifiers::NONE);
const DISABLED: &str = "[history]\nenabled = false\n";
const ENABLED: &str = "[history]\nenabled = true\n";

fn history_file(dir: &TempDir) -> PathBuf {
    dir.0.join("state").join("gledit").join("history.toml")
}

/// `gle` の起動と同じく、設定の反映の後に履歴を読み込む。
fn launch_with(mut ws: Workspace, path: &Path, config: &str) -> Workspace {
    ws.load_startup_config(Ok(Some(config.to_string())));
    ws.set_history_path(Some(path.to_path_buf()));
    ws.load_history();
    run_effects(&mut ws);
    ws
}

fn launch(path: &Path) -> Workspace {
    launch_with(Workspace::new(), path, "")
}

/// 終了と同じく、保存していない履歴を保存する。
fn close(ws: &mut Workspace) {
    ws.save_history();
    run_effects(ws);
    assert!(!ws.is_saving_history());
}

/// `ex` と `search` を順に確定して終了する。
fn record(path: &Path, ex: &[&str], search: &[&str]) {
    let mut ws = launch(path);
    for line in ex {
        press(&mut ws, &format!(":{line}\n"));
    }
    for pattern in search {
        press(&mut ws, &format!("/{pattern}\n"));
    }
    close(&mut ws);
}

fn saved(path: &Path) -> toml::Table {
    toml::from_str(&fs::read_to_string(path).expect("read the history file"))
        .expect("the history file is TOML")
}

fn saved_ex(path: &Path) -> Vec<String> {
    saved(path)["ex"]
        .as_array()
        .expect("ex entries")
        .iter()
        .map(|line| line.as_str().expect("an ex line").to_string())
        .collect()
}

fn saved_search(path: &Path) -> Vec<toml::Table> {
    saved(path)
        .get("search")
        .and_then(toml::Value::as_array)
        .into_iter()
        .flatten()
        .map(|entry| entry.as_table().expect("a search entry").clone())
        .collect()
}

/// ほかのプロセスが持つ場合と同じように、ロックを取って持ち続ける。
fn lock_history(path: &Path) -> fs::File {
    let lock = fs::File::options()
        .write(true)
        .open(path.with_file_name("history.toml.lock"))
        .expect("open the lock file");
    lock.lock().expect("lock the history");
    lock
}

#[cfg(unix)]
fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path).expect("stat").permissions().mode() & 0o777
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("chmod");
}

/// 呼び出し側のExecutorと同じように、別のスレッドで実行する。
fn run_on_thread(effects: Vec<WorkspaceEffect>) -> thread::JoinHandle<Vec<WorkspaceEvent>> {
    thread::spawn(move || {
        effects
            .into_iter()
            .filter_map(WorkspaceEffect::run)
            .collect()
    })
}

fn apply(ws: &mut Workspace, running: thread::JoinHandle<Vec<WorkspaceEvent>>) {
    for event in running.join().expect("the history thread") {
        ws.handle_event(event);
    }
}

/// `config` を `:reload-config` で反映する。
fn reload(ws: &mut Workspace, config: &str) {
    ws.set_config_path(Some(PathBuf::from("/config/gledit/config.toml")));
    type_keys(ws, ":reload-config\n");
    for effect in ws.take_effects() {
        let event = match effect {
            WorkspaceEffect::LoadConfig { request, .. } => Some(WorkspaceEvent::ConfigLoaded {
                request,
                result: Ok(Some(config.to_string())),
            }),
            effect => effect.run(),
        };
        if let Some(event) = event {
            ws.handle_event(event);
        }
    }
    run_effects(ws);
}

#[test]
fn history_survives_a_restart_with_search_modes() {
    let dir = TempDir::new();
    let path = history_file(&dir);
    record(
        &path,
        &["noh", r#"say "a\b" 日本語"#],
        &["foo.*(bar)", "日本"],
    );

    let mut ws = launch(&path);

    assert_eq!(walk_back(&mut ws, ":", 2), [r#"say "a\b" 日本語"#, "noh"]);
    assert_eq!(walk_back(&mut ws, "?", 2), ["日本", "foo.*(bar)"]);
    assert_eq!(status(&ws), "");
    let search = saved_search(&path);
    assert_eq!(search[0]["pattern"].as_str(), Some("foo.*(bar)"));
    assert_eq!(search[0]["kind"].as_str(), Some("literal"));
    assert_eq!(search[0]["case"].as_str(), Some("smart"));
    assert_eq!(saved(&path)["version"].as_integer(), Some(1));
}

#[test]
fn modes_and_fields_from_other_versions_do_not_hide_the_history() {
    let dir = TempDir::new();
    let path = dir.file(
        "history.toml",
        "version = 1\nex = [\"e\"]\n[[search]]\npattern = \"p\"\nkind = \"glob\"\nextra = 1\n",
    );

    let mut ws = launch(&path);

    assert_eq!(status(&ws), "");
    assert_eq!(walk_back(&mut ws, ":", 1), ["e"]);
    assert_eq!(walk_back(&mut ws, "/", 1), ["p"]);
}

#[test]
fn input_before_loading_finishes_follows_the_history_on_disk() {
    let dir = TempDir::new();
    let path = history_file(&dir);
    record(&path, &["a", "b"], &[]);
    let mut ws = Workspace::new();
    ws.set_history_path(Some(path.clone()));
    ws.load_history();

    type_keys(&mut ws, ":c\n");
    run_effects(&mut ws);

    assert_eq!(walk_back(&mut ws, ":", 4), ["c", "b", "a", "a"]);
    close(&mut ws);
    assert_eq!(saved_ex(&path), ["a", "b", "c"]);
}

#[test]
fn loading_while_walking_history_keeps_the_shown_entry_and_the_draft() {
    for (disk, older) in [
        (&["a", "b"][..], &["b", "a", "a"][..]),
        // ディスクの最新と、起動後の最初の入力が同じで、1件に統合される場合。
        (&["a", "x"][..], &["a", "a"][..]),
    ] {
        let dir = TempDir::new();
        let path = history_file(&dir);
        record(&path, disk, &[]);
        let mut ws = Workspace::new();
        ws.set_history_path(Some(path));
        ws.load_history();
        type_keys(&mut ws, ":x\n:y\n:dr");
        ws.handle_key(UP);
        ws.handle_key(UP);
        assert_eq!(ws.command_line_text(), "x", "{disk:?}");

        run_effects(&mut ws);

        assert_eq!(ws.command_line_text(), "x", "{disk:?}");
        for expected in older {
            ws.handle_key(UP);
            assert_eq!(ws.command_line_text(), *expected, "{disk:?}");
        }
        for _ in 0..5 {
            ws.handle_key(DOWN);
        }
        assert_eq!(ws.command_line_text(), "dr", "{disk:?}");
    }
}

#[test]
fn windows_closed_in_any_order_keep_each_others_history() {
    let dir = TempDir::new();
    let path = history_file(&dir);
    record(&path, &["seed"], &[]);
    let mut first = launch(&path);
    let mut second = launch(&path);
    press(&mut first, ":a1\n/sa\n");
    press(&mut second, ":b1\n/sb\n");

    close(&mut second);
    close(&mut first);

    assert_eq!(saved_ex(&path), ["seed", "b1", "a1"]);
    let mut ws = launch(&path);
    assert_eq!(walk_back(&mut ws, "/", 2), ["sa", "sb"]);
    // 保存した項目は、次の保存でもう一度追加しない。
    press(&mut first, ":a2\n");
    close(&mut first);
    assert_eq!(saved_ex(&path), ["seed", "b1", "a1", "a2"]);
}

#[test]
fn merging_keeps_the_newest_100_entries_and_joins_consecutive_duplicates() {
    let dir = TempDir::new();
    let path = history_file(&dir);
    let mut first = launch(&path);
    let mut second = launch(&path);
    for number in 0..60 {
        press(&mut first, &format!(":a{number}\n"));
    }
    for number in 0..59 {
        press(&mut second, &format!(":b{number}\n"));
    }
    press(&mut second, ":same\n");

    close(&mut first);
    close(&mut second);

    let ex = saved_ex(&path);
    assert_eq!(ex.len(), 100);
    assert_eq!((ex[0].as_str(), ex[99].as_str()), ("a20", "same"));

    press(&mut first, ":same\n");
    close(&mut first);
    assert_eq!(saved_ex(&path), ex);
}

#[test]
fn an_entry_repeated_after_another_window_saved_becomes_the_newest_again() {
    let dir = TempDir::new();
    let path = history_file(&dir);
    let mut first = launch(&path);
    press(&mut first, ":a\n");
    close(&mut first);
    record(&path, &["b"], &[]);

    press(&mut first, ":a\n");
    close(&mut first);

    assert_eq!(saved_ex(&path), ["a", "b", "a"]);
}

#[test]
fn concurrent_saves_from_several_windows_lose_nothing() {
    let dir = TempDir::new();
    let path = history_file(&dir);
    let mut windows: Vec<Workspace> = (0..4).map(|_| launch(&path)).collect();

    for round in 0..3 {
        let effects: Vec<Vec<WorkspaceEffect>> = windows
            .iter_mut()
            .enumerate()
            .map(|(window, ws)| {
                type_keys(ws, &format!(":w{window}-{round}\n"));
                // 未知のコマンドなので、実行しても履歴のほかに要求は出ない。
                ws.save_history();
                ws.take_effects()
            })
            .collect();
        let running: Vec<_> = effects.into_iter().map(run_on_thread).collect();
        for (ws, running) in windows.iter_mut().zip(running) {
            apply(ws, running);
        }
    }

    let mut ex = saved_ex(&path);
    ex.sort();
    let expected: Vec<String> = (0..4)
        .flat_map(|window| (0..3).map(move |round| format!("w{window}-{round}")))
        .collect();
    assert_eq!(ex, expected);
}

#[cfg(unix)]
#[test]
fn the_history_file_and_its_directory_are_readable_only_by_the_owner() {
    let dir = TempDir::new();
    let path = history_file(&dir);
    let directory = path.parent().expect("a parent");

    record(&path, &["a"], &[]);
    assert_eq!((mode(directory), mode(&path)), (0o700, 0o600));

    set_mode(directory, 0o755);
    set_mode(&path, 0o644);
    record(&path, &["b"], &[]);
    assert_eq!((mode(directory), mode(&path)), (0o700, 0o600));
    assert_eq!(saved_ex(&path), ["a", "b"]);
}

#[cfg(unix)]
#[test]
fn loading_tightens_the_permissions_of_an_existing_history() {
    let dir = TempDir::new();
    let path = history_file(&dir);
    let directory = path.parent().expect("a parent");
    record(&path, &["a"], &[]);
    set_mode(directory, 0o755);
    set_mode(&path, 0o644);

    launch(&path);

    assert_eq!((mode(directory), mode(&path)), (0o700, 0o600));
}

#[cfg(unix)]
#[test]
fn a_symlinked_history_file_is_refused_and_its_target_left_alone() {
    let dir = TempDir::new();
    let target = dir.file("notes.txt", "unrelated\n");
    set_mode(&target, 0o644);
    let link = dir.0.join("history.toml");
    std::os::unix::fs::symlink(&target, &link).expect("link");

    let mut ws = launch(&link);
    assert!(
        status(&ws).starts_with("History not loaded: not a regular file"),
        "{}",
        status(&ws)
    );
    press(&mut ws, ":a\n");
    close(&mut ws);
    press(&mut ws, ":clear-history\n");

    assert!(
        status(&ws).starts_with("History file not cleared: not a regular file"),
        "{}",
        status(&ws)
    );
    assert!(fs::symlink_metadata(&link).expect("stat").is_symlink());
    assert_eq!(fs::read_to_string(&target).expect("read"), "unrelated\n");
    assert_eq!(mode(&target), 0o644);
}

#[cfg(unix)]
#[test]
fn a_symlinked_lock_file_is_refused() {
    let dir = TempDir::new();
    let target = dir.file("notes.txt", "unrelated\n");
    set_mode(&target, 0o644);
    let path = history_file(&dir);
    let directory = path.parent().expect("a parent");
    fs::create_dir_all(directory).expect("create the directory");
    std::os::unix::fs::symlink(&target, directory.join("history.toml.lock")).expect("link");
    let mut ws = launch(&path);
    press(&mut ws, ":a\n");

    close(&mut ws);

    assert!(
        status(&ws).contains("History not saved: not a regular file"),
        "{}",
        status(&ws)
    );
    assert_eq!(mode(&target), 0o644);
    assert!(!path.exists());
}

#[cfg(unix)]
#[test]
fn a_symlinked_history_directory_is_refused() {
    let dir = TempDir::new();
    let elsewhere = dir.0.join("elsewhere");
    fs::create_dir(&elsewhere).expect("create");
    set_mode(&elsewhere, 0o755);
    let path = history_file(&dir);
    fs::create_dir(dir.0.join("state")).expect("create");
    std::os::unix::fs::symlink(&elsewhere, path.parent().expect("a parent")).expect("link");
    let mut ws = launch(&path);
    press(&mut ws, ":a\n");

    close(&mut ws);

    assert!(
        status(&ws).contains("History not saved: not a regular file"),
        "{}",
        status(&ws)
    );
    assert_eq!(mode(&elsewhere), 0o755);
    assert_eq!(fs::read_dir(&elsewhere).expect("read").count(), 0);
}

#[cfg(unix)]
#[test]
fn a_history_or_lock_file_with_other_hard_links_is_refused() {
    for name in ["history.toml", "history.toml.lock"] {
        let dir = TempDir::new();
        let path = history_file(&dir);
        fs::create_dir_all(path.parent().expect("a parent")).expect("create the directory");
        let shared = dir.file("notes.txt", "unrelated\n");
        set_mode(&shared, 0o644);
        fs::hard_link(&shared, path.with_file_name(name)).expect("link");
        let mut ws = launch(&path);

        press(&mut ws, ":a\n");
        close(&mut ws);
        press(&mut ws, ":clear-history\n");

        assert!(
            status(&ws).starts_with("History file not cleared: file has other hard links"),
            "{name}: {}",
            status(&ws)
        );
        assert_eq!(fs::read_to_string(&shared).expect("read"), "unrelated\n");
        assert_eq!(mode(&shared), 0o644, "{name}");
    }
}

#[cfg(unix)]
#[test]
fn a_save_stays_in_the_checked_directory_when_a_link_replaces_it() {
    let dir = TempDir::new();
    let path = history_file(&dir);
    let directory = path.parent().expect("a parent");
    record(&path, &["old"], &[]);
    let lock_file = path.with_file_name("history.toml.lock");
    let lock = lock_history(&path);
    let mut ws = launch(&path);
    press(&mut ws, ":new\n");
    ws.save_history();
    set_mode(&lock_file, 0o644);
    let saving = run_on_thread(ws.take_effects());
    // 保存側は、ディレクトリを確かめてロックファイルを開くと、権限を0600にしてロックを待つ。
    let deadline = Instant::now() + Duration::from_secs(5);
    while mode(&lock_file) != 0o600 {
        assert!(Instant::now() < deadline, "the save did not start");
        thread::sleep(Duration::from_millis(1));
    }

    let moved = dir.0.join("moved");
    let elsewhere = dir.0.join("elsewhere");
    fs::create_dir(&elsewhere).expect("create");
    fs::rename(directory, &moved).expect("move the directory");
    std::os::unix::fs::symlink(&elsewhere, directory).expect("link");
    drop(lock);
    apply(&mut ws, saving);

    assert_eq!(fs::read_dir(&elsewhere).expect("read").count(), 0);
    assert_eq!(saved_ex(&moved.join("history.toml")), ["old", "new"]);
}

#[cfg(unix)]
#[test]
fn a_special_file_at_the_history_path_is_not_read() {
    use std::os::unix::fs::FileTypeExt;

    let dir = TempDir::new();
    let path = dir.0.join("history.toml");
    let made = std::process::Command::new("mkfifo")
        .arg(&path)
        .status()
        .expect("run mkfifo");
    assert!(made.success());

    // 通常ファイルとして読むと、FIFOの書き手を待ち続ける。
    let mut ws = launch(&path);

    assert!(
        status(&ws).starts_with("History not loaded: not a regular file"),
        "{}",
        status(&ws)
    );
    press(&mut ws, ":a\n");
    close(&mut ws);
    assert!(
        fs::symlink_metadata(&path)
            .expect("stat")
            .file_type()
            .is_fifo()
    );
}

#[test]
fn a_file_with_an_overlong_entry_is_not_loaded() {
    let dir = TempDir::new();
    let content = format!("version = 1\nex = [\"{}\"]\n", "x".repeat(4097));
    let path = dir.file("history.toml", &content);

    let mut ws = launch(&path);

    assert!(
        status(&ws).starts_with("History not loaded: invalid history file: "),
        "{}",
        status(&ws)
    );
    assert_eq!(walk_back(&mut ws, ":", 1), [""]);
}

#[test]
fn an_entry_longer_than_the_limit_stays_in_the_session_only() {
    let dir = TempDir::new();
    let path = history_file(&dir);
    let long = "x".repeat(4097);
    let mut ws = launch(&path);
    press(&mut ws, &format!(":a\n:{long}\n"));

    assert_eq!(walk_back(&mut ws, ":", 1), [long.as_str()]);
    close(&mut ws);

    assert_eq!(saved_ex(&path), ["a"]);
}

#[test]
fn old_entries_are_dropped_so_that_the_saved_file_stays_loadable() {
    let dir = TempDir::new();
    let path = history_file(&dir);
    // 制御文字はTOMLで6バイトに書き出すため、100件で大きさの上限を超える。
    let ex = (0..100)
        .map(|number| format!("{number}{}", "\u{1}".repeat(4000)))
        .collect();
    let save = WorkspaceEffect::SaveHistory {
        request: RequestId(1),
        path: path.clone(),
        changes: HistoryChanges {
            cleared: false,
            added: HistoryData {
                ex,
                ..HistoryData::default()
            },
        },
        cancel: Default::default(),
    };

    save.run();

    let mut ws = launch(&path);
    assert_eq!(status(&ws), "");
    assert!(walk_back(&mut ws, ":", 1)[0].starts_with("99\u{1}"));
}

#[test]
fn a_loaded_history_is_trimmed_to_the_newest_100_entries() {
    let dir = TempDir::new();
    let entries: Vec<String> = (0..150).map(|number| format!("\"{number}\"")).collect();
    let path = dir.file(
        "history.toml",
        &format!("version = 1\nex = [{}]\n", entries.join(", ")),
    );
    let mut ws = Workspace::new();
    ws.set_history_path(Some(path));
    ws.load_history();

    let events: Vec<_> = ws
        .take_effects()
        .into_iter()
        .filter_map(WorkspaceEffect::run)
        .collect();

    let [
        WorkspaceEvent::HistoryLoaded {
            result: Ok(data), ..
        },
    ] = events.as_slice()
    else {
        panic!("the history should be loaded");
    };
    assert_eq!(data.ex.len(), 100);
    assert_eq!(data.ex.front().map(String::as_str), Some("50"));
    assert_eq!(data.ex.back().map(String::as_str), Some("149"));
}

#[test]
fn a_corrupt_file_is_reported_and_replaced_by_the_next_save() {
    let dir = TempDir::new();
    let path = dir.file("history.toml", "ex = [");

    let mut ws = launch(&path);

    assert!(
        status(&ws).starts_with("History not loaded: invalid history file: "),
        "{}",
        status(&ws)
    );
    assert_eq!(walk_back(&mut ws, ":", 1), [""]);
    press(&mut ws, ":a\n");
    close(&mut ws);
    assert_eq!(saved_ex(&path), ["a"]);
}

#[test]
fn the_load_warning_survives_the_message_of_the_first_file() {
    let dir = TempDir::new();
    let path = dir.file("history.toml", "ex = [");
    let mut ws = Workspace::new();
    ws.set_history_path(Some(path));
    ws.load_history();
    ws.open_path(&dir.0.join("new.txt"), None, None);

    run_effects(&mut ws);

    let shown = status(&ws);
    assert!(shown.contains("[New File]"), "{shown}");
    assert!(shown.contains("History not loaded"), "{shown}");
}

#[test]
fn a_file_that_may_hold_unknown_data_is_left_alone_until_cleared() {
    let version = |version: &str| {
        (
            format!("version = {version}\nex = [\"kept\"]\n"),
            format!("unsupported format version {version}"),
        )
    };
    // 大きさの上限を超えるファイルは、中身のバージョンを確かめない。
    let oversized = (
        format!("version = 2\n# {}\n", "x".repeat(1 << 20)),
        "the history file is larger than 1 MiB".to_string(),
    );

    for (content, reason) in [version("0"), version("-1"), version("2"), oversized] {
        let dir = TempDir::new();
        let path = dir.file("history.toml", &content);
        let mut ws = launch(&path);
        assert_eq!(status(&ws), format!("History not loaded: {reason}"));

        press(&mut ws, ":a\n");
        close(&mut ws);

        assert!(
            status(&ws).contains(&format!("History not saved: {reason}")),
            "{}",
            status(&ws)
        );
        assert_eq!(fs::read_to_string(&path).expect("read"), content);

        press(&mut ws, ":clear-history\n");
        assert_eq!(status(&ws), "History cleared");
        assert_eq!(saved_ex(&path), Vec::<String>::new());
    }
}

#[test]
fn disabled_history_neither_reads_nor_writes_the_file() {
    let dir = TempDir::new();
    // 読めば警告が出る内容にする。
    let path = dir.file("history.toml", "ex = [");
    let mut ws = launch_with(Workspace::new(), &path, DISABLED);
    assert_eq!(status(&ws), "");

    press(&mut ws, ":a\n");
    assert_eq!(walk_back(&mut ws, ":", 1), ["a"]);
    close(&mut ws);
    press(&mut ws, ":clear-history\n");
    close(&mut ws);

    assert_eq!(status(&ws), "History cleared");
    assert_eq!(walk_back(&mut ws, ":", 1), [""]);
    assert_eq!(fs::read_to_string(&path).expect("read"), "ex = [");
    assert!(!dir.0.join("history.toml.lock").exists());
}

#[test]
fn reloading_the_config_switches_persistence_on_and_off() {
    let dir = TempDir::new();
    let path = history_file(&dir);
    record(&path, &["old"], &[]);
    let mut ws = launch_with(Workspace::new(), &path, DISABLED);
    press(&mut ws, ":private\n");

    reload(&mut ws, ENABLED);

    assert_eq!(
        walk_back(&mut ws, ":", 3),
        ["reload-config", "private", "old"]
    );
    // 無効にしている間の入力は保存しない。
    press(&mut ws, ":after\n");
    close(&mut ws);
    assert_eq!(saved_ex(&path), ["old", "after"]);

    press(&mut ws, ":unsaved\n");
    reload(&mut ws, DISABLED);
    close(&mut ws);
    assert_eq!(saved_ex(&path), ["old", "after"]);
}

#[test]
fn clear_history_empties_the_session_and_the_file_at_once() {
    let dir = TempDir::new();
    let path = history_file(&dir);
    record(&path, &["a"], &["s"]);
    let mut ws = launch(&path);
    press(&mut ws, ":b\n");

    press(&mut ws, ":clear-history\n");

    assert_eq!(status(&ws), "History cleared");
    assert_eq!(saved_ex(&path), Vec::<String>::new());
    assert!(saved_search(&path).is_empty());
    assert_eq!(walk_back(&mut ws, ":", 1), [""]);
    assert_eq!(walk_back(&mut ws, "/", 1), [""]);

    press(&mut ws, ":c\n");
    close(&mut ws);
    assert_eq!(saved_ex(&path), ["c"]);
}

#[test]
fn entries_other_windows_record_after_a_clear_are_kept() {
    let dir = TempDir::new();
    let path = history_file(&dir);
    let mut first = launch(&path);
    let mut second = launch(&path);
    press(&mut first, ":a\n:clear-history\n");
    press(&mut second, ":b\n");

    close(&mut second);
    close(&mut first);

    assert_eq!(saved_ex(&path), ["b"]);
}

#[test]
fn clearing_before_loading_finishes_does_not_bring_old_entries_back() {
    let dir = TempDir::new();
    let path = history_file(&dir);
    record(&path, &["old"], &[]);
    let mut ws = Workspace::new();
    ws.set_history_path(Some(path.clone()));
    ws.load_history();

    type_keys(&mut ws, ":clear-history\n");
    run_effects(&mut ws);

    assert_eq!(walk_back(&mut ws, ":", 1), [""]);
    assert_eq!(saved_ex(&path), Vec::<String>::new());
}

#[test]
fn a_clear_during_a_save_runs_after_it() {
    let dir = TempDir::new();
    let path = history_file(&dir);
    let mut ws = launch(&path);
    press(&mut ws, ":a\n");
    ws.save_history();

    type_keys(&mut ws, ":clear-history\n");
    run_effects(&mut ws);

    assert!(!ws.is_saving_history());
    assert_eq!(saved_ex(&path), Vec::<String>::new());
}

#[test]
fn a_failed_save_warns_and_the_next_save_writes_the_same_entries() {
    let dir = TempDir::new();
    let blocker = dir.file("blocker", "");
    let path = blocker.join("gledit").join("history.toml");
    let mut ws = launch(&path);
    press(&mut ws, ":a\n");

    close(&mut ws);

    assert!(
        status(&ws).contains("History not saved: I/O error: "),
        "{}",
        status(&ws)
    );
    fs::remove_file(&blocker).expect("remove the blocker");
    press(&mut ws, ":b\n");
    close(&mut ws);
    assert_eq!(saved_ex(&path), ["a", "b"]);
}

#[test]
fn a_failed_clear_replaces_the_success_message() {
    let dir = TempDir::new();
    let blocker = dir.file("blocker", "");
    let mut ws = launch(&blocker.join("history.toml"));

    press(&mut ws, ":clear-history\n");

    assert!(
        status(&ws).starts_with("History file not cleared: "),
        "{}",
        status(&ws)
    );
}

#[test]
fn a_failed_clear_is_not_retried_when_the_window_closes() {
    let dir = TempDir::new();
    let path = history_file(&dir);
    record(&path, &["old"], &[]);
    let mut first = launch(&path);
    let lock = lock_history(&path);
    press(&mut first, ":clear-history\n");
    assert!(
        status(&first).starts_with("History file not cleared: "),
        "{}",
        status(&first)
    );
    drop(lock);
    press(&mut first, ":mine\n");
    record(&path, &["other"], &[]);

    close(&mut first);

    assert_eq!(saved_ex(&path), ["old", "other", "mine"]);
}

#[test]
fn disabling_history_stops_a_save_waiting_for_the_lock() {
    let dir = TempDir::new();
    let path = history_file(&dir);
    record(&path, &["old"], &[]);
    let lock = lock_history(&path);
    let mut ws = launch(&path);
    press(&mut ws, ":new\n");
    ws.save_history();
    let saving = run_on_thread(ws.take_effects());

    reload(&mut ws, DISABLED);
    drop(lock);
    apply(&mut ws, saving);

    assert_eq!(saved_ex(&path), ["old"]);
    assert!(!ws.is_saving_history());
}

#[test]
fn a_load_requested_before_persistence_was_disabled_is_discarded() {
    let dir = TempDir::new();
    let path = history_file(&dir);
    record(&path, &["old"], &[]);
    let mut ws = Workspace::new();
    ws.set_history_path(Some(path.clone()));
    ws.load_history();
    // 無効にする前に読み込みを終え、結果の反映だけが遅れる。
    let stale: Vec<_> = ws
        .take_effects()
        .into_iter()
        .filter_map(WorkspaceEffect::run)
        .collect();
    reload(&mut ws, DISABLED);
    fs::write(&path, "version = 1\nex = [\"new\"]\n").expect("another window saves");
    reload(&mut ws, ENABLED);

    for event in stale {
        ws.handle_event(event);
    }

    assert_eq!(walk_back(&mut ws, ":", 3), ["reload-config", "new", "new"]);
}

#[test]
fn asking_to_save_again_during_a_save_does_not_repeat_it_when_it_fails() {
    let dir = TempDir::new();
    let path = history_file(&dir);
    record(&path, &["old"], &[]);
    let lock = lock_history(&path);
    let mut ws = launch(&path);
    press(&mut ws, ":mine\n");
    ws.save_history();
    let saving = ws.take_effects();

    // 終了を待つ間にもう一度閉じると、新しい項目がないまま保存を求める。
    ws.save_history();
    apply(&mut ws, run_on_thread(saving));

    assert!(!ws.is_saving_history());
    assert!(ws.take_effects().is_empty());
    drop(lock);
}

const REGEX_THEN_LITERAL: &str = "version = 1\n\
    [[search]]\npattern = \"a.b\"\nkind = \"regex\"\ncase = \"exact\"\n\
    [[search]]\npattern = \"x\"\n";

fn newest_search(path: &Path) -> [String; 3] {
    let newest = saved_search(path).pop().expect("a search entry");
    ["pattern", "kind", "case"].map(|key| newest[key].as_str().expect("a string").to_string())
}

#[test]
fn a_recalled_search_keeps_its_mode_when_confirmed_again() {
    let dir = TempDir::new();
    let path = dir.file("history.toml", REGEX_THEN_LITERAL);
    let mut ws = launch(&path);
    press(&mut ws, "/");
    ws.handle_key(UP);
    ws.handle_key(UP);
    assert_eq!(
        ws.search_mode(),
        SearchMode {
            kind: SearchKind::Regex,
            case: CaseSensitivity::Exact,
        }
    );

    press(&mut ws, "\n");
    close(&mut ws);

    assert_eq!(newest_search(&path), ["a.b", "regex", "exact"]);
}

#[test]
fn returning_to_the_draft_restores_the_mode_of_the_draft() {
    let dir = TempDir::new();
    let path = dir.file("history.toml", REGEX_THEN_LITERAL);
    let mut ws = launch(&path);
    press(&mut ws, "/draft");
    for key in [UP, UP, DOWN, DOWN] {
        ws.handle_key(key);
    }
    assert_eq!(ws.search_mode(), SearchMode::default());

    press(&mut ws, "\n");
    close(&mut ws);

    assert_eq!(newest_search(&path), ["draft", "literal", "smart"]);
}

#[test]
fn history_failures_keep_the_result_of_saving_a_document() {
    let dir = TempDir::new();
    let blocker = dir.file("blocker", "");
    let history = blocker.join("history.toml");
    let file = dir.file("doc.txt", "text\n");
    let mut ws = launch_with(Workspace::new(), &history, "");
    ws.open_path(&file, None, None);
    run_effects(&mut ws);

    press(&mut ws, ":w\n");
    let written = status(&ws).to_string();
    assert!(written.starts_with("Written "), "{written}");
    close(&mut ws);
    assert!(
        status(&ws).starts_with(&format!("{written}  |  History not saved")),
        "{}",
        status(&ws)
    );

    press(&mut ws, "ix\x1b");
    fs::write(&file, "changed outside\n").expect("change the file");
    press(&mut ws, ":w\n");
    let failure = status(&ws).to_string();
    assert!(failure.contains("save aborted"), "{failure}");
    close(&mut ws);
    assert_eq!(status(&ws), failure);
}

#[test]
fn a_locked_history_file_is_not_overwritten() {
    let dir = TempDir::new();
    let path = history_file(&dir);
    record(&path, &["a"], &[]);
    let lock = fs::File::options()
        .write(true)
        .open(path.with_file_name("history.toml.lock"))
        .expect("open the lock file");
    let mut ws = launch(&path);
    press(&mut ws, ":b\n");
    lock.lock().expect("lock as another process");

    close(&mut ws);

    assert!(
        status(&ws).contains("History not saved: locked by another process"),
        "{}",
        status(&ws)
    );
    assert_eq!(saved_ex(&path), ["a"]);
    drop(lock);
    close(&mut ws);
    assert_eq!(saved_ex(&path), ["a", "b"]);
}

#[test]
fn drafts_and_file_tree_names_are_not_saved() {
    let dir = TempDir::new();
    let path = history_file(&dir);
    let mut ws = launch_with(Workspace::new_in_directory(&dir.0), &path, "");
    press(&mut ws, ":noh\n:draft\x1b/draft\x1b");
    press(&mut ws, " ea");
    press(&mut ws, "new.txt\n");
    assert!(dir.0.join("new.txt").exists());

    close(&mut ws);

    assert_eq!(saved_ex(&path), ["noh"]);
    assert!(saved_search(&path).is_empty());
}

#[test]
fn a_visual_range_substitute_does_not_keep_its_range_across_restarts() {
    let dir = TempDir::new();
    let path = history_file(&dir);
    let mut ws = launch_with(Workspace::from_text("a\na"), &path, "");
    press(&mut ws, "V:s/a/b/\n");
    assert_eq!(text(&ws), "b\na");
    close(&mut ws);

    let mut ws = launch_with(Workspace::from_text("a\na"), &path, "");
    press(&mut ws, ":");
    ws.handle_key(UP);
    assert_eq!(ws.command_line_text(), "'<,'>s/a/b/");
    press(&mut ws, "\n");

    assert_eq!(text(&ws), "a\na");
}

#[test]
fn the_history_file_follows_the_xdg_state_directory() {
    let resolve = |variables: &[(&str, &str)]| {
        history_path(|name| {
            variables
                .iter()
                .find(|(variable, _)| *variable == name)
                .map(|(_, value)| OsString::from(value))
        })
    };
    let home = Some(PathBuf::from("/home/u/.local/state/gledit/history.toml"));

    assert_eq!(
        resolve(&[("XDG_STATE_HOME", "/state"), ("HOME", "/home/u")]),
        Some(PathBuf::from("/state/gledit/history.toml"))
    );
    for ignored in ["", "relative"] {
        assert_eq!(
            resolve(&[("XDG_STATE_HOME", ignored), ("HOME", "/home/u")]),
            home,
            "{ignored:?}"
        );
    }
    assert_eq!(resolve(&[("HOME", "/home/u")]), home);
    assert_eq!(resolve(&[]), None);
}
