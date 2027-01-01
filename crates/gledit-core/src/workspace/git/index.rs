//! Gitビューの `s` / `u` のステージングとアンステージ（ADR-0048）。実行前の確認、書き込みの
//! 直列化、完了後の再同期を扱う。

use std::path::{Component, Path, PathBuf};

use icu_normalizer::ComposingNormalizerBorrowed;

use crate::effect::{RequestId, WorkspaceEffect};
use crate::git::{GitIndexAction, GitIndexWrite};
use crate::vim::{KeyCode, KeyEvent};
use crate::workspace::Workspace;
use crate::{DocumentId, DocumentRevision};

const BUSY: &str = "Git index update in progress";
const LOADING: &str = "Git status is loading";

/// `s` / `u` の内容と、確認が必要な理由。
#[derive(Debug)]
pub(super) struct IndexPlan {
    root: PathBuf,
    /// 選択していた行のパス。
    path: PathBuf,
    write: GitIndexWrite,
    /// 対象を開いている文書の、組み立てた時点の状態。
    documents: Vec<TargetDocument>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TargetDocument {
    document: DocumentId,
    revision: DocumentRevision,
    dirty: bool,
    saving: bool,
}

impl IndexPlan {
    pub(super) fn confirmation(&self) -> GitConfirmation<'_> {
        GitConfirmation {
            action: self.write.action,
            path: &self.path,
            partial: self.write.discards_partial,
            unsaved: self.has_unsaved(),
        }
    }

    fn has_unsaved(&self) -> bool {
        self.documents.iter().any(|document| document.dirty)
    }

    fn needs_confirmation(&self) -> bool {
        self.write.discards_partial || self.has_unsaved()
    }
}

/// `s` / `u` の実行前に確認する内容。`y` で実行し、ほかのキーで取り消す。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GitConfirmation<'a> {
    pub action: GitIndexAction,
    /// 作業ツリーのルートからの相対パス。
    pub path: &'a Path,
    /// インデックスと作業ツリーの両方に差分がある。
    pub partial: bool,
    /// 対象を開いている文書に未保存の変更がある。
    pub unsaved: bool,
}

/// 結果を待っているインデックスの書き込み。
#[derive(Debug)]
pub(super) struct PendingWrite {
    request: RequestId,
    action: GitIndexAction,
    path: PathBuf,
}

impl Workspace {
    /// 変更一覧の `s` / `u`。選択中のファイルの書き込みを、必要なら確認してから要求する。
    pub(super) fn request_index_write(&mut self, action: GitIndexAction) {
        let Some((root, change)) = self.git.selection() else {
            return;
        };
        let (root, path) = (root.to_path_buf(), change.entry.path.clone());
        if let Some(reason) = self.index_write_refusal(&root) {
            self.status_message = Some(reason.to_string());
            return;
        }
        match self.plan_index_write(action, root, path) {
            Err(message) => self.status_message = Some(message),
            Ok(plan) if plan.needs_confirmation() => self.git.confirmation = Some(plan),
            Ok(plan) => self.start_index_write(plan),
        }
    }

    /// 確認に答える。確認していなければ `false`。削除の確認と同じく、`y` 以外は取り消す。
    pub(super) fn answer_index_confirmation(&mut self, key: KeyEvent) -> bool {
        self.discard_stale_index_confirmation();
        let Some(plan) = self.git.confirmation.take() else {
            return false;
        };
        self.clear_status();
        if key.modifiers.ctrl || !matches!(key.code, KeyCode::Char('y' | 'Y')) {
            return true;
        }
        match self.index_write_refusal(&plan.root) {
            Some(reason) => self.status_message = Some(reason.to_string()),
            None => self.start_index_write(plan),
        }
        true
    }

