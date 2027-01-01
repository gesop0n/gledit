//! 文章・スタイルチェック。形態素解析は使わない（ADR-0039）。

use std::sync::LazyLock;

use regex::Regex;

use crate::Diagnostic;
use crate::markdown::{Block, Char, Document, PLACEHOLDER};

const MAX_SENTENCE_CHARS: usize = 120;
const MAX_COMMAS: usize = 3;

pub(crate) fn check(path: &str, doc: &Document, out: &mut Vec<Diagnostic>) {
    let mut report = |offset: usize, rule: &'static str, message: String| {
        out.push(Diagnostic::new(path, doc.line_of(offset), rule, message));
    };
    for block in doc.blocks.iter().filter(|block| !block.quoted) {
        check_sentences(doc, block, &mut report);

        // 以降の規則は、検出位置が除外範囲にあるかで判定する。
        let mut report = |offset: usize, rule: &'static str, message: String| {
            if !doc.is_disabled(offset) {
                report(offset, rule, message);
            }
        };
        check_spaces(block, &mut report);
        let text = block.text();
        check_desu_masu(block, &text, &mut report);
        check_ai_syntax(block, &text, &mut report);
        check_forbidden_words(block, &text, &mut report);
    }
}

type Report<'a> = dyn FnMut(usize, &'static str, String) + 'a;

fn check_sentences(doc: &Document, block: &Block, report: &mut Report) {
    for sentence in block
        .chars
        .split_inclusive(|c| matches!(c.value, '。' | '！' | '？'))
    {
        let counted: Vec<Char> = sentence
            .iter()
            .copied()
            .filter(|c| c.value != PLACEHOLDER && !doc.is_disabled(c.offset))
            .collect();
        let Some(start) = counted.iter().position(|c| !c.value.is_whitespace()) else {
            continue;
        };
        let end = counted
            .iter()
            .rposition(|c| !c.value.is_whitespace())
            .unwrap_or(start);
        let body = &counted[start..=end];

        if body.len() > MAX_SENTENCE_CHARS {
            report(
                body[0].offset,
                "style-sentence-length",
                format!(
                    "1文が{}文字ある（上限は{MAX_SENTENCE_CHARS}文字）",
                    body.len()
                ),
            );
        }
        let commas = body.iter().filter(|c| c.value == '、').count();
        if commas > MAX_COMMAS {
            report(
                body[0].offset,
                "style-max-commas",
                format!("1文に読点が{commas}個ある（上限は{MAX_COMMAS}個）"),
            );
        }
    }
}

fn check_spaces(block: &Block, report: &mut Report) {
    let chars = &block.chars;
    let is_space = |c: char| c == ' ' || c == '\t';
    let mut i = 0;
    while i < chars.len() {
        if !is_space(chars[i].value) {
            i += 1;
            continue;
        }
        let start = i;
        while i < chars.len() && is_space(chars[i].value) {
            i += 1;
        }
        let (Some(before), Some(after)) = (start.checked_sub(1).map(|b| chars[b]), chars.get(i))
        else {
            continue;
        };
        let mixed = (is_japanese(before.value) && after.value.is_ascii_alphanumeric())
            || (before.value.is_ascii_alphanumeric() && is_japanese(after.value));
        if mixed {
            let excerpt: String = chars[start.saturating_sub(4)..(i + 4).min(chars.len())]
                .iter()
                .map(|c| c.value)
                .filter(|&c| c != PLACEHOLDER)
                .collect();
            report(
                chars[start].offset,
                "style-ja-alnum-space",
                format!("和文と英数字の間の半角スペースを削除する（「{excerpt}」）"),
            );
        }
    }
}

