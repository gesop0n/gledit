use crate::pane::SplitAxis;
use crate::substitute::{
    SubstituteCommand, SubstituteError, SubstituteSpec, parse_project_replace, parse_substitute,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExCommand {
    /// `:w`, or `:w <path>` when `path` is given.
    Write {
        force: bool,
        path: Option<String>,
        /// `:wnf`。保存前の整形を省略する（ADR-0049）。
        skip_format: bool,
    },
    Quit {
        force: bool,
    },
    /// `:wq` / `:x`, optionally with a path as for `:w`.
    WriteAndQuit {
        force: bool,
        path: Option<String>,
        /// `:wqnf`。
        skip_format: bool,
    },
    Reload {
        force: bool,
    },
    /// `:e <path>` / `:e! <path>`。
    Edit {
        force: bool,
        path: String,
    },
    /// `:wa` / `:wa!`。
    WriteAll {
        force: bool,
        /// `:wanf`。
        skip_format: bool,
    },
    /// `:qa` / `:qa!`。
    QuitAll {
        force: bool,
    },
    /// `:wqa` / `:xa`。
    WriteAllAndQuit {
        force: bool,
    },
    /// `:bd` / `:bd!`。
    CloseTab {
        force: bool,
    },
    /// `:split` / `:vsplit [path]`、`Ctrl+w s` / `v`。
    Split {
        axis: SplitAxis,
        path: Option<String>,
    },
    /// `:only` / `:only!`、`Ctrl+w o`。
    Only {
        force: bool,
    },
    /// `:bn`。
    NextTab,
    /// `:bp`。
    PreviousTab,
    /// `:b#`。直前に表示していたタブ。
    AlternateTab,
    /// `:noh` / `:nohlsearch`。
    NoHighlight,
    /// `:fmt` / `:format`。
    Format,
    /// `:lsp-restart`。アクティブな文書の言語サーバーを起動し直す。
    LspRestart,
    /// `:lsp-info`。アクティブな文書の言語サーバーの状態を表示する（ADR-0061）。
    LspInfo,
    /// `:reload-config`。
    ReloadConfig,
    /// `:clear-history`。コマンドと検索の履歴を消去する（ADR-0050）。
    ClearHistory,
    /// `:s` / `:%s`。構文が誤っている場合は、その理由。
    Substitute(Result<SubstituteCommand, SubstituteError>),
    /// `:replace`。プロジェクト横断の置換（ADR-0058）。構文が誤っている場合は、その理由。
    Replace(Result<SubstituteSpec, SubstituteError>),
    Unknown(String),
}

pub(super) fn parse_ex_command(raw: &str) -> ExCommand {
    let command = raw.trim();
    // 検索語と置換後の文字列は空白を含むため、空白で分ける前に判定する。
    if let Some(parsed) = parse_substitute(command) {
        return ExCommand::Substitute(parsed);
    }
    if let Some(parsed) = parse_project_replace(command) {
        return ExCommand::Replace(parsed);
    }
    let (name, path) = match command.split_once(char::is_whitespace) {
        // Everything after the name is the path, so file names may contain spaces.
        Some((name, argument)) => (name, Some(argument.trim_start().to_string())),
        None => (command, None),
    };
    let force = name.ends_with('!');
    match (name, path) {
        ("w" | "w!" | "wnf" | "wnf!", path) => ExCommand::Write {
            force,
            path,
            skip_format: name.starts_with("wnf"),
        },
        ("wq" | "wq!" | "x" | "x!" | "wqnf", path) => ExCommand::WriteAndQuit {
            force,
            path,
            skip_format: name == "wqnf",
        },
        ("q" | "q!", None) => ExCommand::Quit { force },
        ("e" | "e!", None) => ExCommand::Reload { force },
        ("e" | "e!", Some(path)) => ExCommand::Edit { force, path },
        ("wa" | "wa!" | "wanf", None) => ExCommand::WriteAll {
            force,
            skip_format: name == "wanf",
        },
        ("qa" | "qa!", None) => ExCommand::QuitAll { force },
        ("wqa" | "wqa!" | "xa" | "xa!", None) => ExCommand::WriteAllAndQuit { force },
        ("bd" | "bd!", None) => ExCommand::CloseTab { force },
        ("sp" | "split", path) => ExCommand::Split {
            axis: SplitAxis::Horizontal,
            path,
        },
        ("vsp" | "vsplit", path) => ExCommand::Split {
            axis: SplitAxis::Vertical,
            path,
        },
        ("only" | "only!", None) => ExCommand::Only { force },
        ("bn", None) => ExCommand::NextTab,
        ("bp", None) => ExCommand::PreviousTab,
        ("b#", None) => ExCommand::AlternateTab,
        ("b", Some(path)) if path == "#" => ExCommand::AlternateTab,
        ("fmt" | "format", None) => ExCommand::Format,
        ("reload-config", None) => ExCommand::ReloadConfig,
        ("lsp-restart", None) => ExCommand::LspRestart,
        ("lsp-info", None) => ExCommand::LspInfo,
        ("clear-history", None) => ExCommand::ClearHistory,
        (name, None) if name.len() >= 3 && "nohlsearch".starts_with(name) => ExCommand::NoHighlight,
        _ => ExCommand::Unknown(command.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ex_commands_take_a_path_only_where_one_makes_sense() {
        let path = |p: &str| Some(p.to_string());
        let cases = [
            (
                "w",
                ExCommand::Write {
                    force: false,
                    path: None,
                    skip_format: false,
                },
            ),
            (
                "  w!  my notes.txt ",
                ExCommand::Write {
                    force: true,
                    path: path("my notes.txt"),
                    skip_format: false,
                },
            ),
            (
                "wq out.txt",
                ExCommand::WriteAndQuit {
                    force: false,
                    path: path("out.txt"),
                    skip_format: false,
                },
            ),
            (
                "x! out.txt",
                ExCommand::WriteAndQuit {
                    force: true,
                    path: path("out.txt"),
                    skip_format: false,
                },
            ),
            ("q!", ExCommand::Quit { force: true }),
            ("q now", ExCommand::Unknown("q now".to_string())),
            ("write x", ExCommand::Unknown("write x".to_string())),
        ];
        for (raw, expected) in cases {
            assert_eq!(parse_ex_command(raw), expected, "{raw:?}");
        }
    }
}
