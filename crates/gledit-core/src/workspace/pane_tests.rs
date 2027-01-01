//! 画面分割、ペインの移動と閉鎖、ペインをまたぐ編集の追従（ADR-0021）の振る舞い。

use std::fs;
use std::path::Path;

use super::Workspace;
use super::editing_tests::{TempDir, open, press, run_effects, run_with_line_diff, type_keys};
use super::lifecycle_tests::{deliver, edit, open_all, perform, point, read, status, text, titles};
use crate::search::SEARCH_MATCH_LIMIT;
use crate::{
    BackgroundKind, ByteOffset, DIFF_LINE_LIMIT, DiffLineKind, DisplayColumn, KeyEvent, PaneId,
    PaneTree, Point, SplitAxis, TextStyleKind, TokenKind, ViewId, VimMode, VisibleLine,
    WorkspaceEffect, WorkspaceEvent, parse_document_diff,
};

/// `Ctrl+w` に続けて `key` を押す。
fn window(ws: &mut Workspace, key: char) {
    ws.handle_key(KeyEvent::ctrl_char('w'));
    press(ws, &key.to_string());
}

/// 左上から順の、各ペインのタブ名。
fn panes(ws: &Workspace) -> Vec<Vec<String>> {
    ws.pane_tree()
        .panes()
        .into_iter()
        .map(|pane| {
            ws.pane_tab_summaries(pane)
                .unwrap()
                .into_iter()
                .map(|tab| tab.title)
                .collect()
        })
        .collect()
}

/// 左上から順の、各ペインが表示しているタブ名。
fn shown(ws: &Workspace) -> Vec<String> {
    ws.pane_tree()
        .panes()
        .into_iter()
        .map(|pane| {
            ws.pane_tab_summaries(pane)
                .unwrap()
                .into_iter()
                .find(|tab| tab.active)
                .unwrap()
                .title
        })
        .collect()
}

/// アクティブペインが左上から何番目か。
fn focused(ws: &Workspace) -> usize {
    ws.pane_tree()
        .panes()
        .iter()
        .position(|&pane| pane == ws.active_pane())
        .unwrap()
}

fn pane_ids(ws: &Workspace) -> Vec<PaneId> {
    ws.pane_tree().panes()
}

fn numbered(last: usize) -> String {
    (1..=last).map(|n| format!("line {n}\n")).collect()
}

fn line_text(ws: &Workspace, view: ViewId, line: usize) -> String {
    let document = ws.view_by_id(view).unwrap().document_id();
    assert_eq!(document, ws.document().id());
    ws.document().buffer().line_text(line).unwrap().into_owned()
}

/// `view` のカーソルがある行の文字列。
fn cursor_line(ws: &Workspace, view: ViewId) -> String {
    let head = ws.view_by_id(view).unwrap().selection().head;
    line_text(ws, view, ws.document().buffer().byte_to_point(head).line)
}

/// `view` が先頭に表示している行の文字列。
fn top_line(ws: &Workspace, view: ViewId) -> String {
    line_text(ws, view, ws.view_by_id(view).unwrap().scroll_top_line())
}

fn deliver_loads(ws: &mut Workspace, effects: Vec<WorkspaceEffect>) {
    let events: Vec<WorkspaceEvent> = perform(effects);
    deliver(ws, events);
    run_effects(ws);
}

/// `:fmt` を実行し、整形の結果として `formatted` を返す。
fn format_as(ws: &mut Workspace, formatted: &str) {
    type_keys(ws, ":fmt\n");
    let [
        WorkspaceEffect::FormatDocument {
            request,
            document,
            revision,
            ..
        },
    ] = ws.take_effects()[..]
    else {
        panic!("{:?}", ws.status_message());
    };
    ws.handle_event(WorkspaceEvent::DocumentFormatted {
        request,
        document,
        revision,
        result: Ok(formatted.to_string()),
    });
}

/// 左右に分けた2ペインで、同じ文書を表示する。返すのは右（分割元）のビュー。移った先は左。
fn split_in_two(text: &str) -> (Workspace, ViewId) {
    let mut ws = Workspace::from_text(text);
    let original = ws.active_view_id();
    press(&mut ws, ":vsp\n");
    (ws, original)
}

#[test]
fn splitting_without_a_path_copies_the_view_into_a_new_focused_pane_on_the_left_or_above() {
    let mut ws = Workspace::from_text(&numbered(60));
    press(&mut ws, "30Gll");
    ws.scroll_by_lines(20);
    let original = ws.active_view_id();
    let first = ws.active_pane();

    press(&mut ws, ":vsplit\n");

    assert_ne!(ws.active_view_id(), original);
    assert_ne!(ws.active_pane(), first);
    assert_eq!(
        ws.document().id(),
        ws.view_by_id(original).unwrap().document_id()
    );
    assert_eq!(point(&ws), Point::new(29, 2));
    assert_eq!(ws.view().scroll_top_line(), 20);
    assert_eq!(pane_ids(&ws), [ws.active_pane(), first]);
    assert!(matches!(
        ws.pane_tree(),
        PaneTree::Split {
            axis: SplitAxis::Vertical,
            ..
        }
    ));

    press(&mut ws, ":split\n");

    assert_eq!(pane_ids(&ws).len(), 3);
    assert_eq!(focused(&ws), 0);
    let PaneTree::Split { first, .. } = ws.pane_tree() else {
        panic!("{:?}", ws.pane_tree());
    };
    assert!(matches!(
        **first,
        PaneTree::Split {
            axis: SplitAxis::Horizontal,
            ..
        }
    ));
}

