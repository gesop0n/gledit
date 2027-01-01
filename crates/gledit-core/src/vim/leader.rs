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
            _ => return VimOutcome::Ignored,
        };
        VimOutcome::Command(command)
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
