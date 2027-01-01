//! 起動後に作業ディレクトリを切り替える操作（ADR-0029）。

use std::path::PathBuf;

use super::{Overlay, Workspace};
use crate::display::fit_path;
use crate::effect::WorkspaceEffect;
use crate::vim::{CommandLineKind, VimMode};

/// 切り替え先の表示に使う表示列数の上限。超える分はパスの前を省略して、フォルダ名がステータス
/// バーに残るようにする。
const DIRECTORY_COLUMNS: usize = 60;

impl Workspace {
    /// 作業ディレクトリを `directory`（絶対パス）へ切り替えて、必要になった外部処理を返す。呼び出し
    /// 側は、[`Self::take_effects`] の結果と同じように実行する。
    ///
    /// タブ、ペイン、未保存の編集、実行中の保存とファイル操作は変えない。入力途中のExコマンドと、
    /// タブの一覧を除くオーバーレイは、前のディレクトリを対象にしているため閉じる。置換の照合と
    /// 確認は、部分的に適用せず中止する。複数ファイルの編集は、置き換えを始める前なら破棄する。
    /// ファイルツリーと
    /// Gitの状態は新しいディレクトリで作り直す。Insertモードと文書内検索の入力は続ける。
    #[must_use]
    pub fn switch_working_directory(&mut self, directory: PathBuf) -> Vec<WorkspaceEffect> {
        self.cancel_waiting_quit();
        // 相対パスを含むExコマンドを残すと、確定したときに切り替え先のファイルを対象にする。
        // 置換後の文字列の入力も、前のディレクトリの検索語を引き継いでいる。
        if self.vim.mode() == VimMode::Command
            && matches!(
                self.vim.command_line_kind(),
                CommandLineKind::Ex | CommandLineKind::ProjectReplacement
            )
        {
            self.cancel_command_line();
        }
        if !self.showing_save_error {
            self.clear_status();
            let path = fit_path(&directory.display().to_string(), DIRECTORY_COLUMNS);
            self.status_message = Some(format!("[Directory] {path}"));
        }
        // 前のディレクトリで始めた定義ジャンプや置換で、後から表示や本文が変わらないようにする。
        self.cancel_lsp_request();
        self.cancel_substitute();
        self.discard_unapplied_multi_file_edit();
        // カーソルは動かないため、表示の比較では閉じない。
        self.dismiss_popup();
        // 前のディレクトリを基準にした候補は、開いたままにしない。閉じると走査も打ち切られる。
        // タブの一覧は、後で新しいルートからの表示に作り直す。
        if matches!(self.overlay(), Some(overlay) if overlay != Overlay::BufferPicker) {
            self.close_picker();
        }
        self.working_directory = Some(directory);
        self.switch_file_tree_root();
        self.reset_git_state();
        // タブの一覧は、新しいルートからの相対パスで表示し直す。
        self.refresh_buffer_picker();
        self.take_effects()
    }

    /// 選択ダイアログで選んだ対象を開けない理由を表示する。保存の失敗の表示中は上書きしない。
    pub fn report_open_failure(&mut self, message: String) {
        if !self.showing_save_error {
            self.clear_status();
            self.status_message = Some(message);
        }
    }
}
