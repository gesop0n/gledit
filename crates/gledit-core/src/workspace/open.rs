//! ファイルを開く要求と、読み込み結果の反映（ADR-0008、ADR-0009）。

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use super::{Workspace, absolute};
use crate::effect::{LoadResult, RequestId, WorkspaceEffect};
use crate::file_io::{FileFingerprint, FileFormat, FileIoError, FileMeta};
use crate::selection::Selection;
use crate::vim::VimMode;
use crate::{DocumentId, DocumentRevision, ViewId};

#[derive(Debug)]
pub(super) struct PendingOpen {
    request: RequestId,
    path: PathBuf,
    line: Option<usize>,
    column: Option<usize>,
    /// `:e!` の要求時に表示していた文書とバージョン。`path` が別の表記でその文書を指すと
    /// 分かった場合は、後から編集していなければ再読み込みする。
    discard: Option<(DocumentId, DocumentRevision)>,
    /// 要求したタブを利用者が離れた。
    pub(super) left_view: bool,
    /// 読み込み結果を捨てて、保存の完了を待っている。
    waiting: bool,
    /// ファイルがなければ、新しいファイルとして開かずに知らせる。
    must_exist: bool,
}

/// 開いている文書の行を指定して移った後、外部の変更の確認が終わるまで保持する移動先。
/// 再読み込みで行が増えていることがあるため、読み込み直した本文へ移り直す。
#[derive(Debug)]
pub(super) struct PendingGoto {
    view: ViewId,
    line: usize,
    column: Option<usize>,
    /// 移った直後の状態。利用者が移動や編集をしていれば、移り直さない。
    selection: Selection,
    revision: DocumentRevision,
}

impl Workspace {
    /// ファイルを開く（`:e <path>`、ファイル名検索）。すでに開いている場合はそのタブへ移る。
    /// `line` と `column` は1始まり。
    ///
    /// 読み込みが終わる前に利用者がタブを離れたりNormalモードを抜けたりした場合と、キー入力の
    /// 途中の場合は、表示を切り替えずに後ろのタブで開く。
    pub fn open_path(&mut self, path: &Path, line: Option<usize>, column: Option<usize>) {
        let canceled = self.cancel_waiting_quit();
        self.clear_status();
        let path = self.resolve_path(path);
        self.open_resolved(path, line, column, None);
        if canceled {
            self.report_canceled_quit();
        }
    }

    /// 起動引数で指定されたファイルを開く。その親ディレクトリは、ファイル名検索のルートになる
    /// （ADR-0011）。
    pub fn open_launch_file(&mut self, path: &Path, line: Option<usize>, column: Option<usize>) {
        self.launch_file_directory = absolute(&self.resolve_path(path))
            .parent()
            .map(Path::to_path_buf);
        self.open_path(path, line, column);
    }

    pub(super) fn edit_path(&mut self, path: &Path, force: bool) {
        let path = self.resolve_path(path);
        let active = self.view().document_id();
        if self.find_document(&path) == Some(active) {
            self.pending_open = None;
            if force {
                self.reload(true);
            } else {
                self.check_document(active);
            }
            return;
        }
        let discard = force.then(|| (active, self.document().revision()));
        self.open_resolved(path, None, None, discard);
    }

    fn open_resolved(
        &mut self,
        path: PathBuf,
        line: Option<usize>,
        column: Option<usize>,
        discard: Option<(DocumentId, DocumentRevision)>,
    ) {
        // 後から開いたファイルを優先するため、読み込み中の要求は破棄する。
        self.pending_open = None;
        if let Some(document) = self.find_document(&path) {
            self.show_document(document, line, column);
            self.hold_goto(line, column);
            return;
        }
        let request = self.alloc_request_id();
        self.pending_open = Some(PendingOpen {
            request,
            path,
            line,
            column,
            discard,
            left_view: false,
            waiting: false,
            must_exist: false,
        });
        self.request_load();
    }

