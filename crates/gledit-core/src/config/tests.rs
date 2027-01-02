//! 設定ファイルの解析、検証、言語ごとの解決（ADR-0018）の振る舞い。

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::{
    Config, ConfigLoadOutcome, FormatterSpec, IndentStyle, LspSpec, ThemeColor, ThemePreset,
    config_path, language_key_for_path, parse_config,
};

fn loaded(input: &str) -> (Config, Vec<String>) {
    match parse_config(input) {
        ConfigLoadOutcome::Loaded { config, warnings } => (*config, warnings),
        ConfigLoadOutcome::Invalid { message } => panic!("{message}"),
    }
}

fn valid(input: &str) -> Config {
    let (config, warnings) = loaded(input);
    assert_eq!(warnings, Vec::<String>::new(), "{input}");
    config
}

fn formatter(program: &str, args: &[&str]) -> Option<FormatterSpec> {
    Some(FormatterSpec {
        program: program.to_string(),
        args: args.iter().map(ToString::to_string).collect(),
    })
}

fn indent(config: &Config, name: &str) -> IndentStyle {
    config.indent_for_path(Path::new(name))
}

fn lsp(program: &str, args: &[&str]) -> Option<LspSpec> {
    Some(LspSpec {
        program: program.to_string(),
        args: args.iter().map(ToString::to_string).collect(),
    })
}

#[test]
fn an_empty_file_keeps_the_built_in_defaults() {
    let config = valid("");

    assert_eq!(config, Config::default());
    assert_eq!(config.editor.font_family, "Menlo");
    assert_eq!(config.editor.font_size, 14.0);
    assert_eq!(config.editor.line_height, 22.0);
    assert_eq!(config.theme.preset, ThemePreset::CatppuccinMocha);
    assert_eq!(
        config.formatter_for_path(Path::new("main.go")),
        formatter("gofmt", &[])
    );
    for name in ["lib.rs", "flake.nix", "a.cpp", "notes.txt"] {
        assert_eq!(config.formatter_for_path(Path::new(name)), None, "{name}");
    }
    for (name, program) in [
        ("main.go", "gopls"),
        ("a.c", "clangd"),
        ("a.cpp", "clangd"),
        ("lib.rs", "rust-analyzer"),
        ("flake.nix", "nil"),
    ] {
        assert_eq!(
            config.lsp_for_path(Path::new(name)),
            lsp(program, &[]),
            "{name}"
        );
    }
    assert_eq!(config.lsp_for_path(Path::new("a.json")), None);
}

#[test]
fn editor_and_theme_settings_are_read() {
    let config = valid(
        r##"
        [editor]
        font_family = "JetBrains Mono"
        font_size = 16
        line_height = 24.5

        [theme]
        preset = "catppuccin-latte"

        [theme.colors]
        background = "#102030"
        gutter_background = "#AbCdEf80"
        keyword = "#ff00ff"
        "##,
    );

    assert_eq!(config.editor.font_family, "JetBrains Mono");
    assert_eq!(config.editor.font_size, 16.0);
    assert_eq!(config.editor.line_height, 24.5);
    assert_eq!(config.theme.preset, ThemePreset::CatppuccinLatte);
    assert_eq!(
        config.theme.colors.into_iter().collect::<Vec<_>>(),
        [
            (ThemeColor::Background, 0x102030ff),
            (ThemeColor::GutterBackground, 0xabcdef80),
            (ThemeColor::Keyword, 0xff00ffff),
        ]
    );
}

