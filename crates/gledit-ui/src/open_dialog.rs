//! メニューバーとキーから開く、ファイルとフォルダの選択ダイアログ（ADR-0029）。

use std::path::PathBuf;

use gpui::{Context, PathPromptOptions, Window};

use crate::open_request::{OpenRequest, resolve_folder};
use crate::{GleditAppView, OpenFileDialog, OpenFolderDialog};

#[derive(Debug, Clone, Copy)]
enum OpenDialog {
    Files,
    Folder,
}

/// ダイアログで選んだ対象を、ファイルシステムで確認した結果。
pub(crate) enum Chosen {
    Files(OpenRequest),
    Folder(PathBuf),
    Failed(String),
}

impl OpenDialog {
    fn options(self) -> PathPromptOptions {
        let files = matches!(self, Self::Files);
        PathPromptOptions {
            files,
            directories: !files,
            multiple: files,
            prompt: None,
        }
    }

    /// 選んだ対象を確認する。ファイルシステムを参照するため、UIスレッドの外で呼ぶ。
    fn inspect(self, paths: Vec<PathBuf>) -> Option<Chosen> {
        match self {
            Self::Files => Some(match OpenRequest::from_chosen_files(paths) {
                Ok(request) => Chosen::Files(request),
                Err(message) => Chosen::Failed(message),
            }),
            Self::Folder => paths.first().map(|path| match resolve_folder(path) {
                Ok(folder) => Chosen::Folder(folder),
                Err(message) => Chosen::Failed(message),
            }),
        }
    }
}

impl GleditAppView {
    pub(crate) fn on_open_file_dialog(
        &mut self,
        _: &OpenFileDialog,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_open_dialog(OpenDialog::Files, window, cx);
    }

    pub(crate) fn on_open_folder_dialog(
        &mut self,
        _: &OpenFolderDialog,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_open_dialog(OpenDialog::Folder, window, cx);
    }

    /// ダイアログを表示して、選んだ対象を開く。前のダイアログの結果を反映し終えるまでと、終了の
    /// 処理中は何もしない。
    fn show_open_dialog(&mut self, dialog: OpenDialog, window: &Window, cx: &mut Context<Self>) {
        if self.closing || self.open_dialog.is_some() {
            return;
        }
        let response = cx.prompt_for_paths(dialog.options());
        self.open_dialog = Some(cx.spawn_in(window, async move |this, cx| {
            let chosen = match response.await {
                Ok(Ok(Some(paths))) if !paths.is_empty() => {
                    // 応答の遅いマウント先の確認で、UIスレッドを止めない。
                    cx.background_executor()
                        .spawn(async move { dialog.inspect(paths) })
                        .await
                }
                Ok(Err(err)) => Some(Chosen::Failed(format!(
                    "Failed to show the open dialog: {err:#}"
                ))),
                // キャンセルと空の選択では、何も変えない。
                _ => None,
            };
            // ウィンドウを閉じた後は開く先がないため、エラーは無視する。
            let _ = this.update_in(cx, |this, window, cx| {
                this.open_dialog = None;
                if let Some(chosen) = chosen {
                    this.open_chosen(chosen, window, cx);
                }
            });
        }));
    }

    pub(crate) fn open_chosen(
        &mut self,
        chosen: Chosen,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // 言語サーバーの停止を待つ間は、内容を変えない。
        if self.closing {
            return;
        }
        match chosen {
            Chosen::Files(request) => self.open_requested(request, window, cx),
            Chosen::Folder(folder) => {
                let effects = self.workspace.switch_working_directory(folder);
                self.run_effects(effects, window, cx);
                self.after_text_input(window, cx);
            }
            Chosen::Failed(message) => {
                self.workspace.report_open_failure(message);
                cx.notify();
            }
        }
    }
}
