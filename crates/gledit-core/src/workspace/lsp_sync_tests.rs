//! 言語サーバーとの文書同期（ADR-0022）の振る舞い。
//!
//! 通知をLSPの仕様どおりに本文へ適用し、サーバーが持つ本文が、エディタの本文を保存した内容と
//! 同じになることを確かめる。

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use serde_json::{Value, json};

use super::Workspace;
use super::editing_tests::{TempDir, type_keys};
use super::hunk_revert_tests::GitContent;
use super::lsp_tests::{Started, only_started, request_id, response, started, summary};
use crate::effect::RequestId;
use crate::{
    ByteOffset, DocumentId, DocumentRevision, JsonRpcMessage, LspCommand, LspEvent, TaskSlot,
    WorkspaceEffect, WorkspaceEvent, file_uri, path_from_file_uri,
};

/// UIの代わりに外部処理を実行する。送信の待ち時間と整形は、テストが時期を決める。
pub(super) struct Session {
    pub(super) ws: Workspace,
    root: PathBuf,
    /// 待ち時間が過ぎていない [`WorkspaceEffect::ScheduleLspSync`]。
    timers: Vec<(RequestId, DocumentId)>,
    formats: Vec<(RequestId, DocumentId, DocumentRevision)>,
    /// `true` の間は、保存を実行せずに `saves` へためる。
    hold_saves: bool,
    saves: Vec<WorkspaceEffect>,
    /// 最後に起動を指示されたサーバー。
    server: Option<Started>,
    /// 行の差分とハンクの差し戻しの要求に返す内容。`None` の間は応答しない。
    pub(super) git: Option<GitContent>,
}

impl Session {
    fn new(root: &Path) -> Self {
        Self {
            ws: Workspace::new(),
            root: root.to_path_buf(),
            timers: Vec::new(),
            formats: Vec::new(),
            hold_saves: false,
            saves: Vec::new(),
            server: None,
            git: None,
        }
    }

    /// `files` を順に開き、`sync` を `textDocumentSync` とするサーバーの準備を終える。返す指示は
    /// 準備を終えたときのもの。
    pub(super) fn ready(
        sync: Option<Value>,
        files: &[(&str, &str)],
    ) -> (Self, TempDir, Vec<LspCommand>) {
        let dir = TempDir::new();
        Self::new(&dir.0).ready_with(sync, dir, files)
    }

    /// [`Self::ready`] と同じだが、`gle <directory>` のように一時ディレクトリをワークスペース
    /// ルートにする。
    pub(super) fn ready_in_directory(
        sync: Option<Value>,
        files: &[(&str, &str)],
    ) -> (Self, TempDir, Vec<LspCommand>) {
        let dir = TempDir::new();
        let mut session = Self::new(&dir.0);
        session.ws = Workspace::new_in_directory(&dir.0);
        session.ready_with(sync, dir, files)
    }

    fn ready_with(
        self,
        sync: Option<Value>,
        dir: TempDir,
        files: &[(&str, &str)],
    ) -> (Self, TempDir, Vec<LspCommand>) {
        let mut session = self;
        for (name, text) in files {
            let path = dir.file(name, text);
            session.open(&path);
        }
        let commands = session.make_ready(sync);
        (session, dir, commands)
    }

    pub(super) fn drive(&mut self) -> Vec<LspCommand> {
        let mut commands = Vec::new();
        loop {
            let effects = self.ws.take_effects();
            if effects.is_empty() {
                break;
            }
            for effect in effects {
                match effect {
                    WorkspaceEffect::Lsp(command) => commands.push(command),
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
                    WorkspaceEffect::FormatDocument {
                        request,
                        document,
                        revision,
                        ..
                    } => self.formats.push((request, document, revision)),
                    effect @ WorkspaceEffect::SaveFile { .. } if self.hold_saves => {
                        self.saves.push(effect);
                    }
                    WorkspaceEffect::LoadDocumentDiff {
                        request,
                        document,
                        path,
                        ..
                    } if self.git.is_some() => {
                        let git = self.git.as_ref().expect("checked above");
                        let event = WorkspaceEvent::DocumentDiffLoaded {
                            request,
                            document,
                            path,
                            result: Ok(git.diff()),
                            head: git.head(),
                        };
                        self.ws.handle_event(event);
                    }
                    WorkspaceEffect::LoadHunkRevert {
                        request,
                        document,
                        path,
                        hunk,
                        ..
                    } if self.git.is_some() => {
                        let git = self.git.as_ref().expect("checked above");
                        let result = git.restore(hunk.as_ref());
                        self.ws.handle_event(WorkspaceEvent::HunkRevertLoaded {
                            request,
                            document,
                            path,
                            result,
                        });
                    }
                    effect => {
                        if let Some(event) = effect.run() {
                            self.ws.handle_event(event);
                        }
                    }
                }
            }
        }
        if let Some(server) = started(&commands).pop() {
            self.server = Some(server);
        }
        commands
    }

