//! `:lsp-info` が表示する、アクティブな文書の言語サーバーの状態（ADR-0061）。
//!
//! ポップアップの行数には上限があるため、長いパスと失敗の説明は、対応機能まで収まる行数に短縮
//! する。

use std::path::Path;

use super::Workspace;
use crate::config::LspSpec;
use crate::display::{
    POPUP_COLUMNS, POPUP_LINES, PopupLineKind, PopupRows, display_width, fit_end, fit_path,
};
use crate::language::language_key_for_path;
use crate::lsp::{
    LspServerId, LspServerState, ServerCapabilities, ServerGeneration, ServerLaunch, ServerReport,
};

/// 案内に含めるプログラム名の表示列数の上限。
const HINT_PROGRAM_COLUMNS: usize = 30;

impl Workspace {
    /// `:lsp-info`。
    pub(super) fn show_lsp_info(&mut self) {
        // 開いた直後の文書も表示できるように、登録を最新にする。
        self.sync_language_servers();
        let (rows, server) = self.lsp_info_rows();
        self.show_lsp_info_popup(rows, server);
    }

    /// 表示する行と、状態の元になった準備を終えたサーバー。
    fn lsp_info_rows(&self) -> (PopupRows, Option<(LspServerId, ServerGeneration)>) {
        let document = self.view().document_id();
        let language = self
            .file()
            .and_then(|file| language_key_for_path(&file.path));
        let spec = language.and_then(|language| self.config().lsp_for_language(language));
        let registration = spec.as_ref().and_then(|_| self.lsp_registration(document));
        let report = registration
            .as_ref()
            .and_then(|registration| registration.server.as_ref())
            .and_then(|key| self.lsp.manager.report(key));

        let mut rows = InfoRows::default();
        rows.field(
            "State",
            state_label(spec.as_ref(), registration.is_some(), report.as_ref()),
        );
        rows.field("Language", language.unwrap_or("none"));
        match registration.as_ref() {
            Some(registration) => match registration.root {
                Some(root) => rows.path("Root", root, Priority::Root),
                None => rows.field("Root", "resolving"),
            },
            None => rows.field("Root", "-"),
        }
        if let Some(spec) = &spec {
            let (program, args) = report
                .as_ref()
                .map_or((spec.program.as_str(), spec.args.as_slice()), |report| {
                    (report.program, report.args)
                });
            let command: Vec<&str> = std::iter::once(program)
                .chain(args.iter().map(String::as_str))
                .collect();
            rows.long("Command", command.join(" "), Keep::Start, Priority::Command);
        }

        let launch = report.as_ref().and_then(|report| report.launch);
        if spec.is_some() {
            match launch.map(|launch| launch.executable.as_deref()) {
                Some(Some(executable)) => {
                    rows.path("Executable", executable, Priority::Executable);
                }
                Some(None) => rows.field("Executable", "not found in PATH"),
                None => rows.field("Executable", "not started yet"),
            }
        }
        rows.field(
            "Environment",
            &self.environment_label(launch, spec.is_some()),
        );
        let environment_error = launch.and_then(|launch| launch.environment_error.as_deref());
        if let Some(error) = environment_error {
            rows.long("direnv error", error, Keep::BothEnds, Priority::Environment);
        }
        let last_failure = report.as_ref().and_then(|report| report.last_failure);
        if let Some(failure) = last_failure {
            rows.long("Last failure", failure, Keep::BothEnds, Priority::Failure);
        }

        match (&spec, language) {
            (None, Some(language)) => rows.hint(&format!(
                "Set languages.{language}.lsp in config.toml to use a language server"
            )),
            (None, None) => rows.hint("This file type has no language server"),
            (Some(spec), _) => {
                if launch.is_some_and(|launch| launch.executable.is_none()) {
                    rows.hint(&install_hint(&spec.program));
                } else if last_failure.is_some()
                    && report
                        .as_ref()
                        .is_some_and(|report| report.state == LspServerState::Failed)
                {
                    rows.hint("Run :lsp-restart to retry");
                }
                if environment_error.is_some() {
                    rows.hint("Fix .envrc (direnv allow if blocked), then run :lsp-restart");
                }
            }
        }

        if let Some(report) = report.as_ref().filter(|report| report.ready.is_some()) {
            rows.capabilities(report.capabilities);
            let diagnostics = if report.published_diagnostics {
                "published by the server"
            } else {
                "none received yet"
            };
            rows.field("Diagnostics", diagnostics);
        }
        (
            rows.into_rows(self.tab_width()),
            report.and_then(|report| report.ready),
        )
    }