#[test]
fn ui_chrome_colors_are_read_by_their_snake_case_names() {
    let keys = [
        ("popup_background", ThemeColor::PopupBackground),
        ("popup_border", ThemeColor::PopupBorder),
        ("popup_header_background", ThemeColor::PopupHeaderBackground),
        ("diagnostic_info", ThemeColor::DiagnosticInfo),
        ("diagnostic_hint", ThemeColor::DiagnosticHint),
        ("indent_guide", ThemeColor::IndentGuide),
        ("scrollbar_thumb", ThemeColor::ScrollbarThumb),
        ("pending_key", ThemeColor::PendingKey),
        ("tab_active_background", ThemeColor::TabActiveBackground),
        ("tab_inactive_background", ThemeColor::TabInactiveBackground),
        ("pane_accent", ThemeColor::PaneAccent),
        ("pane_accent_inactive", ThemeColor::PaneAccentInactive),
        ("status_conflict", ThemeColor::StatusConflict),
        ("status_deleted", ThemeColor::StatusDeleted),
        ("ignored_file", ThemeColor::IgnoredFile),
    ];
    let lines: String = keys
        .iter()
        .enumerate()
        .map(|(index, (name, _))| format!("{name} = \"#0000{index:02x}\"\n"))
        .collect();

    let colors = valid(&format!("[theme.colors]\n{lines}")).theme.colors;

    assert_eq!(colors.len(), keys.len());
    for ((name, color), value) in keys.into_iter().zip((0x0000_00ff..).step_by(0x100)) {
        assert_eq!(colors.get(&color), Some(&value), "{name}");
    }
}

#[test]
fn an_invalid_ui_chrome_color_is_left_unset_so_it_can_fall_back() {
    let (config, warnings) = loaded(
        r##"
        [theme.colors]
        popup_background = "red"
        popup_border = "#010203"
        "##,
    );

    assert_eq!(
        warnings,
        [r##"theme.colors.popup_background must be "#RRGGBB" or "#RRGGBBAA""##]
    );
    assert_eq!(
        config.theme.colors.into_iter().collect::<Vec<_>>(),
        [(ThemeColor::PopupBorder, 0x010203ff)]
    );
}

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(ToString::to_string).collect()
}

#[test]
fn managed_files_are_excluded_and_ignored_entries_are_shown_by_default() {
    let config = Config::default();

    assert_eq!(
        config.files.exclude,
        strings(&[
            "**/.git",
            "**/.DS_Store",
            "**/.svn",
            "**/.hg",
            "**/.jj",
            "**/Thumbs.db",
        ])
    );
    assert!(config.file_tree.show_dotfiles);
    assert!(config.file_tree.show_ignored);
    assert_eq!(config.file_tree.exclude, strings(&[]));
    assert_eq!(config.search.exclude, strings(&[]));
}

#[test]
fn an_exclude_list_replaces_the_default_unless_it_expands_it() {
    let replaced = valid("[files]\nexclude = ['build']\n");
    assert_eq!(replaced.files.exclude, strings(&["build"]));

    let config = valid(
        r##"
        [files]
        exclude = ["first", "...", "#last"]

        [file_tree]
        show_dotfiles = false
        show_ignored = false
        exclude = ["...", "assets"]

        [search]
        exclude = ["docs/**", "*.min.js"]
        "##,
    );

    let mut expanded = strings(&["first"]);
    expanded.extend(Config::default().files.exclude);
    expanded.push("#last".to_string());
    assert_eq!(config.files.exclude, expanded);
    assert!(!config.file_tree.show_dotfiles);
    assert!(!config.file_tree.show_ignored);
    assert_eq!(config.file_tree.exclude, strings(&["assets"]));
    assert_eq!(config.search.exclude, strings(&["docs/**", "*.min.js"]));
}

#[test]
fn an_unreadable_glob_is_warned_and_only_that_pattern_is_dropped() {
    let (config, warnings) = loaded(
        r#"
        [files]
        exclude = ["[", "build"]

        [file_tree]
        exclude = ["{a", "assets"]
        show_ignored = "no"

        [search]
        exclude = "docs"
        "#,
    );

    assert_eq!(config.files.exclude, strings(&["build"]));
    assert_eq!(config.file_tree.exclude, strings(&["assets"]));
    assert!(config.file_tree.show_ignored);
    assert_eq!(config.search.exclude, strings(&[]));
    let starts = [
        "files.exclude: ",
        "file_tree.show_ignored must be true or false",
        "file_tree.exclude: ",
        "search.exclude must be an array of strings",
    ];
    assert_eq!(warnings.len(), starts.len(), "{warnings:?}");
    for (warning, start) in warnings.iter().zip(starts) {
        assert!(warning.starts_with(start), "{warning}");
    }
    // 横断置換を止める理由として、検索の対象に関わる指定の警告を残す。
    assert_eq!(config.files.invalid, warnings[..1]);
    assert_eq!(config.search.invalid, warnings[3..]);
}

