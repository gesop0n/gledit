//! フォーカスのモデル（ADR-0010）。

use super::Workspace;
use crate::vim::VimMode;

/// 常に表示している領域のうち、キー入力を受け取る対象。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PaneFocus {
    #[default]
    Editor,
    /// Gitの変更一覧（ADR-0016）。
    GitChanges,
    /// 読み取り専用の差分ビュー（ADR-0016）。
    DiffView,
    /// 左サイドバーのファイルツリー（ADR-0026）。
    FileTree,
}

/// ペインの上に一時的に重ねる画面。同時に開けるのは1つ。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Overlay {
    /// プロジェクト内のファイル名検索。
    FilePicker,
    /// 開いているタブの一覧。
    BufferPicker,
    /// プロジェクト内の全文検索（ADR-0019）。
    GrepPicker,
    /// 定義、参照、型定義、実装の候補の一覧（ADR-0024、ADR-0030）。
    LocationPicker(LocationPickerKind),
    /// 開いている全文書の診断の一覧（ADR-0034）。
    DiagnosticsPicker,
    /// アクティブな文書のシンボルの一覧（ADR-0045）。
    DocumentSymbolPicker,
    /// ワークスペース全体のシンボルの検索（ADR-0053）。
    WorkspaceSymbolPicker,
    /// プロジェクト横断置換の適用前の確認（ADR-0058）。
    ReplacePreview,
    /// カーソル位置か選択範囲のコードアクションの一覧（ADR-0056）。
    CodeActionPicker,
    /// 複数ファイルの編集を適用する前の確認（ADR-0056）。
    EditPreview,
}

/// 位置の候補の一覧が並べる候補の種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocationPickerKind {
    Definitions,
    References,
    TypeDefinitions,
    Implementations,
}

/// 実際にキー入力とIMEを受け取る対象。`Overlay`、置換の確認、コマンドライン、ペインの順に
/// 優先する。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    Overlay(Overlay),
    /// `:s` の `c` フラグの確認（ADR-0038）。
    ConfirmSubstitute,
    CommandLine,
    Pane(PaneFocus),
}

impl Workspace {
    pub fn active_focus(&self) -> Focus {
        if let Some(overlay) = self.overlay() {
            Focus::Overlay(overlay)
        } else if self.is_confirming_substitute() {
            Focus::ConfirmSubstitute
        } else if self.vim.mode() == VimMode::Command {
            Focus::CommandLine
        } else {
            Focus::Pane(self.pane_focus)
        }
    }

    /// OSのテキスト入力（IME）を受け付けるか。ピッカーが確定を待つ間は、確定する候補を
    /// 変えないように受け付けない。プロジェクト横断置換の走査中と確認中も受け付けない。
    pub fn accepts_text_input(&self) -> bool {
        if self.is_project_replace_active() {
            return false;
        }
        match self.active_focus() {
            Focus::Overlay(Overlay::EditPreview) => false,
            Focus::Overlay(_) => !self.is_picker_accepting(),
            Focus::ConfirmSubstitute => false,
            Focus::CommandLine => true,
            Focus::Pane(PaneFocus::Editor) => self.vim.accepts_text_input(),
            Focus::Pane(PaneFocus::GitChanges | PaneFocus::DiffView | PaneFocus::FileTree) => false,
        }
    }
}
