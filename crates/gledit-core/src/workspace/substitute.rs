//! `:s` / `:%s` の照合の要求、`c` フラグの確認、一括適用（ADR-0038、ADR-0054）。
//!
//! 照合は [`WorkspaceEffect::FindSubstituteMatches`] で呼び出し側に任せる。確認中は本文を
//! 変更せず、答えがそろってから、置き換える一致を1回のUndoで戻せる編集にまとめて適用する。

use std::borrow::Cow;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::search::ranges_in_lines;
use super::{PaneFocus, Workspace};
use crate::editor::clamp_normal_cursor;
use crate::effect::{RequestId, WorkspaceEffect};
use crate::history::TextEdit;
use crate::position::ByteOffset;
use crate::render::Decorations;
use crate::selection::Selection;
use crate::substitute::{
    SUBSTITUTE_MATCH_LIMIT, SubstituteCommand, SubstituteError, SubstituteMatch,
    SubstituteMatchResult, SubstituteRange, SubstituteSpec,
};
use crate::vim::{KeyCode, KeyEvent, VimMode, VimOutcome};
use crate::{DocumentId, DocumentRevision, EditorView, ViewId};

/// 確認の表示に使う置き換え後の文字列の、文字数の上限。展開した文字列が長くても、UIスレッドでの
/// 整形と幅の計測に時間がかからないようにする。
const PREVIEW_CHAR_LIMIT: usize = 200;

/// `c` フラグの確認中に、利用者に尋ねる内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubstitutePrompt<'a> {
    /// 確認中の一致を置き換えた後の文字列。正規表現の置換では、キャプチャを展開している。長い
    /// 場合は先頭の200文字に `…` を付けたもので、置き換えには全体を使う。
    pub replacement: Cow<'a, str>,
    /// 確認中の一致の番号（1始まり）。
    pub current: usize,
    pub total: usize,
}

/// 照合の結果の待ちと確認は、同時には存在しない。
#[derive(Debug, Default)]
pub(super) struct SubstituteState {
    pending: Option<PendingSubstitute>,
    confirmation: Option<Confirmation>,
    /// 入力中のコマンドラインで `'<,'>` が指す行。Visualの `:` で開いた場合にだけある。
    visual_lines: Option<VisualLines>,
}

/// Visualで `:` を押した時点の選択範囲を含む行（ADR-0046）。
#[derive(Debug)]
struct VisualLines {
    view: ViewId,
    document: DocumentId,
    revision: DocumentRevision,
    lines: Range<usize>,
}

/// 結果を待っている照合。破棄すると走査を打ち切らせる。
#[derive(Debug)]
struct PendingSubstitute {
    request: RequestId,
    view: ViewId,
    document: DocumentId,
    revision: DocumentRevision,
    spec: SubstituteSpec,
    cancel: Arc<AtomicBool>,
}

impl Drop for PendingSubstitute {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

#[derive(Debug)]
struct Confirmation {
    view: ViewId,
    document: DocumentId,
    revision: DocumentRevision,
    /// 文書の順に並ぶ、すべての一致。1件以上ある。
    matches: Vec<SubstituteMatch>,
    /// 確認中の一致の添字。これより前は答えが決まっている。
    current: usize,
    /// 置き換えると答えた一致。文書の順に並ぶ。
    accepted: Vec<SubstituteMatch>,
}

impl Workspace {
    /// Visualの `:`。選択範囲を含む行を、開いたコマンドラインの `'<,'>` の対象にして、選択を
    /// 解除する。
    pub(super) fn retain_visual_lines(&mut self) {
        let selection = self.view().selection();
        let buffer = self.document().buffer();
        let line_of = |at| buffer.byte_to_point(at).line;
        let lines = line_of(selection.start())..line_of(selection.end()) + 1;
        self.substitute.visual_lines = Some(VisualLines {
            view: self.active_view_id(),
            document: self.view().document_id(),
            revision: self.document().revision(),
            lines,
        });
        self.editor().exit_visual();
    }

    /// コマンドラインを確定するときに、`'<,'>` が指す行を取り出す。`:` を押した後に表示する
    /// ビューか本文が変わっていれば `None`。
    pub(super) fn take_visual_lines(&mut self) -> Option<Range<usize>> {
        let retained = self.substitute.visual_lines.take()?;
        (retained.view == self.active_view_id()
            && retained.document == self.view().document_id()
            && retained.revision == self.document().revision())
        .then_some(retained.lines)
    }