#[test]
fn a_search_section_that_is_not_a_table_is_kept_as_a_reason_to_refuse_a_replace() {
    for input in [
        "[[files]]\nexclude = ['a']\n[[search]]\nexclude = ['b']\n",
        "files = 'a'\nsearch = 1\n",
    ] {
        let (config, warnings) = loaded(input);

        assert_eq!(
            warnings,
            ["files must be a table", "search must be a table"],
            "{input}"
        );
        assert_eq!(config.files.exclude, Config::default().files.exclude);
        assert_eq!(config.search.exclude, strings(&[]));
        assert_eq!(config.files.invalid, warnings[..1], "{input}");
        assert_eq!(config.search.invalid, warnings[1..], "{input}");
    }
}

#[test]
fn a_larger_font_widens_the_line_height_unless_it_is_specified() {
    let line_height = |input| valid(input).editor.line_height;

    assert_eq!(line_height("[editor]\nfont_size = 12"), 22.0);
    assert_eq!(line_height("[editor]\nfont_size = 28"), 44.0);
    assert_eq!(
        line_height("[editor]\nfont_size = 28\nline_height = 30"),
        30.0
    );
}

#[test]
fn a_line_height_smaller_than_the_font_is_warned_and_computed_instead() {
    let cases = [
        ("[editor]\nfont_size = 28\nline_height = 18", 28.0, 44.0),
        // 文字の大きさを指定しない場合は、既定の大きさと比べる。
        ("[editor]\nline_height = 10", 14.0, 22.0),
    ];

    for (input, font_size, line_height) in cases {
        let (config, warnings) = loaded(input);

        assert_eq!(config.editor.line_height, line_height, "{input}");
        assert_eq!(
            warnings,
            [format!(
                "editor.line_height must be at least the font size ({font_size})"
            )]
        );
    }
    let same = valid("[editor]\nfont_size = 20\nline_height = 20");
    assert_eq!(same.editor.line_height, 20.0);
}

#[test]
fn each_language_overrides_only_the_specified_fields() {
    let config = valid(
        r#"
        [languages.go]
        indent = { width = 8 }
        formatter = { args = ["-s"] }

        [languages.rust]
        indent = { style = "tabs" }
        formatter = { program = "rustfmt", args = ["--edition", "2024"] }
        lsp = { program = "rust-analyzer" }

        [languages.cpp]
        formatter = { program = "clang-format" }
        "#,
    );

    assert_eq!(indent(&config, "main.go"), IndentStyle::Tabs { width: 8 });
    assert_eq!(indent(&config, "lib.rs"), IndentStyle::Tabs { width: 4 });
    assert_eq!(indent(&config, "a.nix"), IndentStyle::Spaces { width: 2 });
    assert_eq!(
        config.formatter_for_path(Path::new("main.go")),
        formatter("gofmt", &["-s"])
    );
    assert_eq!(
        config.formatter_for_path(Path::new("lib.rs")),
        formatter("rustfmt", &["--edition", "2024"])
    );
    for name in ["a.cpp", "a.cc", "a.h", "a.c"] {
        assert_eq!(
            config.formatter_for_path(Path::new(name)),
            formatter("clang-format", &[]),
            "{name}"
        );
    }
    assert_eq!(
        config.lsp_for_path(Path::new("src/lib.rs")),
        lsp("rust-analyzer", &[])
    );
}

#[test]
fn a_built_in_language_server_can_take_arguments_without_naming_the_program() {
    let config = valid("[languages.go]\nlsp = { args = [\"-remote=auto\"] }\n");

    assert_eq!(
        config.lsp_for_path(Path::new("main.go")),
        lsp("gopls", &["-remote=auto"])
    );
}

