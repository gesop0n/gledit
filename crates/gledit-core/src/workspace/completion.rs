//! Insertモードの言語サーバー補完（ADR-0057）。
//!
//! 候補は本文のフォーカスを移さずに表示する。IMEの未確定文字がある間は表示せず、キーも処理
//! しない。

use std::cmp::Reverse;
use std::ops::Range;

use serde_json::{Map, Value, json};

use super::{Focus, PaneFocus, Workspace, lsp_request::Origin};
use crate::buffer::TextBuffer;
use crate::display::display_width;
use crate::editor::with_line_breaks;
use crate::effect::LspRequestSlot;
use crate::history::TextEdit;
use crate::lsp::{
    AdditionalEdits, CompletionEntry, LspRequestKind, LspServerId, MAX_INSERT_BYTES,
    ServerGeneration, parse_additional_edits, parse_completion,
};
use crate::multi_edit::Utf16Position;
use crate::position::ByteOffset;
use crate::vim::{KeyCode, KeyEvent, VimMode, VimOutcome};

const NO_COMPLETIONS: &str = "LSP: no completions";
const IGNORED_ADDITIONAL_EDITS: &str = "LSP: ignored invalid additional edits";

/// 1回の補完。候補を要求してから、確定するか閉じるまで持つ。
#[derive(Debug)]
pub(super) struct CompletionState {
    /// 候補を表示できる表示位置。本文へ入力するたびに更新する。
    origin: Origin,
    /// 要求した時点のカーソル直前の語の開始位置。カーソルがこれより前に戻ると閉じる。
    word_start: ByteOffset,
    /// 候補を返したサーバー。応答を待っている間は `None`。
    server: Option<(LspServerId, ServerGeneration)>,
    /// `candidates` を受け取ったときのカーソル位置。
    received_at: ByteOffset,
    candidates: Vec<Candidate>,
    is_incomplete: bool,
    /// 入力した文字に一致する `candidates` の番号。
    visible: Vec<usize>,
    /// 選択している `visible` の番号。
    selected: usize,
    /// 利用者が移動して選んだ候補。絞り込み直しても、要求し直しても選択を保つ。
    chosen: Option<Chosen>,
    /// 確定するために解決を待っている `candidates` の番号。
    resolving: Option<usize>,
    /// `Ctrl+Space` か `Ctrl+n` で要求した。候補がないことを知らせる。
    manual: bool,
    kind_columns: usize,
    label_columns: usize,
    detail_columns: usize,
}

#[derive(Debug)]
struct Candidate {
    entry: CompletionEntry,
    /// 置き換える範囲の開始。
    start: ByteOffset,
    /// 置き換える範囲のうち、受け取ったときのカーソルより後ろの長さ。
    suffix_len: usize,
    additional: Additional,
}

#[derive(Debug)]
struct Chosen {
    /// 受け取ったままの候補。要求し直した応答から同じ候補を探す。
    raw: Value,
    /// `candidates` の番号。同じ表示名の候補がない応答では `None`。
    index: Option<usize>,
}

/// `additionalTextEdits` を本文のバイト位置にしたもの。
#[derive(Debug, Clone)]
enum Additional {
    Unspecified,
    Edits(Vec<TextEdit>),
    Invalid,
}

/// 本文への入力の種類。
#[derive(Debug, Clone, Copy)]
pub(super) enum CompletionInput<'a> {
    /// カーソルの位置に打った文字。
    Typed(&'a str),
    /// カーソル直前の1文字の削除。
    Backspace,
    /// 貼り付けや範囲の置き換え。候補が指す位置がずれる可能性がある。
    Replace,
}

#[derive(Debug, Clone, Copy)]
enum CompletionKey {
    Next,
    Previous,
    Accept,
    Close,
}

/// 表示する補完の候補。
#[derive(Debug, Clone, Copy)]
pub struct CompletionMenu<'a> {
    state: &'a CompletionState,
}

/// 表示する1件の候補。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompletionRow<'a> {
    /// `fn` などの短い種別名。種別がない場合は空。
    pub kind: &'static str,
    pub label: &'a str,
    pub detail: Option<&'a str>,
}

impl<'a> CompletionMenu<'a> {
    /// 候補を表示する基準の位置（カーソル位置）。
    pub fn anchor(&self) -> ByteOffset {
        self.state.origin.head
    }

    /// 候補の数。1以上になる。
    pub fn row_count(&self) -> usize {
        self.state.visible.len()
    }

