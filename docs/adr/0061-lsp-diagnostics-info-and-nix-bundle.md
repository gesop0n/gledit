# 0061: :lsp-info起動診断とNix選択式LSP同梱パッケージを採用する

- ステータス: 採用
- 日付: 2027-01-02

## 背景

[0018](./0018-user-config-and-language-settings.md)と[0020](./0020-lsp-process-and-jsonrpc-transport.md)でGo（`gopls`）・C/C++（`clangd`）・Rust（`rust-analyzer`）・Nix（`nil`）の組み込みLSP起動設定を定め、[0027](./0027-gui-launch-path-and-command-env.md)でFinder起動時のログインシェル`PATH`解決を導入した。また、[0032](./0032-readonly-popup-and-lsp-hover.md)で本文フォーカスを維持する読み取り専用ポップアップを定めた。

現在、LSPサーバーの起動に失敗したときや期待する機能が動かないときに、どの言語キー・プロジェクトルート・実行ファイル・環境取得元・サーバー能力が使われているかをエディタ内で確認する手段がない。また、Zedのように導入直後から`rust-analyzer`や`gopls`を使いたい場面がある一方、GleditはNix Flakeで配布する軽量エディタであり、無断のネットワークダウンロードや標準パッケージの肥大化は避けたい。LSPの起動診断コマンドとNixでの選択式バイナリ供給方式を定める必要がある。なお、対応言語プリセットの追加（TypeScript・Python等）と自動ダウンロード機能は本ADRの対象外とする。

## 検討した選択肢

LSPバイナリの標準供給方式については次の3案を比較した。

- 案A（標準の`packages.gle`は軽量なまま維持し、`flake.nix`に主要LSPを同梱する選択式パッケージ`packages.gle-with-lsp`を追加する。同梱ツールは`PATH`の末尾へ追加し、利用者の`nix develop`・`rustup`・Homebrew環境を常に優先する。あわせてエディタ内へ`:lsp-info`診断ポップアップを追加する）: 標準パッケージのサイズとビルド依存を増やさず、すぐ使いたい利用者にはNixの再現性を保った同梱版を提供できる。プロジェクト固有ツールチェーンとの競合も防げる。一方、標準`packages.gle`単体では各LSPの事前導入が必要になる。
- 案B（Zedのように実行ファイル未検出時にGitHub Releases等からバイナリを自動ダウンロードしてローカルへキャッシュする）: 導入手順が最小になる。しかし、配布元の検証・更新・オフライン環境対応・macOS署名・ツールチェーンとのバージョン不整合への保守負担が大きい。
- 案C（標準の`packages.gle`へ常に`rust-analyzer`・`gopls`・`clangd`・`nil`を同梱する）: パッケージ選択が不要になる。しかし、使わない言語の巨大ツールチェーンまで依存に含まれ、Nixのビルド時間とクロージャサイズが大きく膨らむ。

## 決定

案Aを選ぶ。具体的な仕様は次の通りである。

- `:lsp-info`診断ポップアップ:
  - Exコマンド`:lsp-info`を追加し、現在のアクティブ文書に対するLSP状態を[0032](./0032-readonly-popup-and-lsp-hover.md)の読み取り専用ポップアップで表示する（本文フォーカス維持、`Esc`または移動・編集で閉じる）。
  - 表示項目は言語キー・解決済みLSPプロジェクトルート・設定コマンドと選択された実行ファイルパス・起動状態（`Starting`・`Ready`・`Stopped`・未設定）とする。
  - あわせて直近の失敗理由・環境の取得元・サーバー対応機能一覧（補完・定義・参照・ホバー・シンボル・リネーム・コードアクション）・未検出時の導入と`:lsp-restart`案内を表示する。
  - 実行ファイルの解決状況や環境取得元の情報は`gledit-ui`側からイベントでコアへ通知し、コアの純同期性（[0009](./0009-async-effects-and-result-reconciliation.md)）を維持する。
- Nix選択式パッケージ（`packages.gle-with-lsp`）:
  - `flake.nix`の`packages.gle`（および`packages.default`）は従来どおり外部LSPを同梱しない軽量構成を維持する。
  - `packages.gle-with-lsp`（および対応する`apps.gle-with-lsp`・overlay属性）を追加し、`makeWrapper`の`--suffix PATH`で`rust-analyzer`・`gopls`・`clangd`・`nil`のバイナリパスを既存`PATH`の末尾へ補完する。
  - `PATH`末尾への追加により、`nix develop`・`direnv`・`rustup`・Homebrew等で利用者が用意したプロジェクト固有のLSPバイナリが常に優先され、存在しない場合のみ同梱バイナリへフォールバックする。
  - `README.md`に`packages.gle-with-lsp`とHome Managerでの導入例、およびRust/Go本体のツールチェーンが別途必要な旨を記載する。

選んだ理由は、Nix Flakeの再現性と標準パッケージの軽量性を損なわずに、`rust-analyzer`や`gopls`を導入直後から使える導線とトラブル診断手段を揃えられるためである。

他の選択肢を選ばなかった理由は次の通りである。

- Zed風の自動ダウンロード案: 配布元検証・キャッシュ更新・オフライン動作・`rustup`/Nixとのバージョン不整合への対応負担が大きいため。
- 標準`packages.gle`への常時同梱案: 利用しない言語のツールチェーンまで必須依存となり、軽量エディタの配布サイズとビルド時間が膨らむため。

## 影響

- `:lsp-info`でLSPが動かない原因（`PATH`未検出・ルート誤認・機能非対応など）をエディタ内で即座に診断できる。
- `packages.gle-with-lsp`を選べば追加設定なしで`rust-analyzer`・`gopls`・`clangd`・`nil`が動作し、プロジェクト固有の環境があるときはそちらが優先される。
- `flake.nix`を変更するため、実装時は`nix build .#gle`と`nix build .#gle-with-lsp`の両方の通過を確認する。
- 5言語目以降の既定LSPプリセット拡張と自動ダウンロードは本ADRの対象外とする。
