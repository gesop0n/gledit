use crate::selection::SelectionGranularity;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct KeyModifiers {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub meta: bool,
}

impl KeyModifiers {
    pub const NONE: Self = Self {
        ctrl: false,
        alt: false,
        shift: false,
        meta: false,
    };

    pub const CTRL: Self = Self {
        ctrl: true,
        alt: false,
        shift: false,
        meta: false,
    };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KeyCode {
    Char(char),
    Escape,
    Enter,
    Backspace,
    Tab,
    Left,
    Right,
    Up,
    Down,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct KeyEvent {
    pub code: KeyCode,
    pub modifiers: KeyModifiers,
}

impl KeyEvent {
    pub const fn new(code: KeyCode, modifiers: KeyModifiers) -> Self {
        Self { code, modifiers }
    }

    pub const fn char(ch: char) -> Self {
        Self::new(KeyCode::Char(ch), KeyModifiers::NONE)
    }

    pub const fn ctrl_char(ch: char) -> Self {
        Self::new(KeyCode::Char(ch), KeyModifiers::CTRL)
    }

    pub const fn escape() -> Self {
        Self::new(KeyCode::Escape, KeyModifiers::NONE)
    }

    pub const fn enter() -> Self {
        Self::new(KeyCode::Enter, KeyModifiers::NONE)
    }

    pub const fn backspace() -> Self {
        Self::new(KeyCode::Backspace, KeyModifiers::NONE)
    }

    pub const fn tab() -> Self {
        Self::new(KeyCode::Tab, KeyModifiers::NONE)
    }
}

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InsertPosition {
    BeforeCursor,
    AfterCursor,
    LineStart,
    LineEnd,
    NewLineBelow,
    NewLineAbove,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Operator {
    Delete,
    Change,
    Yank,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Motion {
    Left,
    Down,
    Up,
    Right,
    WordForward,
    WordBackward,
    WordEnd,
    LineStart,
    FirstNonBlank,
    LineEnd,
    DocumentStart,
    DocumentEnd,
    FindCharForward(char),
    FindCharBackward(char),
    TillCharForward(char),
    TillCharBackward(char),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TextObject {
    InnerWord,
    AroundWord,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OperatorTarget {
    Motion(Motion),
    TextObject(TextObject),
    CurrentLine,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExCommand {
    Write,
    Quit { force: bool },
    WriteAndQuit,
    Unknown(String),
}

/// Abstract repeatable edit recorded on [`VimState`] for dot-repeat (`.`).
///
/// Kept separate from [`crate::EditHistory`] so [`crate::Document`] stays Vim-agnostic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LastEdit {
    pub action: RepeatableAction,
    pub inserted_text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepeatableAction {
    Operator {
        operator: Operator,
        target: OperatorTarget,
        count: usize,
    },
    DeleteChar {
        count: usize,
    },
    Insert {
        position: InsertPosition,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditorCommand {
    Move {
        motion: Motion,
        count: usize,
    },
    ApplyOperator {
        operator: Operator,
        target: OperatorTarget,
        count: usize,
    },
    ApplyVisualOperator {
        operator: Operator,
    },
    DeleteChar {
        count: usize,
    },
    Paste {
        before: bool,
        count: usize,
    },
    Undo {
        count: usize,
    },
    Redo {
        count: usize,
    },
    RepeatLastEdit(LastEdit),
    EnterInsert(InsertPosition),
    ExitInsert,
    EnterVisual(SelectionGranularity),
    ExitVisual,
    EnterCommand,
    ExitCommand,
    ExecuteExCommand(ExCommand),
    InsertBackspace,
    InsertNewline,
    InsertTab,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VimOutcome {
    /// Multi-key sequence is still incomplete (e.g., `2`, `d`, `ci`, `g`, `f`).
    Pending,
    /// Sequence resolved into an abstract editor command.
    Command(EditorCommand),
    /// Key was ignored or canceled an incomplete sequence.
    Ignored,
    /// Key should be handled by the active OS IME composition rather than Vim.
    PassToIme,
    /// Printable text key in Insert/Command mode; actual text arrives via `EntityInputHandler`.
    ExpectTextInput,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PendingPrefix {
    G,
    FindForward,
    FindBackward,
    TillForward,
    TillBackward,
    InnerObject,
    AroundObject,
}

#[derive(Debug, Clone, Default)]
struct PendingInput {
    count: Option<usize>,
    operator: Option<Operator>,
    operator_count: Option<usize>,
    prefix: Option<PendingPrefix>,
}

impl PendingInput {
    fn clear(&mut self) {
        self.count = None;
        self.operator = None;
        self.operator_count = None;
        self.prefix = None;
    }

    fn is_empty(&self) -> bool {
        self.count.is_none()
            && self.operator.is_none()
            && self.operator_count.is_none()
            && self.prefix.is_none()
    }

    fn push_digit(&mut self, digit: u32) {
        let digit = digit as usize;
        let slot = if self.operator.is_some() {
            &mut self.operator_count
        } else {
            &mut self.count
        };
        let next = slot
            .unwrap_or(0)
            .saturating_mul(10)
            .saturating_add(digit)
            .min(100_000);
        *slot = Some(next);
    }

    fn has_active_count(&self) -> bool {
        if self.operator.is_some() {
            self.operator_count.is_some()
        } else {
            self.count.is_some()
        }
    }

    fn effective_count(&self) -> usize {
        self.count
            .unwrap_or(1)
            .saturating_mul(self.operator_count.unwrap_or(1))
            .max(1)
    }
}

/// Pure-Rust Vim modal state machine.
#[derive(Debug, Clone, Default)]
pub struct VimState {
    mode: VimMode,
    pending: PendingInput,
    command_buffer: String,
    active_recording: Option<LastEdit>,
    last_edit: Option<LastEdit>,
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

    pub fn command_buffer(&self) -> &str {
        &self.command_buffer
    }

    pub fn last_edit(&self) -> Option<&LastEdit> {
        self.last_edit.as_ref()
    }

    /// Clears incomplete multi-key sequences when the window loses focus (ADR-0006).
    pub fn on_focus_lost(&mut self) {
        self.pending.clear();
    }

    /// Records committed text entered during Insert mode so dot-repeat (`.`) can replay it.
    pub fn record_inserted_text(&mut self, text: &str) {
        if self.mode == VimMode::Insert
            && let Some(recording) = &mut self.active_recording
        {
            recording.inserted_text.push_str(text);
        }
    }

    /// Appends committed text (from `EntityInputHandler`) to the command-line buffer.
    pub fn push_command_text(&mut self, text: &str) {
        if self.mode == VimMode::Command {
            self.command_buffer.push_str(text);
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent, has_composition: bool) -> VimOutcome {
        match self.mode {
            VimMode::Normal => self.handle_normal_key(key),
            VimMode::Insert => self.handle_insert_key(key, has_composition),
            VimMode::Visual { granularity } => self.handle_visual_key(key, granularity),
            VimMode::Command => self.handle_command_key(key, has_composition),
        }
    }

    fn handle_insert_key(&mut self, key: KeyEvent, has_composition: bool) -> VimOutcome {
        if has_composition
            && matches!(
                key.code,
                KeyCode::Escape
                    | KeyCode::Enter
                    | KeyCode::Backspace
                    | KeyCode::Left
                    | KeyCode::Right
                    | KeyCode::Up
                    | KeyCode::Down
            )
        {
            return VimOutcome::PassToIme;
        }

        match key.code {
            KeyCode::Escape => {
                self.mode = VimMode::Normal;
                if let Some(recording) = self.active_recording.take() {
                    self.last_edit = Some(recording);
                }
                VimOutcome::Command(EditorCommand::ExitInsert)
            }
            KeyCode::Backspace => VimOutcome::Command(EditorCommand::InsertBackspace),
            KeyCode::Enter => {
                self.record_inserted_text("\n");
                VimOutcome::Command(EditorCommand::InsertNewline)
            }
            KeyCode::Tab => {
                self.record_inserted_text("\t");
                VimOutcome::Command(EditorCommand::InsertTab)
            }
            KeyCode::Char(_) if !key.modifiers.ctrl && !key.modifiers.meta => {
                VimOutcome::ExpectTextInput
            }
            _ => VimOutcome::Ignored,
        }
    }

    fn handle_command_key(&mut self, key: KeyEvent, has_composition: bool) -> VimOutcome {
        if has_composition
            && matches!(
                key.code,
                KeyCode::Escape
                    | KeyCode::Enter
                    | KeyCode::Backspace
                    | KeyCode::Left
                    | KeyCode::Right
                    | KeyCode::Up
                    | KeyCode::Down
            )
        {
            return VimOutcome::PassToIme;
        }

        match key.code {
            KeyCode::Escape => {
                self.command_buffer.clear();
                self.mode = VimMode::Normal;
                VimOutcome::Command(EditorCommand::ExitCommand)
            }
            KeyCode::Backspace => {
                if self.command_buffer.pop().is_none() {
                    self.mode = VimMode::Normal;
                    VimOutcome::Command(EditorCommand::ExitCommand)
                } else {
                    VimOutcome::Pending
                }
            }
            KeyCode::Enter => {
                let raw = std::mem::take(&mut self.command_buffer);
                self.mode = VimMode::Normal;
                VimOutcome::Command(EditorCommand::ExecuteExCommand(parse_ex_command(&raw)))
            }
            KeyCode::Char(_) if !key.modifiers.ctrl && !key.modifiers.meta => {
                VimOutcome::ExpectTextInput
            }
            _ => VimOutcome::Ignored,
        }
    }

    fn handle_visual_key(
        &mut self,
        key: KeyEvent,
        granularity: SelectionGranularity,
    ) -> VimOutcome {
        if key.code == KeyCode::Escape {
            self.pending.clear();
            self.mode = VimMode::Normal;
            return VimOutcome::Command(EditorCommand::ExitVisual);
        }

        if let Some(outcome) = self.consume_prefix_or_count(key, true) {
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
            'd' | 'x' => {
                self.pending.clear();
                self.mode = VimMode::Normal;
                VimOutcome::Command(EditorCommand::ApplyVisualOperator {
                    operator: Operator::Delete,
                })
            }
            'c' => {
                self.pending.clear();
                self.mode = VimMode::Insert;
                VimOutcome::Command(EditorCommand::ApplyVisualOperator {
                    operator: Operator::Change,
                })
            }
            'y' => {
                self.pending.clear();
                self.mode = VimMode::Normal;
                VimOutcome::Command(EditorCommand::ApplyVisualOperator {
                    operator: Operator::Yank,
                })
            }
            _ => {
                if let Some(motion) = single_key_motion(ch) {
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

    fn handle_normal_key(&mut self, key: KeyEvent) -> VimOutcome {
        if key.code == KeyCode::Escape {
            self.pending.clear();
            return VimOutcome::Ignored;
        }

        if key.modifiers.ctrl && key.code == KeyCode::Char('r') {
            let count = self.pending.effective_count();
            self.pending.clear();
            return VimOutcome::Command(EditorCommand::Redo { count });
        }

        if let Some(outcome) = self.consume_prefix_or_count(key, false) {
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

        // Operator-pending text object prefixes (`iw`, `aw`) and doubled operators (`dd`, `cc`, `yy`).
        if let Some(op) = self.pending.operator {
            match ch {
                'i' => {
                    self.pending.prefix = Some(PendingPrefix::InnerObject);
                    return VimOutcome::Pending;
                }
                'a' => {
                    self.pending.prefix = Some(PendingPrefix::AroundObject);
                    return VimOutcome::Pending;
                }
                'd' if op == Operator::Delete => {
                    return self.finish_operator(op, OperatorTarget::CurrentLine);
                }
                'c' if op == Operator::Change => {
                    return self.finish_operator(op, OperatorTarget::CurrentLine);
                }
                'y' if op == Operator::Yank => {
                    return self.finish_operator(op, OperatorTarget::CurrentLine);
                }
                _ => {
                    if let Some(motion) = single_key_motion(ch) {
                        return self.finish_operator(op, OperatorTarget::Motion(motion));
                    }
                    self.pending.clear();
                    return VimOutcome::Ignored;
                }
            }
        }

        // Fresh Normal-mode keys (no active operator).
        match ch {
            'd' => {
                self.pending.operator = Some(Operator::Delete);
                VimOutcome::Pending
            }
            'c' => {
                self.pending.operator = Some(Operator::Change);
                VimOutcome::Pending
            }
            'y' => {
                self.pending.operator = Some(Operator::Yank);
                VimOutcome::Pending
            }
            'i' => self.enter_insert(InsertPosition::BeforeCursor),
            'a' => self.enter_insert(InsertPosition::AfterCursor),
            'I' => self.enter_insert(InsertPosition::LineStart),
            'A' => self.enter_insert(InsertPosition::LineEnd),
            'o' => self.enter_insert(InsertPosition::NewLineBelow),
            'O' => self.enter_insert(InsertPosition::NewLineAbove),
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
                self.pending.clear();
                self.command_buffer.clear();
                self.mode = VimMode::Command;
                VimOutcome::Command(EditorCommand::EnterCommand)
            }
            'x' => {
                let count = self.pending.effective_count();
                self.pending.clear();
                self.last_edit = Some(LastEdit {
                    action: RepeatableAction::DeleteChar { count },
                    inserted_text: String::new(),
                });
                VimOutcome::Command(EditorCommand::DeleteChar { count })
            }
            'u' => {
                let count = self.pending.effective_count();
                self.pending.clear();
                VimOutcome::Command(EditorCommand::Undo { count })
            }
            'p' => {
                let count = self.pending.effective_count();
                self.pending.clear();
                VimOutcome::Command(EditorCommand::Paste {
                    before: false,
                    count,
                })
            }
            'P' => {
                let count = self.pending.effective_count();
                self.pending.clear();
                VimOutcome::Command(EditorCommand::Paste {
                    before: true,
                    count,
                })
            }
            '.' => {
                self.pending.clear();
                match self.last_edit.clone() {
                    Some(edit) => VimOutcome::Command(EditorCommand::RepeatLastEdit(edit)),
                    None => VimOutcome::Ignored,
                }
            }
            _ => {
                if let Some(motion) = single_key_motion(ch) {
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

    fn consume_prefix_or_count(&mut self, key: KeyEvent, visual: bool) -> Option<VimOutcome> {
        let KeyCode::Char(ch) = key.code else {
            return None;
        };
        if key.modifiers.ctrl || key.modifiers.meta {
            return None;
        }

        if let Some(prefix) = self.pending.prefix.take() {
            let outcome = match prefix {
                PendingPrefix::G if ch == 'g' => self.finish_motion(Motion::DocumentStart, visual),
                PendingPrefix::FindForward => {
                    self.finish_motion(Motion::FindCharForward(ch), visual)
                }
                PendingPrefix::FindBackward => {
                    self.finish_motion(Motion::FindCharBackward(ch), visual)
                }
                PendingPrefix::TillForward => {
                    self.finish_motion(Motion::TillCharForward(ch), visual)
                }
                PendingPrefix::TillBackward => {
                    self.finish_motion(Motion::TillCharBackward(ch), visual)
                }
                PendingPrefix::InnerObject if ch == 'w' => {
                    if let Some(op) = self.pending.operator {
                        self.finish_operator(op, OperatorTarget::TextObject(TextObject::InnerWord))
                    } else {
                        self.pending.clear();
                        VimOutcome::Ignored
                    }
                }
                PendingPrefix::AroundObject if ch == 'w' => {
                    if let Some(op) = self.pending.operator {
                        self.finish_operator(op, OperatorTarget::TextObject(TextObject::AroundWord))
                    } else {
                        self.pending.clear();
                        VimOutcome::Ignored
                    }
                }
                _ => {
                    self.pending.clear();
                    VimOutcome::Ignored
                }
            };
            return Some(outcome);
        }

        if ch.is_ascii_digit() && (ch != '0' || self.pending.has_active_count()) {
            self.pending.push_digit(ch.to_digit(10).unwrap_or(0));
            return Some(VimOutcome::Pending);
        }

        match ch {
            'g' => {
                self.pending.prefix = Some(PendingPrefix::G);
                Some(VimOutcome::Pending)
            }
            'f' => {
                self.pending.prefix = Some(PendingPrefix::FindForward);
                Some(VimOutcome::Pending)
            }
            'F' => {
                self.pending.prefix = Some(PendingPrefix::FindBackward);
                Some(VimOutcome::Pending)
            }
            't' => {
                self.pending.prefix = Some(PendingPrefix::TillForward);
                Some(VimOutcome::Pending)
            }
            'T' => {
                self.pending.prefix = Some(PendingPrefix::TillBackward);
                Some(VimOutcome::Pending)
            }
            _ => None,
        }
    }

    fn finish_motion(&mut self, motion: Motion, visual: bool) -> VimOutcome {
        if !visual && let Some(op) = self.pending.operator {
            return self.finish_operator(op, OperatorTarget::Motion(motion));
        }
        let count = self.pending.effective_count();
        self.pending.clear();
        VimOutcome::Command(EditorCommand::Move { motion, count })
    }

    fn finish_operator(&mut self, operator: Operator, target: OperatorTarget) -> VimOutcome {
        let count = self.pending.effective_count();
        self.pending.clear();

        match operator {
            Operator::Change => {
                self.mode = VimMode::Insert;
                self.active_recording = Some(LastEdit {
                    action: RepeatableAction::Operator {
                        operator,
                        target,
                        count,
                    },
                    inserted_text: String::new(),
                });
            }
            Operator::Delete => {
                self.last_edit = Some(LastEdit {
                    action: RepeatableAction::Operator {
                        operator,
                        target,
                        count,
                    },
                    inserted_text: String::new(),
                });
            }
            Operator::Yank => {}
        }

        VimOutcome::Command(EditorCommand::ApplyOperator {
            operator,
            target,
            count,
        })
    }

    fn enter_insert(&mut self, position: InsertPosition) -> VimOutcome {
        self.pending.clear();
        self.mode = VimMode::Insert;
        self.active_recording = Some(LastEdit {
            action: RepeatableAction::Insert { position },
            inserted_text: String::new(),
        });
        VimOutcome::Command(EditorCommand::EnterInsert(position))
    }
}

fn single_key_motion(ch: char) -> Option<Motion> {
    match ch {
        'h' => Some(Motion::Left),
        'j' => Some(Motion::Down),
        'k' => Some(Motion::Up),
        'l' => Some(Motion::Right),
        'w' => Some(Motion::WordForward),
        'b' => Some(Motion::WordBackward),
        'e' => Some(Motion::WordEnd),
        '0' => Some(Motion::LineStart),
        '^' => Some(Motion::FirstNonBlank),
        '$' => Some(Motion::LineEnd),
        'G' => Some(Motion::DocumentEnd),
        _ => None,
    }
}

fn parse_ex_command(raw: &str) -> ExCommand {
    match raw.trim() {
        "w" => ExCommand::Write,
        "q" => ExCommand::Quit { force: false },
        "q!" => ExCommand::Quit { force: true },
        "wq" | "x" => ExCommand::WriteAndQuit,
        other => ExCommand::Unknown(other.to_string()),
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
                inserted_text: "日本語".to_string(),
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
            VimOutcome::Command(EditorCommand::ExecuteExCommand(ExCommand::WriteAndQuit))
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
