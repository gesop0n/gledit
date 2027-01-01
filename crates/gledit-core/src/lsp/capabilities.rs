//! `initialize` の応答が示すサーバーの対応機能（ADR-0022、ADR-0028、ADR-0045、ADR-0052）。

use serde_json::Value;

use super::TextDocumentSync;

/// 利用者の操作で起動するリクエストの種別。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LspRequestKind {
    Definition,
    References,
    TypeDefinition,
    Implementation,
    Hover,
    DocumentSymbol,
    WorkspaceSymbol,
    Completion,
    /// 補完の候補を確定するときの解決。
    CompletionResolve,
    PrepareRename,
    Rename,
    CodeAction,
    CodeActionResolve,
}

impl LspRequestKind {
    pub(crate) fn method(self) -> &'static str {
        match self {
            Self::Definition => "textDocument/definition",
            Self::References => "textDocument/references",
            Self::TypeDefinition => "textDocument/typeDefinition",
            Self::Implementation => "textDocument/implementation",
            Self::Hover => "textDocument/hover",
            Self::DocumentSymbol => "textDocument/documentSymbol",
            Self::WorkspaceSymbol => "workspace/symbol",
            Self::Completion => "textDocument/completion",
            Self::CompletionResolve => "completionItem/resolve",
            Self::PrepareRename => "textDocument/prepareRename",
            Self::Rename => "textDocument/rename",
            Self::CodeAction => "textDocument/codeAction",
            Self::CodeActionResolve => "codeAction/resolve",
        }
    }

    /// ステータスバーのメッセージに表示する名前。
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Definition => "definition",
            Self::References => "references",
            Self::TypeDefinition => "type definition",
            Self::Implementation => "implementation",
            Self::Hover => "hover",
            Self::DocumentSymbol => "document symbols",
            Self::WorkspaceSymbol => "workspace symbols",
            Self::Completion => "completion",
            Self::CompletionResolve => "completion resolve",
            Self::PrepareRename => "prepare rename",
            Self::Rename => "rename",
            Self::CodeAction => "code action",
            Self::CodeActionResolve => "resolve code action",
        }
    }
}

/// `initialize` の応答の `capabilities` のうち、gleditが使う項目。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServerCapabilities {
    pub(crate) sync: TextDocumentSync,
    pub definition: bool,
    pub references: bool,
    pub type_definition: bool,
    pub implementation: bool,
    pub hover: bool,
    pub document_symbol: bool,
    pub workspace_symbol: bool,
    /// リネームに対応しなければ `None`。
    pub rename: Option<RenameOptions>,
    /// コードアクションに対応しなければ `None`。
    pub code_action: Option<CodeActionOptions>,
    /// 補完に対応しなければ `None`。
    pub completion: Option<CompletionOptions>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RenameOptions {
    /// `textDocument/prepareRename` に対応する。
    pub prepare_provider: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CodeActionOptions {
    /// `codeAction/resolve` に対応する。
    pub resolve_provider: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CompletionOptions {
    /// 入力すると補完を要求する文字。
    pub trigger_characters: Vec<String>,
    /// `completionItem/resolve` に対応する。
    pub resolve_provider: bool,
}

impl ServerCapabilities {
    pub(crate) fn from_value(capabilities: Option<&Value>) -> Self {
        let capability = |name| capabilities.and_then(|capabilities| capabilities.get(name));
        // LSPの型は `boolean | XxxOptions` のため、`true` かオブジェクトなら対応する。
        let provider = |name| {
            capability(name).filter(|value| matches!(value, Value::Bool(true) | Value::Object(_)))
        };
        let enabled = |options: &Value, name| options.get(name) == Some(&Value::Bool(true));
        Self {
            sync: TextDocumentSync::from_capability(capability("textDocumentSync")),
            definition: provider("definitionProvider").is_some(),
            references: provider("referencesProvider").is_some(),
            type_definition: provider("typeDefinitionProvider").is_some(),
            implementation: provider("implementationProvider").is_some(),
            hover: provider("hoverProvider").is_some(),
            document_symbol: provider("documentSymbolProvider").is_some(),
            workspace_symbol: provider("workspaceSymbolProvider").is_some(),
            rename: provider("renameProvider").map(|options| RenameOptions {
                prepare_provider: enabled(options, "prepareProvider"),
            }),
            code_action: provider("codeActionProvider").map(|options| CodeActionOptions {
                resolve_provider: enabled(options, "resolveProvider"),
            }),
            completion: provider("completionProvider").map(|options| CompletionOptions {
                trigger_characters: options
                    .get("triggerCharacters")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect(),
                resolve_provider: enabled(options, "resolveProvider"),
            }),
        }
    }

    /// サーバーが `kind` のリクエストに対応するか。
    pub(crate) fn supports(&self, kind: LspRequestKind) -> bool {
        match kind {
            LspRequestKind::Definition => self.definition,
            LspRequestKind::References => self.references,
            LspRequestKind::TypeDefinition => self.type_definition,
            LspRequestKind::Implementation => self.implementation,
            LspRequestKind::Hover => self.hover,
            LspRequestKind::DocumentSymbol => self.document_symbol,
            LspRequestKind::WorkspaceSymbol => self.workspace_symbol,
            LspRequestKind::Completion => self.completion.is_some(),
            LspRequestKind::CompletionResolve => self
                .completion
                .as_ref()
                .is_some_and(|completion| completion.resolve_provider),
            LspRequestKind::PrepareRename => {
                self.rename.is_some_and(|rename| rename.prepare_provider)
            }
            LspRequestKind::Rename => self.rename.is_some(),
            LspRequestKind::CodeAction => self.code_action.is_some(),
            LspRequestKind::CodeActionResolve => self
                .code_action
                .is_some_and(|action| action.resolve_provider),
        }
    }
}