    fn open(&mut self, path: &Path) -> Vec<LspCommand> {
        self.ws.open_path(path, None, None);
        self.drive()
    }

    /// 1キーずつ外部処理を実行しながら入力する。
    pub(super) fn press(&mut self, keys: &str) -> Vec<LspCommand> {
        let mut commands = Vec::new();
        for ch in keys.chars() {
            type_keys(&mut self.ws, &ch.to_string());
            commands.extend(self.drive());
        }
        commands
    }

    /// 待っているすべての送信の待ち時間を、要求した順に過ぎさせる。
    pub(super) fn elapse(&mut self) -> Vec<LspCommand> {
        let mut commands = Vec::new();
        for (request, document) in std::mem::take(&mut self.timers) {
            self.ws
                .handle_event(WorkspaceEvent::LspSyncDue { request, document });
            commands.extend(self.drive());
        }
        commands
    }

    /// ためた保存を実行する。続けて始まる保存は、再びためる。
    fn complete_saves(&mut self) -> Vec<LspCommand> {
        let mut commands = Vec::new();
        for effect in std::mem::take(&mut self.saves) {
            let event = effect.run().expect("a save result");
            self.ws.handle_event(event);
            commands.extend(self.drive());
        }
        commands
    }

    fn server(&self) -> Started {
        self.server.clone().expect("a server was started")
    }

    fn event(&mut self, event: LspEvent) -> Vec<LspCommand> {
        self.ws.handle_event(WorkspaceEvent::Lsp(event));
        self.drive()
    }

    pub(super) fn message(&mut self, message: JsonRpcMessage) -> Vec<LspCommand> {
        let server = self.server();
        self.event(LspEvent::Message {
            server: server.server,
            generation: server.generation,
            message,
        })
    }

    fn make_ready(&mut self, sync: Option<Value>) -> Vec<LspCommand> {
        let server = self.server();
        let initialize = self.event(LspEvent::Started {
            server: server.server,
            generation: server.generation,
        });
        let id = request_id(&initialize, "initialize");
        let capabilities = match sync {
            Some(sync) => json!({"textDocumentSync": sync}),
            None => json!({}),
        };
        self.message(response(id, json!({"capabilities": capabilities})))
    }

    fn exit(&mut self) -> Vec<LspCommand> {
        let server = self.server();
        self.event(LspEvent::Exited {
            server: server.server,
            generation: server.generation,
            code: Some(1),
            at: Instant::now(),
        })
    }

    pub(super) fn text(&self) -> String {
        let buffer = self.ws.document().buffer();
        buffer.slice_to_string(ByteOffset::ZERO..buffer.byte_len())
    }

    pub(super) fn uri(&self) -> String {
        file_uri(&self.ws.file().expect("a named buffer").canonical_path)
    }
}

pub(super) fn incremental() -> Value {
    json!({"openClose": true, "change": 2, "save": {"includeText": true}})
}

/// 文書の通知の、`textDocument/` を除いたメソッド名とパラメータ。
fn notifications(commands: &[LspCommand]) -> Vec<(String, Value)> {
    commands
        .iter()
        .filter_map(|command| match command {
            LspCommand::SendMessage {
                message: JsonRpcMessage::Notification { method, params },
                ..
            } => Some((
                method.strip_prefix("textDocument/")?.to_string(),
                params.clone().expect("params"),
            )),
            _ => None,
        })
        .collect()
}

fn methods(commands: &[LspCommand]) -> Vec<String> {
    notifications(commands)
        .into_iter()
        .map(|(method, _)| method)
        .collect()
}

#[track_caller]
fn only(commands: &[LspCommand], method: &str) -> Value {
    let mut sent = notifications(commands);
    assert_eq!(methods(commands), [method], "{sent:?}");
    sent.remove(0).1
}

/// 通知を受け取って、開いている文書のバージョンと本文を持つサーバー。
#[derive(Default)]
pub(super) struct Server {
    documents: BTreeMap<String, (i64, String)>,
    /// `didSave` を受け取った時点の本文。
    saved: Vec<String>,
}

impl Server {
    #[track_caller]
    pub(super) fn receive(&mut self, commands: &[LspCommand]) {
        for (method, params) in notifications(commands) {
            let document = &params["textDocument"];
            let uri = document["uri"].as_str().expect("uri").to_string();
            match method.as_str() {
                "didOpen" => {
                    let version = document["version"].as_i64().expect("version");
                    let text = document["text"].as_str().expect("text").to_string();
                    assert!(
                        self.documents.insert(uri, (version, text)).is_none(),
                        "opened twice"
                    );
                }
                "didChange" => {
                    let (version, text) = self.documents.get_mut(&uri).expect("not open");
                    assert_eq!(document["version"], json!(*version + 1));
                    *version += 1;
                    for change in params["contentChanges"].as_array().expect("changes") {
                        apply(text, change);
                    }
                }
                "didSave" => {
                    let (_, text) = &self.documents[&uri];
                    if let Some(saved) = params.get("text") {
                        assert_eq!(saved.as_str(), Some(text.as_str()));
                    }
                    self.saved.push(text.clone());
                }
                "didClose" => {
                    assert!(self.documents.remove(&uri).is_some(), "not open");
                }
                _ => {}
            }
        }
    }

