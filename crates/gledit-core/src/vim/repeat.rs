use super::{InsertPosition, Operator, OperatorTarget, RegisterName, VimMode, VimState};

/// Abstract repeatable edit recorded on [`VimState`] for dot-repeat (`.`).
///
/// Kept separate from [`crate::EditHistory`] so [`crate::Document`] stays Vim-agnostic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LastEdit {
    pub action: RepeatableAction,
    pub register: RegisterName,
    /// Insertモードで行った操作を順に並べたもの。
    pub insert_steps: Vec<InsertStep>,
}

/// Insertモードの操作1つ。自動インデントは挿入先の行で決まるため、入力された文字列ではなく
/// 操作を記録し、ドットリピートでやり直す。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InsertStep {
    Text(String),
    /// このセッションで入力した文字列より手前まで、Backspaceで消した書記素の数。
    Backspace(usize),
    Newline,
    Tab,
    /// `}` `)` `]` の入力。
    ClosingBracket(char),
}

impl LastEdit {
    pub(super) fn new(action: RepeatableAction, register: RegisterName) -> Self {
        Self {
            action,
            register,
            insert_steps: Vec::new(),
        }
    }
}

/// Size of a Visual selection, so `.` can apply the same operator to an equally sized area.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VisualExtent {
    /// Linewise selection of this many lines.
    Lines(usize),
    /// Characterwise selection. With `line_span == 0`, `graphemes` counts from the cursor;
    /// otherwise it counts from the start of the last line.
    /// 末尾のカーソル位置は、改行や文書の末尾でも1つに数える。
    Chars { line_span: usize, graphemes: usize },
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
    Paste {
        before: bool,
        count: usize,
    },
    Visual {
        operator: Operator,
        extent: VisualExtent,
    },
    VisualPaste {
        extent: VisualExtent,
        keep_register: bool,
        count: usize,
    },
    ReplaceChar {
        ch: char,
        count: usize,
    },
    JoinLines {
        count: usize,
    },
    SwapCase {
        count: usize,
    },
}

impl VimState {
    /// Records committed text entered during Insert mode so dot-repeat (`.`) can replay it.
    pub fn record_inserted_text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let Some(steps) = self.recording_steps() else {
            return;
        };
        match steps.last_mut() {
            Some(InsertStep::Text(typed)) => typed.push_str(text),
            _ => steps.push(InsertStep::Text(text.to_string())),
        }
    }

    /// Enter、Tab、閉じ括弧の入力を記録する。
    pub(crate) fn record_insert_step(&mut self, step: InsertStep) {
        if let Some(steps) = self.recording_steps() {
            steps.push(step);
        }
    }

    /// Records text erased during Insert mode so dot-repeat erases the same amount.
    pub(crate) fn record_insert_deletion(&mut self, deleted: &str) {
        let Some(steps) = self.recording_steps() else {
            return;
        };
        let mut beyond = deleted;
        if let Some(InsertStep::Text(typed)) = steps.last_mut() {
            if let Some(kept) = typed.strip_suffix(deleted) {
                let kept_len = kept.len();
                typed.truncate(kept_len);
                if typed.is_empty() {
                    steps.pop();
                }
                return;
            }
            // 今回の入力より前からあった文字まで消している。
            beyond = deleted.strip_suffix(typed.as_str()).unwrap_or(deleted);
            steps.pop();
        }
        let graphemes = crop::Rope::from(beyond).graphemes().count();
        match steps.last_mut() {
            Some(InsertStep::Backspace(count)) => *count += graphemes,
            _ => steps.push(InsertStep::Backspace(graphemes)),
        }
    }

    fn recording_steps(&mut self) -> Option<&mut Vec<InsertStep>> {
        if self.mode != VimMode::Insert {
            return None;
        }
        self.active_recording
            .as_mut()
            .map(|recording| &mut recording.insert_steps)
    }

    /// Records a Visual-mode delete or change for dot-repeat. A change keeps recording the text
    /// typed until Insert mode ends.
    pub(crate) fn record_visual_edit(&mut self, action: RepeatableAction, register: RegisterName) {
        let edit = LastEdit::new(action, register);
        match edit.action {
            RepeatableAction::Visual {
                operator: Operator::Change,
                ..
            } => self.active_recording = Some(edit),
            RepeatableAction::Visual {
                operator: Operator::Yank,
                ..
            } => {}
            _ => self.set_last_edit(edit),
        }
    }

    /// Rolls back the latest edit command when the editor found that it could not be applied
    /// (e.g. `cfz` without a `z`): a change does not enter Insert mode, and `.` keeps repeating
    /// the edit before it.
    pub(crate) fn abort_edit(&mut self) {
        if self.mode == VimMode::Insert {
            self.mode = VimMode::Normal;
            self.active_recording = None;
        } else {
            self.last_edit = self.previous_edit.take();
        }
    }

    pub(super) fn set_last_edit(&mut self, edit: LastEdit) {
        self.previous_edit = self.last_edit.replace(edit);
    }
}
