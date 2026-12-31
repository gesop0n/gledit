//! LSP診断の受け取り、下線、件数とメッセージ、`]d` / `[d`（ADR-0025）の振る舞い。

use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::Instant;

use serde_json::{Value, json};

use super::editing_tests::{TempDir, type_keys};
use super::lifecycle_tests::{point, status, text};
use super::lsp_tests::{Started, request_id, response, started};
use super::{DiagnosticCounts, Workspace};
use crate::effect::RequestId;
use crate::{
    DiagnosticUnderline, DocumentId, JsonRpcMessage, KeyEvent, LspCommand, LspEvent, ViewId,
    WorkspaceEffect, WorkspaceEvent, file_uri,
};

use DiagnosticUnderline::{Error, Warning};

/// 3行目（0始まり）の `helper` はUTF-16の列 `1..7`、4行目の `日本😀` は `7..11`。
const MAIN: &str = "package main\n\nfunc main() {\n\thelper(x)\n\ty := \"日本😀\" + z\n}\n";

const ERROR: u64 = 1;
const WARNING: u64 = 2;
const INFORMATION: u64 = 3;
const HINT: u64 = 4;

/// `(行, UTF-16の列)`。
type Position = (usize, usize);

fn diagnostic(start: Position, end: Position, severity: u64, message: &str) -> Value {
    let position = |(line, character): Position| json!({"line": line, "character": character});
    json!({
        "range": {"start": position(start), "end": position(end)},
        "severity": severity,
        "message": message,
    })
}

fn helper_error() -> Value {
    diagnostic((3, 1), (3, 7), ERROR, "undefined: helper")
}

fn string_warning() -> Value {
    diagnostic((4, 7), (4, 11), WARNING, "suspicious string")
}

/// UIの代わりに外部処理を実行する。変更を送る時期は、テストが決める。
struct Session {
    ws: Workspace,
    dir: TempDir,
    root: PathBuf,
    /// 最後に起動を指示されたサーバー。
    server: Option<Started>,
    sent: Vec<LspCommand>,
    /// 待ち時間が過ぎていない [`WorkspaceEffect::ScheduleLspSync`]。
    timers: Vec<(RequestId, DocumentId)>,
    /// 実行を待っている整形の要求。
    formats: Vec<WorkspaceEffect>,
    /// `:reload-config` で読み込ませる設定。
    config: String,
}

impl Session {
    /// [`MAIN`] を `main.go` として開き、サーバーの準備を終える。
    fn new() -> Self {
        let dir = TempDir::new();
        let root = dir.0.canonicalize().expect("canonical root");
        let path = dir.file("main.go", MAIN);
        let mut ws = Workspace::new();
        ws.set_config_path(Some(PathBuf::from("/config/gledit/config.toml")));
        ws.load_startup_config(Ok(Some(String::new())));
        let mut session = Self {
            ws,
            dir,
            root,
            server: None,
            sent: Vec::new(),
            timers: Vec::new(),
            formats: Vec::new(),
            config: String::new(),
        };
        session.open(&path);
        session.make_ready();
        session
    }

    fn drive(&mut self) {
        loop {
            let effects = self.ws.take_effects();
            if effects.is_empty() {
                break;
            }
            for effect in effects {
                match effect {
                    WorkspaceEffect::Lsp(command) => {
                        if let Some(server) = started(std::slice::from_ref(&command)).pop() {
                            self.server = Some(server);
                        }
                        self.sent.push(command);
                    }
                    WorkspaceEffect::ResolveLspRoot {
                        request, document, ..
                    } => self.ws.handle_event(WorkspaceEvent::LspRootResolved {
                        request,
                        document,
                        root: self.root.clone(),
                    }),
                    WorkspaceEffect::ScheduleLspSync { request, document } => {
                        self.timers.push((request, document));
                    }
                    WorkspaceEffect::LoadConfig { request, .. } => {
                        self.ws.handle_event(WorkspaceEvent::ConfigLoaded {
                            request,
                            result: Ok(Some(self.config.clone())),
                        });
                    }
                    effect @ WorkspaceEffect::FormatDocument { .. } => self.formats.push(effect),
                    effect => {
                        if let Some(event) = effect.run() {
                            self.ws.handle_event(event);
                        }
                    }
                }
            }
        }
    }

