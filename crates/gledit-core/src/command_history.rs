//! Exコマンドと検索の履歴（ADR-0046）と、保存していない変更の追跡（ADR-0050）。

use std::collections::VecDeque;

use crate::search::CaseSensitivity;
use crate::vim::{CommandLineKind, KeyCode, KeyEvent};

/// 履歴の種類ごとに保持する件数の上限。
const LIMIT: usize = 100;
/// 保存する1項目の長さの上限（バイト）。超える項目は、起動している間だけ保持する。
pub(crate) const MAX_ENTRY_BYTES: usize = 4096;

/// 履歴をたどる向き。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HistoryStep {
    Older,
    Newer,
}

impl HistoryStep {
    /// `↑` / `Ctrl+p` は古い項目、`↓` / `Ctrl+n` は新しい項目へ移る。
    pub fn from_key(key: KeyEvent) -> Option<Self> {
        if key.modifiers.meta {
            return None;
        }
        match (key.code, key.modifiers.ctrl) {
            (KeyCode::Up, false) | (KeyCode::Char('p'), true) => Some(Self::Older),
            (KeyCode::Down, false) | (KeyCode::Char('n'), true) => Some(Self::Newer),
            _ => None,
        }
    }
}

/// 検索語の照合方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SearchKind {
    #[default]
    Literal,
    Regex,
}

/// 検索の条件のうち、検索語以外のもの。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SearchMode {
    pub kind: SearchKind,
    pub case: CaseSensitivity,
}

impl Default for SearchMode {
    /// `/` / `?` の固定文字列とスマートケース（ADR-0013）。
    fn default() -> Self {
        Self {
            kind: SearchKind::Literal,
            case: CaseSensitivity::Smart,
        }
    }
}

/// 検索履歴の1項目。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SearchHistoryEntry {
    pub pattern: String,
    pub mode: SearchMode,
}

/// 履歴の項目。
trait Entry: Clone + PartialEq {
    /// コマンドラインへ呼び出す文字列。
    fn line(&self) -> &str;
}

impl Entry for String {
    fn line(&self) -> &str {
        self
    }
}

impl Entry for SearchHistoryEntry {
    fn line(&self) -> &str {
        &self.pattern
    }
}

/// 最新の項目として追加する。空白だけの項目と、最新の項目と同じ項目は追加せず、上限を超える
/// 場合は最も古い項目を捨てる。
fn push<E: Entry>(entries: &mut VecDeque<E>, entry: E) {
    if entry.line().trim().is_empty() || entries.back() == Some(&entry) {
        return;
    }
    if entries.len() == LIMIT {
        entries.pop_front();
    }
    entries.push_back(entry);
}

/// Exコマンドと検索の履歴の内容。どちらも古い順。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HistoryData {
    pub ex: VecDeque<String>,
    pub search: VecDeque<SearchHistoryEntry>,
}

impl HistoryData {
    /// 保存する内容へ、`newer` の項目を後から記録したものとして追加する。[`MAX_ENTRY_BYTES`] より
    /// 長い項目は追加しない。
    fn append(&mut self, newer: &Self) {
        for line in &newer.ex {
            if line.len() <= MAX_ENTRY_BYTES {
                push(&mut self.ex, line.clone());
            }
        }
        for entry in &newer.search {
            if entry.pattern.len() <= MAX_ENTRY_BYTES {
                push(&mut self.search, entry.clone());
            }
        }
    }
}

/// 保存していない履歴の変更。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HistoryChanges {
    /// それまでの内容を消去してから `added` を追加する。
    pub cleared: bool,
    /// このプロセスで記録した項目。
    pub added: HistoryData,
}

impl HistoryChanges {
    fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// ほかのプロセスも書き込む `base` へ変更を適用する。
    pub fn apply_to(&self, base: HistoryData) -> HistoryData {
        let mut merged = HistoryData::default();
        if !self.cleared {
            merged.append(&base);
        }
        merged.append(&self.added);
        merged
    }

