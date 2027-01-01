//! セッション内のExコマンドと検索の履歴（ADR-0046）。

use std::collections::VecDeque;

use crate::vim::{CommandLineKind, KeyCode, KeyEvent};

/// 履歴の種類ごとに保持する件数の上限。
const LIMIT: usize = 100;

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

#[derive(Debug, Default)]
pub(crate) struct CommandHistory {
    ex: History,
    search: History,
}

impl CommandHistory {
    /// 確定した入力を記録し、巡回を終える。空白だけの入力と、最新の項目と同じ入力は追加しない。
    pub fn record(&mut self, kind: CommandLineKind, line: &str) {
        self.stop_browsing();
        if line.trim().is_empty() {
            return;
        }
        if let Some(history) = self.history_mut(kind) {
            history.push(line);
        }
    }

    /// `current` を入力中の欄で `step` の向きに移り、置き換える内容を返す。移る先がなければ
    /// `None`。
    pub fn recall(
        &mut self,
        kind: CommandLineKind,
        step: HistoryStep,
        current: &str,
    ) -> Option<String> {
        let history = self.history_mut(kind)?;
        match step {
            HistoryStep::Older => history.older(current),
            HistoryStep::Newer => history.newer(),
        }
    }

    /// 次の呼び出しは、その時点の入力を起点にして最新の項目から始める。
    pub fn stop_browsing(&mut self) {
        self.ex.browsing = None;
        self.search.browsing = None;
    }

    /// ファイル名の入力欄は、履歴を持たない。
    fn history_mut(&mut self, kind: CommandLineKind) -> Option<&mut History> {
        match kind {
            CommandLineKind::Ex => Some(&mut self.ex),
            CommandLineKind::Search(_) => Some(&mut self.search),
            CommandLineKind::NewEntry | CommandLineKind::Rename => None,
        }
    }
}

#[derive(Debug, Default)]
struct History {
    /// 古い順。
    entries: VecDeque<String>,
    browsing: Option<Browsing>,
}

#[derive(Debug)]
struct Browsing {
    index: usize,
    /// 巡回を始める直前の入力。
    draft: String,
}

impl History {
    fn push(&mut self, line: &str) {
        if self.entries.back().is_some_and(|newest| newest == line) {
            return;
        }
        if self.entries.len() == LIMIT {
            self.entries.pop_front();
        }
        self.entries.push_back(line.to_string());
    }

    fn older(&mut self, current: &str) -> Option<String> {
        let index = match &mut self.browsing {
            Some(browsing) => {
                browsing.index = browsing.index.checked_sub(1)?;
                browsing.index
            }
            None => {
                let index = self.entries.len().checked_sub(1)?;
                self.browsing = Some(Browsing {
                    index,
                    draft: current.to_string(),
                });
                index
            }
        };
        self.entries.get(index).cloned()
    }

    fn newer(&mut self) -> Option<String> {
        let browsing = self.browsing.as_mut()?;
        match self.entries.get(browsing.index + 1) {
            Some(entry) => {
                browsing.index += 1;
                Some(entry.clone())
            }
            None => self.browsing.take().map(|browsing| browsing.draft),
        }
    }
}