    /// Gitの変更一覧と差分ビューから、ディスクにあるファイルを開く。`line` は1始まり。
    /// ファイルがなくなっていた場合は、新しいファイルとして開かない。
    pub(super) fn open_existing(&mut self, path: PathBuf, line: Option<usize>) {
        let active = self.view().document_id();
        let existing = self.find_document(&path);
        if existing != Some(active) {
            self.leave_active_view();
        }
        self.open_resolved(path, line, None, None);
        if let Some(open) = &mut self.pending_open {
            open.must_exist = true;
        }
        if existing == Some(active) {
            self.check_document(active);
            self.hold_goto(line, None);
        }
    }

    /// 表示中の文書へ行を指定して移った後に呼ぶ。外部の変更の確認や再読み込みの結果を待って
    /// いれば、移動先を保持する。
    fn hold_goto(&mut self, line: Option<usize>, column: Option<usize>) {
        let entry = self.active_entry();
        let waiting = entry.check.is_some() || entry.pending_check || entry.reload.is_some();
        self.pending_goto = line.filter(|_| waiting).map(|line| PendingGoto {
            view: self.active_view,
            line,
            column,
            selection: self.view().selection(),
            revision: self.document().revision(),
        });
    }

    /// `document` の移動先を取り出す。移った後に利用者が操作していれば `None`。再読み込みが
    /// 位置を変える前に呼ぶ。
    pub(super) fn take_goto(&mut self, document: DocumentId) -> Option<PendingGoto> {
        let goto = self.pending_goto.take_if(|goto| {
            self.views
                .get(&goto.view)
                .is_some_and(|view| view.document_id() == document)
        })?;
        let untouched = goto.view == self.active_view
            && self.view().selection() == goto.selection
            && self.document().revision() == goto.revision;
        untouched.then_some(goto)
    }

    /// 再読み込みした本文で、移動先へ移り直す。次の確認を保留していれば、保持し続ける。
    pub(super) fn resume_goto(&mut self, goto: PendingGoto) {
        self.jump_to(goto.view, Some(goto.line), goto.column);
        self.hold_goto(Some(goto.line), goto.column);
    }

    /// `document` の移動先を破棄する。
    pub(super) fn cancel_goto(&mut self, document: DocumentId) {
        self.pending_goto.take_if(|goto| {
            self.views
                .get(&goto.view)
                .is_none_or(|view| view.document_id() == document)
        });
    }

    /// 開く要求の読み込みを始める。
    fn request_load(&mut self) {
        let request = self.alloc_request_id();
        let Some(open) = &mut self.pending_open else {
            return;
        };
        // 前の要求の結果は、この番号と一致しないため反映されない。
        open.request = request;
        open.waiting = false;
        self.effects.push(WorkspaceEffect::LoadFile {
            request,
            path: open.path.clone(),
        });
    }

    /// 保存の完了後に、保存を待っている要求や、保存前の内容を読んだ可能性のある要求を
    /// 出し直す。保存先を開いている文書があれば、読み込み結果は使わないため出し直さない。
    pub(super) fn retry_pending_open(&mut self, written_by_open_document: bool) {
        if self
            .pending_open
            .as_ref()
            .is_some_and(|open| open.waiting || !written_by_open_document)
        {
            self.request_load();
        }
    }