    pub(super) fn discard_visual_lines(&mut self) {
        self.substitute.visual_lines = None;
    }

    /// `:s` / `:%s` / `:'<,'>s`。前の照合は打ち切る。`visual_lines` は `'<,'>` が指す行。
    pub(super) fn run_substitute(
        &mut self,
        parsed: Result<SubstituteCommand, SubstituteError>,
        visual_lines: Option<Range<usize>>,
    ) {
        self.substitute = SubstituteState::default();
        let buffer = self.document().buffer();
        let current_line = buffer.byte_to_point(self.view().selection().head).line;
        let line_count = buffer.line_count();
        let resolved = parsed.and_then(|command| {
            let lines = match (command.range, visual_lines) {
                (SubstituteRange::VisualSelection, Some(lines)) => lines,
                (range, _) => range.resolve(current_line, line_count)?,
            };
            Ok((command.spec, lines))
        });
        let (spec, lines) = match resolved {
            Ok(resolved) => resolved,
            Err(error) => return self.report_substitute_failure(error.to_string()),
        };

        let request = self.alloc_request_id();
        let document = self.view().document_id();
        let revision = self.document().revision();
        let snapshot = self.document().snapshot();
        let cancel = Arc::new(AtomicBool::new(false));
        self.substitute.pending = Some(PendingSubstitute {
            request,
            view: self.active_view_id(),
            document,
            revision,
            spec: spec.clone(),
            cancel: cancel.clone(),
        });
        self.effects.push(WorkspaceEffect::FindSubstituteMatches {
            request,
            document,
            revision,
            snapshot,
            spec,
            lines,
            limit: SUBSTITUTE_MATCH_LIMIT,
            cancel,
        });
    }

    pub(super) fn on_substitute_matches_found(
        &mut self,
        request: RequestId,
        document: DocumentId,
        revision: DocumentRevision,
        result: SubstituteMatchResult,
    ) {
        let Some(pending) = self
            .substitute
            .pending
            .take_if(|pending| pending.request == request)
        else {
            return;
        };
        // 一致の位置は照合した本文にだけ合う（ADR-0009）。カーソルと移動履歴は要求したビューの
        // ものを使うため、同じ本文を表示する別のペインには適用しない。
        if pending.view != self.active_view_id()
            || document != self.view().document_id()
            || revision != self.document().revision()
        {
            return;
        }
        let matches = match result {
            SubstituteMatchResult::Canceled => return,
            SubstituteMatchResult::TooMany { limit } => {
                return self.report_substitute_failure(format!(
                    "Too many matches (limit: {limit}); substitution aborted"
                ));
            }
            SubstituteMatchResult::TooLarge { limit } => {
                return self.report_substitute_failure(format!(
                    "Replacement is too large (limit: {limit} bytes); substitution aborted"
                ));
            }
            SubstituteMatchResult::Failed(error) => {
                return self.report_substitute_failure(error.to_string());
            }
            SubstituteMatchResult::Matched { matches, .. } => matches,
        };
        if matches.is_empty() {
            let message = format!("Pattern not found: {}", pending.spec.pattern);
            return self.report_substitute_failure(message);
        }
        // 入力の途中で適用すると入力中の編集と1つのUndo単位になり、確認を始めると残りのキーが
        // 答えになる。コマンドラインの入力は本文と別なので、確認しない置換は適用する。
        let typing_command = self.vim.mode() == VimMode::Command
            && self.overlay().is_none()
            && self.pane_focus == PaneFocus::Editor;
        if !(self.is_idle() || typing_command && !pending.spec.confirm) {
            let message = "Substitute canceled by another operation".to_string();
            return self.report_substitute_failure(message);
        }
        if pending.spec.confirm {
            // 最初の一致がカーソルと同じ位置でも、ホイールで画面外にしていれば表示する。
            self.active_view_mut().seen_cursor = None;
            self.substitute.confirmation = Some(Confirmation {
                view: self.active_view_id(),
                document,
                revision,
                matches,
                current: 0,
                accepted: Vec::new(),
            });
        } else {
            self.edit_under_search_input(|ws| ws.apply_substitution(matches));
        }
    }

