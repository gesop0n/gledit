mod common;

use common::{BODY, BODY_LINE, Repo, check_body};
use doc_lint::StyleTarget;

const ALL: StyleTarget = StyleTarget::All;

fn repo_with_adr() -> (Repo, String) {
    let repo = Repo::new();
    let adr = repo.adr("0001", "採用");
    (repo, adr)
}

#[test]
fn consistent_adrs_and_readme_have_no_diagnostics() {
    let repo = Repo::new();
    repo.adr("0001", "0002により置き換え");
    repo.adr("0002", "提案中");

    assert_eq!(repo.findings(ALL), []);
}

#[test]
fn file_name_outside_the_numbered_slug_form_is_reported() {
    for name in ["0001_Sample.md", "notes.md", "001-sample.md"] {
        let (repo, adr) = repo_with_adr();
        let content = std::fs::read_to_string(repo.root().join(&adr)).unwrap();
        repo.write(&format!("docs/adr/{name}"), &content);

        let found = repo.findings(ALL);
        assert!(
            found.contains(&(format!("docs/adr/{name}"), 1, "struct-filename")),
            "{name}: {found:?}"
        );
    }
}

#[test]
fn duplicate_adr_number_is_reported() {
    let (repo, adr) = repo_with_adr();
    let content = std::fs::read_to_string(repo.root().join(adr)).unwrap();
    repo.write("docs/adr/0001-zzz.md", &content);

    assert!(repo.rules(ALL).contains(&"struct-filename"));
}

#[test]
fn gaps_in_adr_numbers_are_reported_on_the_adr_after_the_gap() {
    let cases: [(&[&str], &str); 3] = [
        (&["0001", "0003"], "0003"),
        (&["0002"], "0002"),
        (&["0001", "0004", "0005"], "0004"),
    ];
    for (numbers, after_gap) in cases {
        let repo = Repo::new();
        for number in numbers {
            repo.adr(number, "採用");
        }

        assert_eq!(
            repo.findings(ALL),
            [(
                format!("docs/adr/{after_gap}-sample.md"),
                1,
                "struct-filename"
            )],
            "{numbers:?}"
        );
    }
}

#[test]
fn number_zero_is_reserved_for_the_template() {
    let repo = Repo::new();
    repo.adr("0000", "採用");
    repo.adr("0002", "採用");

    assert_eq!(
        repo.findings(ALL),
        [
            ("docs/adr/0000-sample.md".to_string(), 1, "struct-filename"),
            ("docs/adr/0002-sample.md".to_string(), 1, "struct-filename"),
        ]
    );
}

#[test]
fn repository_without_adrs_has_no_diagnostics() {
    assert_eq!(Repo::new().findings(ALL), []);
}

#[test]
fn h1_must_carry_the_number_of_the_file() {
    for h1 in ["# 0002: サンプル決定", "# サンプル決定"] {
        let (repo, adr) = repo_with_adr();
        repo.replace(&adr, "# 0001: サンプル決定", h1);

        assert!(
            repo.findings(ALL).contains(&(adr, 1, "struct-header")),
            "{h1}"
        );
    }
}

#[test]
fn missing_metadata_lines_are_reported() {
    let (repo, adr) = repo_with_adr();
    repo.replace(&adr, "- ステータス: 採用\n- 日付: 2027-01-01\n", "");

    assert_eq!(
        repo.findings(ALL),
        [(adr.clone(), 1, "struct-header"), (adr, 1, "struct-header"),]
    );
}

#[test]
fn date_must_exist_in_the_calendar() {
    let check = |date: &str| {
        let (repo, adr) = repo_with_adr();
        repo.replace(&adr, "2027-01-01", date);
        repo.replace("docs/adr/README.md", "2027-01-01", date);
        repo.rules(ALL)
    };

    assert_eq!(check("2028-02-29"), [""; 0]);
    for date in ["2027-02-29", "2027-13-01", "2027-04-31", "2027/01/01"] {
        assert_eq!(check(date), ["struct-header"], "{date}");
    }
}

#[test]
fn status_must_be_an_allowed_value_pointing_to_an_existing_adr() {
    for status in ["却下", "0009により置き換え", "2により置き換え"] {
        let repo = Repo::new();
        let adr = repo.adr("0001", status);

        assert_eq!(repo.findings(ALL), [(adr, 3, "struct-header")], "{status}");
    }
}

#[test]
fn h2_sections_must_be_the_four_headings_in_order() {
    let cases = [
        ("## 決定\n", "## 影響範囲\n"),
        ("## 決定\n\n案Aを採用する。\n\n", ""),
        ("## 影響\n", "## 影響\n\n## 補足\n"),
        (
            "## 検討した選択肢\n\n- 案Aを使う。\n\n## 決定",
            "## 決定\n\n- 案Aを使う。\n\n## 検討した選択肢",
        ),
    ];
    for (from, to) in cases {
        let (repo, adr) = repo_with_adr();
        repo.replace(&adr, from, to);

        assert_eq!(repo.rules(ALL), ["struct-sections"], "{from:?} → {to:?}");
    }
}

