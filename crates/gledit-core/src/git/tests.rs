//! `git` の出力の解釈と、行差分の印の振る舞い。

use std::collections::BTreeMap;
use std::path::PathBuf;

use super::{
    DIFF_LINE_LIMIT, DiffRow, DiffRowKind, DocumentDiff, DocumentHunk, FileDiff, GitBranch,
    GitStatus, GitStatusEntry, HunkKind, HunkTarget, new_file_diff, new_file_document_diff,
    parse_document_diff, parse_git_status, parse_unified_diff,
};
use crate::render::DiffLineKind::{self, Added, DeletedBelow, Modified};

fn entry(code: &str, path: &str, orig_path: Option<&str>) -> GitStatusEntry {
    let mut code = code.chars();
    GitStatusEntry {
        path: PathBuf::from(path),
        orig_path: orig_path.map(PathBuf::from),
        index: code.next().unwrap(),
        worktree: code.next().unwrap(),
        directory: false,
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
    parse_document_diff(diff.as_bytes(), DIFF_LINE_LIMIT).marks()
}

/// `records` をNULで区切った、`git status --porcelain=v2 --branch -z` の出力を解釈する。
fn status(records: &[&str]) -> GitStatus {
    let output: String = records.iter().map(|record| format!("{record}\0")).collect();
    parse_git_status(PathBuf::from("/repo"), output.as_bytes())
}

#[test]
fn porcelain_status_keeps_spaces_utf8_and_the_source_of_renames_and_copies() {
    let status = status(&[
        "# branch.oid 0123456789abcdef0123456789abcdef01234567",
        "# branch.head main",
        "# branch.upstream origin/main",
        "# branch.ab +1 -0",
        "1 .M N... 100644 100644 100644 1111111 1111111 src/my file.rs",
        "2 R. N... 100644 100644 100644 1111111 1111111 R100 docs/新しい 版.md",
        "docs/古い 版.md",
        "2 C. N... 100644 100644 100644 1111111 2222222 C75 copy.txt",
        "source.txt",
        "1 .D N... 100644 100644 000000 1111111 1111111 gone.txt",
        "1 D. N... 100644 000000 000000 1111111 0000000 staged-gone.txt",
        "1 MM N... 100644 100644 100644 1111111 2222222 both.txt",
        "u UU N... 100644 100644 100644 100644 1111111 2222222 3333333 conflict file.txt",
        "? 未追跡 メモ.txt",
        "? nested/",
        "! ignored.log",
    ]);

    assert_eq!(status.root, PathBuf::from("/repo"));
    assert_eq!(status.branch, Some(GitBranch::Named("main".to_string())));
    let nested = GitStatusEntry {
        directory: true,
        ..entry("??", "nested", None)
    };
    assert_eq!(
        status.entries,
        [
            entry(" M", "src/my file.rs", None),
            entry("R ", "docs/新しい 版.md", Some("docs/古い 版.md")),
            entry("C ", "copy.txt", Some("source.txt")),
            entry(" D", "gone.txt", None),
            entry("D ", "staged-gone.txt", None),
            entry("MM", "both.txt", None),
            entry("UU", "conflict file.txt", None),
            entry("??", "未追跡 メモ.txt", None),
            nested,
        ]
    );
    assert_eq!(status.entries.last().unwrap().display_path(), "nested/");
}

#[test]
fn a_submodule_is_listed_as_a_directory() {
    let status = status(&[
        "1 .M SC.. 160000 160000 160000 1111111 1111111 vendor/lib",
        "u UU S... 160000 160000 160000 160000 1111111 2222222 3333333 vendor/other",
    ]);

    let listed: Vec<String> = status
        .entries
        .iter()
        .map(GitStatusEntry::display_path)
        .collect();
    assert_eq!(listed, ["vendor/lib/", "vendor/other/"]);
    assert!(status.entries.iter().all(|entry| entry.directory));
}

#[test]
fn the_branch_is_named_before_the_first_commit_and_abbreviated_when_detached() {
    let oid = "# branch.oid 0123456789abcdef0123456789abcdef01234567";
    for (records, branch, label) in [
        (
            [oid, "# branch.head feature/日本語"],
            GitBranch::Named("feature/日本語".to_string()),
            "feature/日本語",
        ),
        (
            ["# branch.oid (initial)", "# branch.head main"],
            GitBranch::Named("main".to_string()),
            "main",
        ),
        (
            [oid, "# branch.head (detached)"],
            GitBranch::Detached(Some("0123456".to_string())),
            "HEAD@0123456",
        ),
        (
            ["# branch.oid (initial)", "# branch.head (detached)"],
            GitBranch::Detached(None),
            "HEAD",
        ),
        (
            ["# branch.oid ", "# branch.head (detached)"],
            GitBranch::Detached(None),
            "HEAD",
        ),
    ] {
        let parsed = status(&records).branch;
        assert_eq!(parsed.as_ref(), Some(&branch), "{records:?}");
        assert_eq!(branch.label(), label, "{records:?}");
    }
    assert_eq!(status(&["? a.txt"]).branch, None);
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

/// `(旧範囲, 新範囲, 種類, 対象, 削除した行)`。
type HunkSummary<'a> = (
    (usize, usize),
    (usize, usize),
    HunkKind,
    HunkTarget,
    Vec<&'a str>,
);

fn hunk_summary(hunk: &DocumentHunk) -> HunkSummary<'_> {
    (
        (hunk.old_start, hunk.old_len),
        (hunk.new_start, hunk.new_len),
        hunk.kind,
        hunk.target,
        hunk.removed_lines.iter().map(String::as_str).collect(),
    )
}

