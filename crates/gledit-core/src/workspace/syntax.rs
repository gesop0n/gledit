//! 構文解析の要求と結果の反映、可視行のハイライト（ADR-0015、ADR-0009）。

use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use tree_sitter::Tree;

use super::{DocumentEntry, Workspace};
use crate::effect::{RequestId, WorkspaceEffect};
use crate::language::LanguageId;
use crate::position::ByteOffset;
use crate::render::TokenKind;
use crate::syntax;
use crate::{DocumentId, DocumentRevision};

/// 最新の構文解析の要求。結果を受け取った後も、解析を要求したバージョンを覚えておくために残す。
/// 置き換えるか破棄すると、実行中の解析を打ち切らせる。
#[derive(Debug)]
pub(super) struct ParseRequest {
    request: RequestId,
    revision: DocumentRevision,
    cancel: Arc<AtomicBool>,
}

impl Drop for ParseRequest {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl Workspace {
    /// ファイル名で言語を選び直し、まだ解析を要求していない本文の解析を要求する。
    pub(super) fn refresh_syntax(&mut self) {
        for document in self.document_ids() {
            let language = self.documents[&document]
                .file
                .as_ref()
                .and_then(|file| self.languages.language_for_path(&file.path));
            let entry = self.entry_mut(document);
            if entry.language.as_ref().map(|language| language.id())
                != language.as_ref().map(|language| language.id())
            {
                entry.language = language.clone();
                entry.parse = None;
                entry.document.set_syntax_tree(None);
            }
            let Some(language) = language else {
                continue;
            };
            let revision = entry.document.revision();
            if entry
                .parse
                .as_ref()
                .is_some_and(|parse| parse.revision == revision)
            {
                continue;
            }
            // 読み込み直後や名前の取得直後は要求がないため、待たずに解析する。
            let debounce = entry.parse.is_some();
            let request = self.alloc_request_id();
            let cancel = Arc::new(AtomicBool::new(false));
            let entry = self.entry_mut(document);
            entry.parse = Some(ParseRequest {
                request,
                revision,
                cancel: cancel.clone(),
            });
            let snapshot = entry.document.snapshot();
            let old_tree = entry.document.syntax_tree().cloned();
            self.effects.push(WorkspaceEffect::ParseSyntax {
                request,
                document,
                revision,
                language,
                snapshot,
                old_tree,
                debounce,
                cancel,
            });
        }
    }

    /// 最新の要求の結果だけを採用する。閉じた文書と、本文や言語が変わった後の結果は破棄する。
    pub(super) fn on_syntax_parsed(
        &mut self,
        request: RequestId,
        document: DocumentId,
        revision: DocumentRevision,
        language: &LanguageId,
        tree: Tree,
    ) {
        let Some(entry) = self.documents.get_mut(&document) else {
            return;
        };
        let latest = entry
            .parse
            .as_ref()
            .is_some_and(|parse| parse.request == request);
        let same_language = entry
            .language
            .as_ref()
            .is_some_and(|current| current.id() == language);
        if latest && same_language && entry.document.revision() == revision {
            entry.document.set_syntax_tree(Some(tree));
        }
    }

    /// `window` に重なる `entry` の文書のトークン。構文木がなければ空。
    pub(super) fn syntax_decorations(
        &self,
        entry: &DocumentEntry,
        window: Range<ByteOffset>,
    ) -> Vec<(Range<ByteOffset>, TokenKind)> {
        let (Some(language), Some(tree)) = (&entry.language, entry.document.syntax_tree()) else {
            return Vec::new();
        };
        let Ok(query) = language.query() else {
            return Vec::new();
        };
        syntax::highlight(query, tree, entry.document.buffer(), window)
    }
}
