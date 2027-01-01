//! `initialize` の応答が示すサーバーの対応機能（ADR-0022、ADR-0028、ADR-0045）。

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
        }
    }

    /// `capabilities` で対応を示す項目の名前。
    fn provider(self) -> &'static str {
        match self {
            Self::Definition => "definitionProvider",
            Self::References => "referencesProvider",
            Self::TypeDefinition => "typeDefinitionProvider",
            Self::Implementation => "implementationProvider",
            Self::Hover => "hoverProvider",
            Self::DocumentSymbol => "documentSymbolProvider",
        }
    }
}

/// `initialize` の応答の `capabilities`。
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ServerCapabilities {
    pub(crate) sync: TextDocumentSync,
    definition: bool,
    references: bool,
    type_definition: bool,
    implementation: bool,
    hover: bool,
    document_symbol: bool,
}

impl ServerCapabilities {
    pub(crate) fn from_value(capabilities: Option<&Value>) -> Self {
        let capability = |name| capabilities.and_then(|capabilities| capabilities.get(name));
        // LSPの型は `boolean | XxxOptions` のため、`true` かオブジェクトなら対応する。
        let provides = |kind: LspRequestKind| {
            matches!(
                capability(kind.provider()),
                Some(Value::Bool(true) | Value::Object(_))
            )
        };
        Self {
            sync: TextDocumentSync::from_capability(capability("textDocumentSync")),
            definition: provides(LspRequestKind::Definition),
            references: provides(LspRequestKind::References),
            type_definition: provides(LspRequestKind::TypeDefinition),
            implementation: provides(LspRequestKind::Implementation),
            hover: provides(LspRequestKind::Hover),
            document_symbol: provides(LspRequestKind::DocumentSymbol),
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
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{LspRequestKind, ServerCapabilities};

    const PROVIDERS: [(LspRequestKind, &str); 5] = [
        (LspRequestKind::Definition, "definitionProvider"),
        (LspRequestKind::References, "referencesProvider"),
        (LspRequestKind::TypeDefinition, "typeDefinitionProvider"),
        (LspRequestKind::Implementation, "implementationProvider"),
        (LspRequestKind::Hover, "hoverProvider"),
    ];

    #[test]
    fn a_feature_is_supported_only_when_its_provider_is_true_or_an_object() {
        for (kind, provider) in PROVIDERS {
            for (value, supported) in [
                (json!(true), true),
                (json!({}), true),
                (json!({"workDoneProgress": true}), true),
                (json!(false), false),
                (json!(null), false),
            ] {
                let capabilities = json!({ provider: value });
                let parsed = ServerCapabilities::from_value(Some(&capabilities));

                // ほかの項目は省略しているため、対応しない。
                for (other, _) in PROVIDERS {
                    let expected = other == kind && supported;
                    assert_eq!(parsed.supports(other), expected, "{capabilities}");
                }
            }
        }

        let without_capabilities = ServerCapabilities::from_value(None);
        for (kind, _) in PROVIDERS {
            assert!(!without_capabilities.supports(kind), "{kind:?}");
        }
    }
}