    fn open(&mut self, path: &Path) {
        self.ws.open_path(path, None, None);
        self.drive();
    }

    fn keys(&mut self, keys: &str) {
        for ch in keys.chars() {
            type_keys(&mut self.ws, &ch.to_string());
            self.drive();
        }
    }

    fn ctrl(&mut self, ch: char) {
        self.ws.handle_key(KeyEvent::ctrl_char(ch));
        self.drive();
    }

    /// 待っている送信の待ち時間を過ぎさせる。
    fn elapse(&mut self) {
        for (request, document) in std::mem::take(&mut self.timers) {
            self.ws
                .handle_event(WorkspaceEvent::LspSyncDue { request, document });
            self.drive();
        }
    }

    /// 待っている整形を、`output` を出力して終える。
    fn finish_format(&mut self, output: &str) {
        let Some(WorkspaceEffect::FormatDocument {
            request,
            document,
            revision,
            ..
        }) = self.formats.pop()
        else {
            panic!("no format request: {:?}", self.ws.status_message());
        };
        self.ws.handle_event(WorkspaceEvent::DocumentFormatted {
            request,
            document,
            revision,
            result: Ok(output.to_string()),
        });
        self.drive();
    }

    fn event(&mut self, event: LspEvent) {
        self.ws.handle_event(WorkspaceEvent::Lsp(event));
        self.drive();
    }

    fn server(&self) -> Started {
        self.server.clone().expect("a server was started")
    }

    fn message_from(&mut self, server: &Started, message: JsonRpcMessage) {
        self.event(LspEvent::Message {
            server: server.server,
            generation: server.generation,
            message,
        });
    }

    fn make_ready(&mut self) {
        let server = self.server();
        self.event(LspEvent::Started {
            server: server.server,
            generation: server.generation,
        });
        let id = request_id(&self.sent, "initialize");
        let capabilities = json!({"textDocumentSync": 2});
        self.message_from(&server, response(id, json!({"capabilities": capabilities})));
        self.sent.clear();
    }

    fn crash(&mut self) {
        let server = self.server();
        self.event(LspEvent::Exited {
            server: server.server,
            generation: server.generation,
            code: Some(1),
            at: Instant::now(),
        });
    }

    fn uri(&self, name: &str) -> String {
        file_uri(&self.root.join(name))
    }

    fn notify_from(&mut self, server: &Started, params: Value) {
        self.message_from(
            server,
            JsonRpcMessage::Notification {
                method: "textDocument/publishDiagnostics".to_string(),
                params: Some(params),
            },
        );
    }

    /// `main.go` の診断を、バージョンを指定せずに届ける。
    fn publish(&mut self, diagnostics: &[Value]) {
        let params = json!({"uri": self.uri("main.go"), "diagnostics": diagnostics});
        self.notify_from(&self.server(), params);
    }

    fn publish_version(&mut self, version: i32, diagnostics: &[Value]) {
        let params = json!({
            "uri": self.uri("main.go"),
            "version": version,
            "diagnostics": diagnostics,
        });
        self.notify_from(&self.server(), params);
    }

    /// `view` の `line` 行目で下線を引く文字列と、下線の種類。
    fn underlines_in(&self, view: ViewId, line: usize) -> Vec<(String, DiagnosticUnderline)> {
        let visible = self
            .ws
            .visible_lines_for_view(view, line..line + 1)
            .remove(0);
        let mut found: Vec<(Range<usize>, DiagnosticUnderline)> = Vec::new();
        for span in &visible.style_spans {
            let Some(underline) = span.underline else {
                continue;
            };
            match found.last_mut() {
                Some((range, kind)) if *kind == underline && range.end == span.range.start => {
                    range.end = span.range.end;
                }
                _ => found.push((span.range.clone(), underline)),
            }
        }
        found
            .into_iter()
            .map(|(range, kind)| (visible.display.text()[range].to_string(), kind))
            .collect()
    }

