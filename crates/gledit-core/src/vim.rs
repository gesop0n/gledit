//! Vimのモードと複数キー列を解釈する純Rustの状態機械（ADR-0006）。

mod command_line;
mod editor_command;
mod ex;
mod insert;
mod key;
mod leader;
mod normal;
mod pending;
mod repeat;
mod visual;

pub use command_line::CommandLineKind;
pub use editor_command::{
    Bracket, EditorCommand, InsertPosition, LineAlignment, Motion, Operator, OperatorTarget, Quote,
    RegisterName, TextObject, VimOutcome,
};
pub use ex::ExCommand;
pub use key::{KeyCode, KeyEvent, KeyModifiers};
pub use repeat::{InsertStep, LastEdit, RepeatableAction, VisualExtent};

use crate::selection::SelectionGranularity;
use pending::PendingInput;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum VimMode {
    #[default]
    Normal,
    Insert,
    Visual {
        granularity: SelectionGranularity,
    },
    Command,
}

impl VimMode {
    /// Returns whether text input (including OS IME) should be enabled in this mode.
    ///
    /// Per ADR-0006, Normal and Visual modes disable text input so physical keys always
    /// dispatch as Vim commands even when Japanese IME is active at the OS level.
    pub const fn accepts_text_input(self) -> bool {
        matches!(self, Self::Insert | Self::Command)
    }
}

/// Pure-Rust Vim modal state machine.
#[derive(Debug, Clone, Default)]
pub struct VimState {
    mode: VimMode,
    pending: PendingInput,
    command_buffer: String,
    command_kind: CommandLineKind,
    active_recording: Option<LastEdit>,
    last_edit: Option<LastEdit>,
    /// `last_edit` before its latest replacement, restored if that edit turns out to do nothing.
    previous_edit: Option<LastEdit>,
}

