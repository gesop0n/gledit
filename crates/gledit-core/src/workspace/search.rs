//! 文書内検索の状態、移動、強調（ADR-0013、ADR-0054）。
//!
//! 照合は [`WorkspaceEffect::SearchDocument`] で呼び出し側に任せ、結果を待つ移動は保留して
//! 結果が届いてから適用する。

use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::Workspace;
use crate::command_history::SearchKind;
use crate::editor::clamp_normal_cursor;
use crate::effect::{RequestId, WorkspaceEffect};
use crate::position::ByteOffset;
use crate::regex_engine::{self, RegexError};
use crate::render::Decorations;
use crate::search::{
    CaseSensitivity, SEARCH_MATCH_LIMIT, SearchDirection, SearchMatches, SearchQuery, Step,
};
use crate::selection::Selection;
use crate::vim::VimMode;
use crate::{DisplayColumn, DocumentId, DocumentRevision, EditorView, TextBuffer, ViewId, word};

#[derive(Debug, Default)]
pub(super) struct SearchState {
    /// 直近に確定した検索。`n` / `N` で使う。
    last: Option<LastSearch>,
    /// `/` / `?` で入力中の検索。
    input: Option<SearchInput>,
    /// 一致を強調する。
    highlight: bool,
    results: Option<SearchResults>,
    pending: Option<PendingSearch>,
    /// 検索の結果を待っている移動。
    jump: Option<Jump>,
    /// 直近の移動で選んだ一致。
    current: Option<CurrentMatch>,
}

/// 検索の移動で選んだ一致。Normalのカーソルは行末に置けないため、行末の空の一致と、最後の文字の
/// 前の空の一致は、カーソルが同じ位置になる。どちらを選んだかを覚えて、次の移動の起点と、現在の
/// 一致の強調に使う。
#[derive(Debug, Clone)]
struct CurrentMatch {
    view: ViewId,
    document: DocumentId,
    revision: DocumentRevision,
    query: SearchQuery,
    /// 一致の開始位置。
    start: ByteOffset,
    /// この一致へ移ったときのカーソル位置。カーソルが動くと、選んでいない扱いにする。
    cursor: ByteOffset,
}

impl SearchState {
    /// 強調と移動の対象にする検索条件。
    fn live_query(&self) -> Option<SearchQuery> {
        match &self.input {
            Some(input) => input.is_searchable().then(|| input.query(&input.pattern)),
            None => self
                .last
                .as_ref()
                .filter(|_| self.highlight)
                .map(|last| last.query.clone()),
        }
    }
}

#[derive(Debug)]
struct LastSearch {
    query: SearchQuery,
    direction: SearchDirection,
}

#[derive(Debug)]
struct SearchInput {
    direction: SearchDirection,
    count: usize,
    /// 確定済みの検索語。IMEの変換中の文字列は含まない。
    pattern: String,
    /// `Ctrl+r` で切り替える、正規表現の検索（ADR-0054）。
    regex: bool,
    /// `pattern` が正規表現として不正な理由。
    error: Option<RegexError>,
    origin: Origin,
    /// 取り消したときに戻す、開始前の強調の状態。
    highlight_before: bool,
}

impl SearchInput {
    fn is_searchable(&self) -> bool {
        !self.pattern.is_empty() && self.error.is_none()
    }

    fn query(&self, pattern: &str) -> SearchQuery {
        SearchQuery {
            pattern: pattern.to_string(),
            whole_word: false,
            regex: self.regex,
        }
    }
}

/// 検索を始める前の表示位置。
#[derive(Debug, Clone)]
struct Origin {
    view: ViewId,
    selection: Selection,
    goal_column: Option<DisplayColumn>,
    scroll_top_line: usize,
    scroll_left_column: DisplayColumn,
    seen_cursor: Option<(usize, usize, usize)>,
    /// 検索中に表示範囲が縮んだことを、戻した後の追従で判定するために残す。
    seen_viewport: Option<(usize, usize)>,
    /// 開始前の位置で選んでいた一致。
    current: Option<CurrentMatch>,
}

#[derive(Debug)]
struct SearchResults {
    document: DocumentId,
    revision: DocumentRevision,
    query: SearchQuery,
    matches: SearchMatches,
}