    /// 選択している行の番号。
    pub fn selected(&self) -> usize {
        self.state.selected
    }

    /// `index` 行目の候補。`index` は [`Self::row_count`] より小さいこと。
    pub fn row(&self, index: usize) -> CompletionRow<'a> {
        let entry = &self.state.candidates[self.state.visible[index]].entry;
        CompletionRow {
            kind: entry.kind,
            label: &entry.label,
            detail: entry.detail.as_deref(),
        }
    }

    /// 絞り込みで消えた候補も含む、種別名の最大の表示列数。絞り込んでも幅を変えないために使う。
    pub fn kind_columns(&self) -> usize {
        self.state.kind_columns
    }

    /// [`Self::kind_columns`] と同じ、表示名の最大の表示列数。
    pub fn label_columns(&self) -> usize {
        self.state.label_columns
    }

    /// [`Self::kind_columns`] と同じ、詳細の最大の表示列数。
    pub fn detail_columns(&self) -> usize {
        self.state.detail_columns
    }
}

impl Workspace {
    /// 表示する補完の候補。IMEの未確定文字がある間は `None`。
    pub fn completion_menu(&self) -> Option<CompletionMenu<'_>> {
        let state = self.completion.as_ref()?;
        (!state.visible.is_empty() && self.is_current_completion(state))
            .then_some(CompletionMenu { state })
    }

    /// 応答で候補を置き換えるたびに増える番号。応答を受け取った後に、描き直すかを判断する。
    pub fn completion_revision(&self) -> u64 {
        self.completion_revision
    }

    /// `Ctrl+Space` と `Ctrl+n`。
    pub(super) fn trigger_completion_manually(&mut self) {
        self.start_completion(json!({"triggerKind": 1}), true);
    }

    /// 候補を閉じて、待っている補完の要求を取り消す。
    pub(super) fn close_completion(&mut self) {
        self.completion = None;
        self.cancel_lsp_slot(LspRequestSlot::Completion);
    }

    /// Insertモードの終了、カーソルの移動、IMEの変換などで使えなくなった候補を閉じる。
    pub(super) fn dismiss_stale_completion(&mut self) {
        if self
            .completion
            .as_ref()
            .is_some_and(|state| !self.is_current_completion(state))
        {
            self.close_completion();
        }
    }

    fn is_current_completion(&self, state: &CompletionState) -> bool {
        self.vim.mode() == VimMode::Insert
            && self.active_focus() == Focus::Pane(PaneFocus::Editor)
            && self.composition().is_none()
            && self.origin() == state.origin
            && state.server.is_none_or(|(server, generation)| {
                self.is_serving(state.origin.document(), server, generation)
            })
    }

    /// 本文へ入力した後に呼ぶ。サーバーが指定した文字を打った場合は候補を要求し直し、それ以外
    /// では表示中の候補を絞り込む。
    pub(super) fn update_completion_after_input(&mut self, input: CompletionInput<'_>) {
        if self.vim.mode() != VimMode::Insert
            || self.active_focus() != Focus::Pane(PaneFocus::Editor)
            || self.composition().is_some()
        {
            return self.close_completion();
        }
        match input {
            CompletionInput::Typed(text) => {
                if let Some(trigger) = self.completion_trigger(text) {
                    self.close_completion();
                    let context = json!({"triggerKind": 2, "triggerCharacter": trigger});
                    return self.start_completion(context, false);
                }
                // 語の区切りの後の `Enter` は、確定ではなく改行にする。
                if !text.chars().all(is_word_char) {
                    return self.close_completion();
                }
            }
            CompletionInput::Backspace => {}
            CompletionInput::Replace => return self.close_completion(),
        }
        let Some(mut state) = self.completion.take() else {
            return;
        };
        // 解決を待つ間に本文が変わった場合は、確定しない。
        state.resolving = None;
        let head = self.view().selection().head;
        if head < state.word_start {
            return self.cancel_lsp_slot(LspRequestSlot::Completion);
        }
        // 受け取ったときより前まで消すと、サーバーが絞り込んだ後の候補では足りない。打ち直しても
        // 古い候補を使わないように捨てて、応答が届くまで要求し直す。
        if head < state.received_at {
            state.server = None;
            state.candidates.clear();
        }
        let needs_request = state.server.is_none() || state.is_incomplete;
        state.refilter(self.document().buffer(), head);
        if state.visible.is_empty() && !needs_request {
            return self.cancel_lsp_slot(LspRequestSlot::Completion);
        }
        state.origin = self.origin();
        let trigger_kind = if state.is_incomplete { 3 } else { 1 };
        self.completion = Some(state);
        if needs_request {
            self.send_completion_request(json!({"triggerKind": trigger_kind}));
        } else {
            self.cancel_lsp_slot(LspRequestSlot::Completion);
        }
    }

    /// `text` の末尾で、サーバーが補完を始める文字列を打った場合は、その文字列。
    fn completion_trigger(&self, text: &str) -> Option<String> {
        let last = text.chars().next_back()?;
        let (server, _) = self.lsp_request_target(self.view().document_id()).ok()?;
        let buffer = self.document().buffer();
        let head = self.view().selection().head;
        let line = buffer.byte_to_point(head).line;
        let before = buffer.slice_to_string(buffer.line_start_byte(line)?..head);
        server
            .capabilities
            .completion?
            .trigger_characters
            .into_iter()
            .find(|trigger| trigger.ends_with(last) && before.ends_with(trigger.as_str()))
    }

    fn start_completion(&mut self, context: Value, manual: bool) {
        let head = self.view().selection().head;
        self.completion = Some(CompletionState {
            origin: self.origin(),
            word_start: word_start(self.document().buffer(), head),
            server: None,
            received_at: head,
            candidates: Vec::new(),
            is_incomplete: false,
            visible: Vec::new(),
            selected: 0,
            chosen: None,
            resolving: None,
            manual,
            kind_columns: 0,
            label_columns: 0,
            detail_columns: 0,
        });
        self.send_completion_request(context);
    }

    fn send_completion_request(&mut self, context: Value) {
        let arguments = Map::from_iter([("context".to_string(), context)]);
        self.send_lsp_request_with(LspRequestKind::Completion, arguments);
        // 送れず、表示する候補もない場合は閉じる。
        if !self.is_awaiting_lsp(LspRequestKind::Completion)
            && self
                .completion
                .as_ref()
                .is_some_and(|state| state.visible.is_empty())
        {
            self.completion = None;
        }
    }

    pub(super) fn show_completion(
        &mut self,
        result: &Value,
        server: LspServerId,
        generation: ServerGeneration,
    ) {
        let Some(mut state) = self.completion.take() else {
            return;
        };
        let tab_width = self.documents[&self.view().document_id()].indent.width();
        let buffer = self.document().buffer();
        let head = self.view().selection().head;
        let word = word_start(buffer, head);
        let mut typed = TypedWord::new(buffer, head);
        // 打った語に一致しない候補は持たない。語を消した場合は要求し直す。
        let response = parse_completion(result, |range, filter_key| {
            let replaced = replaced_range(buffer, head, word, range)?;
            typed
                .is_prefix_of(replaced.start, filter_key)
                .then_some(replaced)
        });
        state.candidates = response
            .items
            .into_iter()
            .map(|(replaced, entry)| Candidate {
                start: replaced.start,
                suffix_len: replaced.end.0 - head.0,
                additional: Additional::new(buffer, &entry.additional),
                entry,
            })
            .collect();
        let widest = |text: fn(&Candidate) -> Option<&str>| {
            state
                .candidates
                .iter()
                .filter_map(text)
                .map(|text| display_width(text, tab_width))
                .max()
                .unwrap_or(0)
        };
        state.kind_columns = widest(|candidate| Some(candidate.entry.kind));
        state.label_columns = widest(|candidate| Some(&candidate.entry.label));
        state.detail_columns = widest(|candidate| candidate.entry.detail.as_deref());
        state.server = Some((server, generation));
        state.received_at = head;
        state.is_incomplete = response.is_incomplete;
        if let Some(chosen) = &mut state.chosen {
            chosen.index = same_candidate(&state.candidates, &chosen.raw);
        }
        state.refilter(buffer, head);
        let report_empty = state.visible.is_empty() && std::mem::take(&mut state.manual);
        // 要求し直す候補は、表示する候補がなくても持ち続ける。
        if !state.visible.is_empty() || state.is_incomplete {
            self.completion = Some(state);
        }
        if report_empty {
            self.report_lsp_request(NO_COMPLETIONS.to_string());
        }
        self.completion_revision += 1;
    }

    /// 補完の要求の失敗と時間切れ。絞り込める候補があれば残す。
    pub(super) fn on_completion_failed(&mut self) {
        if self
            .completion
            .as_ref()
            .is_some_and(|state| state.visible.is_empty())
        {
            self.completion = None;
        }
    }

    /// 候補を表示している間のキー。処理しないキーは `None`。
    pub(super) fn handle_completion_key(&mut self, key: KeyEvent) -> Option<VimOutcome> {
        self.completion_menu()?;
        let modifiers = key.modifiers;
        if modifiers.alt || modifiers.meta {
            return None;
        }
        let plain = !modifiers.ctrl && !modifiers.shift;
        let action = match key.code {
            KeyCode::Down if plain => CompletionKey::Next,
            KeyCode::Char('n') if modifiers.ctrl => CompletionKey::Next,
            KeyCode::Up if plain => CompletionKey::Previous,
            KeyCode::Char('p') if modifiers.ctrl => CompletionKey::Previous,
            KeyCode::Tab | KeyCode::Enter if plain => CompletionKey::Accept,
            KeyCode::Escape => CompletionKey::Close,
            _ => return None,
        };
        let state = self.completion.as_mut()?;
        match action {
            CompletionKey::Close => self.close_completion(),
            // 解決を待つ間は、選択を変えない。
            _ if state.resolving.is_some() => {}
            CompletionKey::Next => state.select((state.selected + 1) % state.visible.len()),
            CompletionKey::Previous => {
                let count = state.visible.len();
                state.select((state.selected + count - 1) % count);
            }
            CompletionKey::Accept => {
                let canceled = self.cancel_waiting_quit();
                self.clear_status();
                self.accept_completion();
                if canceled {
                    self.report_canceled_quit();
                }
            }
        }
        Some(VimOutcome::Consumed)
    }

    /// 選択している候補を確定する。`additionalTextEdits` がなく、サーバーが解決に対応する場合は、
    /// 解決してから適用する。
    fn accept_completion(&mut self) {
        let resolves = self
            .lsp_request_server(LspRequestKind::CompletionResolve)
            .is_ok();
        let Some(state) = &mut self.completion else {
            return;
        };
        let index = state.visible[state.selected];
        let candidate = &state.candidates[index];
        if resolves && matches!(candidate.additional, Additional::Unspecified) {
            let arguments = candidate.entry.raw.as_object().cloned().unwrap_or_default();
            state.resolving = Some(index);
            self.send_lsp_request_with(LspRequestKind::CompletionResolve, arguments);
            if self.is_awaiting_lsp(LspRequestKind::CompletionResolve) {
                return;
            }
        }
        self.apply_completion(index, None);
    }

    /// `completionItem/resolve` の応答。解決した `additionalTextEdits` を含めて適用する。
    pub(super) fn accept_resolved_completion(&mut self, result: &Value) {
        let Some(index) = self.completion.as_ref().and_then(|state| state.resolving) else {
            return;
        };
        // 解決の要求の前に本文の変更を送っているため、位置は今の本文を指す。
        let resolved = Additional::new(self.document().buffer(), &parse_additional_edits(result));
        self.apply_completion(index, Some(resolved));
    }

    /// 解決の失敗と時間切れ。`additionalTextEdits` なしで確定する。
    pub(super) fn accept_unresolved_completion(&mut self) {
        if let Some(index) = self.completion.as_ref().and_then(|state| state.resolving) {
            self.apply_completion(index, None);
        }
    }

    /// `resolved` は、今の本文の位置で表した解決後の `additionalTextEdits`。`None` の場合は、
    /// 候補が持つものを使う。
    fn apply_completion(&mut self, index: usize, resolved: Option<Additional>) {
        let Some(mut state) = self.completion.take() else {
            return;
        };
        self.cancel_lsp_slot(LspRequestSlot::Completion);
        let candidate = state.candidates.swap_remove(index);
        let document = self.view().document_id();
        let eol = self.documents[&document].line_ending().as_str();
        let buffer = self.document().buffer();
        let head = self.view().selection().head;
        let line_end = buffer
            .line_end_byte(buffer.byte_to_point(head).line)
            .unwrap_or(head);
        let end = ByteOffset(head.0 + candidate.suffix_len).min(line_end);
        let entry = candidate.entry;
        let text = with_line_breaks(&entry.text, eol);
        let cursor = with_line_breaks(&entry.text[..entry.cursor], eol)
            .len()
            .min(text.len());
        let main = TextEdit::new(candidate.start..end, text);

        let additional = resolved.unwrap_or_else(|| {
            // 受け取った後に打った分だけ、カーソルより後ろの位置をずらす。
            let shift = |offset: ByteOffset| {
                if offset >= state.received_at {
                    ByteOffset((offset.0 + head.0).saturating_sub(state.received_at.0))
                } else {
                    offset
                }
            };
            match candidate.additional {
                Additional::Edits(edits) => Additional::Edits(
                    edits
                        .into_iter()
                        .map(|edit| {
                            let range = shift(edit.range.start)..shift(edit.range.end);
                            TextEdit::new(range, edit.new_text)
                        })
                        .collect(),
                ),
                other => other,
            }
        });
        let additional = match additional {
            Additional::Unspecified => Some(Vec::new()),
            Additional::Edits(edits) => Some(
                edits
                    .into_iter()
                    .map(|edit| {
                        let text = with_line_breaks(&edit.new_text, eol);
                        TextEdit::new(edit.range, text)
                    })
                    .collect::<Vec<_>>(),
            )
            // 改行コードを変換すると、受け取ったときより大きくなる。
            .filter(|edits| {
                let bytes: usize = edits.iter().map(|edit| edit.new_text.len()).sum();
                bytes <= MAX_INSERT_BYTES && are_disjoint(&main.range, edits, buffer.byte_len())
            }),
            Additional::Invalid => None,
        };
        if additional.is_none() {
            self.report_lsp_request(IGNORED_ADDITIONAL_EDITS.to_string());
        }
        let additional = additional.unwrap_or_default();

        self.take_search_jump();
        self.active_view_mut().seen_cursor = None;
        self.editor().accept_completion(main, cursor, additional);
        self.sync_views(document);
    }
}