#[test]
fn disabling_a_command_removes_even_the_built_in_one() {
    let config = valid(
        r#"
        [languages.go]
        formatter = { enabled = false }
        lsp = { program = "gopls", enabled = false }
        "#,
    );

    assert_eq!(config.formatter_for_path(Path::new("main.go")), None);
    assert_eq!(config.lsp_for_path(Path::new("main.go")), None);
}

#[test]
fn the_editor_indent_applies_where_the_language_has_no_convention() {
    let config = valid(
        r#"
        [editor]
        indent = { style = "tabs", width = 8 }

        [languages.cpp]
        indent = { style = "spaces" }
        "#,
    );

    assert_eq!(indent(&config, "notes.txt"), IndentStyle::Tabs { width: 8 });
    assert_eq!(indent(&config, "Main.java"), IndentStyle::Tabs { width: 8 });
    assert_eq!(config.default_indent(), IndentStyle::Tabs { width: 8 });
    assert_eq!(indent(&config, "a.cpp"), IndentStyle::Spaces { width: 8 });
    // 言語の慣習は、エディタ全体の指定より優先する。
    assert_eq!(indent(&config, "lib.rs"), IndentStyle::Spaces { width: 4 });
    assert_eq!(indent(&config, "Makefile"), IndentStyle::Tabs { width: 4 });
}

#[test]
fn file_names_and_extensions_share_one_language_key() {
    let cases = [
        ("main.go", Some("go")),
        ("a.cxx", Some("cpp")),
        ("a.hh", Some("cpp")),
        ("Cargo.lock", Some("toml")),
        ("dir/GNUmakefile", Some("makefile")),
        ("a.yml", Some("yaml")),
        ("a.jsx", Some("javascript")),
        ("a.tsx", Some("typescript")),
        ("a.bash", Some("sh")),
        ("dir/.zshrc", Some("sh")),
        ("a.pyi", Some("python")),
        ("Gemfile", Some("ruby")),
        ("dir/Dockerfile", Some("dockerfile")),
        ("a.unknown", None),
        ("go", None),
    ];

    for (name, key) in cases {
        assert_eq!(language_key_for_path(Path::new(name)), key, "{name}");
    }
}

fn comment_prefix<'a>(config: &'a Config, name: &str) -> Option<&'a str> {
    config.comment_prefix_for_path(Path::new(name))
}

#[test]
fn each_language_has_a_built_in_line_comment_prefix() {
    let config = Config::default();
    let cases: [(&str, &[&str]); 3] = [
        (
            "//",
            &[
                "main.go",
                "a.c",
                "a.h",
                "a.cpp",
                "lib.rs",
                "a.js",
                "a.jsx",
                "a.ts",
                "a.tsx",
                "Main.java",
                "a.swift",
            ],
        ),
        (
            "#",
            &[
                "flake.nix",
                "Cargo.toml",
                "Makefile",
                "a.yaml",
                "a.sh",
                "a.py",
                "a.rb",
                "Dockerfile",
            ],
        ),
        ("--", &["a.lua", "a.sql"]),
    ];

    for (prefix, names) in cases {
        for name in names {
            assert_eq!(comment_prefix(&config, name), Some(prefix), "{name}");
        }
    }
    for name in ["a.json", "README.md", "notes.txt"] {
        assert_eq!(comment_prefix(&config, name), None, "{name}");
    }
}

#[test]
fn a_comment_prefix_can_be_replaced_added_or_disabled() {
    let config = valid(
        r#"
        [languages.rust]
        comment_prefix = "///"

        [languages.json]
        comment_prefix = " // "

        [languages.python]
        comment_prefix = ""
        "#,
    );

    assert_eq!(comment_prefix(&config, "lib.rs"), Some("///"));
    assert_eq!(comment_prefix(&config, "a.json"), Some("//"));
    assert_eq!(comment_prefix(&config, "a.py"), None);
    assert_eq!(comment_prefix(&config, "main.go"), Some("//"));
}