/// 結果を待っている検索。破棄すると走査を打ち切らせる。
#[derive(Debug)]
struct PendingSearch {
    request: RequestId,
    document: DocumentId,
    revision: DocumentRevision,
    query: SearchQuery,
    debounce: bool,
    cancel: Arc<AtomicBool>,
}

impl Drop for PendingSearch {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

#[derive(Debug)]
pub(super) struct Jump {
    view: ViewId,
    /// 探し始める位置。`None` は、折り返した後の文書の端。
    from: Option<ByteOffset>,
    direction: SearchDirection,
    remaining: usize,
    wrapped: bool,
    /// 検索欄からの移動の、開始前の位置。一致がなければここに戻る。
    origin: Option<Origin>,
    /// 検索欄への入力中の移動。結果をステータスバーに表示せず、検索をデバウンスする。
    preview: bool,
    /// 移る前の位置を移動履歴に残す。
    record: bool,
}

fn regex_error(pattern: &str) -> Option<RegexError> {
    regex_engine::compile(pattern, CaseSensitivity::Smart).err()
}

/// 文書の順に並ぶ重ならない `items` のうち、`range_of` の範囲が `lines` の行に重なるもの。
pub(super) fn ranges_in_lines<'a, T>(
    buffer: &TextBuffer,
    items: &'a [T],
    lines: &Range<usize>,
    range_of: impl Fn(&T) -> &Range<ByteOffset>,
) -> &'a [T] {
    let start = buffer
        .line_start_byte(lines.start)
        .unwrap_or(buffer.byte_len());
    let end = lines
        .end
        .checked_sub(1)
        .and_then(|line| buffer.line_end_byte(line))
        .unwrap_or(buffer.byte_len());
    // 表示する最初の行の先頭にある空の一致は、終端が `start` でも可視行に含める。
    let first = items.partition_point(|item| {
        let range = range_of(item);
        range.end <= start && range.start < start
    });
    let last = items
        .partition_point(|item| range_of(item).start <= end)
        .max(first);
    &items[first..last]
}

/// 選んでいる一致がないときに、カーソル `head` から `direction` へ探す起点。前方では、カーソルの
/// 書記素の中から始まる一致を飛ばす。カーソルが行の最後の書記素にある場合は、`$` などの行末の
/// 空の一致も飛ばす。その一致へ移ってもカーソルは最後の書記素のままで、動かないように見える。
fn search_from(buffer: &TextBuffer, head: ByteOffset, direction: SearchDirection) -> ByteOffset {
    match direction {
        SearchDirection::Forward => {
            let next = buffer.next_grapheme_boundary(head);
            let line = buffer.byte_to_point(head).line;
            if next > head && buffer.line_end_byte(line) == Some(next) {
                return next;
            }
            ByteOffset(next.0.saturating_sub(1).max(head.0))
        }
        SearchDirection::Backward => head,
    }
}

impl Workspace {
    pub(super) fn begin_search(&mut self, direction: SearchDirection, count: usize) {
        self.search.input = Some(SearchInput {
            direction,
            count,
            pattern: String::new(),
            regex: false,
            error: None,
            origin: self.current_origin(),
            highlight_before: self.search.highlight,
        });
    }

    fn current_origin(&self) -> Origin {
        let view = self.view();
        Origin {
            view: self.active_view_id(),
            selection: view.selection(),
            goal_column: view.goal_column(),
            scroll_top_line: view.scroll_top_line,
            scroll_left_column: view.scroll_left_column,
            seen_cursor: view.seen_cursor,
            seen_viewport: view.seen_viewport,
            current: self.current_match().cloned(),
        }
    }

    /// `current` を選んだ後、カーソルが `head` にあるまま、表示する本文が変わっていないか。
    fn is_selected_at(&self, current: &CurrentMatch, head: ByteOffset) -> bool {
        current.view == self.active_view_id()
            && current.document == self.view().document_id()
            && current.revision == self.document().revision()
            && current.cursor == head
    }

    fn current_match(&self) -> Option<&CurrentMatch> {
        let head = self.view().selection().head;
        self.search
            .current
            .as_ref()
            .filter(|current| self.is_selected_at(current, head))
    }

    /// カーソルが選んだ一致から動いていれば、その一致を忘れる。元の位置へ戻っても、そこから
    /// 探し直す。
    pub(super) fn discard_left_search_match(&mut self) {
        if self.current_match().is_none() {
            self.search.current = None;
        }
    }

