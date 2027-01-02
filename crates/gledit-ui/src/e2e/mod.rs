//! GPUI のヘッドレス Metal レンダラと実 CoreText を使った UI E2E テスト。
//!
//! Nix サンドボックスや GPU なしの環境で普段の `cargo test` を壊さないよう、
//! `--features e2e` 指定時のみコンパイルし `#[ignore]` で明示実行する。
//! 環境変数 `GLEDIT_E2E_SCREENSHOT_DIR` を指定すると描画結果の PNG を保存する。

mod command_env;
mod completion;
mod config;
mod editor;
mod git;
mod harness;
mod history;
mod lsp;
mod lsp_info;
mod open;
mod panes;
mod picker;
mod replace;
mod substitute;
mod titlebar;
mod tree;

/// ヘッドレス Metal E2E シナリオを macOS メインスレッド上で順に実行する。
pub fn run_all() {
    // 配列は実行順に並べる。同じモジュールでも実行順が離れるシナリオは、別の配列に分ける。
    let groups = [
        editor::SCENARIOS,
        git::SCENARIOS,
        config::SCENARIOS,
        editor::JUMP_SCENARIOS,
        panes::SCENARIOS,
        lsp::SCENARIOS,
        lsp_info::SCENARIOS,
        completion::SCENARIOS,
        command_env::SCENARIOS,
        picker::GREP_SCENARIOS,
        open::URL_SCENARIOS,
        tree::SCENARIOS,
        open::DIALOG_SCENARIOS,
        picker::DIAGNOSTICS_SCENARIOS,
        git::HUNK_SCENARIOS,
        substitute::SCENARIOS,
        replace::SCENARIOS,
        history::SCENARIOS,
        titlebar::SCENARIOS,
    ];

    for (name, case) in groups.into_iter().flatten() {
        eprint!("e2e::{name} ... ");
        case();
        eprintln!("ok");
    }
}
