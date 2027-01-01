//! `<Space>hr` のハンクの差し戻し（ADR-0047）。要求の前提条件の確認と、取得した内容の反映。

use std::path::Path;

use crate::buffer::TextBuffer;
use crate::editor::clamp_normal_cursor;
use crate::effect::{RequestId, WorkspaceEffect};
use crate::file_io::FileFormat;
use crate::git::{DocumentHunk, HunkRestoration, HunkRevertError, HunkTarget};
use crate::history::{FormatChange, TextEdit};
use crate::position::ByteOffset;
use crate::selection::Selection;
use crate::vim::VimMode;
use crate::workspace::{DiskState, PaneFocus, Workspace};
use crate::{DocumentId, DocumentRevision, ViewId};

const REFUSED: &str = "Cannot revert hunk";
const CANCELED: &str = "Hunk revert canceled";
const NO_HUNK: &str = "No git hunk at cursor";

/// 応答を待っているハンクの差し戻し。
#[derive(Debug)]
pub(in crate::workspace) struct PendingRevert {
    request: RequestId,
    /// 要求した時点の本文のバージョン。
    revision: DocumentRevision,
    /// 要求した時点の行差分が基準にした `HEAD` のコミット。
    head: Option<String>,
    /// 要求した時点のアクティブなビューと、そのカーソル。
    view: ViewId,
    selection: Selection,
}

impl Workspace {
    /// `<Space>hr`。カーソル行のハンクの差し戻しを要求する。
    pub(in crate::workspace) fn request_hunk_revert(&mut self) {
        let document = self.view().document_id();
        if let Some(reason) = self.revert_refusal(document) {
            return self.report_hunk(Some(format!("{REFUSED}: {reason}")));
        }
        let hunk = self.hunk_to_revert();
        // 行差分がハンクを持たない場合は、差し戻せない理由を `git` の結果から知らせる。
        if hunk.is_none() && !self.document().hunks().is_empty() {
            return self.report_hunk(Some(NO_HUNK.to_string()));
        }
        let Some(path) = self.file().map(|file| file.canonical_path.clone()) else {
            return;
        };
        let Some(root) = path.parent().map(Path::to_path_buf) else {
            return;
        };
        let request = self.alloc_request_id();
        let view = self.active_view_id();
        let selection = self.view().selection();
        let entry = self.entry_mut(document);
        entry.revert = Some(PendingRevert {
            request,
            revision: entry.document.revision(),
            head: entry.diff_head.clone(),
            view,
            selection,
        });
        self.report_hunk(None);
        self.effects.push(WorkspaceEffect::LoadHunkRevert {
            request,
            document,
            root,
            path,
            hunk,
        });
    }