#[test]
fn a_new_split_keeps_the_wheel_position_of_the_view_it_copies() {
    for command in [":vsp\n", ":sp\n"] {
        let mut ws = Workspace::from_text(&format!("{}\n", "x".repeat(200)).repeat(60));
        ws.follow_cursor(10, 40);
        ws.scroll_by_lines(20);
        ws.scroll_horizontally_by(30, 10, 40);

        press(&mut ws, command);
        ws.follow_cursor(10, 40);

        assert_eq!(ws.view().scroll_top_line(), 20, "{command:?}");
        assert_eq!(
            ws.view().scroll_left_column(),
            DisplayColumn(30),
            "{command:?}"
        );
    }
}

/// `view` の `(先頭の行, 左端の表示列)`。
fn scroll_of(ws: &Workspace, view: ViewId) -> (usize, usize) {
    let view = ws.view_by_id(view).unwrap();
    (view.scroll_top_line(), view.scroll_left_column().0)
}

/// 200文字の行が60行ある文書で、25行目の61文字目にカーソルを置き、30行と100列の範囲に追従する。
fn cursor_in_a_wide_pane() -> Workspace {
    let mut ws = Workspace::from_text(&format!("{}\n", "x".repeat(200)).repeat(60));
    press(&mut ws, "25G60l");
    ws.follow_cursor(30, 100);
    assert_eq!(scroll_of(&ws, ws.active_view_id()), (0, 0));
    ws
}

/// 1行目が200文字で、`rest` が続く文書を左右に分割し、分割元の非アクティブなビューを
/// 150列目まで横へ送る。表示範囲は、どちらのペインも10行と40列。
fn split_with_a_long_first_line(rest: &str) -> (Workspace, ViewId) {
    let (mut ws, inactive) = split_in_two(&format!("{}\n{rest}", "a".repeat(200)));
    // UIと同じように、分割した直後の表示範囲で両方のビューを確かめる。
    ws.follow_cursor(10, 40);
    ws.clamp_view_scroll_left(inactive, 10, 40);
    ws.scroll_view_by_columns(inactive, 150, 10, 40);
    assert_eq!(scroll_of(&ws, inactive), (0, 150));
    (ws, inactive)
}

#[test]
fn deleting_the_longest_line_pulls_back_the_horizontal_scroll_of_an_inactive_pane() {
    let rest = format!("{}\n", "b".repeat(60)).repeat(5);
    let (mut ws, inactive) = split_with_a_long_first_line(&rest);
    press(&mut ws, "dd");
    ws.follow_cursor(10, 40);
    let selection = ws.view_by_id(inactive).unwrap().selection();
    let focus = ws.active_pane();

    ws.clamp_view_scroll_left(inactive, 10, 40);

    // 残った60文字の行の末尾が、表示範囲の右端に来る位置まで戻る。
    let (_, left) = scroll_of(&ws, inactive);
    assert!((1..60).contains(&left), "{left}");
    ws.scroll_view_by_columns(inactive, 1000, 10, 40);
    assert_eq!(scroll_of(&ws, inactive), (0, left));
    assert_eq!(ws.view_by_id(inactive).unwrap().selection(), selection);
    assert_eq!(ws.active_pane(), focus);
}

#[test]
fn an_inactive_pane_keeps_its_horizontal_scroll_while_the_text_is_unchanged() {
    let (mut ws, inactive) = split_with_a_long_first_line(&"short\n".repeat(30));
    ws.scroll_view_by_lines(inactive, 5);

    ws.clamp_view_scroll_left(inactive, 10, 40);

    assert_eq!(scroll_of(&ws, inactive), (5, 150));
}

#[test]
fn shrinking_an_inactive_pane_pulls_back_its_horizontal_scroll_when_the_long_line_leaves() {
    // 15行目だけが長い。
    let short = "short\n".repeat(14);
    let (mut ws, inactive) = split_in_two(&format!("{short}{}\n{short}", "a".repeat(200)));
    ws.follow_cursor(30, 40);
    ws.clamp_view_scroll_left(inactive, 30, 40);
    ws.scroll_view_by_columns(inactive, 150, 30, 40);
    assert_eq!(scroll_of(&ws, inactive), (0, 150));

    ws.clamp_view_scroll_left(inactive, 10, 40);

    assert_eq!(scroll_of(&ws, inactive), (0, 0));
}

#[test]
fn focusing_a_pane_keeps_a_horizontal_scroll_made_for_a_partly_visible_line() {
    // 10行が欠けずに収まり、11行目が一部だけ見える表示範囲。11行目だけが長い。
    let text = format!("{}{}", "short\n".repeat(10), "a".repeat(200));
    let mut ws = Workspace::from_text(&text);
    let inactive = ws.active_view_id();
    ws.follow_cursor_with_drawn_lines(10, 11, 40);
    press(&mut ws, ":vsp\n");
    ws.follow_cursor_with_drawn_lines(10, 11, 40);
    ws.clamp_view_scroll_left(inactive, 11, 40);
    ws.scroll_view_by_columns(inactive, 150, 11, 40);

    window(&mut ws, 'l');
    assert_eq!(ws.active_view_id(), inactive);
    ws.follow_cursor_with_drawn_lines(10, 11, 40);

    assert_eq!(scroll_of(&ws, inactive), (0, 150));
}

