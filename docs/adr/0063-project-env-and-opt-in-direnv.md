# 0063: オプトインdirenvによるプロジェクト別外部コマンド環境解決を採用する

- ステータス: 採用
- 日付: 2027-01-02

## 背景

[0027](./0027-gui-launch-path-and-command-env.md)で、CLI起動時は親環境を維持し、FinderやSpotlightからのGUI直接起動時はログインシェルの`PATH`を非同期取得してLSP・Git・フォーマッタへ共通適用する仕組みを定めた。

一方で、Nixの`flake.nix`と`.envrc`（`use flake`）を組み合わせたリポジトリでは、`rust-analyzer`・`gopls`・`gofmt`・`rustfmt`などのツールがログインシェルのグローバル`PATH`には入っておらず、プロジェクトごとの`direnv`環境の中にだけ存在する。現在のGleditはGUI起動や別ディレクトリからのファイルオープン時にプロジェクト単位で`direnv`を再評価しないため、該当リポジトリのLSPやフォーマッタが未検出になる。安全性を損なわずにプロジェクト別の`direnv`環境を取り込む仕様を定める必要がある。なお、`config.toml`による任意の環境変数個別上書きとGit CLIへの`direnv`適用は本ADRの対象外とする。

## 検討した選択肢

プロジェクト別の`direnv`環境取得の有効化方針と適用範囲については次の3案を比較した。

- 案A（`config.toml`の`[env].direnv`を既定`false`のオプトインとし、有効かつ`.envrc`が存在するプロジェクトルートに対してのみ非同期で`direnv export json`を実行し、LSPとフォーマッタへ適用する。`direnv allow`は自動実行せず、未許可の`.envrc`は基本環境へフォールバックする）: 意図しないリポジトリで外部コマンドを実行するリスクを抑えつつ、許可済みの`direnv`環境にある`rust-analyzer`や`gofmt`をGUI起動からでも自動で解決できる。また、変数の削除（JSONの`null`値）も正確に反映できる。一方、ルート別の環境キャッシュとタイムアウト制御が必要になる。
- 案B（`.envrc`があれば既定で常に`direnv export json`を実行する）: 設定なしで動く。しかし、信頼していないリポジトリを開いただけで`direnv`が起動し、起動遅延やエラー通知が不要な環境にも波及する。
- 案C（`direnv`連携を入れず、利用者へ常にシェルから`gle`を起動してもらう）: 実装が増えない。しかし、Finder・Spotlight・T3 Codeから開いたときにNix開発シェル内のLSPやフォーマッタを使えない課題が残る。

## 決定

案Aを選ぶ。具体的な仕様は次の通りである。

- 設定とオプトイン原則:
  - `config.toml`に`[env]`セクションを追加し、`direnv = false`（既定値）を設ける。`direnv = true`のときのみプロジェクト別の`direnv`評価を有効にする。
  - セキュリティ原則として、Gleditは`direnv allow`を自動実行しない。利用者が事前に端末で許可した`.envrc`のみを評価対象とし、未許可・失敗・タイムアウト時は基本の`CommandEnv`（[0027](./0027-gui-launch-path-and-command-env.md)）へフォールバックする。
- 非同期評価・適用順・キャッシュ:
  - 環境解決は、(1) CLI親環境またはGUIログインシェル環境（[0027](./0027-gui-launch-path-and-command-env.md)）を確定し、(2) `[env].direnv = true`かつ対象ルートか祖先に`.envrc`があるときに`direnv export json`を非同期実行する。
  - `direnv`のタイムアウトは5秒とし、超過時はプロセスを強制終了して回収する。解決後、必要に応じて[0061](./0061-lsp-diagnostics-info-and-nix-bundle.md)のNix同梱パスを末尾補完する。
  - `direnv export json`が返したJSONオブジェクトについて、文字列値は上書き、`null`値は該当環境変数の削除としてルート専用の`CommandEnv`へ反映する（`std::env::set_var`は使用しない）。
  - 評価結果はプロジェクトルートごとにキャッシュし、`:reload-config`と`:lsp-restart`でキャッシュを破棄して再評価する。
  - 適用対象はLSPサーバー起動とフォーマッタ実行（`:fmt`・`format_on_save`）とする。Git CLIはブランチ表示や差分更新の応答性を保つため基本の`CommandEnv`のまま維持する。
- 診断と純同期コアの維持:
  - 環境の取得元（`cli`・`login shell`・`direnv`・`direnv fallback`）と`direnv`の失敗理由は[0061](./0061-lsp-diagnostics-info-and-nix-bundle.md)の`:lsp-info`で確認できるようにする。
  - 環境解決とプロセス実行はすべて`gledit-ui`に閉じ込め、`gledit-core`の純同期性（[0009](./0009-async-effects-and-result-reconciliation.md)）を維持する。

選んだ理由は、オプトインと未許可`.envrc`の安全フォールバックでセキュリティを守りながら、Nix＋`direnv`環境でのLSPとフォーマッタをGUI起動や別ディレクトリオープンでも確実に利用できるようにするためである。

他の選択肢を選ばなかった理由は次の通りである。

- 既定で常に`direnv`を実行する案: 意図しないリポジトリでの実行や不要な遅延・エラー通知が全利用者へ波及するため。
- 常にシェル起動を前提とする案: FinderやT3 Codeから開いたときにプロジェクト固有のLSPとフォーマッタが見つからない課題が解消しないため。

## 影響

- `[env].direnv = true`を設定すれば、`nix develop`（`.envrc`）内にだけ導入した`rust-analyzer`・`gopls`・`rustfmt`・`gofmt`をGUI起動や別リポジトリ移動後でも自動で利用できる。
- 未許可の`.envrc`や`direnv`未導入環境でも安全に基本環境へフォールバックし、状態は`:lsp-info`で確認できる。
- `config.toml`による任意の環境変数個別上書きと、Git CLIへの`direnv`適用は本ADRの対象外とする。
