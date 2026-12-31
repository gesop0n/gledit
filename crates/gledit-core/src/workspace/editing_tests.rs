use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use super::Workspace;
use crate::vim::{KeyCode, KeyEvent, VimMode, VimOutcome};
use crate::{ByteOffset, DiffLineKind, Point, WorkspaceEffect, WorkspaceEvent};

/// Feeds keys the way the GPUI adapter does: printable characters that Vim defers to the input
/// method arrive as committed text. `\x1b` is Esc, `\n` Enter, `\t` Tab, `\x08` Backspace and
/// `\x12` Ctrl+R.
pub(super) fn press(session: &mut Workspace, keys: &str) {
    for ch in keys.chars() {
        type_key(session, ch);
        run_effects(session);
    }
}

/// [`press`] と同じキー入力を送るが、外部処理は実行せず保留する。
pub(super) fn type_keys(session: &mut Workspace, keys: &str) {
    for ch in keys.chars() {
        type_key(session, ch);
    }
}

fn type_key(session: &mut Workspace, ch: char) {
    let key = match ch {
        '\x1b' => KeyEvent::escape(),
        '\n' => KeyEvent::enter(),
        '\t' => KeyEvent::tab(),
        '\x08' => KeyEvent::backspace(),
        '\x12' => KeyEvent::ctrl_char('r'),
        _ => KeyEvent::new(KeyCode::Char(ch), Default::default()),
    };
    if session.handle_key(key) == VimOutcome::ExpectTextInput {
        session.commit_text_input(&ch.to_string());
    }
}

/// UIの代わりに、要求された外部処理を順にすべて実行する。
pub(super) fn run_effects(session: &mut Workspace) {
    loop {
        let effects = session.take_effects();
        if effects.is_empty() {
            break;
        }
        for effect in effects {
            if let Some(event) = effect.run() {
                session.handle_event(event);
            }
        }
    }
}

/// 行の差分の取得にだけ `marks` を返して、要求がなくなるまで処理する。
pub(super) fn run_with_line_marks(ws: &mut Workspace, marks: &BTreeMap<usize, DiffLineKind>) {
    loop {
        let effects = ws.take_effects();
        if effects.is_empty() {
            break;
        }
        for effect in effects {
            let event = match effect {
                WorkspaceEffect::LoadDocumentDiff {
                    request,
                    document,
                    path,
                    ..
                } => Some(WorkspaceEvent::DocumentDiffLoaded {
                    request,
                    document,
                    path,
                    result: Ok(marks.clone()),
                }),
                effect => effect.run(),
            };
            if let Some(event) = event {
                ws.handle_event(event);
            }
        }
    }
}

pub(super) fn open(path: &Path, line: Option<usize>, column: Option<usize>) -> Workspace {
    let mut session = Workspace::new();
    session.open_path(path, line, column);
    run_effects(&mut session);
    assert!(session.file().is_some(), "{:?}", session.status_message());
    session
}

fn check_external_change(session: &mut Workspace) {
    session.check_external_changes();
    run_effects(session);
}

fn save(session: &mut Workspace, force: bool) {
    session.save(force);
    run_effects(session);
}

fn session(text: &str, keys: &str) -> Workspace {
    let mut session = Workspace::from_text(text);
    press(&mut session, keys);
    session
}

fn text(session: &Workspace) -> String {
    let buf = session.document().buffer();
    buf.slice_to_string(ByteOffset::ZERO..buf.byte_len())
}

fn cursor(session: &Workspace) -> usize {
    session.view().selection().head.0
}

pub(super) struct TempDir(pub(super) PathBuf);

