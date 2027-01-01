mod common;

use common::{BODY_LINE, check_body};

fn assert_flagged(rule: &str, bodies: &[&str]) {
    for body in bodies {
        assert_eq!(check_body(body), [(BODY_LINE, rule)], "{body}");
    }
}

fn assert_accepted(bodies: &[&str]) {
    for body in bodies {
        assert_eq!(check_body(body), [], "{body}");
    }
}

/// 句点を含めて `chars` 文字の1文。
fn sentence(chars: usize) -> String {
    format!("{}。", "あ".repeat(chars - 1))
}

#[test]
fn sentence_longer_than_120_characters_is_flagged() {
    assert_accepted(&[&sentence(120), &format!("{}{}", sentence(80), sentence(80))]);
    assert_flagged("style-sentence-length", &[&sentence(121)]);
}

#[test]
fn wrapped_lines_count_as_one_sentence() {
    let body = format!("{}\n{}", "あ".repeat(60), sentence(61));

    assert_eq!(check_body(&body), [(BODY_LINE, "style-sentence-length")]);
}

#[test]
fn inline_code_urls_and_list_markers_do_not_count_toward_length() {
    let long = "x".repeat(200);
    assert_accepted(&[
        &format!("- {}", sentence(120)),
        &format!("`{long}`{}", sentence(120)),
        &format!("[参照](https://example.com/{long}){}", sentence(118)),
        &format!("<https://example.com/{long}>{}", sentence(120)),
        &format!("{}https://example.com/{long}", "あ".repeat(120)),
    ]);
}

#[test]
fn fourth_comma_in_a_sentence_is_flagged() {
    assert_accepted(&[
        "一、二、三、四である。五、六である。",
        "`a`、`b`、`c`を`、`、使う。",
    ]);
    assert_flagged("style-max-commas", &["一、二、三、四、五である。"]);
}

#[test]
fn space_between_japanese_and_raw_alphanumerics_is_flagged() {
    assert_flagged(
        "style-ja-alnum-space",
        &[
            "Git 状態を読む。",
            "1 回だけ読む。",
            "2 案を比べる。",
            "読む対象は Git。",
            "詳しくは [0001](./0001-sample.md)を読む。",
            "値は **A**である。",
        ],
    );
}

#[test]
fn spaces_around_inline_code_and_between_alphanumerics_are_accepted() {
    assert_accepted(&[
        "既定では `git` の変更を読む。",
        "`a` と `b`を読む。",
        "Nix build結果を読む。",
        "これはNix\nで作る。",
        "[URL](https://example.com/a b)を読む。",
    ]);
}

#[test]
fn polite_sentence_endings_are_flagged() {
    assert_flagged(
        "style-desu-masu",
        &[
            "これは案です。",
            "これを使います。",
            "これは案でした。",
            "これを使いました。",
            "これは使いません。",
            "これは使いませんでした。",
            "これを使いますか？",
            "これを使う（詳しくは後述します）。",
            "- 案Aを使います",
        ],
    );
}

#[test]
fn polite_forms_before_a_comma_conjunction_or_bracket_are_flagged() {
    assert_flagged(
        "style-desu-masu",
        &[
            "候補は2案ありますが、案Aを採用する。",
            "実装は可能ですが、保守費用が増える。",
            "これは案です、と書く。",
            "これは案ですけど直す。",
            "これは案ですけれど直す。",
            "これを使いますので直す。",
            "これを使いますのに直さない。",
            "これは案ですし直す。",
            "これを使いますから直す。",
            "これを使いましたが直す。",
            "これは使いませんが直す。",
            "設定を読み込みます（既定値は1件）。",
            "設定を読み込みます(既定値は1件)。",
        ],
    );
}

#[test]
fn plain_verbs_before_a_conjunction_are_accepted() {
    assert_accepted(&[
        "担当者を励ますが、任せる。",
        "作業を済ますので待つ。",
        "湯を冷ますから待つ。",
        "目を覚ましたが、起きない。",
        "担当者を励ました。",
        "担当者を励ます（週に1回）。",
    ]);
}

#[test]
fn plain_endings_that_resemble_polite_ones_are_accepted() {
    assert_accepted(&[
        "担当者を励ます。",
        "作業を済ます。",
        "文体は`です。`を避ける。",
        "「です・ます」の混在を検出する。",
        "ますます長くなる。",
    ]);
}

#[test]
fn bold_label_with_colon_in_a_list_item_is_flagged() {
    assert_flagged(
        "style-ai-syntax",
        &[
            "- **項目**: 説明する",
            "- **項目**：説明する",
            "- **項目:** 説明する",
        ],
    );
    assert_accepted(&["- **項目**は必須である", "**注意**: 上書きする。"]);
}

