//! `:fmt` の要求と、整形結果の反映（ADR-0014、ADR-0009）。

use super::{Workspace, format_diff};
use crate::editor::{clamp_normal_cursor, with_line_breaks};
use crate::effect::{RequestId, WorkspaceEffect};
use crate::file_io::LineEnding;
use crate::history::TextEdit;
use crate::position::ByteOffset;
use crate::selection::Selection;
use crate::vim::VimMode;
use crate::{DocumentId, DocumentRevision, ViewId};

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
        let hunks = format_diff::hunks(&old, &new);
        let tab_width = entry.indent.width();

        // UndoとRedoで戻るカーソルは、表示中のビュー（なければ最初のタブ）のもの。
        let active = self.active_view_id();
        let primary = if self.view().document_id() == document {
            active
        } else {
            self.view_of(document).expect("a document has a view")
        };
        let selection = self.views[&primary].selection();
        // Insertモードで何も入力していない間に届いた場合は、整形を入力とは別のUndo単位にする。
        let inserting = self.vim.mode() == VimMode::Insert && primary == active;
        let mut views: Vec<(ViewId, Selection)> = self
            .views_of(document)
            .into_iter()
            .map(|id| (id, self.views[&id].selection()))
            .collect();

        let entry = self
            .documents
            .get_mut(&document)
            .expect("the document is open");
        if inserting {
            entry.document.commit_transaction(selection);
        }
        entry.document.begin_transaction(selection);
        let mut applied = Vec::with_capacity(hunks.len());
        // 後ろから適用すると、残りの置き換えの範囲がずれない。
        for hunk in hunks.iter().rev() {
            let before = entry.document.buffer().clone();
            let replaced = ByteOffset(hunk.range.start)..ByteOffset(hunk.range.end);
            applied.push(entry.document.apply_without_marks(
                TextEdit::new(replaced, hunk.text),
                selection,
                selection,
            ));
            let after = entry.document.buffer();
            for (_, selection) in &mut views {
                let map = |at| hunk.map(&before, after, at, tab_width);
                *selection = Selection::new(map(selection.anchor), map(selection.head));
            }
        }
        entry.document.follow_line_marks(&applied);
        let after = entry.document.buffer().clone();
        let splices = entry.document.take_splices();

        let mut selection_after = selection;
        for (id, mapped) in views {
            let typing = inserting && id == primary;
            let place = |at: ByteOffset| {
                if typing {
                    after.clamp_to_grapheme_boundary(at)
                } else {
                    clamp_normal_cursor(&after, at)
                }
            };
            let mapped = Selection::new(place(mapped.anchor), place(mapped.head));
            if id == primary {
                selection_after = mapped;
            }
            if id == active {
                let view = self.active_view_mut();
                view.set_selection(mapped);
                view.set_goal_column(None);
                view.clamp_scroll(after.line_count());
            } else {
                self.follow_edit(id, mapped, &splices);
            }
        }

        let entry = self.entry_mut(document);
        entry.document.commit_transaction(selection_after);
        if inserting {
            entry.document.begin_transaction(selection_after);
        }
        self.report_unless_save_failed(document, "Formatted");
    }
}