impl TempDir {
    pub(super) fn new() -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "gledit-session-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    pub(super) fn file(&self, name: &str, content: &str) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, content).unwrap();
        path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn ciw_with_japanese_ime_undo_and_dot_repeat_work_end_to_end() {
    let mut session = Workspace::from_text("hello world");

    // `ciw` deletes "hello" and enters Insert mode.
    press(&mut session, "ciw");
    assert_eq!(session.vim().mode(), VimMode::Insert);
    assert_eq!(text(&session), " world");

    // IME composing does not mutate the document, and Esc during composition stays in Insert.
    session.update_composition("にほんご", 0..12);
    assert_eq!(text(&session), " world");
    assert_eq!(
        session.handle_key(KeyEvent::escape()),
        VimOutcome::PassToIme
    );
    assert_eq!(session.vim().mode(), VimMode::Insert);

    // Commit Japanese text and leave Insert mode.
    session.commit_text_input("日本語");
    press(&mut session, "\x1b");
    assert_eq!(session.vim().mode(), VimMode::Normal);
    assert_eq!(text(&session), "日本語 world");

    // Single `u` restores "hello world" cleanly.
    press(&mut session, "u");
    assert_eq!(text(&session), "hello world");
    assert!(!session.document().is_dirty());

    // Redo, jump to "world" with `w`, and press `.` to replace "world" with "日本語".
    press(&mut session, "\x12w.");
    assert_eq!(text(&session), "日本語 日本語");
}

#[test]
fn external_change_reloads_when_clean_and_flags_conflict_when_dirty() {
    let dir = TempDir::new();
    let path = dir.file("note.txt", "line1\nline2\n");

    let mut session = open(&path, Some(2), Some(1));
    assert_eq!(
        session
            .document()
            .buffer()
            .byte_to_point(session.view().selection().head),
        Point::new(1, 0)
    );

    // Clean buffer auto-reloads on focus check, without rewinding the revision.
    let revision = session.document().revision();
    fs::write(&path, "updated1\nupdated2\n").unwrap();
    check_external_change(&mut session);
    assert_eq!(text(&session), "updated1\nupdated2");
    assert!(session.document().revision() > revision);
    assert!(!session.has_external_conflict());

    // Dirty buffer flags conflict instead of overwriting user's unsaved edit.
    press(&mut session, "x");
    assert!(session.document().is_dirty());
    fs::write(&path, "from-agent\n").unwrap();
    check_external_change(&mut session);
    assert!(session.has_external_conflict());
    assert!(text(&session).starts_with("updated1"));

    // Normal `:w` refuses to overwrite; `:w!` forces save.
    save(&mut session, false);
    assert!(session.status_message().unwrap().contains("save aborted"));
    assert!(session.document().is_dirty());
    assert_eq!(fs::read_to_string(&path).unwrap(), "from-agent\n");
    save(&mut session, true);
    assert!(!session.has_external_conflict());
    assert!(!session.document().is_dirty());
}

#[test]
fn deleted_file_is_reported_and_only_recreated_with_force() {
    let dir = TempDir::new();
    let path = dir.file("note.txt", "content");
    let mut session = open(&path, None, None);

    fs::remove_file(&path).unwrap();
    check_external_change(&mut session);
    assert!(session.has_external_conflict());
    assert!(session.status_message().unwrap().contains("deleted"));

    press(&mut session, ":w\n");
    assert!(!path.exists());
    assert!(session.status_message().unwrap().contains("deleted"));

    press(&mut session, ":w!\n");
    assert_eq!(fs::read_to_string(&path).unwrap(), "content");
    assert!(!session.has_external_conflict());
}

#[test]
fn new_file_saves_without_force_and_is_not_reported_as_deleted() {
    let dir = TempDir::new();
    let path = dir.0.join("new.txt");
    let mut session = open(&path, None, None);

    check_external_change(&mut session);
    assert!(!session.has_external_conflict());
    press(&mut session, "ihi\x1b:w\n");
    assert_eq!(fs::read_to_string(&path).unwrap(), "hi\n");
    assert!(session.file().unwrap().existed_on_disk);
}

#[test]
fn saving_during_insert_mode_splits_undo_at_the_save_point() {
    let dir = TempDir::new();
    let path = dir.file("note.txt", "base");
    let mut session = open(&path, None, None);

    press(&mut session, "A1");
    save(&mut session, false);
    assert!(!session.document().is_dirty());
    press(&mut session, "23\x1b");
    assert!(session.document().is_dirty());

    // Everything typed after the save is one unit, and undoing it returns to the saved state.
    press(&mut session, "u");
    assert_eq!(text(&session), "base1");
    assert!(!session.document().is_dirty());
    press(&mut session, "u");
    assert_eq!(text(&session), "base");
}

#[test]
fn failed_save_during_insert_mode_does_not_split_the_undo_unit() {
    let dir = TempDir::new();
    let path = dir.file("note.txt", "base");
    let mut session = open(&path, None, None);

    press(&mut session, "A1");
    fs::write(&path, "changed elsewhere").unwrap();
    save(&mut session, false);
    assert!(session.status_message().unwrap().contains("save aborted"));
    press(&mut session, "2\x1bu");
    assert_eq!(text(&session), "base");
}

#[test]
fn reload_during_insert_mode_still_groups_typing_into_one_undo_unit() {
    let dir = TempDir::new();
    let path = dir.file("note.txt", "old");
    let mut session = open(&path, None, None);

    press(&mut session, "i");
    fs::write(&path, "new content").unwrap();
    check_external_change(&mut session);
    press(&mut session, "ab\x1bu");
    assert_eq!(text(&session), "new content");
}

#[test]
fn quitting_is_refused_while_there_are_unsaved_changes() {
    let mut session = Workspace::from_text("abc");
    assert!(session.request_quit());

    // Uncommitted Insert-mode typing already counts.
    press(&mut session, "iz");
    assert!(!session.request_quit());
    assert!(session.status_message().unwrap().contains("Unsaved"));

    press(&mut session, "\x1b:q\n");
    assert!(!session.should_quit());
    press(&mut session, ":");
    assert!(!session.request_quit());
    assert_eq!(session.vim().mode(), VimMode::Normal);
    press(&mut session, ":q!\n");
    assert!(session.should_quit());
}

#[test]
fn directory_argument_is_kept() {
    let session = Workspace::new_in_directory(Path::new("/some/project"));
    assert_eq!(
        session.working_directory(),
        Some(Path::new("/some/project"))
    );
    assert!(session.status_message().unwrap().contains("/some/project"));
}

#[test]
fn linewise_delete_yank_and_paste_handle_the_last_line() {
    let s = session("a\nb\nc", "Gddp");
    assert_eq!((text(&s).as_str(), cursor(&s)), ("a\nb\nc", 4));

    let s = session("a\r\nb", "yyGp");
    assert_eq!((text(&s).as_str(), cursor(&s)), ("a\r\nb\r\na", 6));

    let s = session("a\nb", "Gyy2p");
    assert_eq!((text(&s).as_str(), cursor(&s)), ("a\nb\nb\nb", 4));

    let s = session("a\r\nb", "Gdd");
    assert_eq!((text(&s).as_str(), cursor(&s)), ("a", 0));

    let s = session("a\nb", "GyyggP");
    assert_eq!((text(&s).as_str(), cursor(&s)), ("b\na\nb", 0));

    // An empty line is still something to paste.
    let s = session("x\n\ny", "jyyp");
    assert_eq!(text(&s), "x\n\n\ny");
}

#[test]
fn linewise_change_keeps_line_breaks_and_repeats_the_same_number_of_lines() {
    let mut s = session("one\ntwo\nthree\nfour", "2ccX\x1b");
    assert_eq!(text(&s), "X\nthree\nfour");
    press(&mut s, "j.");
    assert_eq!(text(&s), "X\nX");

    let mut s = session("one\r\ntwo\r\nthree", "VcX\x1b");
    assert_eq!(text(&s), "X\r\ntwo\r\nthree");
    press(&mut s, "j.");
    assert_eq!(text(&s), "X\r\nX\r\nthree");

    let s = session("a\nb\nc", "VjcX\x1b");
    assert_eq!(text(&s), "X\nc");

    let s = session("a\nb", "GVd");
    assert_eq!(text(&s), "a");

    let s = session("a\nb\nc\nd", "cjX\x1b");
    assert_eq!(text(&s), "X\nc\nd");
}

#[test]
fn operators_respect_linewise_and_inclusive_motions() {
    let cases = [
        ("1\n2\n3\n4", "dj", "3\n4"),
        ("1\n2\n3\n4", "jjdk", "1\n4"),
        ("1\n2\n3", "djp", "3\n1\n2"),
        ("a\nb\nc", "jdG", "a"),
        ("a\nb\nc", "jdgg", "c"),
        ("abcabc", "dtc", "cabc"),
        ("abcabc", "dfc", "abc"),
        ("abcabc", "d2fc", ""),
        ("ab", "dtb", "b"),
        ("foo bar", "de", " bar"),
        ("hello\nx", "lld$", "he\nx"),
        ("abc", "lldFa", "c"),
        ("abc", "lldTa", "ac"),
    ];
    for (input, keys, expected) in cases {
        assert_eq!(text(&session(input, keys)), expected, "{input:?} {keys}");
    }
}

#[test]
fn failed_change_stays_in_normal_mode_and_keeps_the_previous_dot_repeat() {
    for (keys, rest) in [
        ("cfz", "bcd"),
        ("ctz", "bcd"),
        ("cj", "bcd"),
        ("ck", "bcd"),
        ("ch", "bcd"),
        ("dfz", "bcd"),
        // Nothing to paste.
        ("\"+P", "bcd"),
    ] {
        let mut s = session("abcd", "x");
        press(&mut s, keys);
        assert_eq!(s.vim().mode(), VimMode::Normal, "{keys}");
        assert!(!s.document().history().has_open_transaction(), "{keys}");
        assert_eq!(text(&s), rest, "{keys}");
        press(&mut s, ".");
        assert_eq!(text(&s), "cd", "{keys} then `.`");
    }
}

#[test]
fn dot_repeat_replays_enter_and_tab_once() {
    let mut s = session("", "ia\nb\tc\x1b");
    assert_eq!(text(&s), "a\nb   c");
    press(&mut s, ".");
    assert_eq!(text(&s), "a\nb   a\nb   cc");
}

#[test]
fn dot_repeat_replays_backspace() {
    // Backspace over text typed in the same insert session.
    let mut s = session("xyz", "A12\x083\x1b");
    assert_eq!(text(&s), "xyz13");
    press(&mut s, ".");
    assert_eq!(text(&s), "xyz1313");

    // Backspace reaching text that existed before.
    let mut s = session("hello world", "A\x08\x08!\x1b");
    assert_eq!(text(&s), "hello wor!");
    press(&mut s, ".");
    assert_eq!(text(&s), "hello wo!");

    let mut s = session("aa bb cc", "wciw\x08X\x1b");
    assert_eq!(text(&s), "aaX cc");
    press(&mut s, "w.");
    assert_eq!(text(&s), "aaXX");
}

#[test]
fn paste_places_the_same_cursor_after_redo() {
    for (input, keys) in [("abc", "ylp"), ("a\nb", "yyp"), ("  ab\nc", "yyjP")] {
        let mut s = session(input, keys);
        let (pasted, at) = (text(&s), cursor(&s));
        press(&mut s, "u\x12");
        assert_eq!((text(&s), cursor(&s)), (pasted, at), "{input:?} {keys}");
    }
}

#[test]
fn dot_repeats_paste_and_visual_edits_instead_of_an_older_delete() {
    let mut s = session("ab", "xp");
    assert_eq!(text(&s), "ba");
    press(&mut s, ".");
    assert_eq!(text(&s), "baa");

    let mut s = session("abcdefgh", "xvld");
    assert_eq!(text(&s), "defgh");
    press(&mut s, ".");
    assert_eq!(text(&s), "fgh");

    let mut s = session("abcdef", "vlcZ\x1b");
    assert_eq!(text(&s), "Zcdef");
    press(&mut s, "l.");
    assert_eq!(text(&s), "ZZef");

    let mut s = session("1\n2\n3\n4\n5", "Vjd");
    assert_eq!(text(&s), "3\n4\n5");
    press(&mut s, ".");
    assert_eq!(text(&s), "5");
    press(&mut s, "u");
    assert_eq!(text(&s), "3\n4\n5");

    // Yanking leaves the recorded edit alone.
    let mut s = session("abcd", "xvy.");
    assert_eq!(text(&s), "cd");
    press(&mut s, "yl.");
    assert_eq!(text(&s), "d");
}

#[test]
fn charwise_visual_edits_include_the_line_break_of_an_empty_line() {
    for (input, keys, expected) in [
        ("abc\n\nghi", "vjd", "ghi"),
        ("abc\n\nghi", "jvd", "abc\nghi"),
        ("abc\n\nghi", "jvkd", "ghi"),
        ("abc\r\n\r\nghi", "vjd", "ghi"),
        ("abc\n\nghi", "vjcZ\x1b", "Zghi"),
        // 末尾の空の行には改行がない。
        ("abc\n", "jvd", "abc\n"),
    ] {
        assert_eq!(text(&session(input, keys)), expected, "{input:?} {keys:?}");
    }
}

#[test]
fn dot_repeat_of_a_visual_edit_with_a_line_break_covers_an_area_of_the_same_size() {
    // 空の行で選んだ1文字分は、ほかの行でも1文字分になる。
    let mut s = session("\nhello\n\nx", "vd.");
    assert_eq!(text(&s), "ello\n\nx");
    press(&mut s, "j.");
    assert_eq!(text(&s), "ello\nx");

    let s = session("ab\n\ncd\nef", "vjd.");
    assert_eq!(text(&s), "f");

    // 末尾の空の行まで選んだ削除は、直前の行の改行まで繰り返す。
    for input in ["one\ntwo\n", "one\r\ntwo\r\n"] {
        let s = session(input, "jvjdk.");
        assert_eq!(text(&s), "", "{input:?}");
    }
}

#[test]
fn edits_that_change_nothing_do_not_create_history() {
    for keys in ["d0", "i\x08\x1b", "a\x1b"] {
        let s = session("abc", keys);
        assert!(!s.document().history().can_undo(), "{keys:?}");
        assert!(!s.document().is_dirty(), "{keys:?}");
        assert_eq!(s.document().revision().0, 0, "{keys:?}");
    }
}

#[test]
fn word_motions_and_objects_keep_grapheme_clusters_together() {
    // Decomposed é and が.
    let s = session("e\u{301}e\u{301} foo", "e");
    assert_eq!(cursor(&s), "e\u{301}".len());
    let s = session("e\u{301} foo", "w");
    assert_eq!(cursor(&s), "e\u{301} ".len());
    let s = session("e\u{301} foo", "wb");
    assert_eq!(cursor(&s), 0);

    let s = session("か\u{3099}き くけ", "diw");
    assert_eq!(text(&s), " くけ");
    let s = session("か\u{3099}き くけ", "lciwX\x1b");
    assert_eq!(text(&s), "X くけ");
    let s = session("e\u{301}-x", "daw");
    assert_eq!(text(&s), "-x");

    // Motions cross lines, including CRLF. `w` and `b` stop on an empty line, `e` does not.
    let mut s = session("ab\r\n\r\n  cd ef", "w");
    assert_eq!(cursor(&s), "ab\r\n".len());
    press(&mut s, "w");
    assert_eq!(cursor(&s), "ab\r\n\r\n  ".len());
    press(&mut s, "b");
    assert_eq!(cursor(&s), "ab\r\n".len());
    press(&mut s, "b");
    assert_eq!(cursor(&s), 0);
    press(&mut s, "ee");
    assert_eq!(cursor(&s), "ab\r\n\r\n  c".len());
}

#[test]
fn ime_ranges_refer_to_the_document_with_the_preedit_spliced_in() {
    // `𠮷` takes two UTF-16 units.
    let mut s = session("𠮷野", "A");
    s.ime_replace_and_mark_text(None, "か", None);
    assert_eq!(s.ime_marked_range(), Some(3..4));
    assert_eq!(s.ime_selected_range(), (4..4, false));
    assert_eq!(s.ime_text_len_utf16(), 4);
    assert_eq!(s.ime_text_for_range(0..4).unwrap().0, "𠮷野か");
    assert_eq!(s.ime_line_column(3), (0, "𠮷野".len()));

    s.ime_replace_and_mark_text(Some(3..4), "かん", Some(1..2));
    assert_eq!(s.ime_marked_range(), Some(3..5));
    assert_eq!(s.ime_selected_range(), (4..5, false));
    assert_eq!(text(&s), "𠮷野");

    // The explicit range starts before the preedit.
    s.ime_replace_and_mark_text(Some(2..5), "缶", None);
    assert_eq!(s.ime_text_for_range(0..3).unwrap().0, "𠮷缶");
    assert_eq!(text(&s), "𠮷野");

    s.ime_replace_text(None, "缶詰");
    assert_eq!(text(&s), "𠮷缶詰");
    assert_eq!(s.ime_marked_range(), None);
    assert_eq!(s.ime_selected_range(), (4..4, false));
}

#[test]
fn ime_commit_honors_an_explicit_replacement_range() {
    let mut s = session("abc", "A");
    s.ime_replace_text(Some(1..3), "日本");
    assert_eq!(text(&s), "a日本");
    assert_eq!(cursor(&s), "a日本".len());

    // Press-and-hold accent menu: replace the character just typed, then repeat it.
    let mut s = session("", "ie");
    s.ime_replace_text(Some(0..1), "é");
    press(&mut s, "\x1b.");
    assert_eq!(text(&s), "éé");

    // A range elsewhere while composing keeps the old preedit as text.
    let mut s = session("abcd", "i");
    s.ime_replace_and_mark_text(None, "X", None);
    s.ime_replace_and_mark_text(Some(3..4), "Y", None);
    assert_eq!(text(&s), "Xabcd");
    s.ime_replace_text(None, "Y");
    assert_eq!(text(&s), "XabYd");
}

#[test]
fn command_line_composition_stays_out_of_the_document() {
    let mut s = session("abc", ":");
    s.ime_replace_and_mark_text(None, "わ", None);
    assert_eq!(s.command_line_text(), "わ");
    assert!(s.view().composition().is_none());
    assert!(s.composition().is_some());
    assert_eq!(s.ime_marked_range(), Some(0..1));
    assert_eq!(s.ime_text_len_utf16(), 1);
    assert_eq!(s.ime_text_for_range(0..1).unwrap().0, "わ");
    assert_eq!(s.ime_line_column(1), (0, "わ".len()));
    assert_eq!(s.handle_key(KeyEvent::enter()), VimOutcome::PassToIme);
    assert_eq!(s.vim().mode(), VimMode::Command);

    s.ime_replace_text(None, "wq");
    assert_eq!(s.vim().command_buffer(), "wq");
    s.ime_replace_text(Some(1..2), "!");
    assert_eq!(s.vim().command_buffer(), "w!");
    assert_eq!(s.ime_selected_range(), (2..2, false));

    // Pasted line breaks do not split the command line.
    s.commit_text_input("\r\nx");
    assert_eq!(s.command_line_text(), "w!  x");
    assert_eq!(text(&s), "abc");
    assert!(!s.document().is_dirty());
}

#[test]
fn delete_word_stops_at_the_end_of_the_line() {
    let cases = [
        ("foo\n  bar", "dw", "\n  bar"),
        ("foo\r\n  bar", "dw", "\r\n  bar"),
        ("foo bar\nbaz", "wdw", "foo \nbaz"),
        ("foo   \nbar", "dw", "\nbar"),
        ("foo bar", "dw", "bar"),
        ("foo bar", "wdw", "foo "),
        // Only the last word of a count keeps to its line.
        ("one two\nthree", "2dw", "\nthree"),
        ("one two\nthree four", "wd2w", "one four"),
        // An empty line is a word.
        ("a\n\nb", "jdw", "a\nb"),
        ("a\n\nb", "2dw", "b"),
        ("foo bar\n\nbaz", "w2dw", "foo \nbaz"),
        ("foo\n\nbar", "dw", "\n\nbar"),
        // Other exclusive motions that end in the first column keep the line break as well.
        ("foo bar\nbaz", "jdb", "foo \nbaz"),
        ("  foo\nbar", "jdb", "bar"),
    ];
    for (input, keys, expected) in cases {
        assert_eq!(text(&session(input, keys)), expected, "{input:?} {keys}");
    }

    let mut s = session("aa bb\n  cc dd\nee", "wdw");
    assert_eq!(text(&s), "aa \n  cc dd\nee");
    press(&mut s, "j^w.");
    assert_eq!(text(&s), "aa \n  cc \nee");

    let s = session("foo\n  bar", "ywP");
    assert_eq!(text(&s), "foofoo\n  bar");
}

#[test]
fn change_word_keeps_the_blanks_after_the_word() {
    let cases = [
        ("foo bar", "cwX\x1b", "X bar"),
        // At the end of a word only that character changes.
        ("foo bar", "llcwX\x1b", "foX bar"),
        ("a b c", "2cwX\x1b", "X c"),
        ("a b c", "c2wX\x1b", "X c"),
        ("foo.bar", "cwX\x1b", "X.bar"),
        ("foo\n  bar", "cwX\x1b", "X\n  bar"),
        // On a blank it covers the blanks up to the next word.
        ("foo   bar", "lllcwX\x1b", "fooXbar"),
        ("foo  \nbar", "lllcwX\x1b", "fooX\nbar"),
        ("a\n\nb", "jcwX\x1b", "a\nX\nb"),
    ];
    for (input, keys, expected) in cases {
        assert_eq!(text(&session(input, keys)), expected, "{input:?} {keys}");
    }

    let mut s = session("foo bar baz", "cwX\x1b");
    press(&mut s, "w.");
    assert_eq!(text(&s), "X X baz");

    let mut s = session("a b c d", "2cwX\x1b");
    press(&mut s, "w.");
    assert_eq!(text(&s), "X X");
}

#[test]
fn counted_capital_g_goes_to_that_line() {
    let numbered = (1..=12)
        .map(|line| format!("  {line}"))
        .collect::<Vec<_>>()
        .join("\n");
    let line_of = |s: &Workspace| {
        s.document()
            .buffer()
            .byte_to_point(s.view().selection().head)
    };

    let mut s = session(&numbered, "10G");
    assert_eq!(line_of(&s), Point::new(9, 2));
    press(&mut s, "1G");
    assert_eq!(line_of(&s), Point::new(0, 2));
    press(&mut s, "G");
    assert_eq!(line_of(&s), Point::new(11, 2));
    press(&mut s, "999G");
    assert_eq!(line_of(&s), Point::new(11, 2));

    assert_eq!(text(&session("1\n2\n3\n4", "d2G")), "3\n4");
    assert_eq!(text(&session("1\n2\n3\n4", "Gd2G")), "1");
    assert_eq!(text(&session("1\n2\n3\n4", "jdG")), "1");
    assert_eq!(text(&session("1\n2\n3\n4", "V3Gd")), "4");
    let s = session(&numbered, "d10G");
    assert_eq!(text(&s), "  11\n  12");

    // Dot repeat goes to the same line number again.
    let mut s = session("1\n2\n3\n4\n5", "d2G");
    press(&mut s, ".");
    assert_eq!(text(&s), "5");
}

#[test]
fn counted_word_objects() {
    let cases = [
        ("foo bar baz", "d2iw", "bar baz"),
        ("foo bar baz", "d3iw", " baz"),
        ("foo bar baz", "d2aw", "baz"),
        ("foo bar baz", "2daw", "baz"),
        ("foo bar baz", "c2iwX\x1b", "Xbar baz"),
        ("foo bar baz", "wd2aw", "foo"),
        ("foo\n  bar", "d2iw", "bar"),
        ("foo\nbar baz", "d2aw", "baz"),
        // Blanks before the word are taken, unless they are the indentation.
        ("a foo", "wdaw", "a"),
        ("  foo", "wdaw", "  "),
        // On blanks, `aw` covers them and the next word.
        ("a   foo b", "ldaw", "a b"),
        // There are not that many objects.
        ("foo", "d2iw", "foo"),
        ("foo bar", "d3aw", "foo bar"),
    ];
    for (input, keys, expected) in cases {
        assert_eq!(text(&session(input, keys)), expected, "{input:?} {keys}");
    }

    let mut s = session("a b c d e", "d2aw");
    press(&mut s, ".");
    assert_eq!(text(&s), "e");
}

#[test]
fn final_line_break_of_a_file_is_not_an_extra_line() {
    let dir = TempDir::new();
    // (file, keys, saved file)
    let cases = [
        ("a\nb\n", "Gdd", "a\n"),
        ("a\r\nb\r\n", "Gdd", "a\r\n"),
        ("a\nb", "Gdd", "a"),
        ("a\nb\n", "Goc\x1b", "a\nb\nc\n"),
        ("a\r\nb\r\n", "Goc\x1b", "a\r\nb\r\nc\r\n"),
        ("a\nb", "Goc\x1b", "a\nb\nc"),
        ("a\nb\n", "Gyyp", "a\nb\nb\n"),
        ("a\n", "dd", ""),
        ("", "", ""),
        ("", "ix\x1b", "x\n"),
        ("\n", "", "\n"),
        ("\n", "ix\x1b", "x\n"),
    ];
    for (content, keys, saved) in cases {
        let path = dir.file("case.txt", content);
        let mut s = open(&path, None, None);
        press(&mut s, keys);
        press(&mut s, ":w\n");
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            saved,
            "{content:?} {keys:?}"
        );
        assert!(!s.document().is_dirty(), "{content:?} {keys:?}");
        // Saving again changes nothing.
        press(&mut s, ":w\n");
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            saved,
            "{content:?} {keys:?}"
        );
    }

    let path = dir.file("note.txt", "a\nb\n");
    let mut s = open(&path, None, None);
    assert_eq!(s.document().buffer().line_count(), 2);
    press(&mut s, "G");
    assert_eq!(cursor(&s), 2);
}

