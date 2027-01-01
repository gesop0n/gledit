use gledit_core::{ThemeColor, Workspace};
use gpui::{AppContext as _, Modifiers, rgba};

use super::harness::{E2eHarness, temp_dir};
use crate::command_env::{CommandEnv, CommandEnvSource, ShellGuard};
use crate::config_file;

pub(super) const SCENARIOS: &[(&str, fn())] = &[
    ("e2e_user_config_and_reload", e2e_user_config_and_reload),
    (
        "e2e_format_on_save_runs_the_formatter_before_writing",
        e2e_format_on_save_runs_the_formatter_before_writing,
    ),
    (
        "e2e_closing_and_quitting_cancel_the_formatter",
        e2e_closing_and_quitting_cancel_the_formatter,
    ),
    (
        "e2e_reload_keeps_the_cursor_visible",
        e2e_reload_keeps_the_cursor_visible,
    ),
    (
        "e2e_block_cursor_and_translucent_background",
        e2e_block_cursor_and_translucent_background,
    ),
];

fn e2e_format_on_save_runs_the_formatter_before_writing() {
    let temp = temp_dir("format_on_save");
    let source = temp.join("main.go");
    std::fs::write(&source, "total\n").expect("write main.go");
    let mut workspace = Workspace::new();
    workspace.load_startup_config(Ok(Some(
        "[languages.go]\nformat_on_save = true\n\
         formatter = { program = 'sed', args = ['s/total/sum/'] }\n"
            .to_string(),
    )));
    workspace.open_path(&source, None, None);
    let mut harness = E2eHarness::open(workspace, 640.0, 300.0);
    let written = || std::fs::read_to_string(&source).expect("read main.go");

    harness.command("w");
    assert_eq!(written(), "sum\n", "{}", harness.status());
    assert_eq!(harness.text(), "sum");

    harness.press_key("u", Some("u"), Modifiers::none());
    assert_eq!(harness.text(), "total");
    harness.command("wnf");
    assert_eq!(written(), "total\n", "{}", harness.status());

    let _ = std::fs::remove_dir_all(&temp);
}

/// 文書を閉じた場合とアプリを終了した場合は、保存前の整形を打ち切る。背景の処理を進める前に
/// 操作して、打ち切ったフォーマッタが起動しないことを調べる。実行中のフォーマッタを強制終了する
/// ことは、`formatter` のテストで確かめる。
fn e2e_closing_and_quitting_cancel_the_formatter() {
    let temp = temp_dir("cancel_formatter");
    let source = temp.join("main.go");
    let other = temp.join("notes.txt");
    let started = temp.join("started");
    std::fs::write(&source, "total\n").expect("write main.go");
    std::fs::write(&other, "notes\n").expect("write notes.txt");
    let workspace = || {
        let mut workspace = Workspace::new();
        workspace.load_startup_config(Ok(Some(format!(
            "[languages.go]\nformat_on_save = true\n\
             formatter = {{ program = 'sh', args = ['-c', 'echo >>\"$0\"; cat', '{}'] }}\n",
            started.display()
        ))));
        workspace.open_path(&other, None, None);
        workspace.open_path(&source, None, None);
        workspace
    };
    let close: fn(&mut E2eHarness) = |harness| harness.command_without_settling("bd!");
    // 保存を待つ間にもう一度指示すると、待たずに終了する。
    let by_command: fn(&mut E2eHarness) = |harness| {
        harness.command_without_settling("qa!");
        harness.command_without_settling("qa!");
    };
    // Dockの終了やログアウトは、終了の確認を通らずにアプリを終了する。
    let by_system: fn(&mut E2eHarness) = |harness| harness.cx.update(|app| app.shutdown());

    for (name, cancel) in [
        ("close", close),
        ("command", by_command),
        ("system", by_system),
    ] {
        let mut harness = E2eHarness::open(workspace(), 640.0, 300.0);
        harness.command_without_settling("w");

        cancel(&mut harness);
        harness.cx.run_until_parked();

        assert!(!started.exists(), "{name}: the formatter started");
    }

    // 起動環境の取得を待つ間に閉じた文書は、取得した後も整形しない。
    let (resolved, receiver) = async_channel::bounded(1);
    let mut harness = E2eHarness::launch_with_env(
        workspace(),
        false,
        CommandEnvSource::Resolving {
            env: receiver,
            shell: ShellGuard::default(),
        },
        640.0,
        300.0,
        None,
    );
    harness.command("w");
    harness.command("bd!");
    harness.cx.allow_parking();
    resolved
        .try_send(CommandEnv::inherit())
        .expect("send the environment");
    harness.settle();
    assert!(!started.exists(), "the closed document was formatted");

    let _ = std::fs::remove_dir_all(&temp);
}