#[test]
fn an_invalid_comment_prefix_falls_back_to_the_built_in_one() {
    for value in ["1", "\"#\\n\""] {
        let (config, warnings) = loaded(&format!("[languages.rust]\ncomment_prefix = {value}\n"));

        assert_eq!(
            warnings,
            ["languages.rust.comment_prefix must be a string without line breaks"],
            "{value}"
        );
        assert_eq!(comment_prefix(&config, "lib.rs"), Some("//"), "{value}");
    }
}

#[test]
fn a_syntax_error_is_reported_with_its_line() {
    let ConfigLoadOutcome::Invalid { message } = parse_config("[editor]\nfont_size = \n") else {
        panic!("the input is not TOML");
    };

    assert!(message.starts_with("line 2: "), "{message}");
    assert!(!message.contains('\n'), "{message}");
}

#[test]
fn unknown_keys_are_reported_and_the_rest_is_applied() {
    let (config, warnings) = loaded(
        r##"
        colour = true

        [editor]
        font_size = 18
        tab_size = 2
        indent = { width = 2, soft = true }

        [theme]
        name = "dark"

        [theme.colors]
        backgroud = "#000000"

        [languages.haskell]
        indent = { width = 4 }

        [languages.go]
        linter = "vet"
        formatter = { command = "goimports" }
        "##,
    );

    assert_eq!(
        warnings,
        [
            "unknown key editor.indent.soft",
            "unknown key editor.tab_size",
            "unknown key theme.name",
            "unknown key theme.colors.backgroud",
            "unknown key languages.go.formatter.command",
            "unknown key languages.go.linter",
            "unknown language languages.haskell",
            "unknown key colour",
        ]
    );
    assert_eq!(config.editor.font_size, 18.0);
    assert_eq!(config.default_indent(), IndentStyle::Spaces { width: 2 });
    assert_eq!(
        config.formatter_for_path(Path::new("main.go")),
        formatter("gofmt", &[])
    );
}

#[test]
fn an_invalid_value_falls_back_only_for_its_field() {
    let (config, warnings) = loaded(
        r##"
        [editor]
        font_family = ""
        font_size = 0
        line_height = 30
        indent = { style = "tab", width = 0 }

        [theme]
        preset = "solarized"

        [theme.colors]
        background = "#12345"
        text = "red"
        keyword = "#+12345"
        string = 1
        comment = "#010203"

        [languages.go]
        indent = { width = 17 }
        formatter = { program = 1, args = ["-s", 2], enabled = "no" }

        [languages.rust]
        formatter = { args = ["--check"] }
        "##,
    );

    assert_eq!(
        warnings,
        [
            "editor.font_family must be a font name",
            "editor.font_size must be a number from 6 to 72",
            r#"editor.indent.style must be "tabs" or "spaces""#,
            "editor.indent.width must be an integer from 1 to 16",
            r#"theme.preset must be "catppuccin-mocha" or "catppuccin-latte""#,
            r##"theme.colors.background must be "#RRGGBB" or "#RRGGBBAA""##,
            r##"theme.colors.keyword must be "#RRGGBB" or "#RRGGBBAA""##,
            r##"theme.colors.string must be "#RRGGBB" or "#RRGGBBAA""##,
            r##"theme.colors.text must be "#RRGGBB" or "#RRGGBBAA""##,
            "languages.go.indent.width must be an integer from 1 to 16",
            "languages.go.formatter.program must be a command name",
            "languages.go.formatter.args must be an array of strings",
            "languages.go.formatter.enabled must be true or false",
            "languages.rust.formatter.program is required",
        ]
    );
    assert_eq!(config.editor.font_family, "Menlo");
    assert_eq!(config.editor.font_size, 14.0);
    assert_eq!(config.editor.line_height, 30.0);
    assert_eq!(config.default_indent(), IndentStyle::default());
    assert_eq!(config.theme.preset, ThemePreset::CatppuccinMocha);
    assert_eq!(
        config.theme.colors.into_iter().collect::<Vec<_>>(),
        [(ThemeColor::Comment, 0x010203ff)]
    );
    assert_eq!(config.languages["go"].indent.width, None);
    assert_eq!(config.languages["go"].formatter, Default::default());
}