#[test]
fn scrolling_a_view_of_an_inactive_pane_moves_only_its_scroll_position() {
    let dir = TempDir::new();
    let long = dir.file("long.txt", &vec!["x".repeat(100); 60].join("\n"));
    let short = dir.file("short.txt", "short");
    let mut ws = open(&long, None, None);
    let inactive = ws.active_view_id();
    press(&mut ws, &format!(":vsp {}\n", short.display()));
    let active = ws.active_view_id();
    let focus = ws.active_pane();
    let selection = ws.view_by_id(inactive).unwrap().selection();

    ws.scroll_view_by_lines(inactive, 10);
    assert_eq!(scroll_of(&ws, inactive), (10, 0));
    // 右端は、アクティブな文書ではなく、動かすビューが表示する行の長さで決まる。
    ws.scroll_view_by_columns(inactive, 1000, 10, 20);
    assert_eq!(scroll_of(&ws, inactive), (10, 100 + 1 + 5 - 20));
    ws.scroll_view_by_lines(inactive, 1000);
    assert_eq!(scroll_of(&ws, inactive).0, 59);
    ws.scroll_view_by_lines(inactive, -1000);
    ws.scroll_view_by_columns(inactive, -1000, 10, 20);
    assert_eq!(scroll_of(&ws, inactive), (0, 0));

    assert_eq!(ws.view_by_id(inactive).unwrap().selection(), selection);
    assert_eq!(scroll_of(&ws, active), (0, 0));
    assert_eq!(ws.active_pane(), focus);
    assert_eq!(ws.active_view_id(), active);

    window(&mut ws, 'l');
    press(&mut ws, ":q\n");
    ws.scroll_view_by_lines(inactive, 1);
    ws.scroll_view_by_columns(inactive, 1, 10, 20);
    assert_eq!(ws.active_view_id(), active);
}

#[test]
fn a_pane_narrowed_by_a_split_scrolls_to_keep_the_cursor_visible() {
    let mut ws = cursor_in_a_wide_pane();
    let original = ws.active_view_id();

    press(&mut ws, ":vsp\n");
    ws.follow_cursor(30, 40);
    assert_eq!(scroll_of(&ws, ws.active_view_id()), (0, 60 + 1 + 5 - 40));

    press(&mut ws, ":sp\n");
    ws.follow_cursor(10, 40);
    assert_eq!(
        scroll_of(&ws, ws.active_view_id()),
        (24 + 1 - 10, 60 + 1 + 5 - 40)
    );

    // 分割元は、移ったときの狭い範囲に合わせる。
    window(&mut ws, 'l');
    assert_eq!(ws.active_view_id(), original);
    ws.follow_cursor(10, 40);
    assert_eq!(scroll_of(&ws, original), (24 + 1 - 10, 60 + 1 + 5 - 40));
}

#[test]
fn narrowing_a_pane_keeps_a_position_that_was_read_away_from_the_cursor() {
    let mut ws = cursor_in_a_wide_pane();
    ws.scroll_by_lines(40);
    ws.follow_cursor(10, 40);
    assert_eq!(scroll_of(&ws, ws.active_view_id()), (40, 0));

    // 分割元をホイールで動かした後は、カーソルが広い範囲の中でも、狭い範囲の外でも動かさない。
    let mut ws = cursor_in_a_wide_pane();
    let original = ws.active_view_id();
    press(&mut ws, ":sp\n");
    ws.follow_cursor(10, 100);
    ws.scroll_view_by_lines(original, 10);
    window(&mut ws, 'j');
    ws.follow_cursor(10, 100);
    assert_eq!(scroll_of(&ws, original), (10, 0));
}

#[test]
fn ctrl_w_moves_by_the_position_on_screen_and_cycles_through_the_panes() {
    let mut ws = Workspace::from_text("abc");
    window(&mut ws, 'v');
    window(&mut ws, 's');
    let panes = pane_ids(&ws);
    let [top_left, bottom_left, right] = panes[..] else {
        panic!("{panes:?}");
    };
    assert_eq!(ws.active_pane(), top_left);

    for (key, expected) in [
        ('j', bottom_left),
        ('j', bottom_left),
        ('l', right),
        ('l', right),
        ('h', top_left),
        ('h', top_left),
        ('w', bottom_left),
        ('w', right),
        ('w', top_left),
        ('k', top_left),
    ] {
        window(&mut ws, key);
        assert_eq!(ws.active_pane(), expected, "{key}");
    }

    // 2打目は `Ctrl` を押したままでもよい。
    ws.handle_key(KeyEvent::ctrl_char('w'));
    ws.handle_key(KeyEvent::ctrl_char('w'));
    assert_eq!(ws.active_pane(), bottom_left);
}

#[test]
fn escape_or_losing_focus_drops_a_pending_ctrl_w() {
    for cancel in [
        |ws: &mut Workspace| {
            ws.handle_key(KeyEvent::escape());
        },
        |ws: &mut Workspace| ws.on_focus_lost(),
    ] {
        let mut ws = Workspace::from_text("abc");
        ws.handle_key(KeyEvent::ctrl_char('w'));
        cancel(&mut ws);

        press(&mut ws, "v");

        assert_eq!(pane_ids(&ws).len(), 1);
        assert!(matches!(ws.vim().mode(), VimMode::Visual { .. }));
    }
}

#[test]
fn splitting_with_a_path_opens_the_file_only_in_the_new_pane() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a");
    let b = dir.file("b.txt", "b");
    let mut ws = open(&a, None, None);

    press(&mut ws, &format!(":vsp {}\n", b.display()));
    assert_eq!(panes(&ws), [["b.txt"], ["a.txt"]]);
    assert_eq!(focused(&ws), 0);

    press(
        &mut ws,
        &format!(":sp {}\n", dir.0.join("new.txt").display()),
    );
    assert_eq!(panes(&ws), [["new.txt"], ["b.txt"], ["a.txt"]]);
    assert!(status(&ws).starts_with("[New File]"));
}