    /// `c` フラグの確認中に尋ねる内容。確認中でなければ `None`。
    pub fn substitute_prompt(&self) -> Option<SubstitutePrompt<'_>> {
        self.substitute
            .confirmation
            .as_ref()
            .map(|confirmation| SubstitutePrompt {
                replacement: preview(&confirmation.matches[confirmation.current].new_text),
                current: confirmation.current + 1,
                total: confirmation.matches.len(),
            })
    }

    pub(super) fn is_confirming_substitute(&self) -> bool {
        self.substitute.confirmation.is_some()
    }

    /// 確認中のキー入力。答えのキー以外は、本文に渡さずに捨てる。
    pub(super) fn handle_substitute_key(&mut self, key: KeyEvent) -> VimOutcome {
        if key.modifiers.meta {
            return VimOutcome::Ignored;
        }
        let Some(confirmation) = &mut self.substitute.confirmation else {
            return VimOutcome::Ignored;
        };
        let finished = match key.code {
            KeyCode::Escape => true,
            _ if key.modifiers.ctrl => return VimOutcome::Consumed,
            KeyCode::Char(answer @ ('y' | 'n')) => {
                if answer == 'y' {
                    let current = confirmation.matches[confirmation.current].clone();
                    confirmation.accepted.push(current);
                }
                confirmation.current += 1;
                confirmation.current == confirmation.matches.len()
            }
            KeyCode::Char('a') => {
                let rest = &confirmation.matches[confirmation.current..];
                confirmation.accepted.extend_from_slice(rest);
                true
            }
            KeyCode::Char('q') => true,
            _ => return VimOutcome::Consumed,
        };
        if finished && let Some(confirmation) = self.substitute.confirmation.take() {
            // 表示は確認中の一致へ移しているため、次の追従でカーソルへ戻す。
            self.active_view_mut().seen_cursor = None;
            self.apply_substitution(confirmation.accepted);
        }
        VimOutcome::Consumed
    }

    /// 文書の順に並ぶ重ならない `matches` を置き換え、1回のUndoで戻せる編集にする。置き換える
    /// 文字列は、一致ごとに異なってよい。
    fn apply_substitution(&mut self, matches: Vec<SubstituteMatch>) {
        let Some(head) = last_start_after_edits(&matches) else {
            return self.report_substitute("0 substitutions");
        };
        let document = self.view().document_id();
        let buffer = self.document().buffer();
        let line_of = |found: &SubstituteMatch| buffer.byte_to_point(found.range.start).line;
        let lines = matches.chunk_by(|a, b| line_of(a) == line_of(b)).count();
        let count = matches.len();

        let from = self.current_place();
        let revision = self.document().revision();
        let selection = self.view().selection();
        let text = &mut self.entry_mut(document).document;
        text.begin_transaction(selection);
        // 後ろから適用すると、残りの一致の位置がずれない。
        let edits = matches
            .into_iter()
            .rev()
            .map(|found| TextEdit::new(found.range, &*found.new_text));
        text.apply_edits(edits, selection, selection);
        let cursor = Selection::cursor(clamp_normal_cursor(text.buffer(), head));
        text.commit_transaction(cursor);

        let view = self.active_view_mut();
        view.set_selection(cursor);
        view.set_goal_column(None);
        view.seen_cursor = None;
        self.sync_views(document);
        if self.document().revision() != revision {
            self.cancel_history_open();
            self.interrupt_external_open();
        }
        self.record_jump(from);

        let substitutions = if count == 1 {
            "substitution"
        } else {
            "substitutions"
        };
        let unit = if lines == 1 { "line" } else { "lines" };
        self.report_substitute(&format!("{count} {substitutions} on {lines} {unit}"));
    }

    /// 本文か表示が変わった照合と確認を破棄する。答えた分も適用しない。
    pub(super) fn discard_stale_substitution(&mut self) {
        let documents = &self.documents;
        self.substitute.pending.take_if(|pending| {
            documents
                .get(&pending.document)
                .is_none_or(|entry| entry.document.revision() != pending.revision)
        });
        let stale = self
            .substitute
            .confirmation
            .as_ref()
            .is_some_and(|confirmation| {
                confirmation.view != self.active_view_id()
                    || confirmation.revision != self.document().revision()
                    || self.overlay().is_some()
                    || self.pane_focus != PaneFocus::Editor
            });
        if stale {
            self.cancel_substitute_confirmation();
        }
    }

    /// 照合と確認を中止する。
    pub(super) fn cancel_substitute(&mut self) {
        self.substitute.pending = None;
        self.cancel_substitute_confirmation();
    }

