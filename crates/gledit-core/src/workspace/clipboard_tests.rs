//! レジスタとシステムクリップボードの連動（ADR-0013）の振る舞い。

use super::Workspace;
use super::editing_tests::type_keys;
use super::lifecycle_tests::{status, text};
use crate::{VimMode, WorkspaceEffect};

/// UIの代わりにクリップボードの内容を保持して、キーを1つずつ処理する前に同期する。
struct Editor {
    ws: Workspace,
    clipboard: Option<String>,
}

impl Editor {
    fn new(text: &str) -> Self {
        Self {
            ws: Workspace::from_text(text),
            clipboard: None,
        }
    }

    fn copy_elsewhere(&mut self, text: &str) {
        self.clipboard = Some(text.to_string());
    }

    /// UIがウィンドウのフォーカスを得たときの同期。
    fn activate(&mut self) {
        self.ws.sync_system_clipboard(self.clipboard.as_deref());
    }

    fn press(&mut self, keys: &str) {
        for key in keys.chars() {
            self.ws.sync_system_clipboard(self.clipboard.as_deref());
            type_keys(&mut self.ws, &key.to_string());
            self.run_effects();
        }
    }

    fn run_effects(&mut self) {
        for effect in self.ws.take_effects() {
            match effect {
                WorkspaceEffect::WriteClipboard(text) => self.clipboard = Some(text),
                effect => self.ws.handle_event(effect.run().expect("an event")),
            }
        }
    }

    fn text(&self) -> String {
        text(&self.ws)
    }

    fn clipboard(&self) -> Option<&str> {
        self.clipboard.as_deref()
    }
}

#[test]
fn yanks_are_copied_to_the_system_clipboard() {
    for (keys, copied) in [
        ("yw", "one "),
        ("yy", "one two\n"),
        ("vey", "one"),
        ("Vy", "one two\n"),
    ] {
        let mut editor = Editor::new("one two\nthree");
        editor.press(keys);
        assert_eq!(editor.clipboard(), Some(copied), "{keys}");
    }
}

#[test]
fn a_charwise_visual_yank_keeps_the_line_break_of_an_empty_line() {
    for (keys, copied) in [("vjy", "abc\n\n"), ("jvy", "\n")] {
        let mut editor = Editor::new("abc\n\nghi");
        editor.press(keys);
        assert_eq!(editor.clipboard(), Some(copied), "{keys}");
    }

    let mut editor = Editor::new("abc\n\nghi");
    editor.press("vj");
    editor.ws.copy_selection();
    editor.run_effects();
    assert_eq!(editor.clipboard(), Some("abc\n\n"));
}

#[test]
fn deletes_and_changes_leave_the_system_clipboard_alone() {
    for keys in ["dd", "dw", "x", "ciwz\x1b", "ved", "Vc\x1b"] {
        let mut editor = Editor::new("one two\nthree");
        editor.copy_elsewhere("kept");
        editor.press(keys);
        assert_eq!(editor.clipboard(), Some("kept"), "{keys}");
    }
}

#[test]
fn ddp_and_xp_paste_the_deleted_text_even_after_copying_elsewhere() {
    let mut editor = Editor::new("ab\ncd");
    editor.copy_elsewhere("outside");

    editor.press("ddp");
    assert_eq!(editor.text(), "cd\nab");

    editor.press("xp");
    assert_eq!(editor.text(), "cd\nba");

    editor.press("\"+p");
    assert_eq!(editor.text(), "cd\nbaoutside");
}

#[test]
fn text_cleared_from_the_clipboard_is_not_pasted_and_the_deleted_line_remains() {
    let mut editor = Editor::new("ab\ncd");
    editor.press("dd");
    editor.copy_elsewhere("secret");
    editor.activate();
    editor.clipboard = None;

    editor.press("p");
    assert_eq!(editor.text(), "cd\nab");

    editor.press("\"+p");
    assert_eq!(editor.text(), "cd\nab");
    assert_eq!(status(&editor.ws), "Clipboard is empty");
}

#[test]
fn p_pastes_text_copied_elsewhere_since_the_last_use() {
    let mut editor = Editor::new("ab");
    editor.copy_elsewhere("X");
    editor.press("p");
    assert_eq!(editor.text(), "aXb");

    editor.press("x");
    editor.copy_elsewhere("line\r\nnext\r\n");
    editor.press("p");
    assert_eq!(editor.text(), "ab\nline\nnext");

    editor.press("ggp");
    assert_eq!(editor.text(), "ab\nline\nnext\nline\nnext");
}

#[test]
fn copied_line_breaks_take_the_line_ending_of_the_document() {
    let mut editor = Editor::new("a\r\nb");
    editor.copy_elsewhere("x\ny");
    editor.press("p");
    assert_eq!(editor.text(), "ax\r\ny\r\nb");

    let mut editor = Editor::new("a\r\nb");
    editor.press("yy");
    assert_eq!(editor.clipboard(), Some("a\n"));
}

