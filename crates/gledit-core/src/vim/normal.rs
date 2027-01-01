use super::pending::PendingPrefix;
use super::{
    CommandLineKind, EditorCommand, ExCommand, InsertPosition, KeyCode, KeyEvent, LastEdit, Motion,
    Operator, OperatorTarget, RegisterName, RepeatableAction, VimMode, VimOutcome, VimState,
};
use crate::pane::{PaneDirection, SplitAxis};
use crate::search::SearchDirection;
use crate::selection::SelectionGranularity;

impl VimState {
    pub(super) fn handle_normal_key(&mut self, key: KeyEvent) -> VimOutcome {
        match self.pending.prefix {
            Some(PendingPrefix::Leader) => return self.handle_leader_key(key),
            Some(PendingPrefix::LeaderHunk) => return self.handle_leader_hunk_key(key),
            Some(PendingPrefix::LeaderRename) => return self.handle_leader_rename_key(key),
            Some(PendingPrefix::LeaderCode) => return self.handle_leader_code_key(key),
            Some(PendingPrefix::Window) => return self.handle_window_key(key),
            Some(PendingPrefix::ReplaceChar) => return self.handle_replace_char_key(key),
            _ => {}
        }

        if key.code == KeyCode::Escape {
            self.pending.clear();
            return VimOutcome::Ignored;
        }

        // US配列の `Ctrl+^` はShiftを伴い `^` として届くため、両方を受け付ける。
        if key.modifiers.ctrl && matches!(key.code, KeyCode::Char('6' | '^')) {
            let idle = self.pending.is_empty();
            self.pending.clear();
            return if idle {
                VimOutcome::Command(EditorCommand::AlternateTab)
            } else {
                VimOutcome::Ignored
            };
        }

        if key.modifiers.ctrl && matches!(key.code, KeyCode::Char('o' | 'i')) {
            let idle = self.pending.is_empty();
            self.pending.clear();
            return match key.code {
                KeyCode::Char('o') if idle => VimOutcome::Command(EditorCommand::JumpBack),
                KeyCode::Char('i') if idle => VimOutcome::Command(EditorCommand::JumpForward),
                _ => VimOutcome::Ignored,
            };
        }

        if key.modifiers.ctrl && key.code == KeyCode::Char('w') {
            let idle = self.pending.is_empty();
            self.pending.clear();
            if !idle {
                return VimOutcome::Ignored;
            }
            self.pending.prefix = Some(PendingPrefix::Window);
            return VimOutcome::Pending;
        }

        if key.modifiers.ctrl && key.code == KeyCode::Char('r') {
            let count = self.pending.effective_count();
            self.pending.clear();
            return VimOutcome::Command(EditorCommand::Redo { count });
        }

        if let Some(outcome) = self.consume_prefix_or_count(key, false) {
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

        if ch == ' ' && self.pending.is_empty() {
            self.pending.prefix = Some(PendingPrefix::Leader);
            return VimOutcome::Pending;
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
                '>' if matches!(op, Operator::Indent { .. }) => {
                    return self.finish_operator(op, OperatorTarget::CurrentLine);
                }
                '<' if matches!(op, Operator::Dedent { .. }) => {
                    return self.finish_operator(op, OperatorTarget::CurrentLine);
                }
                'c' if op == Operator::ToggleComment => {
                    return self.finish_operator(op, OperatorTarget::CurrentLine);
                }
                _ => {
                    if let Some(motion) = self.pending.motion_for_key(ch) {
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
            '>' => {
                self.pending.operator = Some(Operator::Indent { levels: 1 });
                VimOutcome::Pending
            }
            '<' => {
                self.pending.operator = Some(Operator::Dedent { levels: 1 });
                VimOutcome::Pending
            }
            'D' => self.finish_operator(Operator::Delete, OperatorTarget::Motion(Motion::LineEnd)),
            'C' => self.finish_operator(Operator::Change, OperatorTarget::Motion(Motion::LineEnd)),
            'S' => self.finish_operator(Operator::Change, OperatorTarget::CurrentLine),
            'r' => {
                self.pending.prefix = Some(PendingPrefix::ReplaceChar);
                VimOutcome::Pending
            }
            'J' => {
                let count = self.pending.effective_count();
                self.pending.clear();
                self.record_command(
                    RepeatableAction::JoinLines { count },
                    EditorCommand::JoinLines { count },
                )
            }
            '~' => {
                let count = self.pending.effective_count();
                self.pending.clear();
                self.record_command(
                    RepeatableAction::SwapCase { count },
                    EditorCommand::SwapCase { count },
                )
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
                self.enter_command_line(CommandLineKind::Ex);
                VimOutcome::Command(EditorCommand::EnterCommand)
            }
            '/' | '?' => {
                let direction = if ch == '/' {
                    SearchDirection::Forward
                } else {
                    SearchDirection::Backward
                };
                let count = self.pending.effective_count();
                self.enter_command_line(CommandLineKind::Search(direction));
                VimOutcome::Command(EditorCommand::EnterSearch { direction, count })
            }
            'n' | 'N' => {
                let count = self.pending.effective_count();
                self.pending.clear();
                VimOutcome::Command(EditorCommand::SearchNext {
                    reverse: ch == 'N',
                    count,
                })
            }
            '*' | '#' => {
                let direction = if ch == '*' {
                    SearchDirection::Forward
                } else {
                    SearchDirection::Backward
                };
                let count = self.pending.effective_count();
                self.pending.clear();
                VimOutcome::Command(EditorCommand::SearchWord { direction, count })
            }
            'x' => {
                let count = self.pending.effective_count();
                let register = self.pending.register;
                self.pending.clear();
                let action = RepeatableAction::DeleteChar { count };
                self.set_last_edit(LastEdit::new(action, register));
                VimOutcome::Command(EditorCommand::DeleteChar { count, register })
            }
            'u' => {
                let count = self.pending.effective_count();
                self.pending.clear();
                VimOutcome::Command(EditorCommand::Undo { count })
            }
            'p' | 'P' => {
                let before = ch == 'P';
                let count = self.pending.effective_count();
                let register = self.pending.register;
                self.pending.clear();
                let action = RepeatableAction::Paste { before, count };
                self.set_last_edit(LastEdit::new(action, register));
                VimOutcome::Command(EditorCommand::Paste {
                    before,
                    count,
                    register,
                })
            }
            'K' => {
                self.pending.clear();
                VimOutcome::Command(EditorCommand::Hover)
            }
            ']' | '[' => {
                self.pending.prefix = Some(PendingPrefix::Bracket { forward: ch == ']' });
                VimOutcome::Pending
            }
            '.' => {
                let register = self.pending.register;
                let typed_count = self.pending.count;
                self.pending.clear();
                let Some(edit) = self.last_edit.as_mut() else {
                    return VimOutcome::Ignored;
                };
                // Vimと同じく、指定したレジスタは後の `.` にも引き継ぐ。
                if register != RegisterName::Unnamed {
                    edit.register = register;
                }
                // `>>` / `<<` の行数は、`.` の前のcountで置き換え、後の `.` にも引き継ぐ。
                if let Some(typed) = typed_count
                    && let RepeatableAction::Operator {
                        operator, count, ..
                    } = &mut edit.action
                    && operator.is_shift()
                {
                    *count = typed;
                }
                VimOutcome::Command(EditorCommand::RepeatLastEdit(edit.clone()))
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

    pub(super) fn finish_operator(
        &mut self,
        operator: Operator,
        target: OperatorTarget,
    ) -> VimOutcome {
        // `>` と `<` は、行を重ねた `>>` / `<<` だけを受け付ける。
        if operator.is_shift() && target != OperatorTarget::CurrentLine {
            self.pending.clear();
            return VimOutcome::Ignored;
        }
        let count = self.pending.effective_count();
        let register = self.pending.register;
        self.pending.clear();

        let edit = LastEdit::new(
            RepeatableAction::Operator {
                operator,
                target,
                count,
            },
            register,
        );
        match operator {
            Operator::Change => {
                self.mode = VimMode::Insert;
                self.active_recording = Some(edit);
            }
            Operator::Delete
            | Operator::Indent { .. }
            | Operator::Dedent { .. }
            | Operator::ToggleComment
            | Operator::SwapCase => self.set_last_edit(edit),
            Operator::Yank => {}
        }

        VimOutcome::Command(EditorCommand::ApplyOperator {
            operator,
            target,
            count,
            register,
        })
    }

    fn handle_window_key(&mut self, key: KeyEvent) -> VimOutcome {
        self.pending.clear();
        if key.modifiers.meta {
            return VimOutcome::Ignored;
        }
        // Vimと同じく、2打目は `Ctrl` を押したままでもよい。
        let command = match key.code {
            KeyCode::Char('h') | KeyCode::Left => EditorCommand::MoveToPane(PaneDirection::Left),
            KeyCode::Char('j') | KeyCode::Down => EditorCommand::MoveToPane(PaneDirection::Down),
            KeyCode::Char('k') | KeyCode::Up => EditorCommand::MoveToPane(PaneDirection::Up),
            KeyCode::Char('l') | KeyCode::Right => EditorCommand::MoveToPane(PaneDirection::Right),
            KeyCode::Char('w') => EditorCommand::NextPane,
            KeyCode::Char('s') => EditorCommand::ExecuteExCommand(ExCommand::Split {
                axis: SplitAxis::Horizontal,
                path: None,
            }),
            KeyCode::Char('v') => EditorCommand::ExecuteExCommand(ExCommand::Split {
                axis: SplitAxis::Vertical,
                path: None,
            }),
            KeyCode::Char('q') => EditorCommand::ExecuteExCommand(ExCommand::Quit { force: false }),
            KeyCode::Char('o') => EditorCommand::ExecuteExCommand(ExCommand::Only { force: false }),
            _ => return VimOutcome::Ignored,
        };
        VimOutcome::Command(command)
    }

    /// `r` に続くキー。文字、`Enter`、`Tab` 以外は、置き換えを取り消す。
    fn handle_replace_char_key(&mut self, key: KeyEvent) -> VimOutcome {
        let count = self.pending.effective_count();
        self.pending.clear();
        if key.modifiers.ctrl || key.modifiers.meta {
            return VimOutcome::Ignored;
        }
        let ch = match key.code {
            KeyCode::Char(ch) => ch,
            KeyCode::Enter => '\n',
            KeyCode::Tab => '\t',
            _ => return VimOutcome::Ignored,
        };
        self.record_command(
            RepeatableAction::ReplaceChar { ch, count },
            EditorCommand::ReplaceChar { ch, count },
        )
    }

    /// レジスタを使わない編集コマンドを、ドットリピートの対象にして返す。
    fn record_command(&mut self, action: RepeatableAction, command: EditorCommand) -> VimOutcome {
        self.set_last_edit(LastEdit::new(action, RegisterName::Unnamed));
        VimOutcome::Command(command)
    }
}