    /// `document` のハンクを差し戻せない状態であれば、その理由。差し戻した内容を保存する前の
    /// 本文や、ディスクと対応しない本文を置き換えると、内容を失う。
    fn revert_refusal(&self, document: DocumentId) -> Option<&'static str> {
        let entry = &self.documents[&document];
        let Some(file) = &entry.file else {
            return Some("the buffer has no file");
        };
        let reason = match entry.disk {
            DiskState::Conflict => "the file changed on disk",
            DiskState::Deleted => "the file was deleted on disk",
            DiskState::InSync if !file.existed_on_disk => "the file is not saved yet",
            DiskState::InSync if entry.is_saving() => "save in progress",
            DiskState::InSync if entry.document.is_dirty() => "unsaved changes (save first)",
            DiskState::InSync if entry.reload.is_some() => "reload in progress",
            DiskState::InSync if entry.diff_request.is_some() => "git diff is still loading",
            DiskState::InSync => return None,
        };
        Some(reason)
    }

    /// カーソル行のハンク。同じ行で停止する削除のハンクが2つある場合は、行の下の削除を選ぶ。
    fn hunk_to_revert(&self) -> Option<DocumentHunk> {
        let current = self.cursor_line();
        let hunks = self.document().hunks();
        let changed = hunks.iter().find(|hunk| {
            matches!(
                hunk.target,
                HunkTarget::Lines { start, count } if (start..start + count).contains(&current)
            )
        });
        changed
            .or_else(|| {
                hunks
                    .iter()
                    .zip(self.hunk_stop_lines())
                    .rfind(|&(_, stop)| stop == current)
                    .map(|(hunk, _)| hunk)
            })
            .cloned()
    }

    pub(in crate::workspace) fn on_hunk_revert_loaded(
        &mut self,
        request: RequestId,
        document: DocumentId,
        path: &Path,
        result: Result<HunkRestoration, HunkRevertError>,
    ) {
        let Some(pending) = self
            .documents
            .get_mut(&document)
            .and_then(|entry| entry.revert.take_if(|pending| pending.request == request))
        else {
            return;
        };
        let message = match result {
            Ok(restoration) => match self.revert_hunk(document, path, &pending, &restoration) {
                Ok(()) => "Reverted hunk (not saved; u to undo)".to_string(),
                Err(reason) => format!("{CANCELED}: {reason}"),
            },
            Err(HunkRevertError::NoHunk) => NO_HUNK.to_string(),
            Err(HunkRevertError::Changed(reason)) => {
                self.request_document_diff(document);
                format!("{CANCELED}: {reason}")
            }
            Err(HunkRevertError::Refused(reason)) => format!("{REFUSED}: {reason}"),
        };
        self.report_unless_save_failed(document, &message);
    }

    /// 要求した時点の状態と `restoration` の比較元が一致する場合だけ、ハンクを差し戻す。
    /// 中止する場合は、その理由を返す。
    fn revert_hunk(
        &mut self,
        document: DocumentId,
        path: &Path,
        pending: &PendingRevert,
        restoration: &HunkRestoration,
    ) -> Result<(), &'static str> {
        let entry = &self.documents[&document];
        let Some(file) = entry.file.as_ref().filter(|file| {
            file.canonical_path == path && entry.document.revision() == pending.revision
        }) else {
            return Err("the buffer changed");
        };
        // 表示していない本文は、利用者が置き換えを確認できないため変更しない。
        let shown = self.active_view_id() == pending.view
            && self.view().document_id() == document
            && self.view().selection() == pending.selection
            && self.vim.mode() == VimMode::Normal
            && self.pane_focus == PaneFocus::Editor
            && self.overlay().is_none()
            && self.composition().is_none()
            && !self.is_confirming_substitute();
        if !shown {
            return Err("the view changed");
        }
        // オペレーターなどの入力途中で本文を変えると、続くキーが別の内容に作用する。
        if self.vim.has_pending() {
            return Err("a command is being typed");
        }
        if let Some(reason) = self.revert_refusal(document) {
            return Err(reason);
        }

        let read = &restoration.saved;
        if (read.byte_len, read.content_hash)
            != (file.fingerprint.byte_len, file.fingerprint.content_hash)
        {
            self.check_document(document);
            return Err("the file changed on disk");
        }
        let head = Some(restoration.head.as_str());
        if pending.head.as_deref() != head || entry.diff_head.as_deref() != head {
            self.request_document_diff(document);
            return Err("HEAD changed");
        }
        let current = entry.document.format_override().unwrap_or(file.format);
        let (edit, format) = restoration_edit(entry.document.buffer(), current, restoration)
            .ok_or("the git diff does not match the buffer")?;
        // 差し戻した内容を保存すると読み込んだ形式が置き換わるため、戻す形式も値で持つ。
        let format = (format != current).then_some(FormatChange {
            before: Some(current),
            after: Some(format),
        });
        self.apply_restoration(document, edit, format, restoration.first)
    }

    /// アクティブな文書へ、差し戻しを1回のUndo単位で適用する。保存はしない。カーソルは `first` の
    /// 行へ移す。
    fn apply_restoration(
        &mut self,
        document: DocumentId,
        edit: TextEdit,
        format: Option<FormatChange>,
        first: usize,
    ) -> Result<(), &'static str> {
        let selection = self.view().selection();
        let selection = self
            .entry_mut(document)
            .document
            .apply_restoration(edit, format, selection, |buffer| {
                let line = first.min(buffer.line_count() - 1);
                Selection::cursor(clamp_normal_cursor(buffer, buffer.first_non_blank(line)))
            })
            .ok_or("nothing to revert")?;
        let view = self.active_view_mut();
        view.set_selection(selection);
        view.set_goal_column(None);
        view.seen_cursor = None;
        self.sync_views(document);
        // 本文を編集した利用者の表示は、移動履歴で開き直すファイルやOSから指示されたファイルに
        // 切り替えない。
        self.cancel_history_open();
        self.interrupt_external_open();
        Ok(())
    }
}

/// `current` の形式で保存した内容を持つ `buffer` に `restoration` を適用する編集と、適用した後の
/// 形式。`buffer` の行が保存済みの内容と対応しない場合は `None`。
fn restoration_edit(
    buffer: &TextBuffer,
    current: FileFormat,
    restoration: &HunkRestoration,
) -> Option<(TextEdit, FileFormat)> {
    // 末尾に改行を付けない形式のまま、改行で終わる内容を保存すると、本文はその改行を空の末尾行
    // として持つ。
    let holds_final_break =
        restoration.saved_terminated && current.final_line_break(buffer.is_empty()).is_empty();
    // 空のファイルの本文は、空の1行になる。
    let lines = if holds_final_break {
        restoration.saved_lines + 1
    } else {
        restoration.saved_lines.max(1)
    };
    if buffer.line_count() != lines {
        return None;
    }

    let first = restoration.first;
    let end = first + restoration.removed;
    let line_ending = restoration.line_ending.unwrap_or(current.line_ending);
    let replacement = restoration.replacement.as_str();
    let lines_between = || Some(buffer.line_start_byte(first)?..buffer.line_start_byte(end)?);
    let (range, text) = if holds_final_break || end < restoration.saved_lines {
        (lines_between()?, replacement.to_string())
    } else {
        // 末尾の行は本文で改行を持たないため、直前の行の改行から置き換える。
        let body = match replacement.strip_suffix('\n') {
            Some(body) => body.strip_suffix('\r').unwrap_or(body),
            None => replacement,
        };
        if first > 0 {
            let text = if replacement.is_empty() {
                String::new()
            } else {
                format!("{}{body}", line_ending.as_str())
            };
            (buffer.line_end_byte(first - 1)?..buffer.byte_len(), text)
        } else {
            (ByteOffset::ZERO..buffer.byte_len(), body.to_string())
        }
    };
    // 本文が末尾の改行を持つ場合は、形式に改行を加えると二重になる。
    let final_newline = if holds_final_break {
        current.final_newline
    } else {
        restoration.final_newline
    };
    let format = FileFormat {
        line_ending,
        final_newline,
    };
    Some((TextEdit::new(range, text), format))
}