    fn underlines(&self, line: usize) -> Vec<(String, DiagnosticUnderline)> {
        self.underlines_in(self.ws.active_view_id(), line)
    }

    /// ステータスバーに表示するメッセージ。UIと同じく、操作のメッセージを優先する。
    fn shown(&self) -> Option<&str> {
        self.ws
            .status_message()
            .or_else(|| self.ws.diagnostic_message())
    }

    fn counts(&self) -> (usize, usize) {
        let DiagnosticCounts { errors, warnings } = self.ws.diagnostic_counts();
        (errors, warnings)
    }

    /// カーソルの行と、行内のバイト位置。
    fn cursor(&self) -> (usize, usize) {
        let point = point(&self.ws);
        (point.line, point.byte_col)
    }
}

fn marked(text: &str, underline: DiagnosticUnderline) -> Vec<(String, DiagnosticUnderline)> {
    vec![(text.to_string(), underline)]
}

#[test]
fn published_diagnostics_are_underlined_and_counted() {
    let mut session = Session::new();
    let before = session.ws.diagnostics_revision();

    session.publish(&[helper_error(), string_warning()]);

    assert_eq!(session.underlines(3), marked("helper", Error));
    assert_eq!(session.underlines(4), marked("日本😀", Warning));
    assert_eq!(session.counts(), (1, 1));
    assert_ne!(session.ws.diagnostics_revision(), before);

    session.publish(&[]);

    assert_eq!(session.underlines(3), []);
    assert_eq!(session.counts(), (0, 0));
}

#[test]
fn errors_take_priority_over_warnings_on_the_same_text() {
    let mut session = Session::new();

    session.publish(&[
        diagnostic((3, 1), (3, 9), WARNING, "warning on the call"),
        helper_error(),
    ]);

    assert_eq!(
        session.underlines(3),
        [("helper".to_string(), Error), ("(x".to_string(), Warning)]
    );
}

#[test]
fn information_and_hints_are_neither_underlined_nor_counted() {
    let mut session = Session::new();

    session.publish(&[
        diagnostic((3, 1), (3, 7), INFORMATION, "information"),
        diagnostic((4, 1), (4, 2), HINT, "hint"),
    ]);
    session.keys("3j");

    assert_eq!(session.underlines(3), []);
    assert_eq!(session.underlines(4), []);
    assert_eq!(session.counts(), (0, 0));
    assert_eq!(session.ws.diagnostic_message(), Some("information"));
}

#[test]
fn a_missing_severity_is_an_error_and_the_message_is_one_line() {
    let mut session = Session::new();
    let mut unspecified = diagnostic((3, 1), (3, 7), ERROR, "undefined:\n  helper");
    unspecified
        .as_object_mut()
        .expect("an object")
        .remove("severity");

    session.publish(&[unspecified]);
    session.keys("3j");

    assert_eq!(session.underlines(3), marked("helper", Error));
    let message = session.ws.diagnostic_message().expect("a message");
    assert!(!message.contains('\n'), "{message:?}");
    assert!(message.starts_with("undefined:"), "{message:?}");
}

#[test]
fn ranges_are_clamped_to_graphemes_and_empty_ones_cover_a_character() {
    // 3行目はUTF-16で10列。
    let cases: [(&str, Position, Position, usize, &str); 8] = [
        ("empty", (3, 1), (3, 1), 3, "h"),
        ("empty at the line end", (3, 10), (3, 10), 3, ")"),
        ("past the line end", (3, 99), (3, 100), 3, ")"),
        ("only the line break", (3, 10), (4, 0), 3, ")"),
        ("inside a surrogate pair", (4, 10), (4, 10), 4, "😀"),
        ("ending inside a surrogate pair", (4, 9), (4, 10), 4, "😀"),
        ("across lines", (3, 8), (4, 2), 3, "x)"),
        ("past the last line", (99, 0), (99, 1), 5, "}"),
    ];
    let mut session = Session::new();

    for (name, start, end, line, expected) in cases {
        session.publish(&[diagnostic(start, end, ERROR, name)]);

        assert_eq!(session.underlines(line), marked(expected, Error), "{name}");
    }
}