    /// `head` から `direction` へ `query` を探す起点。`current` が `head` で選んだ同じ検索の一致なら、
    /// その開始位置から探す。
    fn jump_from(
        &self,
        current: Option<&CurrentMatch>,
        head: ByteOffset,
        query: &SearchQuery,
        direction: SearchDirection,
    ) -> ByteOffset {
        current
            .filter(|current| current.query == *query && self.is_selected_at(current, head))
            .map_or_else(
                || search_from(self.document().buffer(), head, direction),
                |current| current.start,
            )
    }

    /// `edit` で表示中の本文を変更する。検索欄の入力中は、カーソルが候補の表示に使われている
    /// ため、開始前の表示に戻してから変更し、変更後の表示を開始位置にして候補を探し直す。
    pub(super) fn edit_under_search_input(&mut self, edit: impl FnOnce(&mut Self)) {
        let Some(origin) = self.search.input.as_ref().map(|input| input.origin.clone()) else {
            return edit(self);
        };
        self.restore_origin(&origin);
        edit(self);
        let origin = self.current_origin();
        if let Some(input) = &mut self.search.input {
            input.origin = origin;
            input.pattern.clear();
        }
        self.sync_search_input();
    }

    /// 検索欄の確定済みの文字列が変わっていれば、開始前の位置から最初の一致へ移動し直す。
    pub(super) fn sync_search_input(&mut self) {
        if self.vim.mode() != VimMode::Command {
            return;
        }
        let text = self.vim.command_buffer();
        let Some(input) = self
            .search
            .input
            .as_mut()
            .filter(|input| input.pattern != text)
        else {
            return;
        };
        input.pattern = text.to_string();
        self.preview_search_input();
    }

    /// 検索欄の `Ctrl+r`。固定文字列と正規表現を切り替えて、開始前の位置から探し直す。
    pub(super) fn toggle_search_regex(&mut self) {
        let Some(input) = &mut self.search.input else {
            return;
        };
        input.regex = !input.regex;
        self.search_mode.kind = if input.regex {
            SearchKind::Regex
        } else {
            SearchKind::Literal
        };
        self.history.stop_browsing();
        // 空の検索欄では、直前の検索の強調を残す。
        if !input.pattern.is_empty() {
            self.preview_search_input();
        }
    }

    /// 履歴から復元した検索モードを入力中の検索へ反映する（ADR-0050、ADR-0054）。
    pub(super) fn sync_search_mode_from_history(&mut self) {
        let regex = self.search_mode.kind == SearchKind::Regex;
        let Some(input) = &mut self.search.input else {
            return;
        };
        if input.regex == regex {
            return;
        }
        input.regex = regex;
        // 文字列も同時に変わっている場合は、後続の `sync_search_input` が再検索する。
        if input.pattern == self.vim.command_buffer() && !input.pattern.is_empty() {
            self.preview_search_input();
        }
    }

    /// 検索欄を開いていて、正規表現の検索に切り替えているか。
    pub fn is_regex_search_input(&self) -> bool {
        self.search.input.as_ref().is_some_and(|input| input.regex)
    }

    /// 検索欄の検索語では検索できない理由。正規表現の構文の誤りなど。
    pub fn search_input_error(&self) -> Option<String> {
        let input = self.search.input.as_ref()?;
        let failure = input.error.as_ref().or_else(|| {
            let query = self.search.live_query()?;
            let results = self.search.results.as_ref().filter(|results| {
                results.document == self.view().document_id()
                    && results.revision == self.document().revision()
                    && results.query == query
            })?;
            results.matches.failure()
        })?;
        Some(failure.to_string())
    }

    /// 検索欄の内容で、開始前の位置から最初の一致へ移動し直す。検索できなければ開始前の表示に
    /// 戻す。
    fn preview_search_input(&mut self) {
        let Some(input) = &mut self.search.input else {
            return;
        };
        input.error = (input.regex && !input.pattern.is_empty())
            .then(|| regex_error(&input.pattern))
            .flatten();
        let origin = input.origin.clone();
        self.search.jump = None;
        self.search.pending = None;
        match self.preview_jump() {
            Some(jump) => {
                self.search.highlight = true;
                self.run_jump(jump);
            }
            None => {
                self.search.highlight = false;
                self.search.results = None;
                self.restore_origin(&origin);
            }
        }
    }