    #[track_caller]
    pub(super) fn text(&self, uri: &str) -> &str {
        &self.documents[uri].1
    }
}

fn apply(text: &mut String, change: &Value) {
    let new_text = change["text"].as_str().expect("text");
    match change.get("range") {
        Some(range) => {
            let start = offset(text, &range["start"]);
            let end = offset(text, &range["end"]);
            text.replace_range(start..end, new_text);
        }
        None => *text = new_text.to_string(),
    }
}

/// LSPの仕様どおりに、行（`\n` か `\r\n` で区切る）とUTF-16の列を本文のバイト位置にする。
/// 行の長さを超える列は行末にする。
fn offset(text: &str, position: &Value) -> usize {
    let line = position["line"].as_u64().expect("line") as usize;
    let character = position["character"].as_u64().expect("character") as usize;
    let mut start = 0;
    for _ in 0..line {
        start += text[start..].find('\n').expect("the line exists") + 1;
    }
    let content = match text[start..].split_once('\n') {
        Some((content, _)) => content.strip_suffix('\r').unwrap_or(content),
        None => &text[start..],
    };
    let mut units = 0;
    for (index, ch) in content.char_indices() {
        if units >= character {
            return start + index;
        }
        units += ch.len_utf16();
    }
    start + content.len()
}

fn range(start: (u64, u64), end: (u64, u64), text: &str) -> Value {
    json!({
        "range": {
            "start": {"line": start.0, "character": start.1},
            "end": {"line": end.0, "character": end.1},
        },
        "text": text,
    })
}

#[test]
fn file_uris_round_trip_paths_with_japanese_spaces_and_reserved_characters() {
    assert_eq!(
        file_uri(Path::new("/a b/100%#?/é.go")),
        "file:///a%20b/100%25%23%3F/%C3%A9.go"
    );
    for path in [
        "/tmp/日本語 プロジェクト/100% #1?/main.go",
        "/tmp/😀+&=;,[]/a'b\"c",
        "/",
    ] {
        let path = Path::new(path);
        assert_eq!(
            path_from_file_uri(&file_uri(path)).as_deref(),
            Some(path),
            "{path:?}"
        );
    }
    for (uri, path) in [
        ("file://localhost/a%20b", "/a b"),
        ("FILE:///%e6%97%a5", "/日"),
    ] {
        assert_eq!(path_from_file_uri(uri), Some(PathBuf::from(path)), "{uri}");
    }
    for uri in [
        "https://example.com/a",
        "file://host/a",
        "file:a",
        "file:///a?b",
        "file:///a#b",
        "file:///a%2",
        "file:///a%zz",
        "file:///a%00",
        "日本語のURI",
    ] {
        assert_eq!(path_from_file_uri(uri), None, "{uri}");
    }
}

#[test]
fn the_sync_capability_decides_which_notifications_are_sent() {
    let cases: [(Option<Value>, &[&str]); 10] = [
        (None, &["didOpen", "didChange full", "didClose"]),
        (Some(json!(0)), &[]),
        (
            Some(json!(1)),
            &["didOpen", "didChange full", "didSave", "didClose"],
        ),
        (
            Some(json!(2)),
            &["didOpen", "didChange ranges", "didSave", "didClose"],
        ),
        (
            Some(json!({"openClose": true, "change": 2, "save": true})),
            &["didOpen", "didChange ranges", "didSave", "didClose"],
        ),
        (
            Some(incremental()),
            &["didOpen", "didChange ranges", "didSave text", "didClose"],
        ),
        (
            Some(json!({"openClose": true, "change": 1, "save": false})),
            &["didOpen", "didChange full", "didClose"],
        ),
        (Some(json!({"openClose": true})), &["didOpen", "didClose"]),
        (
            Some(json!({"openClose": true, "change": 0, "save": {}})),
            &["didOpen", "didSave", "didClose"],
        ),
        (Some(json!({})), &[]),
    ];

    for (sync, expected) in cases {
        let (mut session, _dir, mut commands) =
            Session::ready(sync.clone(), &[("main.go", "package main\n")]);
        commands.extend(session.press("Ahi\x1b"));
        commands.extend(session.elapse());
        commands.extend(session.press(":w\n:bd\n"));

        let sent: Vec<String> = notifications(&commands)
            .into_iter()
            .map(|(method, params)| match method.as_str() {
                "didChange" => {
                    let changes = params["contentChanges"].as_array().expect("changes");
                    if changes.iter().all(|change| change.get("range").is_some()) {
                        "didChange ranges".to_string()
                    } else {
                        assert_eq!(changes, &[json!({"text": "package mainhi\n"})]);
                        "didChange full".to_string()
                    }
                }
                "didSave" if params.get("text").is_some() => "didSave text".to_string(),
                _ => method,
            })
            .collect();
        assert_eq!(sent, expected, "{sync:?}");
    }
}

