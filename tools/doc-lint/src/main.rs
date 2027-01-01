use std::ffi::OsString;
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

use doc_lint::{Options, StyleTarget};

const USAGE: &str = "\
使い方: doc-lint [--root <path>] [--all-style] [--] [FILES...]

  --root <path>  検査対象リポジトリのルート（省略時はカレントディレクトリ）
  --all-style    全ADRに文章・スタイルチェックを適用する
  FILES...       指定したADRだけに文章・スタイルチェックを適用する

構造・整合性チェックは、常に全ADRと docs/adr/README.md に適用する。
終了コード: 0は指摘なし、1は指摘あり、2は実行できなかったことを表す。";

/// 指摘がある場合の終了コード1と区別する。
const FAILURE: u8 = 2;

fn main() -> ExitCode {
    let options = match parse(std::env::args_os().skip(1)) {
        Ok(Some(options)) => options,
        Ok(None) => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Err(message) => {
            eprintln!("{message}\n\n{USAGE}");
            return ExitCode::from(FAILURE);
        }
    };
    let report = match doc_lint::lint(&options) {
        Ok(report) => report,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::from(FAILURE);
        }
    };

    for warning in &report.warnings {
        eprintln!("警告: {warning}");
    }
    let mut stdout = std::io::stdout().lock();
    for diagnostic in &report.diagnostics {
        // `head` などで出力先が閉じられた場合も、終了コードは指摘の有無で決める。
        if writeln!(stdout, "{diagnostic}").is_err() {
            break;
        }
    }
    if report.diagnostics.is_empty() {
        ExitCode::SUCCESS
    } else {
        eprintln!("指摘が{}件ある", report.diagnostics.len());
        ExitCode::FAILURE
    }
}

/// `--help` の場合は `None` を返す。
fn parse(mut args: impl Iterator<Item = OsString>) -> Result<Option<Options>, String> {
    let mut root = PathBuf::from(".");
    let mut all_style = false;
    let mut files = Vec::new();
    let mut options_ended = false;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--") if !options_ended => options_ended = true,
            Some("-h" | "--help") if !options_ended => return Ok(None),
            Some("--all-style") if !options_ended => all_style = true,
            Some("--root") if !options_ended => {
                root = args.next().ok_or("--root にはパスが必要である")?.into();
            }
            Some(option) if !options_ended && option.starts_with('-') => {
                return Err(format!("不明なオプション: {option}"));
            }
            _ => files.push(PathBuf::from(arg)),
        }
    }
    let style_target = if all_style {
        StyleTarget::All
    } else if files.is_empty() {
        StyleTarget::ChangedOrProposed
    } else {
        StyleTarget::Files(files)
    };
    Ok(Some(Options { root, style_target }))
}