    /// `document` の照合と確認を中止し、`'<,'>` の対象から外す。外部の変更や削除に気付いた
    /// 場合は、本文が変わる前でも、通知を確認の表示で隠さず、置き換えもしない。
    pub(super) fn cancel_substitute_for(&mut self, document: DocumentId) {
        self.substitute
            .pending
            .take_if(|pending| pending.document == document);
        self.substitute
            .visual_lines
            .take_if(|retained| retained.document == document);
        let confirming = self.substitute.confirmation.as_ref();
        if confirming.is_some_and(|confirmation| confirmation.document == document) {
            self.cancel_substitute_confirmation();
        }
    }

    pub(super) fn cancel_substitute_confirmation(&mut self) {
        let Some(confirmation) = self.substitute.confirmation.take() else {
            return;
        };
        // 表示は確認中の一致へ移しているため、次の追従でカーソルへ戻す。
        if let Some(view) = self.views.get_mut(&confirmation.view) {
            view.seen_cursor = None;
        }
    }

    /// `view` の可視行に重なる、答えが決まっていない一致。確認中の文書を表示していなければ
    /// `None`。確認中の一致は、`active` のビューでだけ区別する。
    pub(super) fn substitute_decorations(
        &self,
        view: &EditorView,
        active: bool,
        lines: &Range<usize>,
    ) -> Option<Decorations> {
        let confirmation = self
            .substitute
            .confirmation
            .as_ref()
            .filter(|confirmation| confirmation.document == view.document_id())?;
        let buffer = self.documents[&confirmation.document].document.buffer();
        let candidate = &confirmation.matches[confirmation.current].range;
        let first = confirmation.current + usize::from(active);
        let rest = &confirmation.matches[first..];
        Some(Decorations {
            search_matches: ranges_in_lines(buffer, rest, lines, |found| &found.range)
                .iter()
                .map(|found| found.range.clone())
                .collect(),
            active_search_match: active.then(|| candidate.clone()),
            ..Decorations::default()
        })
    }

    /// 確認中の一致の `(行, 左端の表示列, 表示列数)`。カーソルの代わりに表示範囲へ入れる。
    pub(super) fn substitute_candidate_columns(&self) -> Option<(usize, usize, usize)> {
        let confirmation = self.substitute.confirmation.as_ref()?;
        let candidate = &confirmation.matches[confirmation.current].range;
        let buffer = self.document().buffer();
        let tab_width = self.tab_width();
        let column = |at| buffer.byte_to_display_column(at, tab_width).0;
        let start = column(candidate.start);
        let width = column(candidate.end).saturating_sub(start).max(1);
        Some((buffer.byte_to_point(candidate.start).line, start, width))
    }

    /// 保存の失敗の表示は、置換の結果で置き換えない。
    fn report_substitute(&mut self, message: &str) {
        self.report_unless_save_failed(self.view().document_id(), message);
    }

    /// 置き換えられなかった理由を表示する。コマンドの入力を始めた時点で保存の失敗を表示して
    /// いた場合は、後ろに並べる。入力中に届いた失敗は利用者が確認していないため、そのまま残す。
    fn report_substitute_failure(&mut self, message: String) {
        if !self.showing_save_error || self.status_message == self.save_error_before_command {
            self.report_attempt_failure(message);
        }
    }
}

/// `text` のうち、確認の表示に使う部分。
fn preview(text: &str) -> Cow<'_, str> {
    match text.char_indices().nth(PREVIEW_CHAR_LIMIT) {
        Some((end, _)) => Cow::Owned(format!("{}…", &text[..end])),
        None => Cow::Borrowed(text),
    }
}

/// 文書の順に並ぶ重ならない `matches` をすべて置き換えた本文で、最後の置き換えが始まる位置を返す。
/// `matches` が空なら `None`。
fn last_start_after_edits(matches: &[SubstituteMatch]) -> Option<ByteOffset> {
    let (last, earlier) = matches.split_last()?;
    // 最後の置き換えの先頭は、それより前の置き換えで増減した長さだけずれる。
    let inserted: usize = earlier.iter().map(|found| found.new_text.len()).sum();
    let removed: usize = earlier
        .iter()
        .map(|found| found.range.end.0 - found.range.start.0)
        .sum();
    Some(ByteOffset(last.range.start.0 + inserted - removed))
}
