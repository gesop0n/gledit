use crate::pane::{PaneDirection, SplitAxis};
use crate::search::SearchDirection;
use crate::selection::SelectionGranularity;
use crate::substitute::{SubstituteCommand, SubstituteError, VISUAL_RANGE, parse_substitute};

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
}

/// 操作の対象にするレジスタ。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum RegisterName {
    #[default]
    Unnamed,
    /// `"+` / `"*`。システムクリップボード。
    Clipboard,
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
    /// `>>` と Visualモードの `>`。行全体を `levels` 段深くする。
    Indent {
        levels: usize,
    },
    /// `<<` と Visualモードの `<`。行全体を `levels` 段浅くする。
    Dedent {
        levels: usize,
    },
    /// `gc`。対象の行のコメントを切り替える（ADR-0044）。
    ToggleComment,
    /// Visualモードの `~`。大文字と小文字を入れ替える。
    SwapCase,
}

impl Operator {
    /// 対象を行単位でインデントする演算子か。
    pub const fn is_shift(self) -> bool {
        matches!(self, Self::Indent { .. } | Self::Dedent { .. })
    }

    /// 文字単位の選択でも、行全体を対象にする演算子か。
    pub(crate) const fn covers_whole_lines(self) -> bool {
        self.is_shift() || matches!(self, Self::ToggleComment)
    }

    const fn keys(self) -> &'static str {
        match self {
            Self::Delete => "d",
            Self::Change => "c",
            Self::Yank => "y",
            Self::Indent { .. } => ">",
            Self::Dedent { .. } => "<",
            Self::ToggleComment => "gc",
            Self::SwapCase => "~",
        }
    }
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
    /// `{count}G`: the line with this 1-based number.
    GotoLine(usize),
    FindCharForward(char),
    FindCharBackward(char),
    TillCharForward(char),
    TillCharBackward(char),
    /// `%`。対応する括弧。
    MatchingBracket,
    /// `{`。前にある空行の並びの先頭へ移る（ADR-0043）。
    ParagraphBackward,
    /// `}`。後にある空行の並びの先頭へ移る。
    ParagraphForward,
}

impl Motion {
    /// Whether an operator applied to this motion affects whole lines.
    pub const fn is_linewise(self) -> bool {
        matches!(
            self,
            Self::Down | Self::Up | Self::DocumentStart | Self::DocumentEnd | Self::GotoLine(_)
        )
    }

    /// 移動する前の位置を移動履歴に残す移動か（ADR-0017）。`{` / `}` は、Normalモードで
    /// 移動した場合だけ残す（ADR-0043）。
    pub const fn is_jump(self) -> bool {
        matches!(
            self,
            Self::DocumentStart
                | Self::DocumentEnd
                | Self::GotoLine(_)
                | Self::MatchingBracket
                | Self::ParagraphBackward
                | Self::ParagraphForward
        )
    }