#[test]
fn unnamed_buffer_takes_the_path_it_is_written_to() {
    let dir = TempDir::new();

    // `gle <directory>`: relative paths are resolved against that directory.
    let mut s = Workspace::new_in_directory(&dir.0);
    press(&mut s, "ihi\x1b:w my note.txt\n");
    let path = dir.0.join("my note.txt");
    assert_eq!(fs::read_to_string(&path).unwrap(), "hi\n");
    assert_eq!(s.file().unwrap().path, path);
    assert!(!s.document().is_dirty());
    // From now on a plain `:w` works.
    press(&mut s, "A!\x1b:w\n");
    assert_eq!(fs::read_to_string(&path).unwrap(), "hi!\n");

    // An existing file is only replaced with `!`.
    let taken = dir.file("taken.txt", "keep me");
    let mut s = Workspace::from_text("new");
    press(&mut s, &format!(":w {}\n", taken.display()));
    assert_eq!(fs::read_to_string(&taken).unwrap(), "keep me");
    assert!(s.status_message().unwrap().contains("add !"));
    assert!(s.file().is_none());
    press(&mut s, &format!(":wq {}\n", taken.display()));
    assert!(!s.should_quit());
    press(&mut s, &format!(":w! {}\n", taken.display()));
    assert_eq!(fs::read_to_string(&taken).unwrap(), "new\n");
    assert_eq!(s.file().unwrap().path, taken);

    let mut s = Workspace::new_in_directory(&dir.0);
    press(&mut s, "ibye\x1b:wq bye.txt\n");
    assert_eq!(fs::read_to_string(dir.0.join("bye.txt")).unwrap(), "bye\n");
    assert!(s.should_quit());

    // A failed write leaves the buffer unnamed and unsaved.
    let mut s = Workspace::new_in_directory(&dir.0);
    press(&mut s, "ix\x1b:wq missing/x.txt\n");
    assert!(s.file().is_none());
    assert!(s.document().is_dirty());
    assert!(!s.should_quit());
}

