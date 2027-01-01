//! 履歴の保存の実行と、終了の前の待機（ADR-0050）。
//!
//! 通常の終了と終了のフックが同じ保存を待てるように、実行中のタスクをビューが持つ。

use std::future::poll_fn;
use std::pin::Pin;
use std::task::Poll;
use std::time::Instant;

use gledit_core::{RequestId, WorkspaceEffect, WorkspaceEvent};
use gpui::{Context, Task, Window};

use crate::{GleditAppView, HISTORY_SAVE_TIMEOUT};

#[derive(Default)]
pub(crate) struct HistorySaving {
    /// 実行中の保存。
    task: Option<(RequestId, Task<Option<WorkspaceEvent>>)>,
    /// 終了の前に保存を待つ期限。
    deadline: Option<Instant>,
    /// 終了の前の保存を終えたか、待つのをやめた。終了のフックでは、もう保存も待機もしない。
    pub(crate) settled: bool,
}

impl GleditAppView {
    /// 保存を実行し、終われば結果を反映する。
    pub(crate) fn spawn_history_save(
        &mut self,
        effect: WorkspaceEffect,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let Some(request) = self.start_history_save(effect, cx) else {
            return;
        };
        cx.spawn_in(window, async move |this, cx| {
            let event = poll_fn(|context| {
                this.update(cx, |this, _| this.poll_history_save(request, context))
                    .unwrap_or(Poll::Ready(None))
            })
            .await;
            let Some(event) = event else {
                return;
            };
            // ウィンドウを閉じた後は反映先がないため、エラーは無視する。
            let _ = this.update_in(cx, |this, window, cx| this.apply_event(event, window, cx));
        })
        .detach();
    }

    fn start_history_save(
        &mut self,
        effect: WorkspaceEffect,
        cx: &mut Context<Self>,
    ) -> Option<RequestId> {
        let request = effect.request()?;
        let task = cx.background_executor().spawn(async move { effect.run() });
        self.history_saving.task = Some((request, task));
        Some(request)
    }

    /// `request` の保存が終わっていれば、結果を引き取る。終了のフックが引き取った場合は `None`。
    fn poll_history_save(
        &mut self,
        request: RequestId,
        context: &mut std::task::Context<'_>,
    ) -> Poll<Option<WorkspaceEvent>> {
        let Some((current, task)) = &mut self.history_saving.task else {
            return Poll::Ready(None);
        };
        if *current != request {
            return Poll::Ready(None);
        }
        let polled = Pin::new(task).poll(context);
        if polled.is_ready() {
            self.history_saving.task = None;
        }
        polled
    }

    /// 終了の前に保存を待つ期限。最初に呼んだ時点から数え、後の呼び出しでは延ばさない。
    pub(crate) fn history_deadline(&mut self) -> Instant {
        *self
            .history_saving
            .deadline
            .get_or_insert_with(|| Instant::now() + HISTORY_SAVE_TIMEOUT)
    }

    /// 実行中の保存と残りの変更の保存を、期限まで順に待つ。終了のフックと、ビューを破棄する前に
    /// 呼ぶ。GPUIは終了のフックのfutureを200msしか待たないため、UIスレッドを止めて待つ。
    pub(crate) fn finish_history_save(&mut self, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.history_saving.settled, true) {
            return;
        }
        let deadline = self.history_deadline();
        self.workspace.save_history();
        loop {
            for effect in self.workspace.take_effects() {
                if matches!(effect, WorkspaceEffect::SaveHistory { .. }) {
                    self.start_history_save(effect, cx);
                }
            }
            let Some((_, mut task)) = self.history_saving.task.take() else {
                return;
            };
            let remaining = deadline.saturating_duration_since(Instant::now());
            let finished = cx
                .foreground_executor()
                .block_with_timeout(remaining, &mut task)
                .ok();
            match finished {
                Some(Some(event)) => {
                    report_history_failure(&event);
                    self.workspace.handle_event(event);
                }
                Some(None) => return,
                None => {
                    report_history_timeout();
                    task.detach();
                    return;
                }
            }
        }
    }
}

/// 終了の前の保存の失敗は画面で確認できないため、標準エラーへ出力する。
pub(crate) fn report_history_failure(event: &WorkspaceEvent) {
    if let WorkspaceEvent::HistorySaved {
        result: Err(err), ..
    } = event
    {
        eprintln!("gle: failed to save history: {err}");
    }
}

pub(crate) fn report_history_timeout() {
    eprintln!("gle: timed out saving history");
}
