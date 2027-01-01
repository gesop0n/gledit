use super::ex::parse_ex_command;
use super::{EditorCommand, KeyCode, KeyEvent, VimMode, VimOutcome, VimState};
use crate::search::SearchDirection;

/// コマンドラインで入力している内容の種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum CommandLineKind {
    /// `:` のExコマンド。
    #[default]
    Ex,
    /// `/` / `?` の検索。
    Search(SearchDirection),
    /// ファイルツリーで作るファイルかディレクトリの相対パス（ADR-0026）。
    NewEntry,
    /// ファイルツリーでリネームする先の名前（ADR-0026）。
    Rename,
    /// プロジェクトGrepから移った、プロジェクト横断置換の置換後の文字列（ADR-0058）。
    ProjectReplacement,
    /// 言語サーバーでリネームするシンボルの新しい名前（ADR-0056）。
    RenameSymbol,
}

impl VimState {
    pub(super) fn handle_command_key(
        &mut self,
        key: KeyEvent,
        has_composition: bool,
    ) -> VimOutcome {
        // 変換中はTabやCtrl併用キーもIMEの操作になるため、すべて渡す。
        if has_composition && !key.modifiers.meta {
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
                VimOutcome::Command(match self.command_kind {
                    CommandLineKind::Ex => EditorCommand::ExecuteExCommand(parse_ex_command(&raw)),
                    CommandLineKind::Search(direction) => EditorCommand::ConfirmSearch {
                        direction,
                        pattern: raw,
                    },
                    CommandLineKind::NewEntry | CommandLineKind::Rename => {
                        EditorCommand::ConfirmFileTreeInput(raw)
                    }
                    CommandLineKind::ProjectReplacement => {
                        EditorCommand::ConfirmProjectReplacement(raw)
                    }
                    CommandLineKind::RenameSymbol => EditorCommand::ConfirmRenameSymbol(raw),
                })
            }
            KeyCode::Char(_) if !key.modifiers.ctrl && !key.modifiers.meta => {
                VimOutcome::ExpectTextInput
            }
            _ => VimOutcome::Ignored,
        }
    }

    pub(crate) fn enter_command_line(&mut self, kind: CommandLineKind) {
        self.pending.clear();
        self.command_buffer.clear();
        self.command_kind = kind;
        self.mode = VimMode::Command;
    }

    /// Leaves Command mode, discarding the command line.
    pub(crate) fn cancel_command_line(&mut self) {
        if self.mode == VimMode::Command {
            self.command_buffer.clear();
            self.mode = VimMode::Normal;
        }
    }

    /// Replaces a byte range of the command line (from an input method or paste). The command
    /// line is a single line, so line breaks become spaces.
    pub(crate) fn replace_command_text(&mut self, range: std::ops::Range<usize>, text: &str) {
        if self.mode != VimMode::Command {
            return;
        }
        let floor = |mut index: usize| {
            index = index.min(self.command_buffer.len());
            while !self.command_buffer.is_char_boundary(index) {
                index -= 1;
            }
            index
        };
        let start = floor(range.start);
        let end = floor(range.end).max(start);
        self.command_buffer
            .replace_range(start..end, &text.replace(['\n', '\r'], " "));
    }

    /// Appends committed text (from `EntityInputHandler`) to the command-line buffer.
    pub fn push_command_text(&mut self, text: &str) {
        let end = self.command_buffer.len();
        self.replace_command_text(end..end, text);
    }
}
