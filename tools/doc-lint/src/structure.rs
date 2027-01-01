//! 構造・整合性チェック。

use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::sync::LazyLock;

use pulldown_cmark::HeadingLevel;
use regex::Regex;

use crate::markdown::{Block, Document};
use crate::{Adr, Diagnostic, README_PATH};

const SECTIONS: [&str; 4] = ["背景", "検討した選択肢", "決定", "影響"];
const README_COLUMNS: [&str; 4] = ["番号", "タイトル", "ステータス", "日付"];

/// ADR本文から読み取った、一覧テーブルと照合する値。
#[derive(Default)]
pub(crate) struct Header {
    pub title: Option<String>,
    pub status: Option<String>,
    pub date: Option<String>,
}

pub(crate) fn check_filenames(adrs: &[Adr], out: &mut Vec<Diagnostic>) {
    static NAME: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[0-9]{4}-[a-z0-9]+(?:-[a-z0-9]+)*\.md$").unwrap());

    let mut by_number: BTreeMap<&str, &Adr> = BTreeMap::new();
    for adr in adrs {
        if !NAME.is_match(&adr.file_name) {
            out.push(Diagnostic::new(
                &adr.path,
                1,
                "struct-filename",
                "ファイル名を `NNNN-slug.md` 形式（slugは半角の小文字英数字とハイフン）にする",
            ));
        }
        let Some(number) = adr.number() else {
            continue;
        };
        if number == "0000" {
            out.push(Diagnostic::new(
                &adr.path,
                1,
                "struct-filename",
                "番号 0000 はテンプレート専用のため、番号を 0001 から始める",
            ));
        }
        if let Some(first) = by_number.get(number) {
            out.push(Diagnostic::new(
                &adr.path,
                1,
                "struct-filename",
                format!("番号 {number} が {} と重複している", first.file_name),
            ));
        } else {
            by_number.insert(number, adr);
        }
    }

    // 4桁に揃った番号は、文字列の順序が数値の順序と一致する。
    let mut expected = 1;
    for (number, adr) in by_number {
        let number: u32 = number.parse().unwrap_or(0);
        if number > expected {
            let missing = if number == expected + 1 {
                format!("{expected:04}")
            } else {
                format!("{expected:04}〜{:04}", number - 1)
            };
            out.push(Diagnostic::new(
                &adr.path,
                1,
                "struct-filename",
                format!("番号 {missing} が欠番になっている"),
            ));
        }
        expected = number + 1;
    }
}

pub(crate) fn check_header(
    adr: &Adr,
    numbers: &HashSet<&str>,
    out: &mut Vec<Diagnostic>,
) -> Header {
    static TITLE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^# ([0-9]{4}): (.*\S)\s*$").unwrap());
    static REPLACED: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^([0-9]{4})により置き換え$").unwrap());

    let doc = &adr.doc;
    let mut report = |line: usize, message: String| {
        out.push(Diagnostic::new(&adr.path, line, "struct-header", message));
    };
    let mut header = Header::default();

    let mut titles = headings(doc, HeadingLevel::H1);
    match titles.next() {
        None => report(1, "H1見出し `# NNNN: タイトル` がない".into()),
        Some(block) => {
            let line = doc.line_of(block.offset);
            match TITLE.captures(doc.line_at(block.offset)) {
                None => report(line, "H1見出しを `# NNNN: タイトル` 形式にする".into()),
                Some(captures) => {
                    if adr.number() != Some(&captures[1]) {
                        report(
                            line,
                            format!("H1の番号 {} がファイル名と一致しない", &captures[1]),
                        );
                    }
                    header.title = Some(captures[2].to_string());
                }
            }
        }
    }
    for extra in titles {
        report(doc.line_of(extra.offset), "H1見出しは1つだけにする".into());
    }

    let metadata_end = headings(doc, HeadingLevel::H2)
        .next()
        .map_or(doc.source.len(), |block| block.offset);
    for block in &doc.blocks {
        if !block.item_lead || block.quoted || block.offset >= metadata_end {
            continue;
        }
        let line_text = doc.line_at(block.offset);
        let line = doc.line_of(block.offset);
        if let Some(value) = line_text.strip_prefix("- ステータス:") {
            let value = value.trim();
            if header.status.is_some() {
                report(line, "`- ステータス:` の行は1つだけにする".into());
                continue;
            }
            header.status = Some(value.to_string());
            match REPLACED.captures(value) {
                Some(captures) if !numbers.contains(&captures[1]) => {
                    report(line, format!("置き換え先のADR {} がない", &captures[1]))
                }
                Some(_) => {}
                None if value == "提案中" || value == "採用" => {}
                None => report(
                    line,
                    format!(
                        "ステータス「{value}」は使えない（`提案中`、`採用`、`NNNNにより置き換え` のいずれかにする）"
                    ),
                ),
            }
        } else if let Some(value) = line_text.strip_prefix("- 日付:") {
            let value = value.trim();
            if header.date.is_some() {
                report(line, "`- 日付:` の行は1つだけにする".into());
                continue;
            }
            header.date = Some(value.to_string());
            if !is_valid_date(value) {
                report(
                    line,
                    format!("日付「{value}」を実在する `YYYY-MM-DD` にする"),
                );
            }
        }
    }
    if header.status.is_none() {
        report(1, "`- ステータス: <値>` の行がない".into());
    }
    if header.date.is_none() {
        report(1, "`- 日付: YYYY-MM-DD` の行がない".into());
    }
    header
}