#[test]
fn splitting_with_an_open_file_shows_the_same_document_at_its_cursor() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "1\n2\n3");
    let b = dir.file("b.txt", "b");
    let mut ws = open_all(&[&a, &b]);
    press(&mut ws, "gt2G");
    press(&mut ws, "gt");

    press(&mut ws, &format!(":vsp {}\n", a.display()));

    assert_eq!(panes(&ws), [vec!["a.txt"], vec!["a.txt", "b.txt"]]);
    assert_eq!(shown(&ws), ["a.txt", "b.txt"]);
    assert_eq!(point(&ws), Point::new(1, 0));
}

#[test]
fn splitting_from_an_untouched_empty_buffer_leaves_it_in_the_original_pane() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a");
    let mut ws = Workspace::new();

    press(&mut ws, &format!(":sp {}\n", a.display()));

    assert_eq!(panes(&ws), [["a.txt"], ["[No Name]"]]);
}

#[cfg(unix)]
#[test]
fn another_spelling_of_an_open_file_shows_that_document_in_the_new_pane() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a");
    let b = dir.file("b.txt", "b");
    std::os::unix::fs::symlink(&a, dir.0.join("link.txt")).unwrap();
    let link = dir.0.join("link.txt");
    for moved_away in [false, true] {
        let mut ws = open_all(&[&a, &b]);

        type_keys(&mut ws, &format!(":vsp {}\n", link.display()));
        let loads = ws.take_effects();
        if moved_away {
            ws.handle_key(KeyEvent::ctrl_char('w'));
            type_keys(&mut ws, "l");
        }
        deliver_loads(&mut ws, loads);

        assert_eq!(panes(&ws), [vec!["a.txt"], vec!["a.txt", "b.txt"]]);
        assert_eq!(focused(&ws), usize::from(moved_away));
    }
}

#[test]
fn a_file_that_cannot_be_read_leaves_the_copied_view_in_the_new_pane() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a");
    fs::create_dir(dir.0.join("folder")).unwrap();
    let mut ws = open(&a, None, None);

    press(
        &mut ws,
        &format!(":vsp {}\n", dir.0.join("folder").display()),
    );

    assert_eq!(panes(&ws), [["a.txt"], ["a.txt"]]);
    assert!(status(&ws).starts_with("Failed to open"), "{}", status(&ws));
}

#[test]
fn a_split_file_that_loads_after_the_user_moved_away_still_fills_its_pane() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a");
    let b = dir.file("b.txt", "b");
    let mut ws = open(&a, None, None);

    type_keys(&mut ws, &format!(":vsp {}\n", b.display()));
    let loads = ws.take_effects();
    ws.handle_key(KeyEvent::ctrl_char('w'));
    type_keys(&mut ws, "l");
    deliver_loads(&mut ws, loads);

    assert_eq!(panes(&ws), [["b.txt"], ["a.txt"]]);
    assert_eq!(focused(&ws), 1);
}

#[test]
fn a_file_that_loads_after_moving_to_another_pane_opens_behind_the_requesting_pane() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a");
    let b = dir.file("b.txt", "b");
    let mut ws = open(&a, None, None);
    press(&mut ws, ":vsp\n");

    type_keys(&mut ws, &format!(":e {}\n", b.display()));
    let loads = ws.take_effects();
    window(&mut ws, 'l');
    deliver_loads(&mut ws, loads);

    assert_eq!(panes(&ws), [vec!["a.txt", "b.txt"], vec!["a.txt"]]);
    assert_eq!(shown(&ws), ["a.txt", "a.txt"]);
    assert_eq!(focused(&ws), 1);
}

#[test]
fn a_file_requested_by_a_closed_pane_is_not_opened() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a");
    let b = dir.file("b.txt", "b");
    let mut ws = open(&a, None, None);

    type_keys(&mut ws, &format!(":vsp {}\n", b.display()));
    let loads = ws.take_effects();
    type_keys(&mut ws, ":q\n");
    deliver_loads(&mut ws, loads);

    assert_eq!(panes(&ws), [["a.txt"]]);
    assert!(!ws.should_quit());
}

/// 未保存の `a.txt` を開いて `:vsp path` を実行し、読み込みの完了前で止める。
fn split_from_unsaved(a: &Path, path: &Path) -> (Workspace, Vec<WorkspaceEffect>) {
    let mut ws = open(a, None, None);
    press(&mut ws, "x");
    type_keys(&mut ws, &format!(":vsp {}\n", path.display()));
    let loads = ws.take_effects();
    (ws, loads)
}

#[test]
fn a_split_file_does_not_replace_the_copy_that_became_the_last_view_of_unsaved_text() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "abc");
    let b = dir.file("b.txt", "b");
    let (mut ws, loads) = split_from_unsaved(&a, &b);
    type_keys(&mut ws, ":only\n");

    deliver_loads(&mut ws, loads);

    assert_eq!(panes(&ws), [["a.txt", "b.txt"]]);
    assert_eq!(shown(&ws), ["b.txt"]);
    press(&mut ws, "gt");
    assert_eq!(text(&ws), "bc");
}

#[test]
fn a_split_file_that_loads_in_a_hidden_pane_keeps_the_last_view_of_unsaved_text() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "abc");
    let b = dir.file("b.txt", "b");
    let (mut ws, loads) = split_from_unsaved(&a, &b);
    window(&mut ws, 'l');
    type_keys(&mut ws, ":bd\n");

    deliver_loads(&mut ws, loads);

    assert_eq!(panes(&ws), [vec!["a.txt", "b.txt"], vec!["[No Name]"]]);
    window(&mut ws, 'h');
    assert_eq!(text(&ws), "bc");
}