#[test]
fn a_ready_server_receives_each_document_with_its_current_text_and_language() {
    let dir = TempDir::new();
    let mut session = Session::new(&dir.0);
    let c = dir.file("main.c", "int main;\n");
    let cpp = dir.file("lib.cpp", "int lib;\n");
    session.open(&c);
    session.open(&cpp);
    assert!(session.press("A // 未保存\x1b").is_empty());
    assert!(session.timers.is_empty());

    let commands = session.make_ready(Some(incremental()));

    let opened: Vec<Value> = notifications(&commands)
        .into_iter()
        .map(|(_, params)| params["textDocument"].clone())
        .collect();
    let document = |path: &Path, language: &str, text: &str| {
        let uri = file_uri(&path.canonicalize().unwrap());
        json!({"uri": uri, "languageId": language, "version": 1, "text": text})
    };
    assert_eq!(
        opened,
        [
            document(&c, "c", "int main;\n"),
            document(&cpp, "cpp", "int lib; // 未保存\n"),
        ]
    );
    assert!(session.elapse().is_empty());
}

#[test]
fn incremental_changes_use_utf16_positions_in_the_text_before_each_edit() {
    let (mut session, _dir, _) =
        Session::ready(Some(incremental()), &[("main.go", "😀日本x\n次の行\n")]);
    let changes = |session: &mut Session, keys: &str| {
        session.press(keys);
        only(&session.elapse(), "didChange")["contentChanges"].clone()
    };

    // 「😀」はUTF-16で2単位になる。
    assert_eq!(
        changes(&mut session, "$x"),
        json!([range((0, 4), (0, 5), "")])
    );
    assert_eq!(
        changes(&mut session, "0liあ👍\x1b"),
        json!([range((0, 2), (0, 2), "あ"), range((0, 3), (0, 3), "👍")])
    );
    assert_eq!(
        changes(&mut session, "dd"),
        json!([range((0, 0), (1, 0), "")])
    );
}

#[test]
fn line_breaks_of_a_crlf_file_are_sent_as_crlf() {
    let (mut session, _dir, commands) =
        Session::ready(Some(incremental()), &[("main.go", "ab\r\ncd\r\n")]);
    let mut server = Server::default();
    server.receive(&commands);

    session.press("ox\x1b");
    let commands = session.elapse();

    assert_eq!(
        only(&commands, "didChange")["contentChanges"],
        json!([range((0, 2), (0, 2), "\r\n"), range((1, 0), (1, 0), "x")])
    );
    server.receive(&commands);
    assert_eq!(server.text(&session.uri()), "ab\r\nx\r\ncd\r\n");
}

#[test]
fn every_edit_path_keeps_the_server_text_identical() {
    let source = "package main\n\nfunc 挨拶() {\n\tprintln(\"😀👨‍👩‍👧 こんにちは\")\n}\n";
    for (text, eol) in [
        (source.to_string(), "\n"),
        (source.replace('\n', "\r\n"), "\r\n"),
    ] {
        let (mut session, _dir, commands) =
            Session::ready(Some(incremental()), &[("main.go", &text)]);
        let mut server = Server::default();
        server.receive(&commands);

        for keys in [
            "jjAあ\x1b",
            "ggdd",
            "p",
            "u",
            "u",
            "\x12",
            "\x12",
            "Gohello 🎉\x1b",
            "ciwワールド\x1b",
            ".",
            "kyyp",
            "0xxx",
            "O// コメント\x1b",
            ">>",
            "ggVjjd",
            "u",
            "i\t絵文字\x08\x08\n\x1b",
        ] {
            let revision = session.ws.document().revision();
            server.receive(&session.press(keys));
            assert_ne!(
                session.ws.document().revision(),
                revision,
                "{keys:?} did not edit"
            );
            server.receive(&session.elapse());
            assert_eq!(
                server.text(&session.uri()),
                session.text() + eol,
                "{keys:?}"
            );
        }

        // 送る前に編集を重ねても、順に適用すれば同じ本文になる。
        server.receive(&session.press("ggOa\x1bjddGp0x"));
        server.receive(&session.press("u"));
        server.receive(&session.elapse());
        assert_eq!(server.text(&session.uri()), session.text() + eol);
    }
}