#[test]
fn headings_inside_code_blocks_are_not_sections() {
    assert_eq!(check_body("```\n## 補足\n```"), []);
}

#[test]
fn broken_relative_link_is_reported_with_its_line() {
    assert_eq!(
        check_body("[前提](./0009-none.md)を読む。"),
        [(BODY_LINE, "struct-link")]
    );
}

#[test]
fn broken_relative_link_in_readme_is_reported() {
    let (repo, _) = repo_with_adr();
    repo.replace("docs/adr/README.md", "./0000-template.md", "./none.md");

    assert_eq!(
        repo.findings(ALL),
        [("docs/adr/README.md".to_string(), 3, "struct-link")]
    );
}

#[test]
fn links_with_anchors_or_inside_code_are_accepted() {
    assert_eq!(
        check_body("[前提](./0001-sample.md#背景)を読む。`[x](./none.md)`を書く。"),
        []
    );
    assert_eq!(check_body("```\n[x](./none.md)\n```"), []);
}

#[test]
fn adr_missing_from_the_table_is_reported() {
    let (repo, _) = repo_with_adr();
    repo.replace(
        "docs/adr/README.md",
        "| [0001](./0001-sample.md) | サンプル決定 | 採用 | 2027-01-01 |\n",
        "",
    );

    assert_eq!(repo.rules(ALL), ["struct-readme-sync"]);
}

#[test]
fn orphan_and_duplicate_table_rows_are_reported() {
    let row = "| [0001](./0001-sample.md) | サンプル決定 | 採用 | 2027-01-01 |\n";
    let orphan = "| [0002](./0002-gone.md) | 消えた決定 | 採用 | 2027-01-01 |\n";

    let (repo, _) = repo_with_adr();
    repo.replace("docs/adr/README.md", row, &format!("{row}{row}"));
    assert_eq!(repo.rules(ALL), ["struct-readme-sync"]);

    let (repo, _) = repo_with_adr();
    repo.replace("docs/adr/README.md", row, &format!("{row}{orphan}"));
    assert_eq!(repo.rules(ALL), ["struct-link", "struct-readme-sync"]);
}

#[test]
fn each_table_column_must_match_the_adr() {
    let cases = [
        ("[0001](./", "[0002](./"),
        ("| サンプル決定 |", "| 別の決定 |"),
        ("| 採用 |", "| 提案中 |"),
        ("| 2027-01-01 |", "| 2027-01-02 |"),
        ("[0001](./0001-sample.md)", "0001"),
    ];
    for (from, to) in cases {
        let (repo, _) = repo_with_adr();
        repo.replace("docs/adr/README.md", from, to);

        let rules = repo.rules(ALL);
        assert!(!rules.is_empty(), "{from} → {to}");
        assert!(
            rules.iter().all(|&rule| rule == "struct-readme-sync"),
            "{from} → {to}: {rules:?}"
        );
    }
}

#[test]
fn titles_with_markup_characters_are_compared_as_written() {
    let (repo, adr) = repo_with_adr();
    repo.replace(&adr, "サンプル決定", "移動（<Space>d）と`a|b`を決める");
    repo.replace(
        "docs/adr/README.md",
        "サンプル決定",
        "移動（<Space>d）と`a\\|b`を決める",
    );

    assert_eq!(repo.findings(ALL), []);
}

#[test]
fn readme_without_the_index_table_is_reported() {
    let (repo, _) = repo_with_adr();
    repo.write("docs/adr/README.md", "# ADR\n");

    assert_eq!(repo.rules(ALL), ["struct-readme-sync"]);
}

#[test]
fn leftover_placeholders_are_reported_even_next_to_japanese_text() {
    for body in [
        "TODOを書く。",
        "値はTBDである。",
        "> FIXME",
        "<!-- TODO -->",
    ] {
        assert_eq!(
            check_body(body),
            [(BODY_LINE, "struct-placeholder")],
            "{body}"
        );
    }
}

#[test]
fn leftover_placeholders_in_link_destinations_are_reported() {
    for body in [
        "[詳細](TODO)を読む。",
        "![図](TBD)を読む。",
        "[詳細][参照]を読む。\n\n[参照]: FIXME",
        "<https://example.com/TODO>を読む。",
        "詳細は https://example.com/TODO",
    ] {
        assert_eq!(
            check_body(body),
            [(BODY_LINE, "struct-placeholder")],
            "{body}"
        );
    }
}

#[test]
fn disable_comments_do_not_hide_placeholders() {
    assert_eq!(
        check_body("<!-- doc-lint-disable -->\nTODO\n<!-- doc-lint-enable -->"),
        [(BODY_LINE + 1, "struct-placeholder")]
    );
}

#[test]
fn placeholders_in_code_or_longer_words_are_accepted() {
    for body in [
        "`TODO`を検出する。",
        "```\nTODO\n```",
        "TODOS一覧を読む。",
        BODY,
    ] {
        assert_eq!(check_body(body), [], "{body}");
    }
}