    pub(super) fn confirm_search(&mut self, direction: SearchDirection, pattern: &str) {
        let Some(input) = self.search.input.take() else {
            return;
        };
        let query = match &self.search.last {
            _ if !pattern.is_empty() => match input.regex.then(|| regex_error(pattern)).flatten() {
                Some(error) => Err(error.to_string()),
                None => Ok(input.query(pattern)),
            },
            Some(last) => Ok(last.query.clone()),
            None => Err("No previous search pattern".to_string()),
        };
        let query = match query {
            Ok(query) => query,
            Err(message) => {
                self.search.highlight = input.highlight_before;
                self.restore_origin(&input.origin);
                self.report_search(message);
                return;
            }
        };
        let head = input.origin.selection.head;
        let from = self.jump_from(input.origin.current.as_ref(), head, &query, direction);
        self.search.last = Some(LastSearch { query, direction });
        self.search.highlight = true;
        self.run_jump(Jump {
            view: input.origin.view,
            from: Some(from),
            direction,
            remaining: input.count,
            wrapped: false,
            origin: Some(input.origin),
            preview: false,
            record: true,
        });
    }

    /// 入力中の検索を取り消し、開始前の位置と強調の状態に戻す。
    pub(super) fn cancel_search_input(&mut self) {
        let Some(input) = self.search.input.take() else {
            return;
        };
        self.search.jump = None;
        if !input.pattern.is_empty() {
            self.search.pending = None;
            self.search.results = None;
        }
        self.search.highlight = input.highlight_before;
        self.restore_origin(&input.origin);
    }

    /// `n` / `N`。
    pub(super) fn search_next(&mut self, reverse: bool, count: usize, waiting: Option<Jump>) {
        let Some(last) = &self.search.last else {
            self.report_search("No previous search pattern".to_string());
            return;
        };
        let direction = if reverse {
            last.direction.reversed()
        } else {
            last.direction
        };
        self.search.highlight = true;
        let jump = match waiting {
            // 結果を待つ間に同じ向きで繰り返した移動は、まとめて適用する。
            Some(mut jump) if !jump.preview && jump.direction == direction => {
                jump.remaining = jump.remaining.saturating_add(count);
                jump
            }
            _ => {
                let head = self.view().selection().head;
                let from = self.jump_from(self.current_match(), head, &last.query, direction);
                Jump {
                    view: self.active_view_id(),
                    from: Some(from),
                    direction,
                    remaining: count,
                    wrapped: false,
                    origin: None,
                    preview: false,
                    record: false,
                }
            }
        };
        self.run_jump(jump);
    }

    /// `*` / `#`。
    pub(super) fn search_word(&mut self, direction: SearchDirection, count: usize) {
        let buffer = self.document().buffer();
        let Some((range, whole_word)) = word::search_word(buffer, self.view().selection().head)
        else {
            self.report_search("No word under cursor".to_string());
            return;
        };
        let query = SearchQuery {
            pattern: buffer.slice_to_string(range.clone()),
            whole_word,
            regex: false,
        };
        // 単語の途中から `#` で探しても、その単語自身に移らないように、単語の先頭を起点にする。
        let from = search_from(buffer, range.start, direction);
        self.search.last = Some(LastSearch { query, direction });
        self.search.highlight = true;
        self.run_jump(Jump {
            view: self.active_view_id(),
            from: Some(from),
            direction,
            remaining: count,
            wrapped: false,
            origin: None,
            preview: false,
            record: true,
        });
    }

    /// 強調を消す。検索語は保ち、`n` / `N` で再び強調する。
    pub(super) fn clear_search_highlight(&mut self) {
        self.search.highlight = false;
        self.search.jump = None;
        self.search.pending = None;
    }

    pub(super) fn take_search_jump(&mut self) -> Option<Jump> {
        self.search.jump.take()
    }

    /// 表示中の本文に対する結果がなく、要求もしていなければ検索する。
    pub(super) fn refresh_search(&mut self) {
        let Some(query) = self.search.live_query() else {
            return;
        };
        let document = self.view().document_id();
        let revision = self.document().revision();
        let has_results = self.search.results.as_ref().is_some_and(|results| {
            results.document == document && results.revision == revision && results.query == query
        });
        let is_pending = self.search.pending.as_ref().is_some_and(|pending| {
            pending.document == document && pending.revision == revision && pending.query == query
        });
        if !has_results && !is_pending {
            self.request_search(query, self.view().selection().head, false);
        }
    }

