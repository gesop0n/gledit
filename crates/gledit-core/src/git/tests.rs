//! `git` の出力の解釈と、行差分の印の振る舞い。

use std::collections::BTreeMap;
use std::path::PathBuf;

use super::{
    DIFF_LINE_LIMIT, DiffRow, DiffRowKind, FileDiff, GitStatusEntry, hunk_marks, new_file_diff,
    new_file_marks, parse_git_status, parse_unified_diff,
};
use crate::render::DiffLineKind::{self, Added, DeletedBelow, Modified};

fn entry(code: &str, path: &str, orig_path: Option<&str>) -> GitStatusEntry {
    let mut code = code.chars();
    GitStatusEntry {
        path: PathBuf::from(path),
        orig_path: orig_path.map(PathBuf::from),
        index: code.next().unwrap(),
        worktree: code.next().unwrap(),
        directory: path.ends_with('/'),
    }
}

fn parsed(diff: &str) -> Vec<DiffRow> {
    match parse_unified_diff(diff.as_bytes(), DIFF_LINE_LIMIT) {
        FileDiff::Text(rows) => rows,
        other => panic!("expected a text diff, got {other:?}"),
    }
}

/// `(記号, 旧行番号, 新行番号, 移動先, 内容)`。
type RowSummary<'a> = (char, Option<usize>, Option<usize>, usize, &'a str);

fn summary(rows: &[DiffRow]) -> Vec<RowSummary<'_>> {
    rows.iter()
        .map(|row| {
            let sign = match row.kind {
                DiffRowKind::HunkHeader => '@',
                DiffRowKind::Context => ' ',
                DiffRowKind::Added => '+',
                DiffRowKind::Removed => '-',
                DiffRowKind::NoNewline => '\\',
            };
            (
                sign,
                row.old_line,
                row.new_line,
                row.target_line,
                row.text.as_str(),
            )
        })
        .collect()
}

fn marks(diff: &str) -> BTreeMap<usize, DiffLineKind> {
    hunk_marks(diff.as_bytes(), DIFF_LINE_LIMIT)
}

#[test]
fn porcelain_status_keeps_spaces_utf8_and_the_source_of_renames_and_copies() {
    let output = concat!(
        " M src/my file.rs\0",
        "R  docs/新しい.md\0docs/古い.md\0",
        "C  copy.txt\0source.txt\0",
        " D gone.txt\0",
        "D  staged-gone.txt\0",
        "MM both.txt\0",
        "UU conflict.txt\0",
        "?? 未追跡 メモ.txt\0",
        "?? nested/\0",
        "!! ignored.log\0",
    );

    let entries = parse_git_status(output.as_bytes());

    assert_eq!(
        entries,
        [
            entry(" M", "src/my file.rs", None),
            entry("R ", "docs/新しい.md", Some("docs/古い.md")),
            entry("C ", "copy.txt", Some("source.txt")),
            entry(" D", "gone.txt", None),
            entry("D ", "staged-gone.txt", None),
            entry("MM", "both.txt", None),
            entry("UU", "conflict.txt", None),
            entry("??", "未追跡 メモ.txt", None),
            entry("??", "nested/", None),
        ]
    );
}

#[test]
fn a_file_counts_as_deleted_only_when_the_worktree_no_longer_has_it() {
    let deleted = ["D ", " D", "AD", "MD", "DD"];
    let present = ["M ", "A ", "R ", " M", "??", "UD", "DU", "AA", "UU"];
    for (codes, expected) in [(&deleted[..], true), (&present[..], false)] {
        for code in codes {
            assert_eq!(entry(code, "a", None).is_deleted(), expected, "{code:?}");
        }
    }
}

const TWO_HUNKS: &str = "diff --git a/a.txt b/a.txt
index 83db48f..f735c4a 100644
--- a/a.txt
+++ b/a.txt
@@ -1,3 +1,3 @@
 one
--- two
+++ TWO
 three
@@ -10,3 +10,4 @@ fn section()
 ten
-eleven
+ELEVEN
+extra
 twelve
\\ No newline at end of file
";

#[test]
fn hunks_number_both_sides_and_give_removed_lines_the_first_line_of_the_hunk() {
    let rows = parsed(TWO_HUNKS);

    assert_eq!(
        summary(&rows),
        [
            ('@', None, None, 1, "@@ -1,3 +1,3 @@"),
            (' ', Some(1), Some(1), 1, "one"),
            // 内容が `-- ` や `++ ` で始まる行は、ファイル見出しではなく本文になる。
            ('-', Some(2), None, 1, "-- two"),
            ('+', None, Some(2), 2, "++ TWO"),
            (' ', Some(3), Some(3), 3, "three"),
            ('@', None, None, 10, "@@ -10,3 +10,4 @@ fn section()"),
            (' ', Some(10), Some(10), 10, "ten"),
            ('-', Some(11), None, 10, "eleven"),
            ('+', None, Some(11), 11, "ELEVEN"),
            ('+', None, Some(12), 12, "extra"),
            (' ', Some(12), Some(13), 13, "twelve"),
            ('\\', None, None, 13, "\\ No newline at end of file"),
        ]
    );
}