impl CompletionState {
    /// 入力した文字に前方一致する候補に絞り込む。大文字と小文字は区別しない。
    fn refilter(&mut self, buffer: &TextBuffer, head: ByteOffset) {
        let mut typed = TypedWord::new(buffer, head);
        self.visible = (0..self.candidates.len())
            .filter(|&index| {
                let candidate = &self.candidates[index];
                typed.is_prefix_of(candidate.start, &candidate.entry.filter_key)
            })
            .collect();
        let chosen = self.chosen.as_ref().and_then(|chosen| chosen.index);
        self.selected = self
            .visible
            .iter()
            .position(|&index| Some(index) == chosen)
            .or_else(|| {
                self.visible
                    .iter()
                    .position(|&index| self.candidates[index].entry.preselect)
            })
            .unwrap_or(0);
    }

    fn select(&mut self, selected: usize) {
        self.selected = selected;
        let index = self.visible[selected];
        self.chosen = Some(Chosen {
            raw: self.candidates[index].entry.raw.clone(),
            index: Some(index),
        });
    }
}

/// `chosen` と同じ表示名の候補のうち、内容が最もよく一致するものの番号。同じ場合は先頭。
fn same_candidate(candidates: &[Candidate], chosen: &Value) -> Option<usize> {
    candidates
        .iter()
        .enumerate()
        .filter(|(_, candidate)| candidate.entry.raw.get("label") == chosen.get("label"))
        .max_by_key(|(index, candidate)| {
            (similarity(&candidate.entry.raw, chosen), Reverse(*index))
        })
        .map(|(index, _)| index)
}