    pub(super) fn on_search_completed(
        &mut self,
        request: RequestId,
        document: DocumentId,
        revision: DocumentRevision,
        matches: SearchMatches,
    ) {
        let Some(pending) = self
            .search
            .pending
            .take_if(|pending| pending.request == request)
        else {
            return;
        };
        // 待つ間に編集やタブの切り替えがあった結果は、位置が合わないため使わない（ADR-0009）。
        if document != self.view().document_id()
            || revision != self.document().revision()
            || self.search.live_query().as_ref() != Some(&pending.query)
        {
            return;
        }
        self.search.results = Some(SearchResults {
            document,
            revision,
            query: pending.query.clone(),
            matches,
        });
        if let Some(jump) = self.search.jump.take().or_else(|| self.preview_jump()) {
            self.run_jump(jump);
        }
    }

    /// `view` の可視行に重なる一致。検索の結果は検索した文書の分だけを保持するため、ほかの文書を
    /// 表示するビューには一致がない。`active` のビューには、カーソル位置の一致も含める。
    pub(super) fn search_decorations(
        &self,
        view: &EditorView,
        active: bool,
        lines: &Range<usize>,
    ) -> Decorations {
        let mut decorations = Decorations::default();
        if !self.search.highlight {
            return decorations;
        }
        let document = &self.documents[&view.document_id()].document;
        let Some(results) = self.search.results.as_ref().filter(|results| {
            results.document == view.document_id()
                && results.revision == document.revision()
                // 入力中は、次の結果が届くまで直前の検索語の一致を残して点滅を防ぐ。
                && (self.search.input.is_some()
                    || self.search.live_query().as_ref() == Some(&results.query))
        }) else {
            return decorations;
        };

        let buffer = document.buffer();
        let ranges = results.matches.ranges();
        decorations.search_matches = ranges_in_lines(buffer, ranges, lines, |range| range).to_vec();

        if active {
            let head = view.selection().head;
            let after = buffer.next_grapheme_boundary(head);
            let selected = self
                .current_match()
                .filter(|current| current.query == results.query)
                .and_then(|current| {
                    ranges
                        .binary_search_by_key(&current.start, |range| range.start)
                        .ok()
                });
            // 空の一致は、終端がカーソル位置でもカーソル上の一致になる。`$` のように行末にある
            // 空の一致は、行の最後の書記素にカーソルを置いて表示する。
            let under_cursor = || {
                let index = ranges.partition_point(|range| range.end <= head && range.start < head);
                ranges.get(index).filter(|range| {
                    range.start < after
                        || range.is_empty() && clamp_normal_cursor(buffer, range.start) == head
                })
            };
            decorations.active_search_match = selected
                .map(|index| &ranges[index])
                .or_else(under_cursor)
                .cloned();
        }
        decorations
    }

    fn preview_jump(&self) -> Option<Jump> {
        let input = self
            .search
            .input
            .as_ref()
            .filter(|input| input.is_searchable())?;
        let head = input.origin.selection.head;
        let query = input.query(&input.pattern);
        let from = self.jump_from(input.origin.current.as_ref(), head, &query, input.direction);
        Some(Jump {
            view: input.origin.view,
            from: Some(from),
            direction: input.direction,
            remaining: input.count,
            wrapped: false,
            origin: Some(input.origin.clone()),
            preview: true,
            record: false,
        })
    }

