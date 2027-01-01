use super::{ExCommand, LastEdit};
use crate::pane::PaneDirection;
use crate::search::SearchDirection;
use crate::selection::SelectionGranularity;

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

    pub(super) const fn keys(self) -> &'static str {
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
    pub(super) fn from_key(ch: char, around: bool) -> Option<Self> {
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
    /// プロジェクトGrepから移った置換後の文字列の確定（ADR-0058）。
    ConfirmProjectReplacement(String),
    /// `<Space>d`。開いている全文書の診断の一覧（ADR-0034）。
    OpenDiagnosticsPicker,
    /// `<Space>s`。アクティブな文書のシンボルの一覧（ADR-0045）。
    OpenSymbolPicker,
    /// `<Space>S`。ワークスペース全体のシンボルの検索（ADR-0053）。
    OpenWorkspaceSymbolPicker,
    /// `<Space>rn`。カーソル位置のシンボルのリネーム（ADR-0056）。
    RenameSymbol,
    /// リネームの入力欄の確定。
    ConfirmRenameSymbol(String),
    /// `<Space>ca`。カーソル位置か選択範囲のコードアクション（ADR-0056）。
    CodeAction,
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
    /// Insertモードの `Ctrl+Space` と `Ctrl+n`。補完の候補を要求する（ADR-0057）。
    TriggerCompletion,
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
    /// `<Space>hr`。カーソル行のハンクを `HEAD` の内容へ差し戻す（ADR-0047）。
    RevertHunk,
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
