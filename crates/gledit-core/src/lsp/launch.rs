//! サーバーのプロセスを起動するときに呼び出し側が選んだ実行ファイルと環境（ADR-0061、ADR-0063）。

use std::path::PathBuf;

/// 外部コマンドの環境の取得元。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnvironmentSource {
    /// CLIから起動した親プロセスの環境。
    Cli,
    /// GUIから起動して取得した、ログインシェルの環境。
    LoginShell,
    /// ログインシェルの環境を取得できず、標準のディレクトリを補った環境。
    LoginShellFallback,
    /// `direnv export json` の結果を反映した環境。
    Direnv,
    /// `direnv` が失敗したため使う、基本の環境。
    DirenvFallback,
}

impl EnvironmentSource {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Cli => "cli",
            Self::LoginShell => "login shell",
            Self::LoginShellFallback => "login shell fallback",
            Self::Direnv => "direnv",
            Self::DirenvFallback => "direnv fallback",
        }
    }
}

/// サーバーのプロセスの起動に使う、実行ファイルと環境。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerLaunch {
    /// `PATH` から選んだ実行ファイル。見つからなければ `None`。
    pub executable: Option<PathBuf>,
    /// 実行ファイルがNixの同梱ディレクトリにある。
    pub bundled: bool,
    pub environment: EnvironmentSource,
    /// `direnv` が失敗した理由。
    pub environment_error: Option<String>,
}
