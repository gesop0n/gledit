//! 起動環境が決まるまで保留する、外部コマンドの要求（ADR-0027）。

use std::time::Instant;

use gledit_core::{LspCommand, LspEvent, LspServerId, ServerGeneration, TaskSlot, WorkspaceEffect};

/// 子プロセスを起動するか、起動する子プロセスを操作する要求か。
pub(crate) fn runs_command(effect: &WorkspaceEffect) -> bool {
    matches!(
        effect,
        WorkspaceEffect::Lsp(_)
            | WorkspaceEffect::FormatDocument { .. }
            | WorkspaceEffect::LoadGitStatus { .. }
            | WorkspaceEffect::LoadGitDiff { .. }
            | WorkspaceEffect::WriteGitIndex { .. }
            | WorkspaceEffect::LoadDocumentDiff { .. }
            | WorkspaceEffect::LoadHunkRevert { .. }
    ) || matches!(
        effect,
        // Rustのルートは `cargo` で判定する。
        WorkspaceEffect::ResolveLspRoot { language, .. } if language.as_str() == "rust"
    )
}

/// 保留した要求。発行した順に持つ。
#[derive(Debug, Default)]
pub(crate) struct CommandQueue {
    effects: Vec<WorkspaceEffect>,
    closed: bool,
}

impl CommandQueue {
    /// `effect` を保留する。同じ [`TaskSlot`] の要求は、新しい要求に置き換える。
    ///
    /// 起動を保留しているサーバーの停止は、起動と送信を取り消して、そのサーバーが終了したことを
    /// 表すイベントを返す。呼び出し側はWorkspaceへ反映する。
    pub(crate) fn push(&mut self, effect: WorkspaceEffect) -> Option<LspEvent> {
        if let WorkspaceEffect::Lsp(LspCommand::StopServer { server, generation }) = effect
            && self.cancel_start(server, generation)
        {
            return Some(LspEvent::Exited {
                server,
                generation,
                code: None,
                at: Instant::now(),
            });
        }
        if let Some(slot) = effect.slot() {
            self.effects.retain(|queued| queued.slot() != Some(slot));
        }
        if !self.closed {
            self.effects.push(effect);
        }
        None
    }

    /// 保留している起動を取り消す。起動を保留していなければ `false`。
    fn cancel_start(&mut self, server: LspServerId, generation: ServerGeneration) -> bool {
        let target = Some((server, generation));
        let pending = self.effects.iter().any(|effect| {
            matches!(effect, WorkspaceEffect::Lsp(LspCommand::StartServer { .. }))
                && lsp_target(effect) == target
        });
        if pending {
            self.effects.retain(|effect| lsp_target(effect) != target);
        }
        pending
    }

    /// `wanted` が `false` を返すスロットの要求を取り消す。
    pub(crate) fn retain_slots(&mut self, wanted: impl Fn(&TaskSlot) -> bool) {
        self.effects
            .retain(|effect| effect.slot().is_none_or(|slot| wanted(&slot)));
    }

    /// アプリが終了に向かうため、保留した要求を取り消し、以後の要求も保留しない。
    pub(crate) fn close(&mut self) {
        self.effects.clear();
        self.closed = true;
    }

    /// 保留した要求を、発行した順に取り出す。
    pub(crate) fn into_effects(self) -> Vec<WorkspaceEffect> {
        self.effects
    }
}

fn lsp_target(effect: &WorkspaceEffect) -> Option<(LspServerId, ServerGeneration)> {
    let WorkspaceEffect::Lsp(command) = effect else {
        return None;
    };
    match command {
        LspCommand::StartServer {
            server, generation, ..
        }
        | LspCommand::SendMessage {
            server, generation, ..
        }
        | LspCommand::StopServer { server, generation }
        | LspCommand::CheckEnvironment { server, generation } => Some((*server, *generation)),
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use gledit_core::{DocumentId, JsonRpcMessage, RequestId};

    use super::*;

    fn start(id: u64) -> WorkspaceEffect {
        WorkspaceEffect::Lsp(LspCommand::StartServer {
            server: LspServerId(id),
            generation: ServerGeneration(id),
            program: "server".to_string(),
            args: Vec::new(),
            root: PathBuf::from("/project"),
        })
    }

    fn exit_notification(id: u64) -> WorkspaceEffect {
        WorkspaceEffect::Lsp(LspCommand::SendMessage {
            server: LspServerId(id),
            generation: ServerGeneration(id),
            message: JsonRpcMessage::Notification {
                method: "exit".to_string(),
                params: None,
            },
        })
    }

    fn stop(id: u64) -> WorkspaceEffect {
        WorkspaceEffect::Lsp(LspCommand::StopServer {
            server: LspServerId(id),
            generation: ServerGeneration(id),
        })
    }

    fn line_diff(request: u64, document: u64) -> WorkspaceEffect {
        WorkspaceEffect::LoadDocumentDiff {
            request: RequestId(request),
            document: DocumentId(document),
            root: PathBuf::from("/project"),
            path: PathBuf::from("/project/a.txt"),
        }
    }

    fn git_status(request: u64) -> WorkspaceEffect {
        WorkspaceEffect::LoadGitStatus {
            request: RequestId(request),
            root: PathBuf::from("/project"),
            fallback: None,
        }
    }

    /// 取り出した要求を、種類と識別子で表す。
    fn drained(queue: CommandQueue) -> Vec<String> {
        queue
            .into_effects()
            .iter()
            .map(|effect| match effect {
                WorkspaceEffect::Lsp(LspCommand::StartServer { server, .. }) => {
                    format!("start {}", server.0)
                }
                WorkspaceEffect::Lsp(_) => "lsp".to_string(),
                effect => format!("request {}", effect.request().expect("a request").0),
            })
            .collect()
    }

    #[test]
    fn requests_keep_their_order_and_a_newer_one_replaces_the_same_slot() {
        let mut queue = CommandQueue::default();

        for effect in [
            line_diff(1, 1),
            start(1),
            git_status(2),
            line_diff(3, 2),
            line_diff(4, 1),
        ] {
            assert_eq!(queue.push(effect), None);
        }

        assert_eq!(
            drained(queue),
            ["start 1", "request 2", "request 3", "request 4"]
        );
    }

    #[test]
    fn stopping_a_server_that_has_not_started_cancels_it_and_reports_its_exit() {
        let mut queue = CommandQueue::default();
        queue.push(start(1));
        queue.push(start(2));
        queue.push(exit_notification(1));

        let exited = queue.push(stop(1));

        assert!(matches!(
            exited,
            Some(LspEvent::Exited {
                server: LspServerId(1),
                generation: ServerGeneration(1),
                code: None,
                ..
            })
        ));
        assert_eq!(drained(queue), ["start 2"]);
    }

    #[test]
    fn requests_for_unwanted_slots_are_dropped() {
        let mut queue = CommandQueue::default();
        queue.push(line_diff(1, 1));
        queue.push(line_diff(2, 2));
        queue.push(start(1));

        queue.retain_slots(|slot| *slot != TaskSlot::DocumentDiff(DocumentId(1)));

        assert_eq!(drained(queue), ["request 2", "start 1"]);
    }

    #[test]
    fn a_closed_queue_keeps_nothing() {
        let mut queue = CommandQueue::default();
        queue.push(git_status(1));

        queue.close();
        queue.push(git_status(2));

        assert!(drained(queue).is_empty());
    }
}