fn e2e_user_config_and_reload() {
    let temp = temp_dir("config");
    let source = temp.join("main.go");
    std::fs::write(
        &source,
        "package main\n\nfunc total() int {\n\treturn 1\n}\n",
    )
    .expect("write main.go");
    let config = temp.join("config.toml");
    let write_config =
        |content: &str| std::fs::write(&config, content).expect("write the config file");
    write_config(
        r##"
[editor]
font_family = "Courier New"
font_size = 18

[theme]
preset = "catppuccin-latte"

[theme.colors]
keyword = "#ff00ff"
gutter_background = "#102030"

[languages.go]
indent = { width = 8 }
formatter = { program = "sed", args = ["s/total/sum/"] }
"##,
    );

    let mut workspace = Workspace::new();
    workspace.open_path(&source, None, None);
    // `gle` の起動と同じ方法で読み込む。
    config_file::load_at_startup(&mut workspace, Some(config.clone()));
    let mut harness = E2eHarness::open(workspace, 640.0, 300.0);

    let (family, font_size, line_height, cell_width) = harness.metrics();
    assert_eq!(
        (family.as_str(), font_size, line_height),
        ("Courier New", 18.0, 28.0)
    );
    assert!(cell_width > 10.0, "{cell_width}");
    assert_eq!(harness.line_top(1) - harness.line_top(0), 28.0);
    assert_eq!(harness.token(3, "return").0, 8..14);
    assert_eq!(harness.status(), "");

    let image = harness.capture("13_config_latte_theme");
    assert!(harness.is_painted(&image, 600.0, 220.0, rgba(0xeff1f5ff)));
    assert!(harness.is_painted(&image, 5.0, 220.0, rgba(0x102030ff)));
    let (columns, _) = harness.token(2, "func");
    assert!(harness.paints_color(&image, 2, columns, rgba(0xff00ffff)));

    harness.command("fmt");
    assert_eq!(harness.status(), "Formatted");
    assert!(harness.text().contains("func sum() int {"));

    write_config(
        r#"
[editor]
font_size = 12
line_height = 18
tab_size = 2

[languages.go]
formatter = { enabled = false }
"#,
    );
    harness.command("reload-config");

    assert_eq!(harness.status(), "Config: unknown key editor.tab_size");
    let (family, font_size, line_height, cell_width) = harness.metrics();
    assert_eq!(
        (family.as_str(), font_size, line_height),
        ("Menlo", 12.0, 18.0)
    );
    assert!(cell_width < 8.0, "{cell_width}");
    assert_eq!(harness.line_top(1) - harness.line_top(0), 18.0);
    assert_eq!(harness.token(3, "return").0, 4..10);

    let image = harness.capture("14_config_reloaded_mocha_theme");
    assert!(harness.is_painted(&image, 600.0, 220.0, rgba(0x1e1e2eff)));
    let (columns, _) = harness.token(2, "func");
    let keyword = harness.theme().color(ThemeColor::Keyword);
    assert_eq!(keyword, rgba(0xcba6f7ff));
    assert!(harness.paints_color(&image, 2, columns, keyword));

    harness.command("fmt");
    assert_eq!(harness.status(), "No formatter configured for main.go");

    write_config("[editor\n");
    harness.command("reload-config");
    let status = harness.status();
    assert!(status.starts_with("Config error: line 1: "), "{status}");
    assert_eq!(harness.metrics().1, 12.0);

    write_config("[editor]\nfont_family = \"Gledit No Such Font\"\n");
    harness.command("reload-config");
    assert_eq!(
        harness.status(),
        "Config: font \"Gledit No Such Font\" is not installed; using Menlo"
    );
    assert_eq!(harness.metrics().0, "Menlo");

    write_config("[editor]\nfont_family = \"Helvetica\"\n");
    harness.command("reload-config");
    assert_eq!(
        harness.status(),
        "Config: font \"Helvetica\" is not monospace; using Menlo"
    );
    assert_eq!(harness.metrics().0, "Menlo");

    let _ = std::fs::remove_dir_all(&temp);
}