#[test]
fn a_formatted_result_is_sent_as_a_change_even_when_it_splits_a_crlf() {
    let (mut session, _dir, commands) = Session::ready(
        Some(incremental()),
        &[("main.go", "a := 1\r\nb := 2\nc := 3\n")],
    );
    let mut server = Server::default();
    server.receive(&commands);
    session.press(":fmt\n");
    let (request, document, revision) = session.formats.remove(0);

    session.ws.handle_event(WorkspaceEvent::DocumentFormatted {
        request,
        document,
        revision,
        result: Ok("a := 1\nb := 2\nc := 3\n".to_string()),
    });
    session.drive();
    let commands = session.elapse();

    // LSPの位置は `\r` と `\n` の間を表せないため、改行の全体を置き換える。
    assert_eq!(
        only(&commands, "didChange")["contentChanges"],
        json!([range((0, 6), (1, 0), "\n")])
    );
    server.receive(&commands);
    assert_eq!(server.text(&session.uri()), session.text() + "\n");
    for keys in ["u", "\x12"] {
        server.receive(&session.press(keys));
        server.receive(&session.elapse());
        assert_eq!(
            server.text(&session.uri()),
            session.text() + "\n",
            "{keys:?}"
        );
    }
}

#[test]
fn ime_preedit_is_not_sent_until_it_is_committed() {
    let (mut session, _dir, commands) =
        Session::ready(Some(incremental()), &[("main.go", "// \n")]);
    let mut server = Server::default();
    server.receive(&commands);
    session.press("A");

    session.ws.ime_replace_and_mark_text(None, "にほん", None);
    assert!(session.drive().is_empty());
    assert!(session.timers.is_empty());

    session.ws.ime_replace_text(None, "日本");
    session.drive();
    let commands = session.elapse();

    assert_eq!(
        only(&commands, "didChange")["contentChanges"],
        json!([range((0, 3), (0, 3), "日本")])
    );
    server.receive(&commands);
    assert_eq!(server.text(&session.uri()), "// 日本\n");
}

#[test]
fn changes_wait_for_the_latest_timer_of_the_document() {
    let (mut session, _dir, _) = Session::ready(Some(incremental()), &[("main.go", "x\n")]);
    type_keys(&mut session.ws, "ia");
    let effects = session.ws.take_effects();
    let schedule = effects
        .into_iter()
        .find(|effect| matches!(effect, WorkspaceEffect::ScheduleLspSync { .. }))
        .expect("a sync timer");
    let document = session.ws.document().id();
    assert_eq!(schedule.slot(), Some(TaskSlot::LspSync(document)));
    let Some(WorkspaceEvent::LspSyncDue {
        request: first,
        document: due,
    }) = schedule.run()
    else {
        panic!("the timer reports that it is due");
    };
    assert_eq!(due, document);
    assert!(session.press("b\x1b").is_empty());
    let (latest, _) = *session.timers.last().expect("a newer timer");
    assert!(latest > first);

    session.ws.handle_event(WorkspaceEvent::LspSyncDue {
        request: first,
        document,
    });
    assert!(session.drive().is_empty());

    let commands = session.elapse();
    let params = only(&commands, "didChange");
    assert_eq!(params["textDocument"]["version"], json!(2));
    assert_eq!(params["contentChanges"].as_array().map(Vec::len), Some(2));
}

#[test]
fn flushing_sends_the_unsent_changes_without_waiting() {
    let (mut session, _dir, _) = Session::ready(Some(incremental()), &[("main.go", "x\n")]);
    session.press("Ay\x1b");

    session.ws.flush_lsp_changes(session.ws.document().id());

    let commands = session.drive();
    only(&commands, "didChange");
    assert!(session.elapse().is_empty());
}

#[test]
fn saving_sends_the_unsent_changes_before_did_save() {
    let (mut session, _dir, _) =
        Session::ready(Some(incremental()), &[("main.go", "package main\n")]);

    let commands = session.press("Ax\x1b:w\n");

    assert_eq!(methods(&commands), ["didChange", "didSave"]);
    assert_eq!(
        notifications(&commands)[1].1["text"],
        json!("package mainx\n")
    );
    assert!(session.elapse().is_empty());
}

#[test]
fn write_and_quit_sends_the_changes_the_save_and_then_the_close() {
    let (mut session, _dir, _) =
        Session::ready(Some(incremental()), &[("a.go", "a\n"), ("b.go", "b\n")]);

    let commands = session.press("Ax\x1b:wq\n");

    assert_eq!(methods(&commands), ["didChange", "didSave", "didClose"]);
}

#[test]
fn reloading_from_disk_sends_the_whole_text() {
    let (mut session, dir, commands) =
        Session::ready(Some(incremental()), &[("main.go", "package main\n")]);
    let mut server = Server::default();
    server.receive(&commands);
    fs::write(dir.0.join("main.go"), "package other // 外部の変更\n").unwrap();

    session.ws.check_external_changes();
    session.drive();
    let commands = session.elapse();

    assert_eq!(
        only(&commands, "didChange")["contentChanges"],
        json!([{"text": "package other // 外部の変更\n"}])
    );
    server.receive(&commands);

    // 送る前の編集は、全文に含まれる。
    fs::write(dir.0.join("main.go"), "package third\n").unwrap();
    server.receive(&session.press(":e\nA!\x1b"));
    let commands = session.elapse();
    assert_eq!(
        only(&commands, "didChange")["contentChanges"],
        json!([{"text": "package third!\n"}])
    );
    server.receive(&commands);
    assert_eq!(server.text(&session.uri()), session.text() + "\n");
}