#[test]
fn writing_a_named_buffer_elsewhere_keeps_its_own_file() {
    let dir = TempDir::new();
    let own = dir.file("own.txt", "a\r\nb\r\n");
    let copy = dir.0.join("copy.txt");
    let mut s = open(&own, None, None);
    press(&mut s, "x");

    press(&mut s, &format!(":wq {}\n", copy.display()));
    assert_eq!(fs::read_to_string(&copy).unwrap(), "\r\nb\r\n");
    assert_eq!(fs::read_to_string(&own).unwrap(), "a\r\nb\r\n");
    assert_eq!(s.file().unwrap().path, own);
    assert!(s.document().is_dirty());
    assert!(!s.should_quit());

    // Naming the buffer's own file is a normal save.
    press(&mut s, &format!(":w {}\n", own.display()));
    assert_eq!(fs::read_to_string(&own).unwrap(), "\r\nb\r\n");
    assert!(!s.document().is_dirty());

    // The same holds for a new file that does not exist yet.
    let new = dir.0.join("new.txt");
    let mut s = open(&new, None, None);
    let spelled_differently = dir.0.join(".").join("new.txt");
    press(
        &mut s,
        &format!("iz\x1b:w {}\n", spelled_differently.display()),
    );
    assert!(!s.document().is_dirty());
    assert_eq!(s.file().unwrap().path, new);
}