#[cfg(unix)]
#[test]
fn another_spelling_of_an_open_file_keeps_the_last_view_of_unsaved_text() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "abc");
    let b = dir.file("b.txt", "b");
    let link = dir.0.join("link.txt");
    std::os::unix::fs::symlink(&b, &link).unwrap();
    let mut ws = open_all(&[&a, &b]);
    press(&mut ws, "gtx");
    type_keys(&mut ws, &format!(":vsp {}\n", link.display()));
    let loads = ws.take_effects();
    window(&mut ws, 'l');
    type_keys(&mut ws, ":bd\n");

    deliver_loads(&mut ws, loads);

    assert_eq!(panes(&ws), [vec!["a.txt", "b.txt"], vec!["b.txt"]]);
    window(&mut ws, 'h');
    assert_eq!(text(&ws), "bc");
}

#[test]
fn a_history_move_is_canceled_when_the_user_moves_to_another_pane() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a");
    let b = dir.file("b.txt", "b");
    let mut ws = open_all(&[&a, &b]);
    press(&mut ws, "gt:bd\n");
    press(&mut ws, ":vsp\n");

    ws.handle_key(KeyEvent::ctrl_char('o'));
    let loads = ws.take_effects();
    window(&mut ws, 'l');
    deliver_loads(&mut ws, loads);

    assert_eq!(panes(&ws), [["b.txt"], ["b.txt"]]);
}

#[test]
fn quitting_closes_the_tab_then_the_pane_and_then_the_app() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a");
    let b = dir.file("b.txt", "b");
    let mut ws = open_all(&[&a, &b]);
    press(&mut ws, ":vsp\n");
    window(&mut ws, 'l');

    press(&mut ws, ":q\n");
    assert_eq!(panes(&ws), [["b.txt"], ["a.txt"]]);
    assert_eq!(focused(&ws), 1);

    window(&mut ws, 'q');
    assert_eq!(panes(&ws), [["b.txt"]]);
    assert_eq!(focused(&ws), 0);
    assert!(!ws.should_quit());

    press(&mut ws, ":q\n");
    assert!(ws.should_quit());
}

#[test]
fn a_closed_pane_hands_the_focus_to_the_pane_that_takes_its_place() {
    let mut ws = Workspace::from_text("abc");
    window(&mut ws, 'v');
    window(&mut ws, 's');
    let panes = pane_ids(&ws);
    let [top_left, bottom_left, right] = panes[..] else {
        panic!("{panes:?}");
    };

    window(&mut ws, 'j');
    window(&mut ws, 'q');
    assert_eq!(ws.active_pane(), top_left);
    assert_eq!(pane_ids(&ws), [top_left, right]);
    assert!(!pane_ids(&ws).contains(&bottom_left));

    window(&mut ws, 'q');
    assert_eq!(ws.active_pane(), right);
}

#[test]
fn an_unsaved_document_is_protected_only_in_its_last_view() {
    let (mut ws, _) = split_in_two("abc");
    press(&mut ws, "x");

    press(&mut ws, ":q\n");
    assert_eq!(pane_ids(&ws).len(), 1);
    assert_eq!(text(&ws), "bc");

    press(&mut ws, ":q\n");
    assert!(!ws.should_quit());
    assert!(
        status(&ws).starts_with("Unsaved changes"),
        "{}",
        status(&ws)
    );
}

#[test]
fn a_pane_that_holds_the_only_view_of_an_unsaved_document_needs_force_to_close() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a");
    let b = dir.file("b.txt", "b");
    let mut ws = open(&a, None, None);
    press(&mut ws, &format!(":vsp {}\n", b.display()));
    press(&mut ws, "x");

    press(&mut ws, ":q\n");
    assert_eq!(panes(&ws), [["b.txt"], ["a.txt"]]);
    assert!(
        status(&ws).starts_with("Unsaved changes"),
        "{}",
        status(&ws)
    );
    window(&mut ws, 'q');
    assert_eq!(pane_ids(&ws).len(), 2);

    press(&mut ws, ":q!\n");
    assert_eq!(panes(&ws), [["a.txt"]]);
    assert_eq!(read(&b), "b");
}

#[test]
fn a_deleted_document_can_be_closed_while_another_pane_shows_it() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a");
    let mut ws = open(&a, None, None);
    press(&mut ws, ":vsp\n");
    fs::remove_file(&a).unwrap();
    ws.check_external_changes();
    run_effects(&mut ws);

    press(&mut ws, ":bd\n");
    assert_eq!(panes(&ws), [["[No Name]"], ["a.txt"]]);
    press(&mut ws, ":q\n");
    assert_eq!(panes(&ws), [["a.txt"]]);
    press(&mut ws, ":q\n");
    assert!(!ws.should_quit());
    assert!(status(&ws).contains("deleted"), "{}", status(&ws));
}

#[test]
fn only_closes_the_other_panes_when_nothing_would_be_lost() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a");
    let b = dir.file("b.txt", "b");
    let mut ws = open(&a, None, None);
    press(&mut ws, &format!(":vsp {}\n", b.display()));
    press(&mut ws, ":sp\n");
    press(&mut ws, "x");
    window(&mut ws, 'l');

    // 未保存のb.txtは、閉じるペインにしかない。
    press(&mut ws, ":only\n");
    assert_eq!(pane_ids(&ws).len(), 3);
    assert_eq!(status(&ws), "Unsaved changes in b.txt (:only! to discard)");
    window(&mut ws, 'o');
    assert_eq!(pane_ids(&ws).len(), 3);

    // 現在のペインにもb.txtのビューがあれば、ほかを閉じても失わない。
    window(&mut ws, 'h');
    press(&mut ws, ":only\n");
    assert_eq!(panes(&ws), [["b.txt"]]);
    assert_eq!(text(&ws), "");
}

