//! 外部処理の結果を、担当する処理へ振り分ける（ADR-0009）。

use super::Workspace;
use super::files::FinishedSave;
use crate::effect::WorkspaceEvent;

impl Workspace {
    /// [`WorkspaceEffect`](crate::effect::WorkspaceEffect) の実行結果を反映する。古い要求の結果と、
    /// 閉じた文書の結果は反映しない。
    pub fn handle_event(&mut self, event: WorkspaceEvent) {
        match event {
            WorkspaceEvent::ConfigLoaded { request, result } => {
                self.on_config_loaded(request, result);
                // タブやディスクの状態は変わらない。
                return;
            }
            WorkspaceEvent::HistoryLoaded { request, result } => {
                self.on_history_loaded(request, result);
                return;
            }
            WorkspaceEvent::HistorySaved { request, result } => {
                self.on_history_saved(request, result);
                return;
            }
            WorkspaceEvent::LspRootResolved {
                request,
                document,
                root,
            } => {
                self.on_lsp_root_resolved(request, document, root);
                return;
            }
            WorkspaceEvent::Lsp(event) => {
                self.on_lsp_event(event);
                return;
            }
            WorkspaceEvent::CommandEnvironmentReady { source } => {
                self.on_command_environment_ready(source);
                return;
            }
            WorkspaceEvent::LspSyncDue { request, document } => {
                self.on_lsp_sync_due(request, document);
                return;
            }
            WorkspaceEvent::LspRequestTimedOut { request } => {
                self.on_lsp_request_timed_out(request);
                return;
            }
            WorkspaceEvent::WorkspaceSymbolSearchDue { request } => {
                self.on_workspace_symbol_search_due(request);
                return;
            }
            WorkspaceEvent::SearchCompleted {
                request,
                document,
                revision,
                matches,
            } => {
                self.on_search_completed(request, document, revision, matches);
                // タブやディスクの状態は変わらない。
                return;
            }
            WorkspaceEvent::SubstituteMatchesFound {
                request,
                document,
                revision,
                result,
            } => self.on_substitute_matches_found(request, document, revision, result),
            WorkspaceEvent::ProjectReplaceScanned { request, result } => {
                self.on_project_replace_scanned(request, result);
            }
            WorkspaceEvent::SyntaxParsed {
                request,
                document,
                revision,
                language,
                tree,
            } => {
                self.on_syntax_parsed(request, document, revision, &language, tree);
                return;
            }
            WorkspaceEvent::DocumentFormatted {
                request,
                document,
                revision,
                result,
            } => self.on_document_formatted(request, document, revision, result),
            WorkspaceEvent::GitStatusLoaded { request, result } => {
                self.on_git_status_loaded(request, result);
                self.sync_file_tree_git_marks();
                return;
            }
            WorkspaceEvent::GitDiffLoaded { request, result } => {
                self.on_git_diff_loaded(request, result);
                return;
            }
            WorkspaceEvent::GitIndexWritten { request, result } => {
                self.on_git_index_written(request, result);
                return;
            }
            WorkspaceEvent::DirectoryLoaded {
                request,
                path,
                result,
            } => {
                self.on_directory_loaded(request, &path, result);
                return;
            }
            WorkspaceEvent::FileOperationFinished {
                request,
                operation,
                result,
            } => self.on_file_operation_finished(request, &operation, result),
            WorkspaceEvent::DocumentDiffLoaded {
                request,
                document,
                path,
                result,
                head,
            } => {
                self.on_document_diff_loaded(request, document, &path, result, head);
                return;
            }
            WorkspaceEvent::HunkRevertLoaded {
                request,
                document,
                path,
                result,
            } => self.on_hunk_revert_loaded(request, document, &path, result),
            WorkspaceEvent::FilesSnapshotted { request, snapshots } => {
                self.on_files_snapshotted(request, snapshots);
            }
            WorkspaceEvent::MultiFileEditPlanned {
                request,
                root,
                result,
            } => {
                self.on_multi_file_edit_planned(request, root, result);
                self.on_project_replace_planned(request);
            }
            WorkspaceEvent::MultiFileEditStaged {
                request,
                result,
                leftover,
            } => {
                self.on_multi_file_edit_staged(request, result, leftover);
            }
            WorkspaceEvent::MultiFileEditVerified { request, result } => {
                self.on_multi_file_edit_verified(request, result);
            }
            WorkspaceEvent::StagedEditDiscarded { request, leftover } => {
                self.on_staged_edit_discarded(request, leftover);
            }
            WorkspaceEvent::MultiFileEditCommitted { request, report } => {
                self.on_multi_file_edit_committed(request, report);
            }
            WorkspaceEvent::FilesListed { request, result } => {
                self.on_files_listed(request, result);
            }
            WorkspaceEvent::FilesFiltered { request, matches } => {
                self.on_files_filtered(request, matches);
            }
            WorkspaceEvent::ProjectGrepped { request, result } => {
                self.on_project_grepped(request, result);
            }
            WorkspaceEvent::FileLoaded {
                request,
                canonical_path,
                result,
            } => {
                self.on_file_loaded(request, canonical_path, result);
                self.keep_startup_config_notice();
                self.keep_history_notice();
            }
            WorkspaceEvent::FileReloaded {
                request,
                document,
                revision,
                result,
            } => self.on_file_reloaded(request, document, revision, result),
            WorkspaceEvent::ExternalChangeChecked {
                request,
                document,
                result,
            } => self.on_external_change_checked(request, document, result),
            WorkspaceEvent::FileSaved {
                request,
                document,
                revision,
                path,
                to_own_file,
                result,
                target_exists,
            } => self.on_file_saved(FinishedSave {
                request,
                document,
                revision,
                path,
                to_own_file,
                result,
                target_exists,
            }),
        }
        // 再読み込みや整形で本文が変わった場合は、置換の確認をすぐに終える。
        self.discard_stale_substitution();
        // 読み込みや保存で、タブの追加・削除や名前の変更が起こる。
        self.refresh_buffer_picker();
        self.refresh_disk_status();
    }
}