    /// 起動に使った環境。起動していなければ、呼び出し側が知らせた基本の環境。
    fn environment_label(&self, launch: Option<&ServerLaunch>, configured: bool) -> String {
        match launch {
            Some(launch) if launch.bundled => {
                format!("{} + Nix bundled server", launch.environment.label())
            }
            Some(launch) => launch.environment.label().to_string(),
            None => {
                let base = self
                    .command_environment()
                    .map_or("resolving", |source| source.label());
                // `direnv` は起動のときに評価するため、起動前の表示には含まれない。
                if configured && self.config().env.direnv {
                    format!("{base} (direnv not applied yet)")
                } else {
                    base.to_string()
                }
            }
        }
    }
}

fn state_label(
    spec: Option<&LspSpec>,
    registered: bool,
    report: Option<&ServerReport<'_>>,
) -> &'static str {
    if spec.is_none() {
        return "Not configured";
    }
    match report {
        Some(report) => match report.state {
            LspServerState::Ready => "Ready",
            LspServerState::Starting | LspServerState::Initializing => "Starting",
            // 起動し直すために終了を待つ間は、起動中とする。
            LspServerState::Stopping if !report.failing => "Starting",
            LspServerState::Stopping | LspServerState::Stopped | LspServerState::Failed => {
                "Stopped"
            }
        },
        None if registered => "Starting",
        None => "Stopped",
    }
}

fn install_hint(program: &str) -> String {
    let bundled = if matches!(program, "rust-analyzer" | "gopls" | "clangd" | "nil") {
        " (or use gle-with-lsp)"
    } else {
        ""
    };
    let program = fit_path(program, HINT_PROGRAM_COLUMNS);
    format!("Install {program} on PATH{bundled}, then run :lsp-restart")
}

/// 1行に収まらない値で、省略するときに残す部分。
#[derive(Clone, Copy)]
enum Keep {
    Start,
    End,
    /// 失敗の説明は、先頭のパスの後ろに原因と対処を書くため、両端を残す。
    BothEnds,
}

/// 余った行を割り当てる順。上のものほど先に割り当てる。パスは末尾を残せば区別できるため、
/// 失敗の説明を優先する。
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Priority {
    Environment,
    Failure,
    Root,
    Executable,
    Command,
}

enum Item {
    Line(PopupLineKind, String),
    /// 行数に合わせて短縮する値。
    Long {
        label: &'static str,
        value: String,
        keep: Keep,
        priority: Priority,
    },
}

#[derive(Default)]
struct InfoRows {
    items: Vec<Item>,
}

/// `text` を `columns` 表示列に収める。収まらない場合は、中ほどを `…` で省略する。
fn fit_both_ends(text: &str, columns: usize) -> String {
    let line = fit_end(text, usize::MAX);
    if display_width(&line, 1) <= columns {
        return line;
    }
    let head = columns / 3;
    let tail = fit_path(&line, columns - head + 1);
    format!("{}{}", fit_end(&line, head), tail.trim_start_matches('…'))
}

impl InfoRows {
    fn push(&mut self, kind: PopupLineKind, line: &str) {
        self.items.push(Item::Line(kind, line.to_string()));
    }

    fn field(&mut self, label: &str, value: &str) {
        self.push(PopupLineKind::Body, &format!("{label}: {value}"));
    }