#[test]
fn saving_a_new_buffer_opens_it_and_writing_a_copy_keeps_it_open() {
    let dir = TempDir::new();
    let mut session = Session::new(&dir.0);
    let path = dir.0.join("new.go");

    session.press(&format!("ipackage main\x1b:w {}\n", path.display()));
    let commands = session.make_ready(Some(incremental()));

    let opened = only(&commands, "didOpen");
    assert_eq!(opened["textDocument"]["uri"], json!(session.uri()));
    assert_eq!(opened["textDocument"]["text"], json!("package main\n"));

    let copy = dir.0.join("copy.go");
    let commands = session.press(&format!(":w {}\n", copy.display()));
    assert!(commands.is_empty(), "{commands:?}");
    assert!(copy.exists());
}

#[cfg(unix)]
#[test]
fn a_save_that_resolves_to_another_file_closes_the_old_uri_and_opens_the_new_one() {
    let dir = TempDir::new();
    let a = dir.file("a.go", "a\n");
    let b = dir.file("b.go", "b\n");
    let link = dir.0.join("link.go");
    std::os::unix::fs::symlink(&a, &link).unwrap();
    let mut session = Session::new(&dir.0);
    session.open(&link);
    session.make_ready(Some(incremental()));
    fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(&b, &link).unwrap();

    let mut commands = session.press("Ax\x1b:w!\n");
    // 使う文書がルートの解決を待つ間にサーバーが停止するため、起動し直してから開く。
    session.message(response(request_id(&commands, "shutdown"), Value::Null));
    only_started(&session.exit());
    commands.extend(session.make_ready(Some(incremental())));

    let uri = |path: &Path| json!(file_uri(&path.canonicalize().unwrap()));
    let sent: Vec<(String, Value)> = notifications(&commands)
        .into_iter()
        .filter(|(method, _)| method.starts_with("did"))
        .map(|(method, params)| (method, params["textDocument"]["uri"].clone()))
        .collect();
    let expected = [("didChange", &a), ("didClose", &a), ("didOpen", &b)]
        .map(|(method, path)| (method.to_string(), uri(path)));
    assert_eq!(sent, expected);
}

#[test]
fn only_closing_the_last_view_closes_the_document_and_drops_unsent_changes() {
    let (mut session, _dir, _) =
        Session::ready(Some(incremental()), &[("a.go", "a\n"), ("b.go", "b\n")]);
    let uri = session.uri();
    session.ws.add_view(session.ws.document().id());
    session.press("Ax\x1b");

    assert!(session.press(":bd\n").is_empty());
    let commands = session.press(":bd!\n");

    assert_eq!(
        only(&commands, "didClose"),
        json!({"textDocument": {"uri": uri}})
    );
    assert!(session.elapse().is_empty());
}

#[test]
fn a_restarted_server_reopens_every_document_with_its_unsaved_text() {
    let (mut session, _dir, commands) =
        Session::ready(Some(incremental()), &[("a.go", "a\n"), ("b.go", "b\n")]);
    let mut server = Server::default();
    server.receive(&commands);
    server.receive(&session.press("Ab\x1b"));
    server.receive(&session.elapse());
    // 未送信の変更が残った状態で終了する。
    server.receive(&session.press("Ac\x1b"));

    let crash = session.exit();
    assert_eq!(summary(&crash), ["start gopls"]);
    assert!(session.press("Ad\x1b").is_empty());
    assert!(session.elapse().is_empty());
    let commands = session.make_ready(Some(incremental()));

    let reopened = |commands: &[LspCommand]| -> Vec<(Value, Value)> {
        notifications(commands)
            .into_iter()
            .map(|(method, params)| {
                assert_eq!(method, "didOpen");
                let document = &params["textDocument"];
                (document["version"].clone(), document["text"].clone())
            })
            .collect()
    };
    let expected = [(json!(1), json!("a\n")), (json!(1), json!("bbcd\n"))];
    assert_eq!(reopened(&commands), expected);
    let mut server = Server::default();
    server.receive(&commands);
    server.receive(&session.press("Ae\x1b"));
    server.receive(&session.elapse());
    assert_eq!(server.text(&session.uri()), "bbcde\n");

    let commands = session.press(":lsp-restart\n");
    assert_eq!(summary(&commands), ["shutdown", "stop"]);
    session.message(response(request_id(&commands, "shutdown"), Value::Null));
    only_started(&session.exit());
    let commands = session.make_ready(Some(incremental()));
    let expected = [(json!(1), json!("a\n")), (json!(1), json!("bbcde\n"))];
    assert_eq!(reopened(&commands), expected);
}