#[test]
fn only_with_force_discards_the_documents_of_the_other_panes() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a");
    let b = dir.file("b.txt", "b");
    let mut ws = open(&a, None, None);
    press(&mut ws, &format!(":vsp {}\n", b.display()));
    press(&mut ws, "x");
    window(&mut ws, 'l');

    press(&mut ws, ":only!\n");

    assert_eq!(panes(&ws), [["a.txt"]]);
    assert_eq!(read(&b), "b");
    press(&mut ws, &format!(":e {}\n", b.display()));
    assert_eq!(text(&ws), "b");
}

#[test]
fn only_waits_for_force_while_another_pane_holds_the_only_view_of_a_deleted_file() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a");
    let b = dir.file("b.txt", "b");
    let mut ws = open(&a, None, None);
    press(&mut ws, &format!(":vsp {}\n", b.display()));
    window(&mut ws, 'l');
    fs::remove_file(&b).unwrap();
    ws.check_external_changes();
    run_effects(&mut ws);

    press(&mut ws, ":only\n");

    assert_eq!(status(&ws), "b.txt was deleted on disk (:only! to close)");
    assert_eq!(pane_ids(&ws).len(), 2);
    press(&mut ws, ":only!\n");
    assert_eq!(panes(&ws), [["a.txt"]]);
}

#[test]
fn only_waits_for_force_while_a_document_of_another_pane_is_being_saved() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a");
    let b = dir.file("b.txt", "b");
    let mut ws = open(&a, None, None);
    press(&mut ws, &format!(":vsp {}\n", b.display()));
    press(&mut ws, "x");
    type_keys(&mut ws, ":w\n");
    let saves = ws.take_effects();
    ws.handle_key(KeyEvent::ctrl_char('w'));
    type_keys(&mut ws, "l");

    type_keys(&mut ws, ":only\n");
    assert_eq!(
        status(&ws),
        "Save in progress in b.txt (:only! to close now)"
    );
    type_keys(&mut ws, ":only!\n");
    assert_eq!(panes(&ws), [["a.txt"]]);

    type_keys(&mut ws, ":q\n");
    assert_eq!(status(&ws), "Save in progress; quit after it finishes");
    type_keys(&mut ws, ":q!\n");
    assert!(!ws.should_quit());
    deliver_loads(&mut ws, saves);
    assert!(ws.should_quit());
    assert_eq!(read(&b), "");
}

#[test]
fn write_and_quit_closes_the_pane_before_the_app() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a");
    let b = dir.file("b.txt", "b");
    let mut ws = open(&a, None, None);
    press(&mut ws, &format!(":vsp {}\n", b.display()));

    press(&mut ws, "x:wq\n");

    assert_eq!(read(&b), "");
    assert_eq!(panes(&ws), [["a.txt"]]);
    assert!(!ws.should_quit());
}

#[test]
fn quit_all_with_unsaved_changes_in_another_pane_offers_to_save_all() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a");
    let b = dir.file("b.txt", "b");
    let mut ws = open(&a, None, None);
    press(&mut ws, &format!(":vsp {}\n", b.display()));
    press(&mut ws, "x");
    window(&mut ws, 'l');

    press(&mut ws, ":qa\n");
    assert!(status(&ws).contains(":wqa to save all"), "{}", status(&ws));

    press(&mut ws, ":wqa\n");
    assert!(ws.should_quit());
    assert_eq!(read(&b), "");
}

#[test]
fn edits_above_keep_the_other_pane_on_the_same_text() {
    let (mut ws, other) = split_in_two(&numbered(50));
    window(&mut ws, 'l');
    press(&mut ws, "30Gll");
    ws.scroll_by_lines(20);
    window(&mut ws, 'h');

    press(&mut ws, "ggOinserted\nmore\x1b");
    assert_eq!(cursor_line(&ws, other), "line 30");
    assert_eq!(top_line(&ws, other), "line 21");

    press(&mut ws, "gg3dd");
    press(&mut ws, "jdd");
    assert_eq!(cursor_line(&ws, other), "line 30");
    assert_eq!(top_line(&ws, other), "line 21");
    let other = ws.view_by_id(other).unwrap();
    assert_eq!(
        ws.document()
            .buffer()
            .byte_to_point(other.selection().head)
            .byte_col,
        2
    );
}

#[test]
fn undo_and_redo_move_the_other_panes_cursor_with_the_text() {
    let (mut ws, other) = split_in_two(&numbered(50));
    window(&mut ws, 'l');
    press(&mut ws, "30G");
    ws.scroll_by_lines(20);
    window(&mut ws, 'h');
    press(&mut ws, "ggOone\ntwo\x1b");

    press(&mut ws, "u");
    assert_eq!(cursor_line(&ws, other), "line 30");
    assert_eq!(top_line(&ws, other), "line 21");

    press(&mut ws, "\x12");
    assert_eq!(cursor_line(&ws, other), "line 30");
    assert_eq!(top_line(&ws, other), "line 21");
}

