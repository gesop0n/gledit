//! `:fmt` の要求と、整形結果の反映（ADR-0014、ADR-0009）。

use super::{ActiveSave, Workspace, absolute, format_diff};
use crate::buffer::TextSnapshot;
use crate::editor::{clamp_normal_cursor, with_line_breaks};
use crate::effect::{RequestId, WorkspaceEffect};
use crate::history::TextEdit;
use crate::position::ByteOffset;
use crate::selection::Selection;
use crate::vim::VimMode;
use crate::{DocumentId, DocumentRevision, ViewId};

impl Workspace {
    /// `:fmt`。アクティブな文書の整形を要求する。
    pub(super) fn format_document(&mut self) {
        let document = self.view().document_id();
        // 保存前の整形中に本文を整形すると、バージョンが変わって保存を中止することになる。
        if matches!(self.active_entry().save, Some(ActiveSave::Formatting(_))) {
            self.status_message = Some("Save in progress; format after it finishes".to_string());
            return;
        }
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
        let path = absolute(&file.path);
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
            path,
            for_save: false,
        });
    }

    pub(super) fn on_document_formatted(
        &mut self,
        request: RequestId,
        document: DocumentId,
        revision: DocumentRevision,
        result: Result<String, String>,
    ) {
        if let Some(save) = self.take_formatting_save(document, request) {
            self.on_formatted_for_save(document, save, revision, result);
            return;
        }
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
        let blank_input = is_blank(&entry.document.snapshot());
        let outcome = result.and_then(|formatted| {
            check_formatted(&formatted, blank_input)?;
            Ok(self.apply_formatted(document, &formatted))
        });
        let message = match outcome {
            Ok(true) => "Formatted".to_string(),
            Ok(false) => "Already formatted".to_string(),
            Err(err) => err,
        };
        self.report_unless_save_failed(document, &message);
    }

    /// [`check_formatted`] を通った整形結果との差分を、1回のUndoで戻せる編集として適用する。
    /// 本文を変更した場合は `true`。
    pub(super) fn apply_formatted(&mut self, document: DocumentId, formatted: &str) -> bool {
        let entry = &self.documents[&document];
        let eol = entry.line_ending();
        // 本文はファイル末尾の改行を持たない。
        let formatted = formatted
            .strip_suffix('\n')
            .map_or(formatted, |text| text.strip_suffix('\r').unwrap_or(text));
        let new = with_line_breaks(formatted, eol.as_str());
        let before = entry.document.buffer().clone();
        let old = before.slice_to_string(ByteOffset::ZERO..before.byte_len());
        if old == new {
            return false;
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
        entry.document.follow_line_diff(&applied);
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
        true
    }
}

/// 本文へ反映できない整形結果であれば、理由を返す。`blank_input` は、整形に渡した本文が空白
/// だけだったか。
pub(super) fn check_formatted(formatted: &str, blank_input: bool) -> Result<(), &'static str> {
    // NULを含むファイルはバイナリとして拒否するため、保存すると次に開けない。
    if formatted.contains('\0') {
        return Err("Formatter returned a NUL byte");
    }
    // 確認だけをする引数（`gofmt -l` など）を指定すると、成功しても何も出力しないことがある。
    // 反映すると本文が消える。
    if !blank_input && formatted.trim().is_empty() {
        return Err("Formatter returned empty output");
    }
    Ok(())
}

pub(super) fn is_blank(snapshot: &TextSnapshot) -> bool {
    snapshot.chunks().all(|chunk| chunk.trim().is_empty())
}
