use super::pending::PendingPrefix;
use super::{
    CommandLineKind, EditorCommand, KeyCode, KeyEvent, Operator, VimMode, VimOutcome, VimState,
};
use crate::selection::SelectionGranularity;
use crate::substitute::VISUAL_RANGE;

impl VimState {
    pub(super) fn handle_visual_key(
        &mut self,
        key: KeyEvent,
        granularity: SelectionGranularity,
    ) -> VimOutcome {
        if key.code == KeyCode::Escape {
            self.pending.clear();
            self.mode = VimMode::Normal;
            return VimOutcome::Command(EditorCommand::ExitVisual);
        }

        match self.pending.prefix {
            Some(PendingPrefix::Leader) => return self.handle_visual_leader_key(key),
            Some(PendingPrefix::LeaderCode) => return self.handle_leader_code_key(key),
            _ => {}
        }

        if let Some(outcome) = self.consume_prefix_or_count(key, true) {
            return outcome;
        }
        if let Some(outcome) = self.consume_half_page_key(key) {
            return outcome;
        }

        let KeyCode::Char(ch) = key.code else {
            self.pending.clear();
            return VimOutcome::Ignored;
        };
        if key.modifiers.ctrl || key.modifiers.meta {
            self.pending.clear();
            return VimOutcome::Ignored;
        }

        match ch {
            'v' if granularity == SelectionGranularity::Char => {
                self.pending.clear();
                self.mode = VimMode::Normal;
                VimOutcome::Command(EditorCommand::ExitVisual)
            }
            'V' if granularity == SelectionGranularity::Line => {
                self.pending.clear();
                self.mode = VimMode::Normal;
                VimOutcome::Command(EditorCommand::ExitVisual)
            }
            'v' => {
                self.pending.clear();
                self.mode = VimMode::Visual {
                    granularity: SelectionGranularity::Char,
                };
                VimOutcome::Command(EditorCommand::EnterVisual(SelectionGranularity::Char))
            }
            'V' => {
                self.pending.clear();
                self.mode = VimMode::Visual {
                    granularity: SelectionGranularity::Line,
                };
                VimOutcome::Command(EditorCommand::EnterVisual(SelectionGranularity::Line))
            }
            ':' => {
                self.enter_command_line(CommandLineKind::Ex);
                self.command_buffer.push_str(VISUAL_RANGE);
                VimOutcome::Command(EditorCommand::EnterCommand)
            }
            'd' | 'x' => self.finish_visual_operator(Operator::Delete),
            'c' => self.finish_visual_operator(Operator::Change),
            'y' => self.finish_visual_operator(Operator::Yank),
            '~' => self.finish_visual_operator(Operator::SwapCase),
            '>' | '<' => {
                let levels = self.pending.effective_count();
                self.finish_visual_operator(if ch == '>' {
                    Operator::Indent { levels }
                } else {
                    Operator::Dedent { levels }
                })
            }
            ' ' if self.pending.is_empty() => {
                self.pending.prefix = Some(PendingPrefix::Leader);
                VimOutcome::Pending
            }
            'i' => {
                self.pending.prefix = Some(PendingPrefix::InnerObject);
                VimOutcome::Pending
            }
            'a' => {
                self.pending.prefix = Some(PendingPrefix::AroundObject);
                VimOutcome::Pending
            }
            'p' | 'P' => {
                let count = self.pending.effective_count();
                let register = self.pending.register;
                self.pending.clear();
                self.mode = VimMode::Normal;
                VimOutcome::Command(EditorCommand::VisualPaste {
                    register,
                    keep_register: ch == 'P',
                    count,
                })
            }
            _ => {
                if let Some(motion) = self.pending.motion_for_key(ch) {
                    let count = self.pending.effective_count();
                    self.pending.clear();
                    VimOutcome::Command(EditorCommand::Move { motion, count })
                } else {
                    self.pending.clear();
                    VimOutcome::Ignored
                }
            }
        }
    }

    pub(super) fn finish_visual_operator(&mut self, operator: Operator) -> VimOutcome {
        let register = self.pending.register;
        self.pending.clear();
        self.mode = if operator == Operator::Change {
            VimMode::Insert
        } else {
            VimMode::Normal
        };
        VimOutcome::Command(EditorCommand::ApplyVisualOperator { operator, register })
    }

    /// テキストオブジェクトを選択した後のVisualモードの単位を変更する。
    pub(crate) fn set_visual_granularity(&mut self, granularity: SelectionGranularity) {
        if matches!(self.mode, VimMode::Visual { .. }) {
            self.mode = VimMode::Visual { granularity };
        }
    }

    /// Visualモードを終了する。Visualモードでなければ `false` を返す。
    pub(crate) fn leave_visual(&mut self) -> bool {
        if !matches!(self.mode, VimMode::Visual { .. }) {
            return false;
        }
        self.mode = VimMode::Normal;
        true
    }
}
