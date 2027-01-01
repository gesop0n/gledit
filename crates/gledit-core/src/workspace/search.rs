//! 文書内検索の状態、移動、強調（ADR-0013）。
//!
//! 照合は [`WorkspaceEffect::SearchDocument`] で呼び出し側に任せ、結果を待つ移動は保留して
//! 結果が届いてから適用する。

use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::Workspace;
use crate::editor::clamp_normal_cursor;
use crate::effect::{RequestId, WorkspaceEffect};
use crate::position::ByteOffset;
use crate::render::Decorations;
use crate::search::{SEARCH_MATCH_LIMIT, SearchDirection, SearchMatches, SearchQuery, Step};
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
}

impl SearchState {
    /// 強調と移動の対象にする検索条件。
    fn live_query(&self) -> Option<SearchQuery> {
        match &self.input {
            Some(input) => (!input.pattern.is_empty()).then(|| literal(&input.pattern)),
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
    origin: Origin,
    /// 取り消したときに戻す、開始前の強調の状態。
    highlight_before: bool,
}

/// 検索を始める前の表示位置。
#[derive(Debug, Clone, Copy)]
struct Origin {
    view: ViewId,
    selection: Selection,
    goal_column: Option<DisplayColumn>,
    scroll_top_line: usize,
    scroll_left_column: DisplayColumn,
    seen_cursor: Option<(usize, usize, usize)>,
    /// 検索中に表示範囲が縮んだことを、戻した後の追従で判定するために残す。
    seen_viewport: Option<(usize, usize)>,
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

fn literal(pattern: &str) -> SearchQuery {
    SearchQuery {
        pattern: pattern.to_string(),
        whole_word: false,
    }
}

/// 文書の順に並ぶ重ならない `ranges` のうち、`lines` の行に重なるもの。
pub(super) fn ranges_in_lines<'a>(
    buffer: &TextBuffer,
    ranges: &'a [Range<ByteOffset>],
    lines: &Range<usize>,
) -> &'a [Range<ByteOffset>] {
    let start = buffer
        .line_start_byte(lines.start)
        .unwrap_or(buffer.byte_len());
    let end = lines
        .end
        .checked_sub(1)
        .and_then(|line| buffer.line_end_byte(line))
        .unwrap_or(buffer.byte_len());
    let first = ranges.partition_point(|range| range.end <= start);
    let last = ranges
        .partition_point(|range| range.start <= end)
        .max(first);
    &ranges[first..last]
}

/// カーソル `head` から `direction` へ探すときの起点。前方では、カーソルの書記素の中から
/// 始まる一致を飛ばす。
fn search_from(buffer: &TextBuffer, head: ByteOffset, direction: SearchDirection) -> ByteOffset {
    match direction {
        SearchDirection::Forward => {
            let next = buffer.next_grapheme_boundary(head);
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
        }
    }

    /// `edit` で表示中の本文を変更する。検索欄の入力中は、カーソルが候補の表示に使われている
    /// ため、開始前の表示に戻してから変更し、変更後の表示を開始位置にして候補を探し直す。
    pub(super) fn edit_under_search_input(&mut self, edit: impl FnOnce(&mut Self)) {
        let Some(origin) = self.search.input.as_ref().map(|input| input.origin) else {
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
        let origin = input.origin;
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
            _ if !pattern.is_empty() => literal(pattern),
            Some(last) => last.query.clone(),
            None => {
                self.search.highlight = input.highlight_before;
                self.restore_origin(&input.origin);
                self.report_search("No previous search pattern".to_string());
                return;
            }
        };
        self.search.last = Some(LastSearch { query, direction });
        self.search.highlight = true;
        let head = input.origin.selection.head;
        self.run_jump(Jump {
            view: input.origin.view,
            from: Some(search_from(self.document().buffer(), head, direction)),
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
                Jump {
                    view: self.active_view_id(),
                    from: Some(search_from(self.document().buffer(), head, direction)),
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
        decorations.search_matches = ranges_in_lines(buffer, ranges, lines).to_vec();

        if active {
            let head = view.selection().head;
            let after = buffer.next_grapheme_boundary(head);
            decorations.active_search_match = ranges
                .get(ranges.partition_point(|range| range.end <= head))
                .filter(|range| range.start < after)
                .cloned();
        }
        decorations
    }

    fn preview_jump(&self) -> Option<Jump> {
        let input = self
            .search
            .input
            .as_ref()
            .filter(|input| !input.pattern.is_empty())?;
        let head = input.origin.selection.head;
        Some(Jump {
            view: input.origin.view,
            from: Some(search_from(self.document().buffer(), head, input.direction)),
            direction: input.direction,
            remaining: input.count,
            wrapped: false,
            origin: Some(input.origin),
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
                    jump.from = Some(search_from(buffer, cursor, jump.direction));
                    jump.wrapped |= wrapped;
                    jump.remaining -= 1;
                    target = Some((cursor, results.matches.number(index)));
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

        if let Some(origin) = refill {
            self.request_search(query, origin, jump.preview);
            self.search.jump = Some(jump);
            return;
        }
        if let Some(origin) = &jump.origin {
            self.restore_origin(origin);
        }
        let Some((cursor, number)) = target else {
            if !jump.preview {
                self.report_search(format!("Pattern not found: {}", query.pattern));
            }
            return;
        };
        let from = jump.record.then(|| self.current_place());
        let view = self.active_view_mut();
        view.set_selection(Selection::cursor(cursor));
        view.set_goal_column(None);
        view.seen_cursor = None;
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