    pub(super) fn on_file_loaded(
        &mut self,
        request: RequestId,
        canonical_path: PathBuf,
        result: LoadResult,
    ) {
        let Some(open) = self.pending_open.take_if(|open| open.request == request) else {
            return;
        };
        // 切り替えると入力途中のキー列は破棄され、残りのキーが別の文書を操作する。ピッカーや
        // Gitビューを開いている間も、背後の表示は切り替えない。
        let take_focus = !open.left_view
            && self.overlay().is_none()
            && !self.is_git_view_open()
            && self.vim.mode() == VimMode::Normal
            && !self.vim.has_pending();
        // 別の表記で開いていた文書や、読み込み中に `:w <path>` などで作った文書がある。
        if let Some(document) = self
            .find_document(&canonical_path)
            .or_else(|| self.find_document(&open.path))
        {
            self.show_already_open(document, &open, take_focus);
            return;
        }
        // 書き込み中のファイルを読んだ可能性があるため、結果を捨てて保存の完了後に読み直す。
        let spelled = absolute(&open.path);
        if self
            .saves_in_flight
            .values()
            .any(|save| save.may_write(&spelled, &canonical_path))
        {
            self.pending_open = Some(PendingOpen {
                waiting: true,
                ..open
            });
            self.status_message = Some("Opening after the save finishes".to_string());
            return;
        }

        let (text, file) = match result {
            Ok(loaded) => loaded,
            Err(FileIoError::Io(err)) if err.kind() == ErrorKind::NotFound && open.must_exist => {
                self.status_message = Some(format!("File not found: {}", open.path.display()));
                return;
            }
            Err(FileIoError::Io(err)) if err.kind() == ErrorKind::NotFound => (
                String::new(),
                new_file_meta(open.path.clone(), canonical_path),
            ),
            Err(err) => {
                self.status_message =
                    Some(format!("Failed to open {}: {err}", open.path.display()));
                return;
            }
        };
        let new_file =
            (!file.existed_on_disk).then(|| format!("[New File] {}", file.path.display()));
        if take_focus {
            if new_file.is_some() {
                self.status_message = new_file;
            }
            self.present_new_document(&text, file);
            self.jump_to(self.active_view, open.line, open.column);
        } else {
            let opened = new_file.unwrap_or_else(|| file.path.display().to_string());
            let view = self.open_in_background(&text, file);
            self.jump_to(view, open.line, open.column);
            self.status_message = Some(format!("{opened} opened in a background tab"));
        }
        self.refresh_git_view();
    }

    /// 読み込んだファイルを、すでに文書が開いていた場合の処理。
    fn show_already_open(&mut self, document: DocumentId, open: &PendingOpen, take_focus: bool) {
        let active = self.view().document_id() == document;
        if !take_focus {
            if !active {
                if let Some(view) = self.view_of(document) {
                    self.jump_to(view, open.line, open.column);
                }
                let message = format!("{} is already open in another tab", self.label(document));
                self.status_message = Some(message);
            }
            return;
        }
        self.show_document(document, open.line, open.column);
        if active {
            match open.discard {
                Some((_, revision)) if self.document().revision() == revision => self.reload(true),
                Some(_) => {
                    self.status_message =
                        Some("Reload canceled because the buffer was edited".to_string());
                }
                None => self.check_document(document),
            }
        }
        self.hold_goto(open.line, open.column);
    }

    pub(super) fn resolve_path(&self, path: &Path) -> PathBuf {
        // `join` keeps an absolute `path` as it is.
        match &self.working_directory {
            Some(directory) => directory.join(path),
            None => path.to_path_buf(),
        }
    }

    /// `path` を開いている文書、または保存が終わると `path` を名前にする文書を探す。
    ///
    /// UIスレッドを止めないようにファイルシステムは参照せず、パスの表記と、読み込みや保存で
    /// 解決した表記を比べる。シンボリックリンクなどの別の表記は、読み込みの結果で判定する。
    pub(super) fn find_document(&self, path: &Path) -> Option<DocumentId> {
        let spelled = absolute(path);
        self.document_ids().into_iter().find(|id| {
            let entry = &self.documents[id];
            match &entry.file {
                Some(file) => absolute(&file.path) == spelled || file.canonical_path == spelled,
                None => entry
                    .name_being_taken()
                    .is_some_and(|name| absolute(name) == spelled),
            }
        })
    }
}

/// まだ存在しないパスへ結び付けるファイル情報。
fn new_file_meta(path: PathBuf, canonical_path: PathBuf) -> FileMeta {
    FileMeta {
        path,
        canonical_path,
        format: FileFormat::default(),
        fingerprint: FileFingerprint::from_bytes(&[], None),
        existed_on_disk: false,
    }
}