    /// `jump` を適用する。必要な結果がなければ検索して、届くまで保留する。
    fn run_jump(&mut self, mut jump: Jump) {
        if jump.view != self.active_view_id() {
            return;
        }
        let Some(query) = self.search.live_query() else {
            return;
        };
        let document = self.view().document_id();
        let revision = self.document().revision();
        let buffer = self.documents[&document].document.buffer();
        let end = buffer.byte_len();
        let Some(results) = self.search.results.as_ref().filter(|results| {
            results.document == document && results.revision == revision && results.query == query
        }) else {
            let waiting = self.search.pending.as_ref().is_some_and(|pending| {
                pending.document == document
                    && pending.revision == revision
                    && pending.query == query
                    && (!pending.debounce || jump.preview)
            });
            if !waiting {
                let origin = jump.from.unwrap_or(match jump.direction {
                    SearchDirection::Forward => ByteOffset::ZERO,
                    SearchDirection::Backward => end,
                });
                self.request_search(query, origin, jump.preview);
            }
            self.search.jump = Some(jump);
            return;
        };

        let mut target = None;
        let mut refill = None;
        while jump.remaining > 0 {
            match results.matches.step(jump.from, jump.direction, end) {
                Step::Found { index, wrapped } => {
                    let start = results.matches.ranges()[index].start;
                    let cursor = clamp_normal_cursor(buffer, start);
                    // カーソル位置ではなく一致の開始位置から進み、同じ位置に表示する一致を
                    // 飛ばさない。
                    jump.from = Some(start);
                    jump.wrapped |= wrapped;
                    jump.remaining -= 1;
                    target = Some((start, cursor, results.matches.number(index)));
                }
                Step::Refill { origin, from } => {
                    jump.wrapped |= from.is_none();
                    jump.from = from;
                    refill = Some(origin);
                    break;
                }
                Step::NotFound => break,
            }
        }
        let total = results.matches.total_label();
        let failure = results.matches.failure().map(ToString::to_string);

        if let Some(origin) = refill {
            self.request_search(query, origin, jump.preview);
            self.search.jump = Some(jump);
            return;
        }
        if let Some(origin) = &jump.origin {
            self.restore_origin(origin);
        }
        let Some((start, cursor, number)) = target else {
            if !jump.preview {
                self.report_search(
                    failure.unwrap_or_else(|| format!("Pattern not found: {}", query.pattern)),
                );
            }
            return;
        };
        let from = jump.record.then(|| self.current_place());
        let view = self.active_view_mut();
        view.set_selection(Selection::cursor(cursor));
        view.set_goal_column(None);
        view.seen_cursor = None;
        self.search.current = Some(CurrentMatch {
            view: jump.view,
            document,
            revision,
            query: query.clone(),
            start,
            cursor,
        });
        if let Some(from) = from {
            self.record_jump(from);
        }
        if !jump.preview {
            self.report_search(match (jump.wrapped, jump.direction) {
                (true, SearchDirection::Forward) => {
                    format!("search hit BOTTOM, continuing at TOP [{number}/{total}]")
                }
                (true, SearchDirection::Backward) => {
                    format!("search hit TOP, continuing at BOTTOM [{number}/{total}]")
                }
                (false, SearchDirection::Forward) => {
                    format!("/{} [{number}/{total}]", query.pattern)
                }
                (false, SearchDirection::Backward) => {
                    format!("?{} [{number}/{total}]", query.pattern)
                }
            });
        }
    }

    fn request_search(&mut self, query: SearchQuery, origin: ByteOffset, debounce: bool) {
        let request = self.alloc_request_id();
        let document = self.view().document_id();
        let revision = self.document().revision();
        let snapshot = self.document().snapshot();
        let cancel = Arc::new(AtomicBool::new(false));
        self.search.pending = Some(PendingSearch {
            request,
            document,
            revision,
            query: query.clone(),
            debounce,
            cancel: cancel.clone(),
        });
        self.effects.push(WorkspaceEffect::SearchDocument {
            request,
            document,
            revision,
            snapshot,
            query,
            origin,
            limit: SEARCH_MATCH_LIMIT,
            debounce,
            cancel,
        });
    }

    fn restore_origin(&mut self, origin: &Origin) {
        self.search.current = origin.current.clone();
        let Some(view) = self.views.get_mut(&origin.view) else {
            return;
        };
        let buffer = self.documents[&view.document_id()].document.buffer();
        let head = clamp_normal_cursor(buffer, origin.selection.head);
        view.set_selection(Selection::cursor(head));
        view.set_goal_column(origin.goal_column);
        view.scroll_top_line = origin.scroll_top_line;
        view.clamp_scroll(buffer.line_count());
        view.scroll_left_column = origin.scroll_left_column;
        view.seen_cursor = origin.seen_cursor;
        view.seen_viewport = origin.seen_viewport;
    }

    /// 保存の失敗の表示は、後から届く検索の結果で置き換えない。
    fn report_search(&mut self, message: String) {
        if !self.showing_save_error {
            self.status_message = Some(message);
        }
    }
}
