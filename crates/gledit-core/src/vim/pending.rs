use super::{
    EditorCommand, KeyCode, KeyEvent, LineAlignment, Motion, Operator, OperatorTarget,
    RegisterName, TextObject, VimOutcome, VimState,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PendingPrefix {
    G,
    FindForward,
    FindBackward,
    TillForward,
    TillBackward,
    InnerObject,
    AroundObject,
    /// `z` の後の、表示位置の操作を選ぶキー待ち。
    Z,
    /// `<Space>` の後の、ワークスペース操作を選ぶキー待ち。
    Leader,
    /// `<Space>h` の後の、ハンクの操作を選ぶキー待ち。
    LeaderHunk,
    /// `<Space>r` の後のキー待ち。
    LeaderRename,
    /// `<Space>c` の後のキー待ち。
    LeaderCode,
    /// `"` の後の、レジスタ名の待ち。
    Register,
    /// `Ctrl+w` の後の、ペイン操作を選ぶキー待ち。
    Window,
    /// `]`（`forward`）か `[` の後の、移動先の種類を選ぶキー待ち。
    Bracket {
        forward: bool,
    },
    /// `r` の後の、置き換える文字の待ち。
    ReplaceChar,
}

impl PendingPrefix {
    const fn label(self) -> &'static str {
        match self {
            Self::G => "g",
            Self::FindForward => "f",
            Self::FindBackward => "F",
            Self::TillForward => "t",
            Self::TillBackward => "T",
            Self::InnerObject => "i",
            Self::AroundObject => "a",
            Self::Z => "z",
            Self::Leader => "Space",
            Self::LeaderHunk => "Space h",
            Self::LeaderRename => "Space r",
            Self::LeaderCode => "Space c",
            Self::Register => "\"",
            Self::Window => "Ctrl+w",
            Self::Bracket { forward: true } => "]",
            Self::Bracket { forward: false } => "[",
            Self::ReplaceChar => "r",
        }
    }
}

#[derive(Debug, Clone, Default)]
pub(super) struct PendingInput {
    pub(super) count: Option<usize>,
    pub(super) operator: Option<Operator>,
    pub(super) operator_count: Option<usize>,
    pub(super) prefix: Option<PendingPrefix>,
    pub(super) register: RegisterName,
}

impl PendingInput {
    pub(super) fn clear(&mut self) {
        self.count = None;
        self.operator = None;
        self.operator_count = None;
        self.prefix = None;
        self.register = RegisterName::Unnamed;
    }

    pub(super) fn is_empty(&self) -> bool {
        self.count.is_none()
            && self.operator.is_none()
            && self.operator_count.is_none()
            && self.prefix.is_none()
            && self.register == RegisterName::Unnamed
    }

    pub(super) fn keys(&self) -> String {
        let mut keys = String::new();
        match self.register {
            RegisterName::Unnamed => {}
            RegisterName::Clipboard => keys.push_str("\"+"),
        }
        if let Some(count) = self.count {
            keys.push_str(&count.to_string());
        }
        if let Some(operator) = self.operator {
            keys.push_str(operator.keys());
        }
        if let Some(count) = self.operator_count {
            keys.push_str(&count.to_string());
        }
        if let Some(prefix) = self.prefix {
            keys.push_str(prefix.label());
        }
        keys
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

    pub(super) fn effective_count(&self) -> usize {
        self.count
            .unwrap_or(1)
            .saturating_mul(self.operator_count.unwrap_or(1))
            .max(1)
    }

    /// The motion of a single key. A typed count turns `G` from "last line" into "that line".
    pub(super) fn motion_for_key(&self, ch: char) -> Option<Motion> {
        let counted = self.count.is_some() || self.operator_count.is_some();
        if ch == 'G' && counted {
            return Some(Motion::GotoLine(self.effective_count()));
        }
        // `{count}%` は文書内の割合を指定する別の移動で、未対応。
        if ch == '%' {
            return (!counted).then_some(Motion::MatchingBracket);
        }
        single_key_motion(ch)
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
        '{' => Some(Motion::ParagraphBackward),
        '}' => Some(Motion::ParagraphForward),
        _ => None,
    }
}

impl VimState {
    /// `Ctrl+d` / `Ctrl+u`。演算子や後続キーを待っている場合は、入力途中のキー列を取り消す。
    pub(super) fn consume_half_page_key(&mut self, key: KeyEvent) -> Option<VimOutcome> {
        let down = match key.code {
            KeyCode::Char('d') if key.modifiers.ctrl => true,
            KeyCode::Char('u') if key.modifiers.ctrl => false,
            _ => return None,
        };
        let waiting = self.pending.operator.is_some() || self.pending.prefix.is_some();
        let count = self.pending.count;
        self.pending.clear();
        Some(if waiting {
            VimOutcome::Ignored
        } else {
            VimOutcome::Command(EditorCommand::ScrollHalfPage { down, count })
        })
    }