#[test]
fn a_section_that_is_not_a_table_is_reported() {
    let (config, warnings) = loaded("editor = 1\nlanguages = { go = \"tabs\" }");

    assert_eq!(
        warnings,
        ["editor must be a table", "languages.go must be a table"]
    );
    assert_eq!(config, Config::default());
}

#[test]
fn the_config_path_prefers_the_variable_over_the_xdg_and_home_directories() {
    let resolve = |vars: &[(&str, &str)]| {
        config_path(|name| {
            vars.iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| OsString::from(value))
        })
    };
    let path = |path: &str| Some(PathBuf::from(path));

    assert_eq!(
        resolve(&[
            ("GLEDIT_CONFIG", "/etc/gle.toml"),
            ("XDG_CONFIG_HOME", "/xdg"),
            ("HOME", "/home/u"),
        ]),
        path("/etc/gle.toml")
    );
    assert_eq!(
        resolve(&[("XDG_CONFIG_HOME", "/xdg"), ("HOME", "/home/u")]),
        path("/xdg/gledit/config.toml")
    );
    // 空の値と、相対パスの `XDG_CONFIG_HOME` は使わない。
    assert_eq!(
        resolve(&[
            ("GLEDIT_CONFIG", ""),
            ("XDG_CONFIG_HOME", "xdg"),
            ("HOME", "/home/u"),
        ]),
        path("/home/u/.config/gledit/config.toml")
    );
    assert_eq!(resolve(&[]), None);
}

#[test]
fn format_on_save_prefers_the_language_setting_over_the_editor_setting() {
    let resolve = |input: &str, name: &str| valid(input).format_on_save_for_path(Path::new(name));

    assert!(!resolve("", "main.go"));
    assert!(resolve("[editor]\nformat_on_save = true", "main.go"));
    assert!(resolve("[editor]\nformat_on_save = true", "notes.txt"));
    assert!(resolve("[languages.go]\nformat_on_save = true", "main.go"));
    assert!(!resolve("[languages.go]\nformat_on_save = true", "lib.rs"));
    let disabled_for_go = "[editor]\nformat_on_save = true\n[languages.go]\nformat_on_save = false";
    assert!(!resolve(disabled_for_go, "main.go"));
    assert!(resolve(disabled_for_go, "lib.rs"));
    // 言語の指定がない項目は、`[editor]` の指定を使う。
    let only_indent = "[editor]\nformat_on_save = true\n[languages.go]\nindent = { width = 2 }";
    assert!(resolve(only_indent, "main.go"));
}

#[test]
fn a_non_boolean_format_on_save_is_reported_and_ignored() {
    let (config, warnings) =
        loaded("[editor]\nformat_on_save = 1\n[languages.go]\nformat_on_save = \"yes\"");

    assert!(!config.format_on_save_for_path(Path::new("main.go")));
    assert_eq!(
        warnings,
        [
            "editor.format_on_save must be true or false",
            "languages.go.format_on_save must be true or false",
        ]
    );
}

#[test]
fn history_persistence_can_be_disabled() {
    assert!(valid("").history.enabled);
    assert!(!valid("[history]\nenabled = false").history.enabled);

    let (config, warnings) = loaded("[history]\nenabled = \"no\"\nlimit = 5");

    assert!(config.history.enabled);
    assert_eq!(
        warnings,
        [
            "history.enabled must be true or false",
            "unknown key history.limit"
        ]
    );
}

#[test]
fn direnv_is_off_until_the_env_table_turns_it_on() {
    assert!(!valid("").env.direnv);
    assert!(valid("[env]\ndirenv = true\n").env.direnv);

    let (config, warnings) = loaded("[env]\ndirenv = \"yes\"\nshell = \"zsh\"\n");
    assert!(!config.env.direnv);
    assert_eq!(
        warnings,
        ["env.direnv must be true or false", "unknown key env.shell",]
    );
}
