//! `nucleo-matcher` を包む薄いラッパー（ADR-0011）。照合方式を差し替えるときに、呼び出し側を
//! 変更せずに済むようにする。

use std::cmp::Reverse;
use std::sync::Arc;

use nucleo_matcher::pattern::{AtomKind, CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32String};

/// 照合する文字列。キー入力のたびに変換し直さないように、UTF-32の表現を保持する。
#[derive(Debug)]
pub(crate) struct Candidate {
    text: String,
    haystack: Utf32String,
}

impl Candidate {
    pub(crate) fn new(text: String) -> Self {
        let haystack = Utf32String::from(text.as_str());
        Self { text, haystack }
    }

    pub(crate) fn text(&self) -> &str {
        &self.text
    }
}

/// 絞り込みの対象の一覧。別のスレッドで実行する絞り込みと共有するため、作成後は変更しない。
#[derive(Debug, Clone, Default)]
pub struct Candidates(Arc<[Candidate]>);

impl Candidates {
    pub(crate) fn new(texts: impl IntoIterator<Item = String>) -> Self {
        Self(texts.into_iter().map(Candidate::new).collect())
    }

    pub(crate) fn get(&self, index: usize) -> &Candidate {
        &self.0[index]
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &Candidate> {
        self.0.iter()
    }
}

#[derive(Debug)]
pub(crate) struct FuzzyMatcher(Matcher);

impl FuzzyMatcher {
    pub(crate) fn new() -> Self {
        Self(Matcher::new(Config::DEFAULT.match_paths()))
    }

    /// 一致した候補の添字を、スコアの高い順に返す。同点は短い候補を先にする。`query` が
    /// 空白だけの場合は、すべての候補を元の順で返す。
    pub(crate) fn rank<'a>(
        &mut self,
        query: &str,
        candidates: impl Iterator<Item = &'a Candidate>,
    ) -> Vec<usize> {
        let pattern = pattern(query);
        if pattern.atoms.is_empty() {
            return (0..candidates.count()).collect();
        }
        let mut matches: Vec<(Reverse<u32>, usize, usize)> = candidates
            .enumerate()
            .filter_map(|(index, candidate)| {
                let haystack = candidate.haystack.slice(..);
                let score = pattern.score(haystack, &mut self.0)?;
                Some((Reverse(score), haystack.len(), index))
            })
            .collect();
        matches.sort_unstable();
        matches.into_iter().map(|(_, _, index)| index).collect()
    }

    /// 一致した候補の添字を、順位を付けずに元の順で返す。`query` が空白だけの場合は、すべて
    /// 一致する。
    pub(crate) fn filter<'a>(
        &mut self,
        query: &str,
        candidates: impl Iterator<Item = &'a Candidate>,
    ) -> Vec<usize> {
        let pattern = pattern(query);
        candidates
            .enumerate()
            .filter(|(_, candidate)| {
                pattern
                    .score(candidate.haystack.slice(..), &mut self.0)
                    .is_some()
            })
            .map(|(index, _)| index)
            .collect()
    }

    /// `query` に一致した文字の位置を、`candidate` の文字（`char`）単位で昇順に返す。
    pub(crate) fn positions(&mut self, query: &str, candidate: &Candidate) -> Vec<usize> {
        let mut indices = Vec::new();
        if pattern(query)
            .indices(candidate.haystack.slice(..), &mut self.0, &mut indices)
            .is_none()
        {
            return Vec::new();
        }
        indices.sort_unstable();
        indices.dedup();
        grapheme_to_char_indices(&candidate.text, &indices)
    }
}

/// スマートケースとスペース区切りの複数語検索。ファイル名に含まれる `$` や `!` を検索
/// できるように、fzf形式の記号は解釈しない。
fn pattern(query: &str) -> Pattern {
    // 日本語IMEのスペースは全角で入力されることがあるため、区切りとして扱う。
    Pattern::new(
        &query.replace('\u{3000}', " "),
        CaseMatching::Smart,
        Normalization::Smart,
        AtomKind::Fuzzy,
    )
}

/// `nucleo-matcher` は非ASCIIの文字列を書記素ごとに1文字として照合するため、返される位置を
/// `char` の位置へ戻す。
fn grapheme_to_char_indices(text: &str, graphemes: &[u32]) -> Vec<usize> {
    if text.is_ascii() {
        return graphemes.iter().map(|&index| index as usize).collect();
    }
    let rope = crop::Rope::from(text);
    let mut wanted = graphemes.iter().map(|&index| index as usize).peekable();
    let mut positions = Vec::with_capacity(graphemes.len());
    let mut char_index = 0;
    for (grapheme_index, grapheme) in rope.graphemes().enumerate() {
        if wanted.next_if_eq(&grapheme_index).is_some() {
            positions.push(char_index);
        }
        char_index += grapheme.chars().count();
    }
    positions
}