pub(crate) fn check_sections(adr: &Adr, out: &mut Vec<Diagnostic>) {
    let doc = &adr.doc;
    let found: Vec<(String, usize)> = headings(doc, HeadingLevel::H2)
        .map(|block| (block.text().trim().to_string(), doc.line_of(block.offset)))
        .collect();
    let names: Vec<&str> = found.iter().map(|(name, _)| name.as_str()).collect();
    if names == SECTIONS {
        return;
    }
    let first_wrong = names
        .iter()
        .enumerate()
        .find(|(i, name)| SECTIONS.get(*i) != Some(*name))
        .map(|(i, _)| found[i].1);
    out.push(Diagnostic::new(
        &adr.path,
        first_wrong.unwrap_or(1),
        "struct-sections",
        format!(
            "H2見出しを「{}」の順にする（現在: 「{}」）",
            SECTIONS.join("、"),
            names.join("、")
        ),
    ));
}

pub(crate) fn check_links(path: &str, dir: &Path, doc: &Document, out: &mut Vec<Diagnostic>) {
    for link in &doc.links {
        if !link.destination.starts_with("./") {
            continue;
        }
        let target = link.destination.split('#').next().unwrap_or_default();
        if !dir.join(target).exists() {
            out.push(Diagnostic::new(
                path,
                doc.line_of(link.offset),
                "struct-link",
                format!("リンク先 {} がない", link.destination),
            ));
        }
    }
}

pub(crate) fn check_placeholders(path: &str, doc: &Document, out: &mut Vec<Diagnostic>) {
    // 和文に隣接する `TODOを` も検出するため、単語境界はASCIIで判定する。
    static MARKER: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?-u:\b)(?:TODO|TBD|FIXME)(?-u:\b)").unwrap());

    let mut found: Vec<(usize, String)> = Vec::new();
    for block in &doc.blocks {
        let text = block.text();
        for m in MARKER.find_iter(&text) {
            found.push((block.offset_at(&text, m.start()), m.as_str().to_string()));
        }
    }
    for range in &doc.html {
        for m in MARKER.find_iter(&doc.source[range.clone()]) {
            found.push((range.start + m.start(), m.as_str().to_string()));
        }
    }
    for link in &doc.links {
        for m in MARKER.find_iter(&link.destination) {
            found.push((link.offset, m.as_str().to_string()));
        }
    }
    for (offset, word) in found {
        out.push(Diagnostic::new(
            path,
            doc.line_of(offset),
            "struct-placeholder",
            format!("`{word}` が残っている"),
        ));
    }
}

/// `adrs` と `headers` は同じ順序で渡す。
pub(crate) fn check_readme(
    readme: &Document,
    adrs: &[Adr],
    headers: &[Header],
    out: &mut Vec<Diagnostic>,
) {
    static NUMBER_CELL: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^\[([0-9]{4})\]\(\./([^)#]+)\)$").unwrap());

    let mut report = |line: usize, message: String| {
        out.push(Diagnostic::new(
            README_PATH,
            line,
            "struct-readme-sync",
            message,
        ));
    };
    let Some(table) = readme
        .tables
        .iter()
        .find(|table| table.header == README_COLUMNS)
    else {
        report(
            1,
            format!("列が「{}」の一覧テーブルがない", README_COLUMNS.join("、")),
        );
        return;
    };

    let mut listed = HashSet::new();
    for row in &table.rows {
        let line = readme.line_of(row.offset);
        let cell = |i: usize| row.cells.get(i).map_or("", String::as_str);
        let Some(captures) = NUMBER_CELL.captures(cell(0)) else {
            report(
                line,
                "番号の列を `[NNNN](./ファイル名.md)` 形式にする".into(),
            );
            continue;
        };
        let (number, file_name) = (&captures[1], &captures[2]);
        let Some(index) = adrs.iter().position(|adr| adr.file_name == file_name) else {
            report(line, format!("{file_name} に対応するADRがない"));
            continue;
        };
        if !listed.insert(index) {
            report(line, format!("{file_name} の行が重複している"));
            continue;
        }
        if adrs[index].number() != Some(number) {
            report(
                line,
                format!("番号 {number} が {file_name} の番号と一致しない"),
            );
        }
        let header = &headers[index];
        let expected = [&header.title, &header.status, &header.date];
        for (column, value) in expected.into_iter().enumerate() {
            let actual = cell(column + 1);
            if let Some(value) = value
                && value != actual
            {
                report(
                    line,
                    format!(
                        "{}「{actual}」が {file_name} の「{value}」と一致しない",
                        README_COLUMNS[column + 1]
                    ),
                );
            }
        }
    }

    let table_line = readme.line_of(table.offset);
    for (index, adr) in adrs.iter().enumerate() {
        if !listed.contains(&index) {
            report(
                table_line,
                format!("一覧テーブルに {} の行がない", adr.file_name),
            );
        }
    }
}

fn headings(doc: &Document, level: HeadingLevel) -> impl Iterator<Item = &Block> {
    doc.blocks
        .iter()
        .filter(move |block| !block.quoted && block.heading == Some(level))
}

fn is_valid_date(value: &str) -> bool {
    static DATE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^([0-9]{4})-([0-9]{2})-([0-9]{2})$").unwrap());

    let Some(captures) = DATE.captures(value) else {
        return false;
    };
    let part = |i: usize| captures[i].parse::<u32>().unwrap_or(0);
    let (year, month, day) = (part(1), part(2), part(3));
    let leap = year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    (1..=days).contains(&day)
}