/// 2つの候補の近さ。大きいほど近い。比べる項目と `data` がすべて一致する候補を最も近いとする。
/// 次に一致する項目と `data` のキーの数で、同じ場合は一致しないキーの少なさで比べる。
/// `textEdit` の範囲は入力するたびに変わるため比べない。
fn similarity(left: &Value, right: &Value) -> (bool, usize, Reverse<usize>) {
    let fields = [
        "/detail",
        "/labelDetails",
        "/kind",
        "/insertText",
        "/textEdit/newText",
        "/additionalTextEdits",
    ];
    let same_fields = fields
        .iter()
        .filter(|field| left.pointer(field) == right.pointer(field))
        .count();
    let (left, right) = (left.get("data"), right.get("data"));
    let identical = same_fields == fields.len() && left == right;
    // `data` にカーソル位置を含むサーバーがあるため、一致しない場合はキーごとに比べる。
    let (same_keys, different_keys) = match (left, right) {
        (Some(Value::Object(left)), Some(Value::Object(right))) => {
            let same = left
                .iter()
                .filter(|&(key, value)| right.get(key) == Some(value))
                .count();
            let only_right = right.keys().filter(|&key| !left.contains_key(key)).count();
            (same, left.len() + only_right - same)
        }
        _ => (usize::from(left == right), usize::from(left != right)),
    };
    (identical, same_fields + same_keys, Reverse(different_keys))
}

