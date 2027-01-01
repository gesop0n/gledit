//! 開いている全文書の診断の一覧（`<Space>d`、ADR-0034）の候補と、確定したときの移動。絞り込みと
//! 選択は `picker` が扱う。

use std::path::{Component, Path, PathBuf};

use super::{Overlay, PickerDiagnostic, Workspace, absolute};
use crate::jump::TargetPosition;
use crate::lsp::DocumentDiagnostic;
use crate::{ByteOffset, DocumentId, DocumentRevision, FileMeta};

/// 一覧に並べる診断の上限。
const DIAGNOSTIC_LIMIT: usize = 2_000;

/// 一覧の候補が指す診断。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ListedDiagnostic {
    document: DocumentId,
    at: ByteOffset,
    message: String,
    pub(super) row: PickerDiagnostic,
}

impl ListedDiagnostic {
    pub(super) fn document(&self) -> DocumentId {
        self.document
    }

    /// 一覧を作り直す前と後で、同じ診断を指すか。
    pub(super) fn is_same(&self, other: &Self) -> bool {
        self.document == other.document && self.at == other.at && self.message == other.message
    }
}

/// 一覧を作った時点の、候補と並び順のもとになる状態。
#[derive(Debug, PartialEq, Eq)]
pub(super) struct DiagnosticsStamp {
    diagnostics: u64,
    active: DocumentId,
    documents: Vec<(DocumentId, DocumentRevision, Option<PathBuf>)>,
}

impl Workspace {
    /// 開いている文書に診断があれば一覧を開き、なければ知らせる。保存の失敗の表示は、一覧を
    /// 開かない場合に残すため、呼び出し側はステータスメッセージを消さずに呼ぶ。
    pub(super) fn open_diagnostics_picker(&mut self) {
        let found = self.documents.values().any(|entry| {
            entry
                .document
                .diagnostics()
                .is_some_and(|diagnostics| !diagnostics.items.is_empty())
        });
        if found {
            self.clear_status();
            self.open_picker(Overlay::DiagnosticsPicker);
        } else if !self.showing_save_error {
            self.clear_status();
            self.status_message = Some("No diagnostics".to_string());
        }
    }

    /// 診断の一覧を開いていて、診断、本文、開いている文書のどれかが変わっていれば作り直す。
    pub(super) fn refresh_diagnostics_picker(&mut self) {
        if self.overlay() != Some(Overlay::DiagnosticsPicker) {
            return;
        }
        let stamp = self.diagnostics_stamp();
        if self
            .picker
            .as_ref()
            .is_some_and(|picker| picker.diagnostics_stamp.as_ref() == Some(&stamp))
        {
            return;
        }
        let (items, truncated) = self.listed_diagnostics();
        if let Some(picker) = &mut self.picker {
            picker.diagnostics_stamp = Some(stamp);
            picker.replace_diagnostics(items, truncated);
        }
    }

    fn diagnostics_stamp(&self) -> DiagnosticsStamp {
        DiagnosticsStamp {
            diagnostics: self.diagnostics_revision(),
            active: self.view().document_id(),
            documents: self
                .document_ids()
                .into_iter()
                .map(|id| {
                    let entry = &self.documents[&id];
                    let path = entry.file.as_ref().map(|file| file.path.clone());
                    (id, entry.document.revision(), path)
                })
                .collect(),
        }
    }

    /// 一覧の行の文字列と、行が指す診断。重要度、アクティブな文書か、表示するパス、位置の順に
    /// 並ぶ。上限を超えた診断を除いた場合は `true` を返す。
    fn listed_diagnostics(&self) -> (Vec<(String, ListedDiagnostic)>, bool) {
        let active = self.view().document_id();
        let root = without_parent_components(&self.workspace_root());
        let mut documents: Vec<(bool, String, DocumentId)> = self
            .document_ids()
            .into_iter()
            .map(|id| {
                let path = self.documents[&id]
                    .file
                    .as_ref()
                    .map_or_else(|| "[No Name]".to_string(), |file| listed_path(&root, file));
                (id != active, path, id)
            })
            .collect();
        documents.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
        let mut found: Vec<(&str, DocumentId, &DocumentDiagnostic)> = documents
            .iter()
            .flat_map(|(_, path, id)| {
                self.documents[id]
                    .document
                    .diagnostics()
                    .into_iter()
                    .flat_map(|diagnostics| &diagnostics.items)
                    .map(move |item| (path.as_str(), *id, item))
            })
            .collect();
        // 文書内は位置の順に並んでいるため、安定ソートで重要度の順にする。
        found.sort_by_key(|(.., item)| item.severity);
        let truncated = found.len() > DIAGNOSTIC_LIMIT;
        let items = found
            .into_iter()
            .take(DIAGNOSTIC_LIMIT)
            .map(|(path, document, item)| {
                let buffer = self.documents[&document].document.buffer();
                let line = buffer.byte_to_point(item.range.start).line + 1;
                let location = format!("{path}:{line}");
                let message = item.message.split_whitespace().collect::<Vec<_>>();
                let label = format!("{location}  {}", message.join(" "));
                let listed = ListedDiagnostic {
                    document,
                    at: item.range.start,
                    message: item.message.clone(),
                    row: PickerDiagnostic {
                        severity: item.severity,
                        location_chars: location.chars().count(),
                    },
                };
                (label, listed)
            })
            .collect();
        (items, truncated)
    }

    /// 一覧で選んだ診断の位置へ、アクティブペインで移る。移る前の位置は移動履歴に残る。
    pub(super) fn jump_to_listed_diagnostic(&mut self, diagnostic: &ListedDiagnostic) {
        let buffer = self.documents[&diagnostic.document].document.buffer();
        let point = buffer.byte_to_point(diagnostic.at);
        // 外部の変更の再読み込みで移り直せるように、行と行内の位置で指定する。
        let position = TargetPosition::Byte {
            line: point.line,
            byte_col: point.byte_col,
        };
        let from = self.current_place();
        self.show_document(diagnostic.document, Some(position));
        let origin = self.record_jump(from);
        self.hold_goto(Some(position), origin);
    }
}

/// 一覧に表示するパス。`root` の内側は相対パス、外側は絶対パスにする。
fn listed_path(root: &Path, file: &FileMeta) -> String {
    let spelled = absolute(&file.path);
    // `..` を含む表記は前方一致で内外を判定できないため、読み込みと保存のときに解決した表記を使う。
    let path = if spelled
        .components()
        .any(|part| part == Component::ParentDir)
    {
        &file.canonical_path
    } else {
        &spelled
    };
    path.strip_prefix(root)
        .unwrap_or(path)
        .display()
        .to_string()
}

/// `..` を直前の要素と打ち消したパス。core はファイルI/Oをしないため、字面で解決する。
fn without_parent_components(path: &Path) -> PathBuf {
    let mut resolved = PathBuf::new();
    for part in absolute(path).components() {
        if part == Component::ParentDir {
            resolved.pop();
        } else {
            resolved.push(part);
        }
    }
    resolved
}
