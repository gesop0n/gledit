use super::pending::PendingPrefix;
use super::{EditorCommand, KeyCode, KeyEvent, VimOutcome, VimState};

impl VimState {
    pub(super) fn handle_leader_key(&mut self, key: KeyEvent) -> VimOutcome {
        self.pending.clear();
        if key.modifiers.ctrl || key.modifiers.meta {
            return VimOutcome::Ignored;
        }
        let command = match key.code {
            KeyCode::Char('f') => EditorCommand::OpenFilePicker,
            KeyCode::Char('b') => EditorCommand::OpenBufferPicker,
            KeyCode::Char('g') => EditorCommand::OpenGitView,
            KeyCode::Char('e') => EditorCommand::OpenFileTree,
            KeyCode::Char('/') => EditorCommand::OpenGrepPicker,
            KeyCode::Char('d') => EditorCommand::OpenDiagnosticsPicker,
            KeyCode::Char('s') => EditorCommand::OpenSymbolPicker,
            KeyCode::Char('S') => EditorCommand::OpenWorkspaceSymbolPicker,
            KeyCode::Char(' ') => EditorCommand::AlternateTab,
            KeyCode::Char('h') => {
                self.pending.prefix = Some(PendingPrefix::LeaderHunk);
                return VimOutcome::Pending;
            }
            KeyCode::Char('r') => {
                self.pending.prefix = Some(PendingPrefix::LeaderRename);
                return VimOutcome::Pending;
            }
            KeyCode::Char('c') => {
                self.pending.prefix = Some(PendingPrefix::LeaderCode);
                return VimOutcome::Pending;
            }
            _ => return VimOutcome::Ignored,
        };
        VimOutcome::Command(command)
    }

    /// Visualモードの `<Space>`。選択範囲を対象にする操作だけを受け付ける。
    pub(super) fn handle_visual_leader_key(&mut self, key: KeyEvent) -> VimOutcome {
        self.pending.clear();
        if key.modifiers.ctrl || key.modifiers.meta || key.code != KeyCode::Char('c') {
            return VimOutcome::Ignored;
        }
        self.pending.prefix = Some(PendingPrefix::LeaderCode);
        VimOutcome::Pending
    }

    pub(super) fn handle_leader_rename_key(&mut self, key: KeyEvent) -> VimOutcome {
        self.pending.clear();
        if key.modifiers.ctrl || key.modifiers.meta {
            return VimOutcome::Ignored;
        }
        match key.code {
            KeyCode::Char('n') => VimOutcome::Command(EditorCommand::RenameSymbol),
            _ => VimOutcome::Ignored,
        }
    }

    pub(super) fn handle_leader_code_key(&mut self, key: KeyEvent) -> VimOutcome {
        self.pending.clear();
        if key.modifiers.ctrl || key.modifiers.meta {
            return VimOutcome::Ignored;
        }
        match key.code {
            KeyCode::Char('a') => VimOutcome::Command(EditorCommand::CodeAction),
            _ => VimOutcome::Ignored,
        }
    }

    pub(super) fn handle_leader_hunk_key(&mut self, key: KeyEvent) -> VimOutcome {
        self.pending.clear();
        if key.modifiers.ctrl || key.modifiers.meta {
            return VimOutcome::Ignored;
        }
        match key.code {
            KeyCode::Char('p') => VimOutcome::Command(EditorCommand::PreviewHunk),
            KeyCode::Char('r') => VimOutcome::Command(EditorCommand::RevertHunk),
            _ => VimOutcome::Ignored,
        }
    }
}
