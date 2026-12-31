//! `:fmt` の要求と、整形結果の反映（ADR-0014、ADR-0009）。

use super::Workspace;
use crate::editor::{clamp_normal_cursor, with_line_breaks};
use crate::effect::{RequestId, WorkspaceEffect};
use crate::file_io::LineEnding;
use crate::history::TextEdit;
use crate::position::ByteOffset;
use crate::selection::Selection;
use crate::vim::VimMode;
use crate::{DocumentId, DocumentRevision, TextBuffer, ViewId};

impl Workspace {
    /// `:fmt`。アクティブな文書の整形を要求する。
    pub(super) fn format_document(&mut self) {
        let document = self.view().document_id();
        let Some(file) = &self.active_entry().file else {
            self.status_message =
                Some("No formatter for an unnamed buffer (:w <path> first)".to_string());
            return;
        };
        let Some(formatter) = self.settings.config().formatter_for_path(&file.path) else {
            let name = file.path.file_name().unwrap_or(file.path.as_os_str());
            self.status_message = Some(format!(
                "No formatter configured for {}",
                name.to_string_lossy()
            ));
            return;
        };
        let request = self.alloc_request_id();
        let entry = self.entry_mut(document);
        entry.format = Some(request);
        let revision = entry.document.revision();
        let snapshot = entry.document.snapshot();
        self.effects.push(WorkspaceEffect::FormatDocument {
            request,
            document,
            revision,
            snapshot,
            formatter,
        });
    }

    pub(super) fn on_document_formatted(
        &mut self,
        request: RequestId,
        document: DocumentId,
        revision: DocumentRevision,
        result: Result<String, String>,
    ) {
        let composing = self.is_composing(document);
        let Some(entry) = self.documents.get_mut(&document) else {
            return;
        };
        if entry
            .format
            .take_if(|current| *current == request)
            .is_none()
        {
            return;
        }
        if entry.document.revision() != revision {
            self.report_unless_save_failed(document, "Format canceled because the buffer changed");
            return;
        }
        // 変換中の文字列は文書の外にあるため、本文を変更すると差し込む位置がずれる。
        if composing {
            self.report_unless_save_failed(document, "Format canceled while composing text");
            return;
        }
        match result {
            Ok(formatted) => self.apply_formatted(document, &formatted),
            Err(err) => self.report_unless_save_failed(document, &err),
        }
    }

    /// 整形結果との差分を、1回のUndoで戻せる編集として適用する。
    fn apply_formatted(&mut self, document: DocumentId, formatted: &str) {
        let entry = &self.documents[&document];
        let eol = entry
            .file
            .as_ref()
            .map_or_else(LineEnding::default, |file| file.format.line_ending);
        // 本文はファイル末尾の改行を持たない。
        let formatted = formatted
            .strip_suffix('\n')
            .map_or(formatted, |text| text.strip_suffix('\r').unwrap_or(text));
        let new = with_line_breaks(formatted, eol.as_str());
        let before = entry.document.buffer().clone();
        let old = before.slice_to_string(ByteOffset::ZERO..before.byte_len());
        // 確認だけをする引数（`gofmt -l` など）を指定すると、成功しても何も出力しないことがある。
        // 反映すると本文が消える。
        if new.trim().is_empty() && !old.trim().is_empty() {
            self.report_unless_save_failed(document, "Formatter returned empty output");
            return;
        }
        if old == new {
            self.report_unless_save_failed(document, "Already formatted");
            return;
        }
        let change = Change::between(&old, &new);
        let tab_width = entry.indent.width();

        // UndoとRedoで戻るカーソルは、表示中のビュー（なければ最初のタブ）のもの。
        let primary = if self.view().document_id() == document {
            self.active_view
        } else {
            self.view_of(document).expect("a document has a view")
        };
        let selection = self.views[&primary].selection();
        // Insertモードで何も入力していない間に届いた場合は、整形を入力とは別のUndo単位にする。
        let inserting = self.vim.mode() == VimMode::Insert && primary == self.active_view;
        let views: Vec<ViewId> = self
            .views
            .iter()
            .filter(|(_, view)| view.document_id() == document)
            .map(|(&id, _)| id)
            .collect();

        let entry = self
            .documents
            .get_mut(&document)
            .expect("the document is open");
        if inserting {
            entry.document.commit_transaction(selection);
        }
        entry.document.begin_transaction(selection);
        entry.document.apply_edit(
            TextEdit::new(change.replaced(), &new[change.start..change.new_end]),
            selection,
            selection,
        );
        let after = entry.document.buffer().clone();

        let mut selection_after = selection;
        for id in views {
            let typing = inserting && id == primary;
            let place = |at: ByteOffset| {
                let mapped = change.map(&before, &after, at, tab_width);
                if typing {
                    after.clamp_to_grapheme_boundary(mapped)
                } else {
                    clamp_normal_cursor(&after, mapped)
                }
            };
            let view = self.views.get_mut(&id).expect("the view exists");
            let current = view.selection();
            let mapped = Selection::new(place(current.anchor), place(current.head));
            if id == primary {
                selection_after = mapped;
            }
            view.set_selection(mapped);
            view.set_goal_column(None);
            view.clamp_scroll(after.line_count());
        }

        let entry = self.entry_mut(document);
        entry.document.commit_transaction(selection_after);
        if inserting {
            entry.document.begin_transaction(selection_after);
        }
        self.report_unless_save_failed(document, "Formatted");
    }
}

/// 2つの本文で異なる範囲。`start` より前と、`old_end`（`new_end`）より後ろは一致する。
struct Change {
    start: usize,
    old_end: usize,
    new_end: usize,
}

impl Change {
    fn between(old: &str, new: &str) -> Self {
        let common = |a: &mut dyn Iterator<Item = u8>, b: &mut dyn Iterator<Item = u8>| {
            a.zip(b).take_while(|(a, b)| a == b).count()
        };
        let mut start = common(&mut old.bytes(), &mut new.bytes());
        while !old.is_char_boundary(start) {
            start -= 1;
        }
        let mut suffix = common(
            &mut old[start..].bytes().rev(),
            &mut new[start..].bytes().rev(),
        );
        while !old.is_char_boundary(old.len() - suffix) {
            suffix -= 1;
        }
        Self {
            start,
            old_end: old.len() - suffix,
            new_end: new.len() - suffix,
        }
    }

    fn replaced(&self) -> std::ops::Range<ByteOffset> {
        ByteOffset(self.start)..ByteOffset(self.old_end)
    }

    /// 整形前の位置 `at` に対応する位置。変更の前後にある位置は同じ文字を指し、変更の中にある
    /// 位置は行と表示列を保つ。
    fn map(
        &self,
        before: &TextBuffer,
        after: &TextBuffer,
        at: ByteOffset,
        tab_width: usize,
    ) -> ByteOffset {
        if at.0 < self.start {
            at
        } else if at.0 >= self.old_end {
            ByteOffset(at.0 - self.old_end + self.new_end)
        } else {
            let line = before.byte_to_point(at).line;
            let column = before.byte_to_display_column(at, tab_width);
            after.display_column_to_byte(line, column, tab_width)
        }
    }
}