    /// Whether an operator also affects the grapheme the motion lands on.
    pub const fn is_inclusive(self) -> bool {
        matches!(
            self,
            Self::FindCharForward(_)
                | Self::TillCharForward(_)
                | Self::WordEnd
                | Self::LineEnd
                | Self::MatchingBracket
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TextObject {
    InnerWord,
    AroundWord,
    /// `i(` / `a(` などの括弧の組。`around` は括弧を含む。
    Bracket {
        bracket: Bracket,
        around: bool,
    },
    /// `i"` / `a"` などのクォートの組。`around` はクォートと隣の空白を含む。
    Quote {
        quote: Quote,
        around: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Bracket {
    /// `(` `)` `b`
    Paren,
    /// `{` `}` `B`
    Brace,
    /// `[` `]`
    Square,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Quote {
    Double,
    Single,
    Backtick,
}

impl TextObject {
    /// `i` / `a` の後に続くキーが表すテキストオブジェクト。
    fn from_key(ch: char, around: bool) -> Option<Self> {
        let bracket = |bracket| Some(Self::Bracket { bracket, around });
        let quote = |quote| Some(Self::Quote { quote, around });
        match ch {
            'w' if around => Some(Self::AroundWord),
            'w' => Some(Self::InnerWord),
            '(' | ')' | 'b' => bracket(Bracket::Paren),
            '{' | '}' | 'B' => bracket(Bracket::Brace),
            '[' | ']' => bracket(Bracket::Square),
            '"' => quote(Quote::Double),
            '\'' => quote(Quote::Single),
            '`' => quote(Quote::Backtick),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OperatorTarget {
    Motion(Motion),
    TextObject(TextObject),
    CurrentLine,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExCommand {
    /// `:w`, or `:w <path>` when `path` is given.
    Write {
        force: bool,
        path: Option<String>,
    },
    Quit {
        force: bool,
    },
    /// `:wq` / `:x`, optionally with a path as for `:w`.
    WriteAndQuit {
        force: bool,
        path: Option<String>,
    },
    Reload {
        force: bool,
    },
    /// `:e <path>` / `:e! <path>`。
    Edit {
        force: bool,
        path: String,
    },
    /// `:wa` / `:wa!`。
    WriteAll {
        force: bool,
    },
    /// `:qa` / `:qa!`。
    QuitAll {
        force: bool,
    },
    /// `:wqa` / `:xa`。
    WriteAllAndQuit {
        force: bool,
    },
    /// `:bd` / `:bd!`。
    CloseTab {
        force: bool,
    },
    /// `:split` / `:vsplit [path]`、`Ctrl+w s` / `v`。
    Split {
        axis: SplitAxis,
        path: Option<String>,
    },
    /// `:only` / `:only!`、`Ctrl+w o`。
    Only {
        force: bool,
    },
    /// `:bn`。
    NextTab,
    /// `:bp`。
    PreviousTab,
    /// `:b#`。直前に表示していたタブ。
    AlternateTab,
    /// `:noh` / `:nohlsearch`。
    NoHighlight,
    /// `:fmt` / `:format`。
    Format,
    /// `:lsp-restart`。アクティブな文書の言語サーバーを起動し直す。
    LspRestart,
    /// `:reload-config`。
    ReloadConfig,
    /// `<Space>s`。アクティブな文書のシンボルの一覧（ADR-0045）。コマンド欄の名前はない。
    DocumentSymbols,
    /// `:s` / `:%s`。構文が誤っている場合は、その理由。
    Substitute(Result<SubstituteCommand, SubstituteError>),
    Unknown(String),
}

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
    fn new(action: RepeatableAction, register: RegisterName) -> Self {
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

/// カーソル行を表示範囲のどこに置くか。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LineAlignment {
    /// `zt`。
    Top,
    /// `zz`。
    Center,
    /// `zb`。
    Bottom,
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
        register: RegisterName,
    },
    ApplyVisualOperator {
        operator: Operator,
        register: RegisterName,
    },
    /// Visualモードの `i{` などで、テキストオブジェクトを選択する。
    SelectTextObject {
        object: TextObject,
        count: usize,
    },
    /// Visualモードの `p` / `P`。`keep_register`（`P`）は、置き換えた内容をレジスタに入れない。
    VisualPaste {
        register: RegisterName,
        keep_register: bool,
        count: usize,
    },
    DeleteChar {
        count: usize,
        register: RegisterName,
    },
    /// `r`。カーソル位置から `count` 書記素を `ch` に置き換える。`ch` が `\n` の場合は、
    /// まとめて1つの改行にする。
    ReplaceChar {
        ch: char,
        count: usize,
    },
    /// `J`。カーソル行から `count` 行（2未満は2行）を1行にする。
    JoinLines {
        count: usize,
    },
    /// Normalモードの `~`。カーソル位置から `count` 書記素の大文字と小文字を入れ替える。
    SwapCase {
        count: usize,
    },
    Paste {
        before: bool,
        count: usize,
        register: RegisterName,
    },
    /// `/` / `?`。検索欄を開く。
    EnterSearch {
        direction: SearchDirection,
        count: usize,
    },
    /// 検索欄の `Enter`。`pattern` が空なら、直前の検索語を使う。
    ConfirmSearch {
        direction: SearchDirection,
        pattern: String,
    },
    /// `n` / `N`。
    SearchNext {
        reverse: bool,
        count: usize,
    },
    /// `*` / `#`。カーソル下の単語を検索する。
    SearchWord {
        direction: SearchDirection,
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
    /// `gt`。`index` を指定した場合（`{count}gt`）は、1始まりでその番号のタブへ移る。
    NextTab {
        index: Option<usize>,
    },
    /// `gT`。
    PreviousTab {
        count: usize,
    },
    /// `Ctrl+6` / `Ctrl+^` / `<Space><Space>`。直前に表示していたタブ。
    AlternateTab,
    /// `<Space>f`。
    OpenFilePicker,
    /// `<Space>b`。
    OpenBufferPicker,
    /// `<Space>g`。
    OpenGitView,
    /// `<Space>e`。ファイルツリーを開くか、開いていればフォーカスを移す（ADR-0026）。
    OpenFileTree,
    /// ファイルツリーのコマンド欄の確定。
    ConfirmFileTreeInput(String),
    /// `<Space>/`。
    OpenGrepPicker,
    /// `<Space>d`。開いている全文書の診断の一覧（ADR-0034）。
    OpenDiagnosticsPicker,
    /// `Ctrl+o`。移動履歴を1つ戻る。
    JumpBack,
    /// `Ctrl+i`。移動履歴を1つ進む。
    JumpForward,
    /// `Ctrl+w h` / `j` / `k` / `l`。
    MoveToPane(PaneDirection),
    /// `Ctrl+w w`。
    NextPane,
    /// `gd`。カーソル位置のシンボルの定義へ移る（ADR-0024）。
    GoToDefinition,
    /// `gr`。カーソル位置のシンボルを参照する箇所の一覧を開く（ADR-0030）。
    GoToReferences,
    /// `gy`。カーソル位置のシンボルの型定義へ移る（ADR-0030）。
    GoToTypeDefinition,
    /// `gI`。カーソル位置のシンボルの実装へ移る（ADR-0030）。
    GoToImplementation,
    /// `K`。カーソル位置のシンボルの型と説明をポップアップに表示する（ADR-0032）。
    Hover,
    /// `]d`（`forward`）と `[d`。次か前の診断へ移る（ADR-0025）。
    GoToDiagnostic {
        forward: bool,
    },
    /// `]c`（`forward`）と `[c`。次か前のハンクへ移る（ADR-0037）。
    GoToHunk {
        forward: bool,
    },
    /// `<Space>hp`。カーソル行のハンクの変更前の内容をポップアップに表示する（ADR-0037）。
    PreviewHunk,
    /// `Ctrl+d`（`down`）と `Ctrl+u`。カーソルと表示位置を `count` 行、指定がなければ表示行数の
    /// 半分だけ移す（ADR-0043）。
    ScrollHalfPage {
        down: bool,
        count: Option<usize>,
    },
    /// `zt` / `zz` / `zb`。カーソルを動かさず、表示位置だけを移す（ADR-0043）。
    AlignCursorLine(LineAlignment),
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
    /// オーバーレイや読み取り専用ポップアップがキーを処理した。
    Consumed,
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
    /// `z` の後の、表示位置の操作を選ぶキー待ち。
    Z,
    /// `<Space>` の後の、ワークスペース操作を選ぶキー待ち。
    Leader,
    /// `<Space>h` の後の、ハンクの操作を選ぶキー待ち。
    LeaderHunk,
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
            Self::Register => "\"",
            Self::Window => "Ctrl+w",
            Self::Bracket { forward: true } => "]",
            Self::Bracket { forward: false } => "[",
            Self::ReplaceChar => "r",
        }
    }
}

#[derive(Debug, Clone, Default)]
struct PendingInput {
    count: Option<usize>,
    operator: Option<Operator>,
    operator_count: Option<usize>,
    prefix: Option<PendingPrefix>,
    register: RegisterName,
}

impl PendingInput {
    fn clear(&mut self) {
        self.count = None;
        self.operator = None;
        self.operator_count = None;
        self.prefix = None;
        self.register = RegisterName::Unnamed;
    }

    fn is_empty(&self) -> bool {
        self.count.is_none()
            && self.operator.is_none()
            && self.operator_count.is_none()
            && self.prefix.is_none()
            && self.register == RegisterName::Unnamed
    }

    fn keys(&self) -> String {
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

    fn effective_count(&self) -> usize {
        self.count
            .unwrap_or(1)
            .saturating_mul(self.operator_count.unwrap_or(1))
            .max(1)
    }

    /// The motion of a single key. A typed count turns `G` from "last line" into "that line".
    fn motion_for_key(&self, ch: char) -> Option<Motion> {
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

    /// テキストオブジェクトを選択した後のVisualモードの単位を変更する。
    pub(crate) fn set_visual_granularity(&mut self, granularity: SelectionGranularity) {
        if matches!(self.mode, VimMode::Visual { .. }) {
            self.mode = VimMode::Visual { granularity };
        }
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

    fn set_last_edit(&mut self, edit: LastEdit) {
        self.previous_edit = self.last_edit.replace(edit);
    }

    /// Leaves Command mode, discarding the command line.
    pub(crate) fn cancel_command_line(&mut self) {
        if self.mode == VimMode::Command {
            self.command_buffer.clear();
            self.mode = VimMode::Normal;
        }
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

    /// Visualモードを終了する。Visualモードでなければ `false` を返す。
    pub(crate) fn leave_visual(&mut self) -> bool {
        if !matches!(self.mode, VimMode::Visual { .. }) {
            return false;
        }
        self.mode = VimMode::Normal;
        true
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

    pub fn handle_key(&mut self, key: KeyEvent, has_composition: bool) -> VimOutcome {
        match self.mode {
            VimMode::Normal => self.handle_normal_key(key),
            VimMode::Insert => self.handle_insert_key(key, has_composition),
            VimMode::Visual { granularity } => self.handle_visual_key(key, granularity),
            VimMode::Command => self.handle_command_key(key, has_composition),
        }
    }

    fn handle_insert_key(&mut self, key: KeyEvent, has_composition: bool) -> VimOutcome {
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
            KeyCode::Char(_) if !key.modifiers.ctrl && !key.modifiers.meta => {
                VimOutcome::ExpectTextInput
            }
            _ => VimOutcome::Ignored,
        }
    }

    fn handle_command_key(&mut self, key: KeyEvent, has_composition: bool) -> VimOutcome {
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
                })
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

    fn finish_visual_operator(&mut self, operator: Operator) -> VimOutcome {
        let register = self.pending.register;
        self.pending.clear();
        self.mode = if operator == Operator::Change {
            VimMode::Insert
        } else {
            VimMode::Normal
        };
        VimOutcome::Command(EditorCommand::ApplyVisualOperator { operator, register })
    }

    pub(crate) fn enter_command_line(&mut self, kind: CommandLineKind) {
        self.pending.clear();
        self.command_buffer.clear();
        self.command_kind = kind;
        self.mode = VimMode::Command;
    }

    fn handle_leader_key(&mut self, key: KeyEvent) -> VimOutcome {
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
            KeyCode::Char('s') => EditorCommand::ExecuteExCommand(ExCommand::DocumentSymbols),
            KeyCode::Char(' ') => EditorCommand::AlternateTab,
            KeyCode::Char('h') => {
                self.pending.prefix = Some(PendingPrefix::LeaderHunk);
                return VimOutcome::Pending;
            }
            _ => return VimOutcome::Ignored,
        };
        VimOutcome::Command(command)
    }

    fn handle_leader_hunk_key(&mut self, key: KeyEvent) -> VimOutcome {
        self.pending.clear();
        if key.modifiers.ctrl || key.modifiers.meta || key.code != KeyCode::Char('p') {
            return VimOutcome::Ignored;
        }
        VimOutcome::Command(EditorCommand::PreviewHunk)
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

    fn handle_normal_key(&mut self, key: KeyEvent) -> VimOutcome {
        match self.pending.prefix {
            Some(PendingPrefix::Leader) => return self.handle_leader_key(key),
            Some(PendingPrefix::LeaderHunk) => return self.handle_leader_hunk_key(key),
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

    /// `Ctrl+d` / `Ctrl+u`。演算子や後続キーを待っている場合は、入力途中のキー列を取り消す。
    fn consume_half_page_key(&mut self, key: KeyEvent) -> Option<VimOutcome> {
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

    fn consume_prefix_or_count(&mut self, key: KeyEvent, visual: bool) -> Option<VimOutcome> {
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

    fn finish_operator(&mut self, operator: Operator, target: OperatorTarget) -> VimOutcome {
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

    fn enter_insert(&mut self, position: InsertPosition) -> VimOutcome {
        self.pending.clear();
        self.mode = VimMode::Insert;
        let action = RepeatableAction::Insert { position };
        self.active_recording = Some(LastEdit::new(action, RegisterName::Unnamed));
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
        '{' => Some(Motion::ParagraphBackward),
        '}' => Some(Motion::ParagraphForward),
        _ => None,
    }
}

fn parse_ex_command(raw: &str) -> ExCommand {
    let command = raw.trim();
    // 検索語と置換後の文字列は空白を含むため、空白で分ける前に判定する。
    if let Some(parsed) = parse_substitute(command) {
        return ExCommand::Substitute(parsed);
    }
    let (name, path) = match command.split_once(char::is_whitespace) {
        // Everything after the name is the path, so file names may contain spaces.
        Some((name, argument)) => (name, Some(argument.trim_start().to_string())),
        None => (command, None),
    };
    let force = name.ends_with('!');
    match (name, path) {
        ("w" | "w!", path) => ExCommand::Write { force, path },
        ("wq" | "wq!" | "x" | "x!", path) => ExCommand::WriteAndQuit { force, path },
        ("q" | "q!", None) => ExCommand::Quit { force },
        ("e" | "e!", None) => ExCommand::Reload { force },
        ("e" | "e!", Some(path)) => ExCommand::Edit { force, path },
        ("wa" | "wa!", None) => ExCommand::WriteAll { force },
        ("qa" | "qa!", None) => ExCommand::QuitAll { force },
        ("wqa" | "wqa!" | "xa" | "xa!", None) => ExCommand::WriteAllAndQuit { force },
        ("bd" | "bd!", None) => ExCommand::CloseTab { force },
        ("sp" | "split", path) => ExCommand::Split {
            axis: SplitAxis::Horizontal,
            path,
        },
        ("vsp" | "vsplit", path) => ExCommand::Split {
            axis: SplitAxis::Vertical,
            path,
        },
        ("only" | "only!", None) => ExCommand::Only { force },
        ("bn", None) => ExCommand::NextTab,
        ("bp", None) => ExCommand::PreviousTab,
        ("b#", None) => ExCommand::AlternateTab,
        ("b", Some(path)) if path == "#" => ExCommand::AlternateTab,
        ("fmt" | "format", None) => ExCommand::Format,
        ("reload-config", None) => ExCommand::ReloadConfig,
        ("lsp-restart", None) => ExCommand::LspRestart,
        (name, None) if name.len() >= 3 && "nohlsearch".starts_with(name) => ExCommand::NoHighlight,
        _ => ExCommand::Unknown(command.to_string()),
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

    #[test]
    fn ex_commands_take_a_path_only_where_one_makes_sense() {
        let path = |p: &str| Some(p.to_string());
        let cases = [
            (
                "w",
                ExCommand::Write {
                    force: false,
                    path: None,
                },
            ),
            (
                "  w!  my notes.txt ",
                ExCommand::Write {
                    force: true,
                    path: path("my notes.txt"),
                },
            ),
            (
                "wq out.txt",
                ExCommand::WriteAndQuit {
                    force: false,
                    path: path("out.txt"),
                },
            ),
            (
                "x! out.txt",
                ExCommand::WriteAndQuit {
                    force: true,
                    path: path("out.txt"),
                },
            ),
            ("q!", ExCommand::Quit { force: true }),
            ("q now", ExCommand::Unknown("q now".to_string())),
            ("write x", ExCommand::Unknown("write x".to_string())),
        ];
        for (raw, expected) in cases {
            assert_eq!(parse_ex_command(raw), expected, "{raw:?}");
        }
    }
}