#[test]
fn a_diagnostic_on_an_empty_line_is_not_underlined_but_still_counted() {
    let mut session = Session::new();

    session.publish(&[diagnostic((1, 0), (1, 0), ERROR, "expected declaration")]);
    session.keys("j");

    assert_eq!(session.underlines(1), []);
    assert_eq!(session.counts(), (1, 0));
    assert_eq!(
        session.ws.diagnostic_message(),
        Some("expected declaration")
    );
}

#[test]
fn notifications_for_an_older_version_of_the_text_are_ignored() {
    let mut session = Session::new();
    session.keys("A \x1b");
    session.elapse();

    // `didOpen` が1で、今の変更を送ったバージョンは2。
    session.publish_version(1, &[helper_error()]);
    assert_eq!(session.counts(), (0, 0));

    session.publish_version(2, &[helper_error()]);
    session.publish_version(1, &[]);
    assert_eq!(session.counts(), (1, 0));

    session.publish(&[string_warning()]);
    assert_eq!(session.counts(), (0, 1));
}

#[test]
fn notifications_for_other_files_and_from_replaced_servers_are_ignored() {
    let mut session = Session::new();
    let params = json!({"uri": session.uri("other.go"), "diagnostics": [helper_error()]});
    session.notify_from(&session.server(), params);
    assert_eq!(session.counts(), (0, 0));

    let replaced = session.server();
    session.crash();
    session.make_ready();
    let params = json!({"uri": session.uri("main.go"), "diagnostics": [helper_error()]});
    session.notify_from(&replaced, params);

    assert_eq!(session.counts(), (0, 0));
    session.publish(&[helper_error()]);
    assert_eq!(session.counts(), (1, 0));
}

#[test]
fn diagnostics_are_cleared_when_their_server_or_text_is_replaced() {
    type Replace = fn(&mut Session);
    let cases: [(&str, Replace); 6] = [
        ("crash", Session::crash),
        ("shutdown", |session| {
            session.ws.shutdown_language_servers();
            session.drive();
        }),
        ("restart", |session| session.keys(":lsp-restart\n")),
        ("disabled by config", |session| {
            session.config = "[languages.go]\nlsp = { enabled = false }\n".to_string();
            session.keys(":reload-config\n");
        }),
        ("another command by config", |session| {
            session.config = "[languages.go]\nlsp = { program = \"gopls-next\" }\n".to_string();
            session.keys(":reload-config\n");
        }),
        ("reload from disk", |session| {
            fs::write(session.dir.0.join("main.go"), "package other\n").expect("write");
            session.ws.check_external_changes();
            session.drive();
            assert_eq!(text(&session.ws), "package other");
        }),
    ];

    for (name, replace) in cases {
        let mut session = Session::new();
        session.publish(&[helper_error()]);
        assert_eq!(session.counts(), (1, 0), "{name}");
        let before = session.ws.diagnostics_revision();

        replace(&mut session);

        assert_eq!(session.counts(), (0, 0), "{name}");
        assert_ne!(session.ws.diagnostics_revision(), before, "{name}");
    }
}

#[test]
fn edits_move_later_diagnostics_and_drop_the_ones_they_touch() {
    let mut session = Session::new();
    session.publish(&[helper_error(), string_warning()]);

    session.keys("O// top\x1b");

    assert_eq!(session.underlines(4), marked("helper", Error));
    assert_eq!(session.underlines(5), marked("日本😀", Warning));

    // `helper` の中の `e` を削除する。
    session.keys("4j0llx");

    assert_eq!(session.underlines(4), []);
    assert_eq!(session.underlines(5), marked("日本😀", Warning));
    assert_eq!(session.counts(), (0, 1));

    // 取り消しても、次の通知が届くまでは戻らない。
    session.keys("u");
    assert_eq!(session.counts(), (0, 1));

    session.keys("u");
    assert_eq!(session.underlines(4), marked("日本😀", Warning));

    session.ctrl('r');
    assert_eq!(session.underlines(5), marked("日本😀", Warning));
}