#[test]
fn edits_made_while_saving_are_sent_after_the_did_save_of_the_written_text() {
    for include_text in [false, true] {
        let sync = json!({"openClose": true, "change": 2, "save": {"includeText": include_text}});
        let (mut session, dir, opened) = Session::ready(Some(sync), &[("main.go", "x\n")]);
        let mut server = Server::default();
        server.receive(&opened);
        session.hold_saves = true;

        let mut commands = session.press("Aa\x1b:w\n");
        commands.extend(session.press("Ab\x1b"));
        commands.extend(session.elapse());
        commands.extend(session.complete_saves());
        commands.extend(session.elapse());

        assert_eq!(methods(&commands), ["didChange", "didSave", "didChange"]);
        server.receive(&commands);
        let disk = fs::read_to_string(dir.0.join("main.go")).unwrap();
        assert_eq!(disk, "xa\n");
        assert_eq!(server.saved, [disk.as_str()]);
        assert_eq!(server.text(&session.uri()), "xab\n");
        let text = notifications(&commands)[1].1.get("text").cloned();
        assert_eq!(text, include_text.then(|| json!(disk)));
    }
}

#[test]
fn a_save_queued_behind_another_sends_its_changes_between_the_two_did_saves() {
    let (mut session, _dir, opened) = Session::ready(Some(incremental()), &[("main.go", "x\n")]);
    let mut server = Server::default();
    server.receive(&opened);
    session.hold_saves = true;

    let mut commands = session.press(":w\nAy\x1b:w\n");
    commands.extend(session.complete_saves());
    commands.extend(session.complete_saves());

    assert_eq!(methods(&commands), ["didSave", "didChange", "didSave"]);
    server.receive(&commands);
    assert_eq!(server.saved, ["x\n", "xy\n"]);
}

#[test]
fn a_save_sends_no_did_save_once_the_server_has_newer_text() {
    let (mut session, _dir, _) = Session::ready(Some(incremental()), &[("main.go", "x\n")]);
    session.hold_saves = true;
    session.press(":w\nAy\x1b");

    // 定義ジャンプなどは、保存中でも最新の本文を送る。
    session.ws.flush_lsp_changes(session.ws.document().id());
    let mut commands = session.drive();
    commands.extend(session.complete_saves());

    assert_eq!(methods(&commands), ["didChange"]);
}

#[test]
fn edits_made_during_a_failed_save_are_sent_without_did_save() {
    let (mut session, dir, _) = Session::ready(Some(incremental()), &[("main.go", "x\n")]);
    session.hold_saves = true;
    session.press(":w\nAy\x1b");
    fs::write(dir.0.join("main.go"), "external\n").unwrap();

    let mut commands = session.complete_saves();
    commands.extend(session.elapse());

    assert_eq!(methods(&commands), ["didChange"]);
}

#[test]
fn a_server_that_becomes_ready_during_a_save_gets_did_save_only_for_the_written_text() {
    let cases: [(&str, &[&str]); 2] = [("", &["didOpen", "didSave"]), ("Ay\x1b", &["didOpen"])];
    for (keys, expected) in cases {
        let dir = TempDir::new();
        let mut session = Session::new(&dir.0);
        session.open(&dir.file("main.go", "x\n"));
        session.hold_saves = true;
        session.press(":w\n");
        session.press(keys);

        let mut commands = session.make_ready(Some(incremental()));
        commands.extend(session.complete_saves());

        assert_eq!(methods(&commands), expected, "{keys:?}");
    }
}

#[test]
fn saving_through_another_spelling_of_the_own_file_sends_the_changes_and_did_save() {
    let (mut session, dir, _) = Session::ready(Some(incremental()), &[("main.go", "x\n")]);
    fs::create_dir(dir.0.join("sub")).unwrap();
    let alias = dir.0.join("sub/../main.go");

    let commands = session.press(&format!("Ay\x1b:w {}\n", alias.display()));

    assert_eq!(methods(&commands), ["didChange", "didSave"]);
}

#[test]
fn the_synced_text_ends_with_the_line_break_that_the_file_is_saved_with() {
    for source in ["ab\n", "ab\r\n"] {
        let (mut session, dir, opened) =
            Session::ready(Some(incremental()), &[("main.go", source)]);
        let mut server = Server::default();
        server.receive(&opened);
        assert_eq!(server.text(&session.uri()), source);

        session.press("Ac\x1b");
        let commands = session.elapse();
        assert!(only(&commands, "didChange")["contentChanges"][0]["range"].is_object());
        server.receive(&commands);
        server.receive(&session.press(":w\n"));

        let disk = fs::read_to_string(dir.0.join("main.go")).unwrap();
        assert_eq!(server.saved, [disk.as_str()], "{source:?}");
        assert_eq!(server.text(&session.uri()), disk);
    }
}

