//! Vimのレジスタと、システムクリップボードとの連動（ADR-0013）。
//!
//! このクレートはOSのクリップボードを参照しない。現在の内容は呼び出し側が同期し、書き込みは
//! [`WorkspaceEffect::WriteClipboard`](crate::WorkspaceEffect::WriteClipboard) で要求する。

use crate::vim::RegisterName;

#[derive(Debug, Clone)]
pub(crate) struct Register {
    /// For a linewise register: the lines joined by `\n`, without a trailing line break.
    pub(crate) text: String,
    pub(crate) linewise: bool,
}

impl Register {
    /// 改行で終わる内容は、行単位として扱う。
    fn from_clipboard(text: &str) -> Self {
        let mut text = text.replace("\r\n", "\n");
        let linewise = text.ends_with('\n');
        if linewise {
            text.pop();
        }
        Self { text, linewise }
    }

    fn to_clipboard(&self) -> String {
        let mut text = self.text.replace("\r\n", "\n");
        if self.linewise {
            text.push('\n');
        }
        text
    }
}

#[derive(Debug, Default)]
pub(crate) struct Registers {
    /// エディタ内のヤンク、削除、変更の内容。外部の内容は入れない。
    unnamed: Option<Register>,
    /// システムクリップボードの、最後に読み書きした内容。
    clipboard: Option<String>,
    /// 無名レジスタの貼り付けで、`unnamed` の代わりに `clipboard` を使う。
    prefer_clipboard_on_unnamed_paste: bool,
    write: Option<String>,
}

impl Registers {
    /// 前回の内容と違う場合は、ほかのアプリでコピーされた内容として次の貼り付けに使う。
    /// 消去された場合は内容を保持せず、無名レジスタの貼り付けに戻る。
    pub(crate) fn sync_clipboard(&mut self, text: Option<&str>) {
        if text == self.clipboard.as_deref() {
            return;
        }
        self.clipboard = text.map(str::to_string);
        self.prefer_clipboard_on_unnamed_paste = text.is_some();
    }

    /// 無名レジスタに入れる。ヤンクと `"+` / `"*` の操作は、システムクリップボードにも書き込む。
    pub(crate) fn store(&mut self, content: Register, name: RegisterName, yank: bool) {
        if yank || name == RegisterName::Clipboard {
            let text = content.to_clipboard();
            self.clipboard = Some(text.clone());
            self.write = Some(text);
        }
        self.unnamed = Some(content);
        self.prefer_clipboard_on_unnamed_paste = false;
    }

    /// 貼り付ける内容。
    pub(crate) fn read(&self, name: RegisterName) -> Option<Register> {
        if name == RegisterName::Clipboard || self.prefer_clipboard_on_unnamed_paste {
            self.clipboard.as_deref().map(Register::from_clipboard)
        } else {
            self.unnamed.clone()
        }
    }

    pub(crate) fn take_clipboard_write(&mut self) -> Option<String> {
        self.write.take()
    }
}
