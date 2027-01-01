//! 本文のハンクが、未保存の編集とUndo・Redoに追従する振る舞い（ADR-0035）。

use super::Workspace;
use super::editing_tests::{TempDir, press, run_with_line_diff};
use crate::DiffLineKind::{self, Added, DeletedBelow, Modified};
use crate::{DIFF_LINE_LIMIT, HunkKind, HunkTarget, parse_document_diff};

const CONTENT: &str = "l0\nl1\nl2\nl3\nl4\nl5\nl6\nl7\nl8\nl9\n";
/// 行1から3が置き換え、行6と7が追加、行8の下が削除。
const DIFF: &str = "@@ -2 +2,3 @@
-old
+l1
+l2
+l3
@@ -4,0 +7,2 @@
+l6
+l7
@@ -6 +9,0 @@
-gone
";

type Hunks = Vec<(HunkKind, HunkTarget)>;

fn modified(start: usize, count: usize) -> (HunkKind, HunkTarget) {
    (HunkKind::Modified, HunkTarget::Lines { start, count })
}

fn added(start: usize, count: usize) -> (HunkKind, HunkTarget) {
    (HunkKind::Added, HunkTarget::Lines { start, count })
}

fn deleted(anchor_line: usize) -> (HunkKind, HunkTarget) {
    (HunkKind::Deleted, HunkTarget::Anchor { anchor_line })
}

fn hunks(ws: &Workspace) -> Hunks {
    ws.document()
        .hunks()
        .iter()
        .map(|hunk| (hunk.kind, hunk.target))
        .collect()
}

fn marks(ws: &Workspace) -> Vec<(usize, DiffLineKind)> {
    ws.document()
        .line_diffs()
        .iter()
        .map(|(&line, &kind)| (line, kind))
        .collect()
}

fn opened() -> (TempDir, Workspace) {
    let dir = TempDir::new();
    let path = dir.file("a.txt", CONTENT);
    let mut ws = Workspace::new();
    ws.open_path(&path, None, None);
    run_with_line_diff(
        &mut ws,
        &parse_document_diff(DIFF.as_bytes(), DIFF_LINE_LIMIT),
    );
    (dir, ws)
}

#[test]
fn hunks_stretch_shrink_and_collapse_with_unsaved_edits_and_return_after_undo() {
    let original = vec![modified(1, 3), added(6, 2), deleted(8)];
    let original_marks = vec![
        (1, Modified),
        (2, Added),
        (3, Added),
        (6, Added),
        (7, Added),
        (8, DeletedBelow),
    ];

    // 操作、Undoの回数、操作後のハンクと印。
    let cases = [
        // 手前への行の挿入は、後ろのハンクをまとめて下げる。
        (
            "ggOx\x1b",
            1,
            vec![modified(2, 3), added(7, 2), deleted(9)],
            vec![
                (2, Modified),
                (3, Added),
                (4, Added),
                (7, Added),
                (8, Added),
                (9, DeletedBelow),
            ],
        ),
        // 末尾への挿入はハンクを伸ばし、挿入した行には印を付けない。
        (
            "4Gox\x1b",
            1,
            vec![modified(1, 4), added(7, 2), deleted(9)],
            vec![
                (1, Modified),
                (2, Added),
                (3, Added),
                (7, Added),
                (8, Added),
                (9, DeletedBelow),
            ],
        ),
        // 一部の行の削除はハンクを縮める。
        (
            "3Gdd",
            1,
            vec![modified(1, 2), added(5, 2), deleted(7)],
            vec![
                (1, Modified),
                (2, Added),
                (5, Added),
                (6, Added),
                (7, DeletedBelow),
            ],
        ),
        // 置き換えた行をすべて削除すると、直前の行の削除になる。
        (
            "2G3dd",
            1,
            vec![deleted(0), added(3, 2), deleted(5)],
            vec![(0, DeletedBelow), (3, Added), (4, Added), (5, DeletedBelow)],
        ),
        // 追加した行をすべて削除したハンクはなくなる。
        (
            "7G2dd",
            1,
            vec![modified(1, 3), deleted(6)],
            vec![(1, Modified), (2, Added), (3, Added), (6, DeletedBelow)],
        ),
        // 停止行の削除は、直前の行へ移す。同じ行の追加の印を優先する。
        (
            "9Gdd",
            1,
            vec![modified(1, 3), added(6, 2), deleted(7)],
            vec![
                (1, Modified),
                (2, Added),
                (3, Added),
                (6, Added),
                (7, Added),
            ],
        ),
        // 削除が2つのハンクにまたがると、それぞれの残りの行になる。
        (
            "4G4dd",
            1,
            vec![modified(1, 2), added(3, 1), deleted(4)],
            vec![(1, Modified), (2, Added), (3, Added), (4, DeletedBelow)],
        ),
        // 縮退したハンクも、以後の編集で移動する。
        (
            "2G3ddggOx\x1b",
            2,
            vec![deleted(1), added(4, 2), deleted(6)],
            vec![(1, DeletedBelow), (4, Added), (5, Added), (6, DeletedBelow)],
        ),
        // 全体の削除。
        (
            "gg10dd",
            1,
            vec![deleted(0), deleted(0)],
            vec![(0, DeletedBelow)],
        ),
        // 取得時の行がすべてなくなり、挿入した行だけが残るハンクにも印を付ける。
        (
            "7Gox\x1b7Gddjdd",
            3,
            vec![modified(1, 3), added(6, 1), deleted(7)],
            vec![
                (1, Modified),
                (2, Added),
                (3, Added),
                (6, Added),
                (7, DeletedBelow),
            ],
        ),
    ];

    for (keys, undos, expected, expected_marks) in cases {
        let (_dir, mut ws) = opened();
        assert_eq!(hunks(&ws), original);
        assert_eq!(marks(&ws), original_marks);

        press(&mut ws, keys);
        assert_eq!(hunks(&ws), expected, "{keys:?}");
        assert_eq!(marks(&ws), expected_marks, "{keys:?}");

        press(&mut ws, &"u".repeat(undos));
        assert_eq!(hunks(&ws), original, "{keys:?} then undo");
        assert_eq!(marks(&ws), original_marks, "{keys:?} then undo");

        press(&mut ws, &"\x12".repeat(undos));
        assert_eq!(hunks(&ws), expected, "{keys:?} then redo");
        assert_eq!(marks(&ws), expected_marks, "{keys:?} then redo");
    }
}