    fn long(
        &mut self,
        label: &'static str,
        value: impl Into<String>,
        keep: Keep,
        priority: Priority,
    ) {
        self.items.push(Item::Long {
            label,
            value: value.into(),
            keep,
            priority,
        });
    }

    fn path(&mut self, label: &'static str, path: &Path, priority: Priority) {
        self.long(label, path.to_string_lossy(), Keep::End, priority);
    }

    fn hint(&mut self, text: &str) {
        self.push(PopupLineKind::Note, text);
    }

    /// 見出しを付けた表示用の行。値を1行ずつにしても余る行を、1行に収まらない値へ
    /// [`Priority`] の順に割り当て、その行数に短縮する。
    fn into_rows(self, tab_width: usize) -> PopupRows {
        let header = |rows: &mut PopupRows| rows.push_header("LSP info", None, tab_width);
        let mut fixed = PopupRows::default();
        header(&mut fixed);
        let mut wrapping = Vec::new();
        let mut long_values = 0;
        for item in &self.items {
            match item {
                Item::Line(kind, line) => fixed.push(*kind, "", line, tab_width),
                Item::Long {
                    label,
                    value,
                    priority,
                    ..
                } => {
                    long_values += 1;
                    if label.len() + 2 + display_width(value, 1) > POPUP_COLUMNS {
                        wrapping.push(*priority);
                    }
                }
            }
        }
        wrapping.sort_unstable();
        wrapping.truncate(POPUP_LINES.saturating_sub(fixed.count() + long_values));

        let mut rows = PopupRows::default();
        header(&mut rows);
        for item in self.items {
            match item {
                Item::Line(kind, line) => rows.push(kind, "", &line, tab_width),
                Item::Long {
                    label,
                    value,
                    keep,
                    priority,
                } => {
                    // 全角文字は行末の1列を余らせることがあるため、2行の場合は1列を空ける。
                    let value_columns = if wrapping.contains(&priority) {
                        2 * POPUP_COLUMNS - 1
                    } else {
                        POPUP_COLUMNS
                    } - (label.len() + 2);
                    let value = match keep {
                        Keep::Start => fit_end(&value, value_columns),
                        Keep::End => fit_path(&value, value_columns),
                        Keep::BothEnds => fit_both_ends(&value, value_columns),
                    };
                    rows.push(
                        PopupLineKind::Body,
                        "",
                        &format!("{label}: {value}"),
                        tab_width,
                    );
                }
            }
        }
        rows
    }

    fn capabilities(&mut self, capabilities: &ServerCapabilities) {
        let features = [
            ("completion", capabilities.completion.is_some()),
            ("definition", capabilities.definition),
            ("references", capabilities.references),
            ("type definition", capabilities.type_definition),
            ("implementation", capabilities.implementation),
            ("hover", capabilities.hover),
            ("document symbols", capabilities.document_symbol),
            ("workspace symbols", capabilities.workspace_symbol),
            ("rename", capabilities.rename.is_some()),
            ("code action", capabilities.code_action.is_some()),
        ];
        let named = |supported: bool| {
            features
                .iter()
                .filter(move |(_, is_supported)| *is_supported == supported)
                .map(|&(name, _)| name)
        };
        self.list("Supported", named(true));
        self.list("Unsupported", named(false));
    }

    /// 名前を語の途中で分けずに、行に並べる。名前がなければ何も表示しない。
    fn list<'a>(&mut self, label: &str, names: impl Iterator<Item = &'a str>) {
        let mut names = names.peekable();
        if names.peek().is_none() {
            return;
        }
        let mut line = format!("{label}:");
        let mut first = true;
        while let Some(name) = names.next() {
            let comma = if names.peek().is_some() { "," } else { "" };
            let word = format!("{name}{comma}");
            if !first && display_width(&line, 1) + 1 + display_width(&word, 1) > POPUP_COLUMNS {
                self.push(PopupLineKind::Body, &line);
                line = format!("  {word}");
            } else {
                line = format!("{line} {word}");
            }
            first = false;
        }
        self.push(PopupLineKind::Body, &line);
    }
}