    pub(super) fn consume_prefix_or_count(
        &mut self,
        key: KeyEvent,
        visual: bool,
    ) -> Option<VimOutcome> {
        let KeyCode::Char(ch) = key.code else {
            return None;
        };
        if key.modifiers.ctrl || key.modifiers.meta {
            return None;
        }

        if let Some(prefix) = self.pending.prefix.take() {
            let outcome = match prefix {
                PendingPrefix::Register if matches!(ch, '+' | '*') => {
                    self.pending.register = RegisterName::Clipboard;
                    VimOutcome::Pending
                }
                PendingPrefix::G if ch == 'g' => self.finish_motion(Motion::DocumentStart, visual),
                PendingPrefix::G if ch == 'c' && self.pending.operator.is_none() => {
                    if visual {
                        self.finish_visual_operator(Operator::ToggleComment)
                    } else {
                        self.pending.operator = Some(Operator::ToggleComment);
                        VimOutcome::Pending
                    }
                }
                PendingPrefix::G
                    if matches!(ch, 'd' | 'r' | 'y' | 'I')
                        && !visual
                        && self.pending.operator.is_none() =>
                {
                    self.pending.clear();
                    VimOutcome::Command(match ch {
                        'd' => EditorCommand::GoToDefinition,
                        'r' => EditorCommand::GoToReferences,
                        'y' => EditorCommand::GoToTypeDefinition,
                        _ => EditorCommand::GoToImplementation,
                    })
                }
                PendingPrefix::Bracket { forward } if matches!(ch, 'c' | 'd') && !visual => {
                    self.pending.clear();
                    VimOutcome::Command(if ch == 'c' {
                        EditorCommand::GoToHunk { forward }
                    } else {
                        EditorCommand::GoToDiagnostic { forward }
                    })
                }
                PendingPrefix::G
                    if matches!(ch, 't' | 'T') && !visual && self.pending.operator.is_none() =>
                {
                    let count = self.pending.count;
                    self.pending.clear();
                    VimOutcome::Command(if ch == 't' {
                        EditorCommand::NextTab { index: count }
                    } else {
                        EditorCommand::PreviousTab {
                            count: count.unwrap_or(1),
                        }
                    })
                }
                // `{count}zz` などは指定した行へ移る別の操作で、未対応。
                PendingPrefix::Z
                    if matches!(ch, 't' | 'z' | 'b') && self.pending.count.is_none() =>
                {
                    self.pending.clear();
                    VimOutcome::Command(EditorCommand::AlignCursorLine(match ch {
                        't' => LineAlignment::Top,
                        'z' => LineAlignment::Center,
                        _ => LineAlignment::Bottom,
                    }))
                }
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
                PendingPrefix::InnerObject | PendingPrefix::AroundObject => {
                    match TextObject::from_key(ch, prefix == PendingPrefix::AroundObject) {
                        Some(object) => self.finish_text_object(object, visual),
                        None => {
                            self.pending.clear();
                            VimOutcome::Ignored
                        }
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
            '"' if self.pending.operator.is_none() => {
                self.pending.prefix = Some(PendingPrefix::Register);
                Some(VimOutcome::Pending)
            }
            'g' => {
                self.pending.prefix = Some(PendingPrefix::G);
                Some(VimOutcome::Pending)
            }
            'z' if self.pending.operator.is_none() => {
                self.pending.prefix = Some(PendingPrefix::Z);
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

    fn finish_text_object(&mut self, object: TextObject, visual: bool) -> VimOutcome {
        if visual {
            let count = self.pending.effective_count();
            self.pending.clear();
            return VimOutcome::Command(EditorCommand::SelectTextObject { object, count });
        }
        match self.pending.operator {
            Some(operator) => self.finish_operator(operator, OperatorTarget::TextObject(object)),
            None => {
                self.pending.clear();
                VimOutcome::Ignored
            }
        }
    }
}