/// 置き換える範囲の開始からカーソルまでの、打った語（小文字）。開始位置は多くの候補で同じに
/// なるため、直前に作った語を使い回す。
struct TypedWord<'a> {
    buffer: &'a TextBuffer,
    head: ByteOffset,
    cached: Option<(ByteOffset, String)>,
}

impl<'a> TypedWord<'a> {
    fn new(buffer: &'a TextBuffer, head: ByteOffset) -> Self {
        Self {
            buffer,
            head,
            cached: None,
        }
    }

    fn is_prefix_of(&mut self, start: ByteOffset, filter_key: &str) -> bool {
        if start > self.head {
            return false;
        }
        let (_, typed) = match &mut self.cached {
            Some(cached) if cached.0 == start => cached,
            cached => {
                let typed = self.buffer.slice_to_string(start..self.head).to_lowercase();
                cached.insert((start, typed))
            }
        };
        filter_key.starts_with(typed.as_str())
    }
}

/// 候補が置き換える範囲。指定がない候補は、カーソル直前の語を置き換える。指定した範囲が
/// カーソルのある行の中でカーソルを含まない候補は `None`。
fn replaced_range(
    buffer: &TextBuffer,
    head: ByteOffset,
    word_start: ByteOffset,
    range: Option<&Range<Utf16Position>>,
) -> Option<Range<ByteOffset>> {
    let Some(range) = range else {
        return Some(word_start..head);
    };
    let line = buffer.byte_to_point(head).line;
    if range.start.line != line || range.end.line != line {
        return None;
    }
    let start = utf16_offset(buffer, range.start)?;
    let end = utf16_offset(buffer, range.end)?;
    (start <= head && end >= head).then_some(start..end)
}