#[test]
fn inserting_next_to_a_diagnostic_keeps_it_on_the_same_text() {
    let mut session = Session::new();
    session.publish(&[helper_error()]);

    // `helper` の直前と直後に入力する。
    session.keys("3jli_\x1b");
    session.keys("f(i_\x1b");

    assert_eq!(session.underlines(3), marked("helper", Error));
}

#[test]
fn formatting_moves_diagnostics_with_the_text() {
    let mut session = Session::new();
    session.publish(&[helper_error()]);

    session.keys(":fmt\n");
    session.finish_format(&format!("// formatted\n{MAIN}"));

    assert_eq!(session.underlines(4), marked("helper", Error));
}

#[test]
fn diagnostics_for_text_the_server_has_not_received_are_moved_to_the_current_text() {
    let mut session = Session::new();
    // 行の追加と、`z` の前の挿入はまだ送っていない。
    session.keys("3jO// note\x1b2jfzi_\x1b");

    session.publish(&[
        helper_error(),
        string_warning(),
        diagnostic((4, 15), (4, 16), ERROR, "undefined: z"),
    ]);

    assert_eq!(session.underlines(4), marked("helper", Error));
    assert_eq!(
        session.underlines(5),
        [("日本😀".to_string(), Warning), ("z".to_string(), Error)]
    );

    // 送る前に本文を書き換えた範囲の診断は残さない。
    session.keys("k0fex");
    session.publish(&[helper_error()]);
    assert_eq!(session.counts(), (0, 0));
}

#[test]
fn every_view_of_the_document_shows_the_underlines() {
    let mut session = Session::new();
    let first = session.ws.active_view_id();
    session.publish(&[helper_error()]);

    session.keys(":vsplit\n");
    let second = session.ws.active_view_id();
    assert_ne!(first, second);

    assert_eq!(session.underlines_in(first, 3), marked("helper", Error));
    assert_eq!(session.underlines_in(second, 3), marked("helper", Error));
}

#[test]
fn the_message_is_for_the_cursor_and_falls_back_to_the_current_line() {
    let mut session = Session::new();
    session.publish(&[
        diagnostic((3, 1), (3, 7), WARNING, "on helper"),
        diagnostic((3, 8), (3, 9), ERROR, "on x"),
        string_warning(),
    ]);

    assert_eq!(session.ws.diagnostic_message(), None);

    // 行頭では、同じ行の重い方を表示する。
    session.keys("3j");
    assert_eq!(session.ws.diagnostic_message(), Some("on x"));

    session.keys("l");
    assert_eq!(session.ws.diagnostic_message(), Some("on helper"));

    session.keys("fx");
    assert_eq!(session.ws.diagnostic_message(), Some("on x"));
}

#[test]
fn the_message_gives_way_to_other_messages_and_the_command_line() {
    let mut session = Session::new();
    session.publish(&[helper_error()]);
    session.keys("3j");
    assert_eq!(session.ws.diagnostic_message(), Some("undefined: helper"));

    session.keys(":");
    assert_eq!(session.ws.diagnostic_message(), None);

    session.keys("nope\n");
    assert_eq!(status(&session.ws), "Unknown command: :nope");
    assert_eq!(session.ws.diagnostic_message(), None);

    session.keys("l");
    assert_eq!(session.ws.diagnostic_message(), Some("undefined: helper"));
}