#[test]
fn the_final_line_break_follows_whether_an_empty_file_has_text() {
    let (mut session, dir, opened) = Session::ready(Some(incremental()), &[("main.go", "")]);
    let mut server = Server::default();
    server.receive(&opened);
    assert_eq!(server.text(&session.uri()), "");

    for (keys, expected) in [
        ("ix\x1b", "x\n"),
        ("dd", ""),
        ("u", "x\n"),
        // 1回の送信の中で空になって戻る。
        ("ddiy\x1b", "y\n"),
        ("dd", ""),
    ] {
        server.receive(&session.press(keys));
        server.receive(&session.elapse());
        assert_eq!(server.text(&session.uri()), expected, "{keys:?}");
    }
    server.receive(&session.press(":w\n"));
    assert_eq!(server.saved, [""]);
    assert_eq!(fs::read_to_string(dir.0.join("main.go")).unwrap(), "");
}

#[test]
fn files_without_a_final_line_break_or_with_only_one_are_synced_as_saved() {
    for (source, keys, expected) in [
        ("ab", "Ac\x1b", "abc"),
        ("ab", "dd", ""),
        ("\n", "ix\x1b", "x\n"),
        ("\n", "ix\x1bx", "\n"),
    ] {
        let (mut session, dir, opened) =
            Session::ready(Some(incremental()), &[("main.go", source)]);
        let mut server = Server::default();
        server.receive(&opened);
        assert_eq!(server.text(&session.uri()), source);

        server.receive(&session.press(keys));
        server.receive(&session.elapse());
        assert_eq!(server.text(&session.uri()), expected, "{source:?} {keys:?}");
        server.receive(&session.press(":w\n"));
        assert_eq!(server.saved, [expected]);
        assert_eq!(fs::read_to_string(dir.0.join("main.go")).unwrap(), expected);
    }
}

/// 文書の通知を、メソッド名とURIの組にする。
#[cfg(unix)]
fn document_uris(commands: &[LspCommand]) -> Vec<(String, Value)> {
    notifications(commands)
        .into_iter()
        .map(|(method, params)| (method, params["textDocument"]["uri"].clone()))
        .collect()
}

/// `link.go` が `a.go` を指す状態で、`others` と `link.go` を順に開く。
#[cfg(unix)]
fn linked(others: &[&str]) -> (Session, TempDir, Vec<LspCommand>) {
    let dir = TempDir::new();
    let a = dir.file("a.go", "a\n");
    dir.file("b.go", "b\n");
    dir.file("c.go", "c\n");
    let link = dir.0.join("link.go");
    std::os::unix::fs::symlink(&a, &link).unwrap();
    let mut session = Session::new(&dir.0);
    for name in others {
        session.open(&dir.0.join(name));
    }
    session.open(&link);
    let opened = session.make_ready(Some(incremental()));
    (session, dir, opened)
}

#[cfg(unix)]
fn repoint(dir: &TempDir, target: &str) {
    let link = dir.0.join("link.go");
    fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(dir.0.join(target), &link).unwrap();
}

#[cfg(unix)]
fn uri_in(dir: &TempDir, name: &str) -> Value {
    json!(file_uri(&dir.0.join(name).canonicalize().unwrap()))
}

#[cfg(unix)]
#[test]
fn reloading_a_repointed_link_closes_the_old_uri_without_sending_it_the_new_text() {
    // `c.go` は、サーバーを停止させないために開く。
    let (mut session, dir, _) = linked(&["c.go"]);
    repoint(&dir, "b.go");

    let mut commands = session.press(":e!\n");
    commands.extend(session.elapse());

    let expected = [("didClose", "a.go"), ("didOpen", "b.go")]
        .map(|(method, name)| (method.to_string(), uri_in(&dir, name)));
    assert_eq!(document_uris(&commands), expected);
}

#[cfg(unix)]
#[test]
fn a_document_that_comes_to_share_a_uri_is_opened_after_the_other_is_closed() {
    let (mut session, dir, opened) = linked(&["c.go", "b.go"]);
    let mut server = Server::default();
    server.receive(&opened);
    repoint(&dir, "b.go");

    let commands = session.press(":e!\n");
    assert_eq!(
        document_uris(&commands),
        [("didClose".to_string(), uri_in(&dir, "a.go"))]
    );
    server.receive(&commands);
    assert!(session.press("Ax\x1b").is_empty());
    assert!(session.elapse().is_empty());

    // `b.go` のタブへ移って閉じる。
    let commands = session.press(":bp\n:bd\n");
    let expected = ["didClose", "didOpen"].map(|method| (method.to_string(), uri_in(&dir, "b.go")));
    assert_eq!(document_uris(&commands), expected);
    server.receive(&commands);
    assert_eq!(server.text(&session.uri()), "bx\n");
}