#[test]
fn the_plus_and_star_registers_always_use_the_system_clipboard() {
    for register in ["\"+", "\"*"] {
        let mut editor = Editor::new("ab\ncd\nef");
        editor.press(&format!("{register}dd"));
        assert_eq!(editor.clipboard(), Some("ab\n"), "{register}");

        editor.copy_elsewhere("zz\n");
        editor.press("dd");
        editor.press(&format!("{register}p"));
        assert_eq!(editor.text(), "ef\nzz", "{register}");

        editor.press(&format!("{register}P"));
        assert_eq!(editor.text(), "ef\nzz\nzz", "{register}");

        for (keys, copied) in [("yy", "zz\n"), ("x", "z"), ("cwq\x1b", "z")] {
            editor.press(&format!("{register}{keys}"));
            assert_eq!(editor.clipboard(), Some(copied), "{register}{keys}");
        }
    }
}

#[test]
fn a_register_prefix_combines_with_counts_and_dot_repeat() {
    let mut editor = Editor::new("a\nb\nc\nd");
    editor.press("2\"+dd");
    assert_eq!(editor.clipboard(), Some("a\nb\n"));

    editor.press("\"+1dd.");
    assert_eq!(editor.clipboard(), Some("d\n"));

    editor.copy_elsewhere("y");
    editor.press("\"+p");
    editor.copy_elsewhere("z");
    editor.press(".");
    assert_eq!(editor.text(), "yz");
}

#[test]
fn a_register_given_to_dot_replaces_the_register_of_the_repeated_edit() {
    for register in ["\"+", "\"*"] {
        let mut editor = Editor::new("abcd");
        editor.press("x");
        editor.press(&format!("{register}."));
        assert_eq!(editor.clipboard(), Some("b"), "{register}");

        editor.press(".");
        assert_eq!(editor.clipboard(), Some("c"), "{register}");
        assert_eq!(editor.text(), "d", "{register}");
    }

    let mut editor = Editor::new("ab");
    editor.copy_elsewhere("Z");
    editor.press("xp");
    editor.press("\"+.");
    assert_eq!(editor.text(), "baZ");
}

#[test]
fn an_empty_clipboard_is_reported_and_leaves_the_text_alone() {
    for keys in ["\"+p", "v\"+p"] {
        let mut editor = Editor::new("ab");
        editor.press("yl");
        editor.clipboard = None;
        editor.press(keys);
        assert_eq!(editor.text(), "ab", "{keys}");
        assert_eq!(status(&editor.ws), "Clipboard is empty", "{keys}");
        assert_eq!(editor.ws.vim().mode(), VimMode::Normal, "{keys}");
    }
}

#[test]
fn visual_p_replaces_the_selection_and_keeps_what_it_replaced_in_the_editor_only() {
    let mut editor = Editor::new("one two");
    editor.press("yiww");
    editor.press("vep");
    assert_eq!(editor.text(), "one one");
    assert_eq!(editor.clipboard(), Some("one"));

    editor.press("$p");
    assert_eq!(editor.text(), "one onetwo");
}

#[test]
fn visual_paste_covers_charwise_and_linewise_selections() {
    for (text, keys, expected) in [
        ("ab\ncd", "yyjVp", "ab\nab"),
        ("ab\ncd", "yljVp", "ab\na"),
        ("abc\nxy", "jyy kvlp", "abc"),
        ("ab cd", "yiwwvlP", "ab ab"),
    ] {
        let keys = keys.replace(' ', "");
        let mut editor = Editor::new(text);
        editor.press(&keys);
        if keys.contains("yykvl") {
            assert_eq!(editor.text(), "\nxy\nc\nxy", "{keys}");
        } else {
            assert_eq!(editor.text(), expected, "{keys}");
        }
    }
}

#[test]
fn visual_clipboard_operators_and_dot_repeat() {
    let mut editor = Editor::new("abcdef");
    editor.press("vl\"+d");
    assert_eq!(editor.clipboard(), Some("ab"));
    assert_eq!(editor.text(), "cdef");

    editor.copy_elsewhere("Z");
    editor.press("vl\"+p");
    assert_eq!(editor.text(), "Zef");

    editor.press("l.");
    assert_eq!(editor.text(), "ZZ");

    editor.press("vh\"+y");
    assert_eq!(editor.clipboard(), Some("ZZ"));
}

#[test]
fn cmd_c_copies_the_visual_selection_and_returns_to_normal_mode() {
    let mut editor = Editor::new("abc def");
    editor.press("wve");

    editor.ws.copy_selection();
    editor.run_effects();

    assert_eq!(editor.clipboard(), Some("def"));
    assert_eq!(editor.ws.vim().mode(), VimMode::Normal);
    assert_eq!(editor.ws.view().selection().head.0, 4);
    editor.press("0P");
    assert_eq!(editor.text(), "defabc def");

    editor.copy_elsewhere("kept");
    editor.ws.copy_selection();
    editor.run_effects();
    assert_eq!(editor.clipboard(), Some("kept"));
}
