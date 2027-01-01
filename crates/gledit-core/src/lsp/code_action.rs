//! `textDocument/codeAction` の応答の解釈（ADR-0056）。

use serde_json::Value;

use super::single_line;

/// コードアクションの候補。
#[derive(Debug)]
pub(crate) struct CodeAction {
    /// 改行を含まない表示名。
    pub(crate) title: String,
    /// 一覧に表示する種別。`refactor.extract` は `refactor` にする。
    pub(crate) kind: String,
    /// 応答の要素。`codeAction/resolve` へそのまま返す。
    pub(crate) value: Value,
}

/// `codeAction` の応答の候補。表示名のない要素と、サーバーが無効にした要素は除く。
pub(crate) fn parse_code_actions(result: &Value) -> Vec<CodeAction> {
    result
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(code_action)
        .collect()
}

fn code_action(value: &Value) -> Option<CodeAction> {
    if value
        .get("disabled")
        .is_some_and(|disabled| !disabled.is_null())
    {
        return None;
    }
    let title = single_line(value.get("title")?.as_str()?);
    // 応答の要素は `Command` か `CodeAction`。`command` が文字列なら `Command`。
    let kind = if value.get("command").is_some_and(Value::is_string) {
        "command"
    } else {
        value
            .get("kind")
            .and_then(Value::as_str)
            .and_then(|kind| kind.split('.').next())
            .filter(|kind| !kind.is_empty())
            .unwrap_or("action")
    };
    Some(CodeAction {
        title,
        kind: single_line(kind),
        value: value.clone(),
    })
}

/// サーバー側のコマンドを実行しないと完了しない候補か。
pub(crate) fn has_command(action: &Value) -> bool {
    action
        .get("command")
        .is_some_and(|command| !command.is_null())
}
