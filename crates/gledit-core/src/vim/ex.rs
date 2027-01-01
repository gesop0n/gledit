use crate::pane::SplitAxis;
use crate::substitute::{SubstituteCommand, SubstituteError, parse_substitute};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExCommand {
    /// `:w`, or `:w <path>` when `path` is given.
    Write {
        force: bool,
        path: Option<String>,
    },
    Quit {
        force: bool,
    },
    /// `:wq` / `:x`, optionally with a path as for `:w`.
    WriteAndQuit {
        force: bool,
        path: Option<String>,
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
    /// `:reload-config`。
    ReloadConfig,
    /// `:s` / `:%s`。構文が誤っている場合は、その理由。
    Substitute(Result<SubstituteCommand, SubstituteError>),
    Unknown(String),
}

pub(super) fn parse_ex_command(raw: &str) -> ExCommand {
    let command = raw.trim();
    // 検索語と置換後の文字列は空白を含むため、空白で分ける前に判定する。
    if let Some(parsed) = parse_substitute(command) {
        return ExCommand::Substitute(parsed);
    }
    let (name, path) = match command.split_once(char::is_whitespace) {
        // Everything after the name is the path, so file names may contain spaces.
        Some((name, argument)) => (name, Some(argument.trim_start().to_string())),
        None => (command, None),
    };
    let force = name.ends_with('!');
    match (name, path) {
        ("w" | "w!", path) => ExCommand::Write { force, path },
        ("wq" | "wq!" | "x" | "x!", path) => ExCommand::WriteAndQuit { force, path },
        ("q" | "q!", None) => ExCommand::Quit { force },
        ("e" | "e!", None) => ExCommand::Reload { force },
        ("e" | "e!", Some(path)) => ExCommand::Edit { force, path },
        ("wa" | "wa!", None) => ExCommand::WriteAll { force },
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
                },
            ),
            (
                "  w!  my notes.txt ",
                ExCommand::Write {
                    force: true,
                    path: path("my notes.txt"),
                },
            ),
            (
                "wq out.txt",
                ExCommand::WriteAndQuit {
                    force: false,
                    path: path("out.txt"),
                },
            ),
            (
                "x! out.txt",
                ExCommand::WriteAndQuit {
                    force: true,
                    path: path("out.txt"),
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