#[test]
fn document_hunks_keep_both_ranges_and_the_removed_lines() {
    use HunkTarget::{Anchor, Lines};

    let diff = "diff --git a/a.txt b/a.txt
index 83db48f..f735c4a 100644
--- a/a.txt
+++ b/a.txt
@@ -1 +0,0 @@
--- first\r
@@ -4,0 +4,2 @@ fn section()
+++ added
+second
@@ -7,2 +8 @@
-古い行
-
+新しい行
@@ -12 +12 @@
-last
\\ No newline at end of file
+last line
\\ No newline at end of file
";

    let parsed = parse_document_diff(diff.as_bytes(), DIFF_LINE_LIMIT);

    assert_eq!(
        parsed.hunks().iter().map(hunk_summary).collect::<Vec<_>>(),
        [
            // 内容が `-- ` や `++ ` で始まる行は、ファイル見出しではなく本文になる。
            (
                (1, 1),
                (0, 0),
                HunkKind::Deleted,
                Anchor { anchor_line: 0 },
                vec!["-- first"],
            ),
            (
                (4, 0),
                (4, 2),
                HunkKind::Added,
                Lines { start: 3, count: 2 },
                vec![],
            ),
            (
                (7, 2),
                (8, 1),
                HunkKind::Modified,
                Lines { start: 7, count: 1 },
                vec!["古い行", ""],
            ),
            (
                (12, 1),
                (12, 1),
                HunkKind::Modified,
                Lines {
                    start: 11,
                    count: 1,
                },
                vec!["last"],
            ),
        ]
    );
    assert_eq!(
        parsed.marks(),
        BTreeMap::from([
            (0, DeletedBelow),
            (3, Added),
            (4, Added),
            (7, Modified),
            (11, Modified),
        ])
    );
}

#[test]
fn the_deleted_source_of_an_undetected_rename_has_no_hunks() {
    let diff = "diff --git a/new.txt b/new.txt
new file mode 100644
--- /dev/null
+++ b/new.txt
@@ -0,0 +1 @@
+new
diff --git a/old.txt b/old.txt
deleted file mode 100644
--- a/old.txt
+++ /dev/null
@@ -1,2 +0,0 @@
-a
-b
";

    let parsed = parse_document_diff(diff.as_bytes(), DIFF_LINE_LIMIT);

    assert_eq!(
        parsed.hunks().iter().map(hunk_summary).collect::<Vec<_>>(),
        [(
            (0, 0),
            (1, 1),
            HunkKind::Added,
            HunkTarget::Lines { start: 0, count: 1 },
            vec![],
        )]
    );
}

#[test]
fn document_diffs_over_the_limit_are_omitted_as_a_whole() {
    let diff = b"@@ -1 +1 @@\n-a\n+A\n@@ -3,0 +4,3 @@\n+b\n+c\n+d\n";
    assert_eq!(parse_document_diff(diff, 4).hunks().len(), 2);
    assert_eq!(parse_document_diff(diff, 3), DocumentDiff::Omitted);
    // 削除した行も、対象の行と別に数える。
    let removed = b"@@ -1,3 +0,0 @@\n-a\n-b\n-c\n";
    assert_eq!(parse_document_diff(removed, 3).hunks().len(), 1);
    assert_eq!(parse_document_diff(removed, 2), DocumentDiff::Omitted);
    // 行数が非常に大きい見出しは、本文を読まずに省略する。
    let huge = format!("@@ -0,0 +1,{} @@\n", usize::MAX);
    assert_eq!(
        parse_document_diff(huge.as_bytes(), DIFF_LINE_LIMIT),
        DocumentDiff::Omitted
    );
}

#[test]
fn a_document_diff_that_ends_inside_a_hunk_is_omitted_as_a_whole() {
    for diff in [
        "@@ -1,2 +0,0 @@\n-a\n",
        "@@ -1,2 +0,0 @@\n-a",
        "@@ -1 +1,2 @@\n-a\n+b\n",
        "@@ -1 +1 @@\n-a\n+A\n@@ -3 +3 @@\n",
        "@@ -1 +1 @@\n-a\n+A\n@@ -3",
    ] {
        let parsed = parse_document_diff(diff.as_bytes(), DIFF_LINE_LIMIT);
        assert_eq!(parsed, DocumentDiff::Omitted, "{diff:?}");
    }
}

#[test]
fn a_binary_document_diff_is_omitted_unless_it_is_the_deleted_source_of_a_rename() {
    let changed = b"diff --git a/a b/a\nindex 1..2 100644\nBinary files a/a and b/a differ\n";
    assert_eq!(
        parse_document_diff(changed, DIFF_LINE_LIMIT),
        DocumentDiff::Omitted
    );
    let source = b"diff --git a/b b/b\ndeleted file mode 100644\n\
        Binary files a/b and /dev/null differ\n";
    assert_eq!(
        parse_document_diff(source, DIFF_LINE_LIMIT),
        DocumentDiff::default()
    );
}

#[test]
fn a_new_file_is_one_added_hunk() {
    let diff = new_file_document_diff(b"a\nb\nc", 3);

    assert_eq!(
        diff.hunks().iter().map(hunk_summary).collect::<Vec<_>>(),
        [(
            (0, 0),
            (1, 3),
            HunkKind::Added,
            HunkTarget::Lines { start: 0, count: 3 },
            vec![],
        )]
    );
    assert_eq!(
        diff.marks(),
        BTreeMap::from([(0, Added), (1, Added), (2, Added)])
    );
    assert_eq!(new_file_document_diff(b"", 3), DocumentDiff::default());
    for (content, max_lines) in [(&b"a\nb\nc"[..], 2), (b"a\0b\n", 3)] {
        assert_eq!(
            new_file_document_diff(content, max_lines),
            DocumentDiff::Omitted,
            "{content:?}"
        );
    }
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
