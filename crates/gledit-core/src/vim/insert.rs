use super::{
    EditorCommand, InsertPosition, KeyCode, KeyEvent, LastEdit, RegisterName, RepeatableAction,
    VimMode, VimOutcome, VimState,
};

impl VimState {
    pub(super) fn handle_insert_key(&mut self, key: KeyEvent, has_composition: bool) -> VimOutcome {
        // 変換中はTabやCtrl併用キーもIMEの操作になるため、すべて渡す。
        if has_composition && !key.modifiers.meta {
            return VimOutcome::PassToIme;
        }

        match key.code {
            KeyCode::Escape => {
                self.leave_insert();
                VimOutcome::Command(EditorCommand::ExitInsert)
            }
            KeyCode::Backspace => VimOutcome::Command(EditorCommand::InsertBackspace),
            KeyCode::Enter => VimOutcome::Command(EditorCommand::InsertNewline),
            KeyCode::Tab => VimOutcome::Command(EditorCommand::InsertTab),
            KeyCode::Char(' ' | 'n') if key.modifiers.ctrl && !key.modifiers.meta => {
                VimOutcome::Command(EditorCommand::TriggerCompletion)
            }
            KeyCode::Char(_) if !key.modifiers.ctrl && !key.modifiers.meta => {
                VimOutcome::ExpectTextInput
            }
            _ => VimOutcome::Ignored,
        }
    }

    pub(super) fn enter_insert(&mut self, position: InsertPosition) -> VimOutcome {
        self.pending.clear();
        self.mode = VimMode::Insert;
        let action = RepeatableAction::Insert { position };
        self.active_recording = Some(LastEdit::new(action, RegisterName::Unnamed));
        VimOutcome::Command(EditorCommand::EnterInsert(position))
    }

    /// Insertモードを終了し、入力した内容をドットリピートの対象として確定する。
    /// Insertモードでなければ `false` を返す。
    pub(crate) fn leave_insert(&mut self) -> bool {
        if self.mode != VimMode::Insert {
            return false;
        }
        self.mode = VimMode::Normal;
        if let Some(recording) = self.active_recording.take() {
            self.last_edit = Some(recording);
        }
        true
    }
}