#[test]
fn bold_list_label_containing_a_url_or_a_line_break_is_judged() {
    assert_accepted(&[
        "- **https://example.com**",
        "- **採用する\n  理由**",
        "- **https://example.com**を読む",
    ]);
    assert_flagged(
        "style-ai-syntax",
        &[
            "- **https://example.com**: 説明",
            "- **https://example.com:** 説明",
            "- **採用する\n  理由**: 説明",
        ],
    );
}

#[test]
fn decorative_emoji_at_the_start_of_a_list_item_is_flagged() {
    assert_flagged(
        "style-ai-syntax",
        &[
            "- ✅ 対応する",
            "- ❌ 対応しない",
            "- 💡 案である",
            "- 🚀 速い",
        ],
    );
    assert_accepted(&["- 左から右（→）へ進む", "`✅`を表示する。"]);
}

#[test]
fn bold_in_a_heading_is_flagged() {
    assert_flagged("style-ai-syntax", &["### **背景**の補足"]);
}

#[test]
fn disable_comments_apply_to_each_bold_in_a_heading() {
    let disabled = "<!-- doc-lint-disable -->**例外**<!-- doc-lint-enable -->";

    assert_accepted(&[&format!("### 比較 {disabled}")]);
    assert_flagged("style-ai-syntax", &[&format!("### **比較** {disabled}")]);
}

#[test]
fn colon_after_a_predicate_before_a_list_or_code_is_flagged() {
    assert_flagged(
        "style-ai-syntax",
        &[
            "次の処理をする:\n\n- 読む",
            "次のように実行します：\n```\ncargo test\n```",
            "次の順で進めた:\n1. 読む",
        ],
    );
    assert_eq!(
        check_body("- 次の処理をする:\n  - 読む"),
        [(BODY_LINE, "style-ai-syntax")]
    );
}

#[test]
fn colon_after_a_noun_or_without_a_following_list_is_accepted() {
    assert_accepted(&[
        "対象:\n\n- 読む",
        "旧版との違い:\n\n- 読む",
        "次の処理をする: 読む。",
        "- 次の処理をする:\n- 読む",
    ]);
}

#[test]
fn hype_words_are_flagged() {
    for word in ["革命的", "画期的", "圧倒的", "世界初", "劇的に"] {
        assert_flagged("style-ai-syntax", &[&format!("これは{word}な案である。")]);
    }
}

#[test]
fn each_word_to_avoid_is_flagged() {
    let phrases = [
        "確認を行う",
        "確認を行い",
        "確認を行っ",
        "確認を行わ",
        "確認を行え",
        "ここにおいて",
        "これに関して",
        "読むことをすることができ",
        "適切な",
        "適切に",
        "効果的な",
        "効果的に",
        "様々",
        "さまざま",
        "柔軟な",
        "柔軟に",
        "しっかり",
        "これで足りる",
        "これで足りれ",
        "手元",
        "本丸",
        "目玉",
        "導出",
        "正本",
        "退行",
        "毀損",
        "帰結",
        "所与",
        "表出",
    ];
    for phrase in phrases {
        assert_flagged("style-forbidden-words", &[&format!("{phrase}。")]);
    }
}

#[test]
fn headings_and_table_cells_are_checked() {
    assert_flagged("style-forbidden-words", &["### 手元の環境"]);
    assert_eq!(
        check_body("| 列 |\n| --- |\n| 手元 |"),
        [(BODY_LINE + 2, "style-forbidden-words")]
    );
}

#[test]
fn code_and_quotes_are_not_checked() {
    assert_accepted(&[
        "`手元`を検出する。",
        "```\n手元の Git です。\n```",
        "    手元の Git です。",
        "> 手元の Git です。",
        "> 引用する。\n手元の Git です。",
    ]);
}

#[test]
fn disable_comments_skip_only_the_enclosed_range() {
    assert_accepted(&[
        "<!-- doc-lint-disable -->\n手元の Git です。\n<!-- doc-lint-enable -->",
        "前文<!-- doc-lint-disable -->手元<!-- doc-lint-enable -->後文。",
    ]);
    assert_eq!(
        check_body("<!-- doc-lint-disable -->\n手元\n<!-- doc-lint-enable -->\n\n本丸"),
        [(BODY_LINE + 4, "style-forbidden-words")]
    );
}

#[test]
fn disable_comment_written_as_code_does_not_disable_checks() {
    assert_eq!(
        check_body("`<!-- doc-lint-disable -->`で除外する。\n\n手元"),
        [(BODY_LINE + 2, "style-forbidden-words")]
    );
}