    /// `root` への書き込みを、今は始められない理由。
    fn index_write_refusal(&self, root: &Path) -> Option<&'static str> {
        if self.git.writes.contains_key(root) {
            Some(BUSY)
        } else if self.git.status_request.is_some() {
            // 一覧が古く、別のリポジトリのものである場合もある。
            Some(LOADING)
        } else {
            None
        }
    }

    /// Gitビューを離れたか、対象の文書が編集や保存で変わった確認を取り消す。
    pub(in crate::workspace) fn discard_stale_index_confirmation(&mut self) {
        let Some(plan) = &self.git.confirmation else {
            return;
        };
        if !self.is_git_view_open()
            || self.target_documents(&plan.root, &plan.write.paths) != plan.documents
        {
            self.git.confirmation = None;
        }
    }

    /// `root` の `paths` を開いている文書の状態。
    fn target_documents(&self, root: &Path, paths: &[PathBuf]) -> Vec<TargetDocument> {
        let targets: Vec<PathBuf> = paths.iter().map(|path| root.join(path)).collect();
        self.document_ids()
            .into_iter()
            .filter_map(|document| {
                let entry = &self.documents[&document];
                let file = entry.file.as_ref()?;
                let target = targets
                    .iter()
                    .any(|path| same_path(&file.canonical_path, path));
                target.then(|| TargetDocument {
                    document,
                    revision: entry.document.revision(),
                    dirty: entry.document.is_dirty(),
                    saving: entry.is_saving(),
                })
            })
            .collect()
    }

    /// 取得済みの状態から、`path` の書き込みを組み立てる。実行できない場合は、その理由。
    fn plan_index_write(
        &self,
        action: GitIndexAction,
        root: PathBuf,
        path: PathBuf,
    ) -> Result<IndexPlan, String> {
        let (verb, nothing) = match action {
            GitIndexAction::Stage => ("stage", "Nothing to stage"),
            GitIndexAction::Unstage => ("unstage", "Nothing to unstage"),
        };
        let status = self
            .git
            .status
            .as_ref()
            .filter(|status| status.root == root);
        let entries = status.map_or(&[][..], |status| &status.entries);
        // 名前の変更は、移動前の記録も一緒に書き換えないと、削除だけが残る。
        let renamed_from = entries
            .iter()
            .filter(|entry| {
                let code = match action {
                    GitIndexAction::Stage => entry.worktree,
                    GitIndexAction::Unstage => entry.index,
                };
                entry.path == path && code == 'R'
            })
            .filter_map(|entry| entry.orig_path.clone());
        let paths: Vec<PathBuf> = std::iter::once(path.clone()).chain(renamed_from).collect();
        let documents = self.target_documents(&root, &paths);

        let mut write = GitIndexWrite {
            action,
            paths,
            listed: Vec::new(),
            discards_partial: false,
        };
        let sides = write
            .inspect(entries)
            .map_err(|reason| format!("Cannot {verb} {}: {reason}", path.display()))?;
        let applicable = match action {
            GitIndexAction::Stage => sides.unstaged,
            GitIndexAction::Unstage => sides.staged,
        };
        if !applicable {
            return Err(format!("{nothing}: {}", path.display()));
        }
        write.listed = write.related(entries).cloned().collect();
        write.discards_partial = sides.staged && sides.unstaged;
        Ok(IndexPlan {
            root,
            path,
            write,
            documents,
        })
    }

    fn start_index_write(&mut self, plan: IndexPlan) {
        let request = self.alloc_request_id();
        let pending = PendingWrite {
            request,
            action: plan.write.action,
            path: plan.path,
        };
        self.git.writes.insert(plan.root.clone(), pending);
        self.effects.push(WorkspaceEffect::WriteGitIndex {
            request,
            root: plan.root,
            write: plan.write,
        });
    }

    pub(in crate::workspace) fn on_git_index_written(
        &mut self,
        request: RequestId,
        result: Result<(), String>,
    ) {
        let Some(root) = self
            .git
            .writes
            .iter()
            .find(|(_, pending)| pending.request == request)
            .map(|(root, _)| root.clone())
        else {
            return;
        };
        let pending = self.git.writes.remove(&root).expect("the write is pending");
        if !self.showing_save_error {
            let path = pending.path.display();
            self.status_message = Some(match (result, pending.action) {
                (Ok(()), GitIndexAction::Stage) => format!("Staged {path}"),
                (Ok(()), GitIndexAction::Unstage) => format!("Unstaged {path}"),
                (Err(err), GitIndexAction::Stage) => format!("Failed to stage {path}: {err}"),
                (Err(err), GitIndexAction::Unstage) => format!("Failed to unstage {path}: {err}"),
            });
        }
        // 失敗しても一部が書き換わることがあるため、結果に関係なく取得し直す。差分ビューと
        // ファイルツリーの印は、変更一覧の結果で更新する。
        self.refresh_git_status();
        for document in self.document_ids() {
            self.request_document_diff(document);
        }
    }
}

/// 文字の合成と分解の違いを除いて、同じパスか。macOSのファイルシステムは両方を同じ名前として扱い、
/// `git` は合成したパスを出力する。削除されたファイルはディスク上の表記を調べられないため、構成要素ごとに
/// 比較し、UTF-8の要素だけNFCへそろえる。
fn same_path(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    let nfc = ComposingNormalizerBorrowed::new_nfc();
    let mut a = a.components();
    let mut b = b.components();
    loop {
        match (a.next(), b.next()) {
            (None, None) => return true,
            (Some(Component::Normal(left)), Some(Component::Normal(right))) => {
                if left == right {
                    continue;
                }
                match (left.to_str(), right.to_str()) {
                    (Some(left), Some(right)) if nfc.normalize(left) == nfc.normalize(right) => {}
                    _ => return false,
                }
            }
            (Some(left), Some(right)) if left == right => {}
            _ => return false,
        }
    }
}