fn check_desu_masu(block: &Block, text: &str, report: &mut Report) {
    // 敬体の後ろが文や節の切れ目である場合に限り、語の一部との一致を避ける。
    static ENDING: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(ませんでした|でした|ました|ません|でしょう|ましょう|ください|下さい|です|ます)",
            r"[かねよ]?[ \t]*(?:[。！？!?（(）)、]|が|けど|けれど|ので|のに|し|から|$)",
        ))
        .unwrap()
    });

    for captures in ENDING.captures_iter(text) {
        let Some(ending) = captures.get(1) else {
            continue;
        };
        // 「励ます」「励ました」のように、辞書形が「ます」で終わる動詞は除く。
        let plain_verb = matches!(ending.as_str(), "ます" | "ました")
            && text[..ending.start()].ends_with(['励', '済', '冷', '覚', '澄', '悩', '醒']);
        if !plain_verb {
            report(
                block.offset_at(text, ending.start()),
                "style-desu-masu",
                format!("「{}」を、だ・である調にする", ending.as_str()),
            );
        }
    }
}

fn check_ai_syntax(block: &Block, text: &str, report: &mut Report) {
    static PREDICATE_COLON: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?:[うくぐすつぬぶむるただ]|ません|ない|しい|たい)[ \t]*([:：])[ \t]*$")
            .unwrap()
    });
    static HYPE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new("革命的|画期的|圧倒的|世界初|劇的に").unwrap());
    const RULE: &str = "style-ai-syntax";

    if let Some(end) = block.lead_strong_end {
        let is_colon = |c: &Char| c.value == ':' || c.value == '：';
        let inside = block
            .chars
            .iter()
            .rfind(|c| c.offset < end)
            .is_some_and(is_colon);
        let after = block
            .chars
            .iter()
            .find(|c| c.offset >= end && !c.value.is_whitespace())
            .is_some_and(is_colon);
        if inside || after {
            report(
                block.offset,
                RULE,
                "太字とコロンで始まる箇条書きを、通常の文にする".into(),
            );
        }
    }
    if block.item_lead
        && let Some(first) = block.chars.iter().find(|c| !c.value.is_whitespace())
        && is_emoji(first.value)
    {
        report(
            first.offset,
            RULE,
            format!("箇条書きの先頭の絵文字「{}」を削除する", first.value),
        );
    }
    if block.heading.is_some() {
        for &offset in &block.strong_offsets {
            report(offset, RULE, "見出しの太字を外す".into());
        }
    }
    if block.before_list_or_code
        && let Some(colon) = PREDICATE_COLON.captures(text).and_then(|c| c.get(1))
    {
        report(
            block.offset_at(text, colon.start()),
            RULE,
            "述語の直後のコロンを、句点にする".into(),
        );
    }
    for m in HYPE.find_iter(text) {
        report(
            block.offset_at(text, m.start()),
            RULE,
            format!("誇張表現「{}」を、具体的な事実に置き換える", m.as_str()),
        );
    }
}

fn check_forbidden_words(block: &Block, text: &str, report: &mut Report) {
    static WORDS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            "を行[ういっえわ]|において|に関して|することができ|適切[なに]|効果的[なに]|",
            "様々|さまざま|柔軟[なに]|しっかり|で足り[るれ]|手元|本丸|目玉|導出|正本|",
            "退行|毀損|帰結|所与|表出",
        ))
        .unwrap()
    });

    for m in WORDS.find_iter(text) {
        report(
            block.offset_at(text, m.start()),
            "style-forbidden-words",
            format!("避ける表現「{}」を言い換える", m.as_str()),
        );
    }
}

fn is_japanese(c: char) -> bool {
    // 中黒（U+30FB）は記号なので含めない。
    matches!(c,
        '\u{3005}'..='\u{3007}'
        | '\u{3041}'..='\u{309F}'
        | '\u{30A1}'..='\u{30FA}'
        | '\u{30FC}'..='\u{30FF}'
        | '\u{3400}'..='\u{4DBF}'
        | '\u{4E00}'..='\u{9FFF}'
        | '\u{F900}'..='\u{FAFF}'
        | '\u{FF66}'..='\u{FF9F}'
        | '\u{20000}'..='\u{3FFFF}')
}

fn is_emoji(c: char) -> bool {
    matches!(c,
        '\u{203C}'
        | '\u{2049}'
        | '\u{2139}'
        | '\u{23E9}'..='\u{23FA}'
        | '\u{2600}'..='\u{27BF}'
        | '\u{2B00}'..='\u{2BFF}'
        | '\u{1F000}'..='\u{1FAFF}')
}