#[test]
fn typing_before_the_cursor_of_the_other_pane_keeps_it_on_the_same_character() {
    let (mut ws, other) = split_in_two("abc日本語");
    window(&mut ws, 'l');
    press(&mut ws, "fe0llll");
    window(&mut ws, 'h');

    press(&mut ws, "iああ\x1b");

    let head = ws.view_by_id(other).unwrap().selection().head;
    assert_eq!(&text(&ws)[head.0..], "本語");
}

#[test]
fn deleting_the_text_under_the_other_panes_cursor_moves_it_to_the_start_of_the_deletion() {
    let (mut ws, other) = split_in_two("one two three");
    window(&mut ws, 'l');
    press(&mut ws, "5l");
    window(&mut ws, 'h');

    press(&mut ws, "wdw");

    assert_eq!(text(&ws), "one three");
    assert_eq!(
        ws.view_by_id(other).unwrap().selection().head,
        ByteOffset(4)
    );
}

#[test]
fn an_edit_in_another_pane_keeps_the_wheel_position_when_returning() {
    let (mut ws, _) = split_in_two(&numbered(60));
    window(&mut ws, 'l');
    ws.follow_cursor(10, 80);
    ws.scroll_by_lines(40);
    window(&mut ws, 'h');
    press(&mut ws, "Onew\x1b");

    window(&mut ws, 'l');
    ws.follow_cursor(10, 80);

    assert_eq!(ws.view().scroll_top_line(), 41);
    assert_eq!(point(&ws), Point::new(1, 0));
}

#[test]
fn formatting_keeps_the_other_pane_on_the_same_text() {
    let dir = TempDir::new();
    let path = dir.file("main.go", &numbered(50));
    let mut ws = open(&path, None, None);
    let original = ws.active_view_id();
    press(&mut ws, "30G");
    ws.scroll_by_lines(20);
    press(&mut ws, ":vsp\ngg");

    format_as(&mut ws, &format!("added\n{}", numbered(50)));

    assert_eq!(cursor_line(&ws, original), "line 30");
    assert_eq!(top_line(&ws, original), "line 21");
}

#[test]
fn undoing_and_redoing_a_format_keeps_the_other_pane_on_the_same_character() {
    // 整形前の本文、カーソルを置くキー、整形の結果、カーソルから後ろに続く文字列。
    let cases = [
        // 変更する行の間に、変更しない行がある。
        (
            "var a=1\nvar middle = 2\nvar b=3",
            "j",
            "var a = 1\nvar middle = 2\nvar b = 3\n",
            "var middle",
        ),
        // 続く行をまとめて変更する。
        (
            "var a=1\nvar middle=2\nvar b=3",
            "j$",
            "var a = 1\nvar middle = 2\nvar b = 3\n",
            "2\n",
        ),
        // 1行を複数の行に分ける。
        (
            "x:=1\nif a {return}\ny:=2",
            "jwww",
            "x := 1\nif a {\n\treturn\n}\ny := 2\n",
            "return",
        ),
        // 字下げと一緒に、行末の文字も削除する。
        (
            "func main() {\n    println(\"hi\");\n}",
            "jw",
            "func main() {\n\tprintln(\"hi\")\n}\n",
            "println",
        ),
        // 行の途中の空白と、行末の文字を変更する。
        (
            "func main() {\n    x:=f(a,b);\n}",
            "jwww",
            "func main() {\n\tx := f(a, b)\n}\n",
            "f(a",
        ),
    ];
    for (content, keys, formatted, rest) in cases {
        let dir = TempDir::new();
        let path = dir.file("main.go", content);
        let mut ws = open(&path, None, None);
        let original = ws.active_view_id();
        press(&mut ws, keys);
        press(&mut ws, ":vsp\n");

        format_as(&mut ws, formatted);

        for key in ["", "u", "\x12"] {
            press(&mut ws, key);
            let head = ws.view_by_id(original).unwrap().selection().head;
            let after_cursor = &text(&ws)[head.0..];
            assert!(
                after_cursor.starts_with(rest),
                "{content:?} {key:?}: {after_cursor:?}"
            );
        }
        assert_eq!(text(&ws), formatted.trim_end(), "{content:?}");
    }
}

fn backgrounds(line: &VisibleLine) -> Vec<BackgroundKind> {
    line.bg_highlights
        .iter()
        .map(|highlight| highlight.kind)
        .collect()
}

#[test]
fn another_pane_can_be_drawn_without_moving_the_focus() {
    let dir = TempDir::new();
    let main = dir.file("main.go", "package main\n\nfunc main() {\n}\n");
    let other = dir.file("other.txt", "other");
    let diff = parse_document_diff(b"@@ -3 +3 @@\n-x\n+func main() {\n", DIFF_LINE_LIMIT);
    let mut ws = Workspace::new();
    ws.open_path(&main, None, None);
    run_with_line_diff(&mut ws, &diff);
    press(&mut ws, "jj$");
    let width = ws.tab_width();
    let focused_line = ws.visible_lines(0..10).remove(2);
    assert!(focused_line.cursor.is_some());
    assert!(backgrounds(&focused_line).contains(&BackgroundKind::MatchingBracket));
    let view = ws.active_view_id();

    press(&mut ws, &format!(":vsp {}\n", other.display()));
    let focus = ws.active_pane();
    let document = ws.view_by_id(view).unwrap().document_id();
    let lines = ws.visible_lines_for_view(view, 0..10);

    let buffer = ws.document_by_id(document).unwrap().buffer();
    assert_eq!(
        buffer.slice_to_string(ByteOffset::ZERO..buffer.byte_len()),
        "package main\n\nfunc main() {\n}"
    );
    assert_eq!(ws.tab_width_for_view(view), Some(width));
    let texts: Vec<&str> = lines.iter().map(|line| line.display.text()).collect();
    assert_eq!(texts, ["package main", "", "func main() {", "}"]);
    assert_eq!(lines[2].line_diff, Some(DiffLineKind::Modified));
    assert_eq!(
        lines[0].style_spans[0].style,
        TextStyleKind::Syntax(TokenKind::Keyword)
    );
    assert!(!backgrounds(&lines[2]).contains(&BackgroundKind::MatchingBracket));
    assert!(lines.iter().all(|line| line.cursor.is_none()));
    assert!(lines.iter().all(|line| !line.is_current_line));
    assert!(!backgrounds(&lines[2]).contains(&BackgroundKind::CurrentLine));
    assert_eq!(ws.active_pane(), focus);
    assert_eq!(text(&ws), "other");

    window(&mut ws, 'l');
    press(&mut ws, ":q\n");
    assert!(ws.visible_lines_for_view(view, 0..10).is_empty());
    assert!(ws.document_by_id(document).is_none());
    assert_eq!(ws.tab_width_for_view(view), None);
}