impl Additional {
    fn new(buffer: &TextBuffer, edits: &AdditionalEdits) -> Self {
        match edits {
            AdditionalEdits::Unspecified => Self::Unspecified,
            AdditionalEdits::Invalid => Self::Invalid,
            AdditionalEdits::Edits(edits) => edits
                .iter()
                .map(|edit| {
                    let start = utf16_offset(buffer, edit.range.start)?;
                    let end = utf16_offset(buffer, edit.range.end)?;
                    Some(TextEdit::new(start..end, edit.new_text.clone()))
                })
                .collect::<Option<Vec<_>>>()
                .map_or(Self::Invalid, Self::Edits),
        }
    }
}

/// UTF-16の位置のバイト位置。行か列が本文の外にある場合と、サロゲートペアの途中は `None`。
fn utf16_offset(buffer: &TextBuffer, position: Utf16Position) -> Option<ByteOffset> {
    let start = buffer.line_start_byte(position.line)?;
    if position.line >= buffer.line_count() {
        return None;
    }
    let line = buffer.line_text(position.line)?;
    let mut units = 0;
    for (byte, ch) in line.char_indices() {
        if units >= position.character {
            return (units == position.character).then(|| ByteOffset(start.0 + byte));
        }
        units += ch.len_utf16();
    }
    (units == position.character).then(|| ByteOffset(start.0 + line.len()))
}

/// 範囲が本文の中にあり、互いに重ならず、`main` とも重ならないか。
fn are_disjoint(main: &Range<ByteOffset>, edits: &[TextEdit], len: ByteOffset) -> bool {
    let mut ranges: Vec<(ByteOffset, ByteOffset)> = edits
        .iter()
        .map(|edit| (edit.range.start, edit.range.end))
        .collect();
    ranges.sort_unstable();
    ranges
        .iter()
        .all(|&(start, end)| start <= end && end <= len && !(start < main.end && end > main.start))
        && ranges.windows(2).all(|pair| pair[0].1 <= pair[1].0)
}

fn word_start(buffer: &TextBuffer, head: ByteOffset) -> ByteOffset {
    let line = buffer.byte_to_point(head).line;
    let line_start = buffer.line_start_byte(line).unwrap_or(ByteOffset::ZERO);
    let before = buffer.slice_to_string(line_start..head);
    let word = before.len() - before.trim_end_matches(is_word_char).len();
    ByteOffset(head.0 - word)
}

fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}