fn e2e_reload_keeps_the_cursor_visible() {
    let temp = temp_dir("reload");
    let config = temp.join("config.toml");
    let write_config =
        |content: &str| std::fs::write(&config, content).expect("write the config file");
    write_config("[editor]\nfont_family = \"Gledit No Such Font\"\n");
    let long_lines = format!("{}\n", "x".repeat(60)).repeat(100);
    let scroll = |harness: &E2eHarness| {
        harness.cx.read_entity(&harness.view, |view, _| {
            let view = view.workspace.view();
            (view.scroll_top_line(), view.scroll_left_column().0)
        })
    };
    let assert_cursor_line_shown = |harness: &E2eHarness| {
        let capacity = harness.cx.read_entity(&harness.view, |view, _| {
            view.pane_capacity(view.workspace.active_pane()).lines
        });
        let (top, line) = (scroll(harness).0, harness.cursor().0);
        assert!(
            (top..top + capacity).contains(&line),
            "line {line} is outside {top}..+{capacity}"
        );
    };

    let mut workspace = Workspace::from_text(&long_lines);
    config_file::load_at_startup(&mut workspace, Some(config.clone()));
    let mut harness = E2eHarness::open(workspace, 640.0, 300.0);
    assert_eq!(
        harness.status(),
        "Config: font \"Gledit No Such Font\" is not installed; using Menlo"
    );

    for _ in 0..11 {
        harness.press_key("j", Some("j"), Modifiers::none());
    }
    write_config("[editor]\nfont_size = 40\n");
    harness.command("reload-config");

    assert_eq!(harness.status(), "Config reloaded");
    assert_cursor_line_shown(&harness);
    harness.capture("15_config_large_font");

    // 配色だけの変更では、カーソルから離れて読んでいる位置を動かさない。
    harness.scroll_pixels(-300.0, 0.0);
    let position = scroll(&harness);
    assert!(position.1 > 0, "{position:?}");
    write_config("[editor]\nfont_size = 40\n\n[theme]\npreset = \"catppuccin-latte\"\n");
    harness.command("reload-config");

    assert_eq!(
        harness.theme().color(ThemeColor::Background),
        rgba(0xeff1f5ff)
    );
    assert_eq!(scroll(&harness), position);

    // 別のタブを表示している間に文字を大きくしても、戻ったタブはカーソルを表示する。
    write_config("");
    harness.command("reload-config");
    let other = temp.join("other.txt");
    std::fs::write(&other, &long_lines).expect("write other.txt");
    harness.command(&format!("e {}", other.display()));
    for _ in 0..8 {
        harness.press_key("j", Some("j"), Modifiers::none());
    }
    let switch_tab = |harness: &mut E2eHarness| {
        harness.press_key("g", Some("g"), Modifiers::none());
        harness.press_key("t", Some("t"), Modifiers::none());
    };
    switch_tab(&mut harness);
    write_config("[editor]\nfont_size = 40\n");
    harness.command("reload-config");
    switch_tab(&mut harness);

    assert_eq!(harness.cursor().0, 8);
    assert_cursor_line_shown(&harness);

    let _ = std::fs::remove_dir_all(&temp);
}

fn e2e_block_cursor_and_translucent_background() {
    let temp = temp_dir("colors");
    let source = temp.join("a.txt");
    std::fs::write(&source, "MMMM\n").expect("write a.txt");
    let config = temp.join("config.toml");
    let write_config =
        |content: &str| std::fs::write(&config, content).expect("write the config file");
    write_config("");

    // Gitビューがテストを実行するディレクトリの変更を表示しないように、作業ディレクトリを指定する。
    let mut workspace = Workspace::new_in_directory(&temp);
    workspace.open_path(&source, None, None);
    config_file::load_at_startup(&mut workspace, Some(config.clone()));
    let mut harness = E2eHarness::open(workspace, 640.0, 300.0);

    for (name, content) in [
        ("16_cursor_mocha", ""),
        (
            "17_cursor_latte",
            "[theme]\npreset = \"catppuccin-latte\"\n",
        ),
        (
            "18_cursor_opaque_red",
            "[theme.colors]\ncursor_block = \"#ff0000\"\n",
        ),
    ] {
        write_config(content);
        harness.command("reload-config");
        let image = harness.capture(name);
        let theme = harness.theme();
        let cursor = theme
            .color(ThemeColor::Background)
            .blend(theme.color(ThemeColor::CurrentLine))
            .blend(theme.color(ThemeColor::CursorBlock));

        // カーソルの色と、その上に描いた文字の色の両方がある。
        assert!(harness.paints_inside_cell(&image, 0, 0, cursor), "{name}");
        let text = theme.block_cursor_text_color();
        assert!(harness.paints_inside_cell(&image, 0, 0, text), "{name}");
    }

    // 透過する背景を重ねて塗ると、赤が濃くなる。
    write_config("[theme.colors]\nbackground = \"#ff000080\"\n");
    harness.command("reload-config");
    let painted_once = rgba(0x800000ff);
    let image = harness.capture("19_translucent_background");
    assert!(harness.is_painted(&image, 600.0, 220.0, painted_once));

    harness.press_key("space", Some(" "), Modifiers::none());
    harness.press_key("g", Some("g"), Modifiers::none());
    let git_view_open = harness
        .cx
        .read_entity(&harness.view, |view, _| view.workspace.git_view().is_some());
    assert!(git_view_open);
    let image = harness.capture("20_translucent_background_git_view");
    assert!(harness.is_painted(&image, 600.0, 220.0, painted_once));

    let _ = std::fs::remove_dir_all(&temp);
}