    /// `self` の後に `later` を行った場合の変更。
    fn then(self, later: Self) -> Self {
        if later.cleared {
            return later;
        }
        Self {
            cleared: self.cleared,
            added: later.apply_to(self.added),
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct CommandHistory {
    ex: History<String>,
    search: History<SearchHistoryEntry>,
    unsaved: HistoryChanges,
    /// 設定で保存を無効にしている。この間の変更は、後で有効にしても保存しない。
    session_only: bool,
}

impl CommandHistory {
    /// 確定した入力を記録し、巡回を終える。空白だけの入力と、最新の項目と同じ入力は追加しない。
    /// `mode` は検索の条件で、Exコマンドでは使わない。
    pub fn record(&mut self, kind: CommandLineKind, line: &str, mode: SearchMode) {
        self.stop_browsing();
        let mut added = HistoryData::default();
        match kind {
            CommandLineKind::Ex => push(&mut added.ex, line.to_string()),
            CommandLineKind::Search(_) => push(
                &mut added.search,
                SearchHistoryEntry {
                    pattern: line.to_string(),
                    mode,
                },
            ),
            CommandLineKind::NewEntry
            | CommandLineKind::Rename
            | CommandLineKind::ProjectReplacement
            | CommandLineKind::RenameSymbol => {}
        }
        for line in &added.ex {
            push(&mut self.ex.entries, line.clone());
        }
        for entry in &added.search {
            push(&mut self.search.entries, entry.clone());
        }
        // 直前の保存の後に、ほかのプロセスが項目を追加している場合がある。セッション内で
        // 統合した入力も、最新の項目として保存する。
        if !self.session_only {
            self.unsaved.added.append(&added);
        }
    }

    /// `current` を `mode` の条件で入力中の欄で `step` の向きに移り、置き換える内容と条件を返す。
    /// 移る先がなければ `None`。Exコマンドの条件は `mode` のまま返す。ファイル名の入力欄は、
    /// 履歴を持たない。
    pub fn recall(
        &mut self,
        kind: CommandLineKind,
        step: HistoryStep,
        current: &str,
        mode: SearchMode,
    ) -> Option<(String, SearchMode)> {
        match kind {
            CommandLineKind::Ex => self
                .ex
                .recall(step, current.to_string())
                .map(|line| (line, mode)),
            CommandLineKind::Search(_) => {
                let current = SearchHistoryEntry {
                    pattern: current.to_string(),
                    mode,
                };
                self.search
                    .recall(step, current)
                    .map(|entry| (entry.pattern, entry.mode))
            }
            CommandLineKind::NewEntry
            | CommandLineKind::Rename
            | CommandLineKind::ProjectReplacement
            | CommandLineKind::RenameSymbol => None,
        }
    }

    /// 次の呼び出しは、その時点の入力を起点にして最新の項目から始める。
    pub fn stop_browsing(&mut self) {
        self.ex.browsing = None;
        self.search.browsing = None;
    }

    /// ファイルから読み込んだ内容を、このセッションで記録した項目より古いものとして取り込む。
    pub fn load(&mut self, data: HistoryData) {
        self.ex.prepend(data.ex);
        self.search.prepend(data.search);
    }

    pub fn clear(&mut self) {
        self.ex = History::default();
        self.search = History::default();
        self.unsaved = HistoryChanges {
            cleared: !self.session_only,
            added: HistoryData::default(),
        };
    }

    /// 変更を保存するか。
    pub fn set_persistent(&mut self, persistent: bool) {
        self.session_only = !persistent;
        if self.session_only {
            self.unsaved = HistoryChanges::default();
        }
    }

    pub fn is_persistent(&self) -> bool {
        !self.session_only
    }

    /// 保存していない変更があるか。
    pub fn has_unsaved(&self) -> bool {
        !self.unsaved.is_empty()
    }

    /// 保存する変更を取り出す。変更がなければ `None`。
    pub fn take_unsaved(&mut self) -> Option<HistoryChanges> {
        self.has_unsaved()
            .then(|| std::mem::take(&mut self.unsaved))
    }

    /// 保存に失敗した `changes` を、取り出した後の変更より前の変更として戻す。
    pub fn restore_unsaved(&mut self, changes: HistoryChanges) {
        if !self.session_only {
            self.unsaved = changes.then(std::mem::take(&mut self.unsaved));
        }
    }
}

#[derive(Debug, Default)]
struct History<E> {
    /// 古い順。
    entries: VecDeque<E>,
    browsing: Option<Browsing<E>>,
}

#[derive(Debug)]
struct Browsing<E> {
    index: usize,
    /// 巡回を始める直前の入力。
    draft: E,
}

impl<E: Entry> History<E> {
    fn recall(&mut self, step: HistoryStep, current: E) -> Option<E> {
        match step {
            HistoryStep::Older => self.older(current),
            HistoryStep::Newer => self.newer(),
        }
    }

    fn older(&mut self, current: E) -> Option<E> {
        let index = match &mut self.browsing {
            Some(browsing) => {
                browsing.index = browsing.index.checked_sub(1)?;
                browsing.index
            }
            None => {
                let index = self.entries.len().checked_sub(1)?;
                self.browsing = Some(Browsing {
                    index,
                    draft: current,
                });
                index
            }
        };
        self.entries.get(index).cloned()
    }

    fn newer(&mut self) -> Option<E> {
        let browsing = self.browsing.as_mut()?;
        if browsing.index + 1 < self.entries.len() {
            browsing.index += 1;
            let index = browsing.index;
            return self.entries.get(index).cloned();
        }
        self.browsing.take().map(|browsing| browsing.draft)
    }

    fn prepend(&mut self, older: VecDeque<E>) {
        let newer = std::mem::take(&mut self.entries);
        // 巡回中は、表示している項目を指し続けるように、最新端からの距離を保つ。
        let from_end = self
            .browsing
            .as_ref()
            .map(|browsing| newer.len() - browsing.index);
        for entry in older.into_iter().chain(newer) {
            push(&mut self.entries, entry);
        }
        if let Some((browsing, from_end)) = self.browsing.as_mut().zip(from_end) {
            browsing.index = self.entries.len() - from_end;
        }
    }
}