impl VimState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn mode(&self) -> VimMode {
        self.mode
    }

    pub fn accepts_text_input(&self) -> bool {
        self.mode.accepts_text_input()
    }

    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    /// 入力途中のキー列の表示（例: `2d`、`"+y`、`Space h`、`Ctrl+w`）。入力途中でなければ
    /// `None`。レジスタはcountより先に並べ、`"*` は同じレジスタを指す `"+` にする。
    pub fn pending_keys(&self) -> Option<String> {
        let keys = self.pending.keys();
        (!keys.is_empty()).then_some(keys)
    }

    pub fn command_buffer(&self) -> &str {
        &self.command_buffer
    }

    /// Commandモードで入力している内容の種類。
    pub fn command_line_kind(&self) -> CommandLineKind {
        self.command_kind
    }

    pub fn last_edit(&self) -> Option<&LastEdit> {
        self.last_edit.as_ref()
    }

    /// Clears incomplete multi-key sequences when the window loses focus (ADR-0006).
    pub fn on_focus_lost(&mut self) {
        self.pending.clear();
    }

    pub fn handle_key(&mut self, key: KeyEvent, has_composition: bool) -> VimOutcome {
        match self.mode {
            VimMode::Normal => self.handle_normal_key(key),
            VimMode::Insert => self.handle_insert_key(key, has_composition),
            VimMode::Visual { granularity } => self.handle_visual_key(key, granularity),
            VimMode::Command => self.handle_command_key(key, has_composition),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normal_mode_parses_counts_operators_motions_and_prefixes() {
        let mut vim = VimState::new();
        assert_eq!(vim.mode(), VimMode::Normal);
        assert!(!vim.accepts_text_input());

        // `2d3w` -> Delete WordForward count=6
        assert_eq!(
            vim.handle_key(KeyEvent::char('2'), false),
            VimOutcome::Pending
        );
        assert_eq!(
            vim.handle_key(KeyEvent::char('d'), false),
            VimOutcome::Pending
        );
        assert_eq!(
            vim.handle_key(KeyEvent::char('3'), false),
            VimOutcome::Pending
        );
        assert_eq!(
            vim.handle_key(KeyEvent::char('w'), false),
            VimOutcome::Command(EditorCommand::ApplyOperator {
                operator: Operator::Delete,
                target: OperatorTarget::Motion(Motion::WordForward),
                count: 6,
                register: RegisterName::Unnamed,
            })
        );
        assert!(!vim.has_pending());

        // `0` without active count -> LineStart; `10j` -> Down count=10
        assert_eq!(
            vim.handle_key(KeyEvent::char('0'), false),
            VimOutcome::Command(EditorCommand::Move {
                motion: Motion::LineStart,
                count: 1,
            })
        );
        assert_eq!(
            vim.handle_key(KeyEvent::char('1'), false),
            VimOutcome::Pending
        );
        assert_eq!(
            vim.handle_key(KeyEvent::char('0'), false),
            VimOutcome::Pending
        );
        assert_eq!(
            vim.handle_key(KeyEvent::char('j'), false),
            VimOutcome::Command(EditorCommand::Move {
                motion: Motion::Down,
                count: 10,
            })
        );

        // `gg`, `f(`, `2dd`, `Ctrl+r`
        assert_eq!(
            vim.handle_key(KeyEvent::char('g'), false),
            VimOutcome::Pending
        );
        assert_eq!(
            vim.handle_key(KeyEvent::char('g'), false),
            VimOutcome::Command(EditorCommand::Move {
                motion: Motion::DocumentStart,
                count: 1,
            })
        );
        assert_eq!(
            vim.handle_key(KeyEvent::char('f'), false),
            VimOutcome::Pending
        );
        assert_eq!(
            vim.handle_key(KeyEvent::char('('), false),
            VimOutcome::Command(EditorCommand::Move {
                motion: Motion::FindCharForward('('),
                count: 1,
            })
        );
        assert_eq!(
            vim.handle_key(KeyEvent::char('2'), false),
            VimOutcome::Pending
        );
        assert_eq!(
            vim.handle_key(KeyEvent::char('d'), false),
            VimOutcome::Pending
        );
        assert_eq!(
            vim.handle_key(KeyEvent::char('d'), false),
            VimOutcome::Command(EditorCommand::ApplyOperator {
                operator: Operator::Delete,
                target: OperatorTarget::CurrentLine,
                count: 2,
                register: RegisterName::Unnamed,
            })
        );
        assert_eq!(
            vim.handle_key(KeyEvent::ctrl_char('r'), false),
            VimOutcome::Command(EditorCommand::Redo { count: 1 })
        );
    }

    #[test]
    fn ciw_records_dot_repeat_and_insert_respects_ime_composition() {
        let mut vim = VimState::new();

        // `ciw` transitions to Insert mode.
        assert_eq!(
            vim.handle_key(KeyEvent::char('c'), false),
            VimOutcome::Pending
        );
        assert_eq!(
            vim.handle_key(KeyEvent::char('i'), false),
            VimOutcome::Pending
        );
        assert_eq!(
            vim.handle_key(KeyEvent::char('w'), false),
            VimOutcome::Command(EditorCommand::ApplyOperator {
                operator: Operator::Change,
                target: OperatorTarget::TextObject(TextObject::InnerWord),
                count: 1,
                register: RegisterName::Unnamed,
            })
        );
        assert_eq!(vim.mode(), VimMode::Insert);
        assert!(vim.accepts_text_input());

        // Printable characters in Insert mode defer to EntityInputHandler (no double input).
        assert_eq!(
            vim.handle_key(KeyEvent::char('a'), false),
            VimOutcome::ExpectTextInput
        );

        // Esc while IME composition is active passes to IME and keeps Insert mode.
        assert_eq!(
            vim.handle_key(KeyEvent::escape(), true),
            VimOutcome::PassToIme
        );
        assert_eq!(vim.mode(), VimMode::Insert);

        // Committed IME text is recorded for dot-repeat.
        vim.record_inserted_text("日本語");

        // Esc without composition exits Insert mode and finalizes LastEdit.
        assert_eq!(
            vim.handle_key(KeyEvent::escape(), false),
            VimOutcome::Command(EditorCommand::ExitInsert)
        );
        assert_eq!(vim.mode(), VimMode::Normal);
        assert!(!vim.accepts_text_input());

        // `.` emits RepeatLastEdit with the recorded Change(InnerWord) + "日本語".
        assert_eq!(
            vim.handle_key(KeyEvent::char('.'), false),
            VimOutcome::Command(EditorCommand::RepeatLastEdit(LastEdit {
                action: RepeatableAction::Operator {
                    operator: Operator::Change,
                    target: OperatorTarget::TextObject(TextObject::InnerWord),
                    count: 1,
                },
                register: RegisterName::Unnamed,
                insert_steps: vec![InsertStep::Text("日本語".to_string())],
            }))
        );
    }

    #[test]
    fn visual_and_command_modes_and_focus_lost_behave_as_specified() {
        let mut vim = VimState::new();

        // Visual char -> Visual line -> delete -> Normal
        assert_eq!(
            vim.handle_key(KeyEvent::char('v'), false),
            VimOutcome::Command(EditorCommand::EnterVisual(SelectionGranularity::Char))
        );
        assert!(!vim.accepts_text_input());
        assert_eq!(
            vim.handle_key(KeyEvent::char('V'), false),
            VimOutcome::Command(EditorCommand::EnterVisual(SelectionGranularity::Line))
        );
        assert_eq!(
            vim.handle_key(KeyEvent::char('d'), false),
            VimOutcome::Command(EditorCommand::ApplyVisualOperator {
                operator: Operator::Delete,
                register: RegisterName::Unnamed,
            })
        );
        assert_eq!(vim.mode(), VimMode::Normal);

        // Command mode `:wq<Enter>`
        assert_eq!(
            vim.handle_key(KeyEvent::char(':'), false),
            VimOutcome::Command(EditorCommand::EnterCommand)
        );
        assert!(vim.accepts_text_input());
        assert_eq!(
            vim.handle_key(KeyEvent::char('w'), false),
            VimOutcome::ExpectTextInput
        );
        vim.push_command_text("wq");
        assert_eq!(vim.command_buffer(), "wq");
        assert_eq!(
            vim.handle_key(KeyEvent::enter(), false),
            VimOutcome::Command(EditorCommand::ExecuteExCommand(ExCommand::WriteAndQuit {
                force: false,
                path: None,
                skip_format: false,
            }))
        );
        assert_eq!(vim.mode(), VimMode::Normal);
        assert_eq!(vim.command_buffer(), "");

        // Backspace on empty Command mode exits back to Normal.
        vim.handle_key(KeyEvent::char(':'), false);
        assert_eq!(
            vim.handle_key(KeyEvent::backspace(), false),
            VimOutcome::Command(EditorCommand::ExitCommand)
        );
        assert_eq!(vim.mode(), VimMode::Normal);

        // Focus lost clears pending Normal-mode operator/count.
        assert_eq!(
            vim.handle_key(KeyEvent::char('2'), false),
            VimOutcome::Pending
        );
        assert_eq!(
            vim.handle_key(KeyEvent::char('d'), false),
            VimOutcome::Pending
        );
        assert!(vim.has_pending());
        vim.on_focus_lost();
        assert!(!vim.has_pending());
    }
}