/// 検索の一致を強調する行。
fn matched_lines(lines: Vec<VisibleLine>) -> Vec<usize> {
    lines
        .iter()
        .filter(|line| backgrounds(line).contains(&BackgroundKind::SearchMatch))
        .map(|line| line.line_index)
        .collect()
}

#[test]
fn the_views_of_the_searched_document_show_the_same_matches_up_to_the_limit() {
    // 1行に1件ずつ、上限より5件多い一致がある。
    let (mut ws, original) = split_in_two(&"a\n".repeat(SEARCH_MATCH_LIMIT + 5));

    press(&mut ws, "/a\n");

    let around_limit = SEARCH_MATCH_LIMIT - 5..SEARCH_MATCH_LIMIT + 5;
    let kept: Vec<usize> = (SEARCH_MATCH_LIMIT - 5..SEARCH_MATCH_LIMIT).collect();
    assert_eq!(matched_lines(ws.visible_lines(around_limit.clone())), kept);
    let other = ws.visible_lines_for_view(original, around_limit);
    assert_eq!(matched_lines(other), kept);
    // カーソル位置の一致は、キー入力を受け取るビューだけに出す。
    let first = ws.visible_lines_for_view(original, 0..1).remove(0);
    assert!(!backgrounds(&first).contains(&BackgroundKind::ActiveSearchMatch));
}

#[test]
fn drawing_a_view_of_another_document_does_not_search_it() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "foo");
    let b = dir.file("b.txt", "foo");
    let mut ws = open(&a, None, None);
    let original = ws.active_view_id();
    press(&mut ws, &format!(":vsp {}\n", b.display()));

    press(&mut ws, "/foo\n");

    assert_eq!(matched_lines(ws.visible_lines(0..1)), [0]);
    let other = ws.visible_lines_for_view(original, 0..1);
    assert!(matched_lines(other).is_empty());
}

#[test]
fn each_pane_keeps_its_own_jump_history() {
    let mut ws = Workspace::from_text(&numbered(30));
    press(&mut ws, "10G");
    press(&mut ws, ":vsp\n");

    // 分割した時点の履歴は引き継ぐ。
    press(&mut ws, "20G");
    window(&mut ws, 'l');
    ws.handle_key(KeyEvent::ctrl_char('o'));
    assert_eq!(point(&ws), Point::new(0, 0));
    ws.handle_key(KeyEvent::ctrl_char('o'));
    assert_eq!(status(&ws), "Already at oldest position");

    window(&mut ws, 'h');
    ws.handle_key(KeyEvent::ctrl_char('o'));
    assert_eq!(point(&ws), Point::new(9, 0));
    ws.handle_key(KeyEvent::ctrl_char('o'));
    assert_eq!(point(&ws), Point::new(0, 0));
}

#[test]
fn an_open_file_is_shown_by_a_new_view_in_the_pane_where_it_is_opened() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "1\n2\n3");
    let b = dir.file("b.txt", "b");
    let mut ws = open(&a, None, None);
    press(&mut ws, "2G");
    press(&mut ws, &format!(":vsp {}\n", b.display()));

    edit(&mut ws, &a);

    assert_eq!(panes(&ws), [vec!["b.txt", "a.txt"], vec!["a.txt"]]);
    assert_eq!(focused(&ws), 0);
    assert_eq!(point(&ws), Point::new(1, 0));
    edit(&mut ws, &b);
    assert_eq!(titles(&ws), ["b.txt", "a.txt"]);
}

#[test]
fn the_buffer_picker_lists_the_tabs_of_the_active_pane() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a");
    let b = dir.file("b.txt", "b");
    let mut ws = open_all(&[&a, &b]);
    press(&mut ws, ":vsp\n");

    press(&mut ws, " b");

    assert_eq!(ws.picker().unwrap().total, 1);
    press(&mut ws, "\x1b");
    window(&mut ws, 'l');
    press(&mut ws, " b");
    assert_eq!(ws.picker().unwrap().total, 2);
}

#[test]
fn saving_all_reports_an_unnamed_buffer_in_another_pane() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", "a");
    let mut ws = Workspace::new();
    press(&mut ws, "iunsaved\x1b");
    press(&mut ws, &format!(":vsp {}\n", a.display()));
    press(&mut ws, "x");

    press(&mut ws, ":wa\n");

    assert_eq!(
        status(&ws),
        "No file name for a tab in another pane (:w <path> there first)"
    );
    assert_eq!(read(&a), "a");
}