#[test]
fn next_and_previous_diagnostic_visit_every_diagnostic_and_wrap_around() {
    let mut session = Session::new();
    session.publish(&[
        string_warning(),
        diagnostic((2, 5), (2, 9), INFORMATION, "on main"),
        diagnostic((3, 1), (3, 7), WARNING, "warning on helper"),
        helper_error(),
    ]);
    // 4行目の `日` は、行内の8バイト目。
    let stops = [
        ((2, 5), "on main"),
        ((3, 1), "undefined: helper"),
        ((3, 1), "warning on helper"),
        ((4, 7), "suspicious string"),
        ((2, 5), "on main"),
    ];

    for (cursor, message) in stops {
        session.keys("]d");

        assert_eq!(session.cursor(), cursor);
        assert_eq!(session.shown(), Some(message));
    }
    for (cursor, message) in stops.iter().rev().skip(1) {
        session.keys("[d");

        assert_eq!(session.cursor(), *cursor);
        assert_eq!(session.shown(), Some(*message));
    }
    // 先頭の診断から戻ると、末尾へ折り返す。
    session.keys("[d");
    assert_eq!(session.cursor(), (4, 7));
}

#[test]
fn diagnostics_sharing_one_position_are_visited_most_severe_first() {
    let mut session = Session::new();
    session.publish(&[
        diagnostic((3, 1), (3, 7), WARNING, "warning"),
        diagnostic((3, 1), (3, 7), ERROR, "first error"),
        diagnostic((3, 1), (3, 9), ERROR, "second error"),
    ]);

    for message in ["first error", "second error", "warning", "first error"] {
        session.keys("]d");

        assert_eq!(session.shown(), Some(message));
        assert_eq!(session.cursor(), (3, 1));
    }
    for message in ["warning", "second error", "first error"] {
        session.keys("[d");

        assert_eq!(session.shown(), Some(message));
    }

    // 移動して戻ると、選んだ診断ではなく、カーソル位置の最も重い診断を表示する。
    session.keys("]d");
    session.keys("lh");
    assert_eq!(session.shown(), Some("first error"));
}

#[test]
fn the_message_after_moving_follows_new_notifications() {
    let mut session = Session::new();
    session.publish(&[helper_error()]);
    session.keys("]d");
    assert_eq!(session.shown(), Some("undefined: helper"));

    session.publish(&[diagnostic((3, 1), (3, 7), ERROR, "not a function")]);
    assert_eq!(session.shown(), Some("not a function"));

    session.publish(&[]);
    assert_eq!(session.shown(), None);
}

#[test]
fn the_message_is_hidden_while_an_operation_is_in_progress() {
    let mut session = Session::new();
    session.publish(&[helper_error()]);
    session.keys("3j");

    // Insert、Visual、キー列の入力途中。
    for keys in ["i", "v", "V", "d", "g", "]", "2"] {
        session.keys(keys);
        assert_eq!(session.ws.diagnostic_message(), None, "{keys}");

        session.keys("\x1b");
        assert_eq!(
            session.ws.diagnostic_message(),
            Some("undefined: helper"),
            "{keys}"
        );
    }

    session.keys("i");
    session.ws.ime_replace_and_mark_text(None, "にほん", None);
    assert_eq!(session.ws.diagnostic_message(), None);
    session.ws.cancel_composition();
    session.keys("\x1b");
    assert_eq!(session.ws.diagnostic_message(), Some("undefined: helper"));
}

#[test]
fn moving_to_a_diagnostic_can_be_undone_with_the_jump_list() {
    let mut session = Session::new();
    session.publish(&[helper_error()]);

    session.keys("]d");
    session.ctrl('o');
    assert_eq!(session.cursor(), (0, 0));

    session.ctrl('i');
    assert_eq!(session.cursor(), (3, 1));
}

#[test]
fn moving_without_diagnostics_reports_it_and_stays() {
    let mut session = Session::new();
    session.keys("jj");

    for keys in ["]d", "[d"] {
        session.keys(keys);

        assert_eq!(status(&session.ws), "No diagnostics", "{keys}");
        assert_eq!(session.cursor(), (2, 0), "{keys}");
    }
}