#[test]
fn hunk_headers_tell_modified_added_and_deleted_lines_apart() {
    assert_eq!(
        marks(
            "diff --git a/a b/a\n--- a/a\n+++ b/a\n@@ -5,2 +4,0 @@\n-a\n-b\n@@ -9 +7 @@\n-c\n+C\n"
        ),
        BTreeMap::from([(3, DeletedBelow), (6, Modified)])
    );
    // 置き換えた行より多い追加は、追加になる。
    assert_eq!(
        marks("@@ -2 +2,3 @@ fn section()\n-b\n+x\n+y\n+z\n"),
        BTreeMap::from([(1, Modified), (2, Added), (3, Added)])
    );
    // 先頭の行の削除。
    assert_eq!(
        marks("@@ -1 +0,0 @@\n-first\n"),
        BTreeMap::from([(0, DeletedBelow)])
    );
    // 内容が見出しに似た行。
    assert_eq!(
        marks("@@ -0,0 +1 @@\n+@@ -1 +9 @@\n"),
        BTreeMap::from([(0, Added)])
    );
    assert_eq!(
        marks("diff --git a/a.png b/a.png\nBinary files a/a.png and b/a.png differ\n"),
        BTreeMap::new()
    );
}

#[test]
fn marks_over_the_limit_are_omitted_as_a_whole() {
    let diff = b"@@ -1 +1 @@\n-a\n+A\n@@ -3,0 +4,3 @@\n+b\n+c\n+d\n";
    assert_eq!(hunk_marks(diff, 4).len(), 4);
    assert_eq!(hunk_marks(diff, 3), BTreeMap::new());
    // 行数が非常に大きい見出しは、印を作らずに省略する。
    let huge = format!("@@ -0,0 +1,{} @@\n", usize::MAX);
    assert_eq!(
        hunk_marks(huge.as_bytes(), DIFF_LINE_LIMIT),
        BTreeMap::new()
    );

    assert_eq!(
        new_file_marks(b"a\nb\nc", 3),
        BTreeMap::from([(0, Added), (1, Added), (2, Added)])
    );
    assert_eq!(new_file_marks(b"a\nb\nc", 2), BTreeMap::new());
    assert_eq!(new_file_marks(b"a\0b\n", 3), BTreeMap::new());
    assert_eq!(new_file_marks(b"", 3), BTreeMap::new());
}

#[test]
fn carriage_returns_are_removed_from_the_displayed_text() {
    let rows = parsed("@@ -1 +1 @@\r\n-a\r\n+b\r\n");

    assert_eq!(
        rows.iter().map(|row| row.text.as_str()).collect::<Vec<_>>(),
        ["@@ -1 +1 @@", "a", "b"]
    );
}

#[test]
fn binary_and_content_free_diffs_have_no_rows() {
    for diff in [
        "diff --git a/a.png b/a.png\nBinary files a/a.png and b/a.png differ\n",
        "diff --git a/a.png b/a.png\nindex 1..2\nGIT binary patch\nliteral 3\n",
    ] {
        assert_eq!(
            parse_unified_diff(diff.as_bytes(), DIFF_LINE_LIMIT),
            FileDiff::Binary,
            "{diff:?}"
        );
    }
    let renamed =
        "diff --git a/a b/b\nsimilarity index 100%\nrename from a\nrename to b\n".as_bytes();
    assert_eq!(
        parse_unified_diff(renamed, DIFF_LINE_LIMIT),
        FileDiff::Empty
    );
    assert_eq!(parse_unified_diff(b"", DIFF_LINE_LIMIT), FileDiff::Empty);
}

#[test]
fn diffs_longer_than_the_limit_are_omitted() {
    let diff = |lines: usize| format!("@@ -0,0 +1,{lines} @@\n{}", "+x\n".repeat(lines));
    let parse = |lines| parse_unified_diff(diff(lines).as_bytes(), DIFF_LINE_LIMIT);

    assert_eq!(parse(DIFF_LINE_LIMIT).rows().len(), DIFF_LINE_LIMIT + 1);
    assert_eq!(parse(DIFF_LINE_LIMIT + 1), FileDiff::TooLarge);

    let content = |lines: usize| "x\n".repeat(lines).into_bytes();
    assert_eq!(
        new_file_diff(&content(DIFF_LINE_LIMIT), DIFF_LINE_LIMIT)
            .rows()
            .len(),
        DIFF_LINE_LIMIT + 1
    );
    assert_eq!(
        new_file_diff(&content(DIFF_LINE_LIMIT + 1), DIFF_LINE_LIMIT),
        FileDiff::TooLarge
    );
}

#[test]
fn a_new_file_is_shown_as_entirely_added() {
    let diff = new_file_diff("あい\r\n\nlast".as_bytes(), DIFF_LINE_LIMIT);

    assert_eq!(
        summary(diff.rows()),
        [
            ('@', None, None, 1, "@@ -0,0 +1,3 @@"),
            ('+', None, Some(1), 1, "あい"),
            ('+', None, Some(2), 2, ""),
            ('+', None, Some(3), 3, "last"),
            ('\\', None, None, 3, "\\ No newline at end of file"),
        ]
    );
    assert_eq!(new_file_diff(b"a\0b", DIFF_LINE_LIMIT), FileDiff::Binary);
    assert_eq!(new_file_diff(b"", DIFF_LINE_LIMIT), FileDiff::Empty);
}
