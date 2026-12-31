# 0020: 純同期LSP状態機械とUI常駐プロセス管理による双方向JSON-RPC基盤を採用する

- ステータス: 採用
- 日付: 2026-12-31

## 背景

[0003](./0003-core-ui-separation.md)で `gledit-core` の GPUI 非依存、[0009](./0009-async-effects-and-result-reconciliation.md)で純同期の Effect / Event 駆動とバックグラウンド実行、[0017](./0017-project-scope-jumps-and-jump-list.md)で言語ごとの LSP プロジェクトルート解決規則、[0018](./0018-user-config-and-language-settings.md)で `config.toml` の `[languages.<id>].lsp` 設定を定めた。

Go（`gopls`）・C++（`clangd`）・Rust（`rust-analyzer`）・Nix（`nil`）等の言語サーバーと接続するには、従来のワンショット型 `WorkspaceEffect`（1 要求に対して 1 完了イベント）と異なり、常駐プロセスとの双方向 JSON-RPC（`Content-Length` フレーミング、リクエスト・レスポンス・サーバー通知・サーバー発リクエスト、クラッシュ再起動）を安全に扱う基盤が必要である。なお、本ADRは [0009](./0009-async-effects-and-result-reconciliation.md) を置き換えるものではなく、常駐双方向チャネル向けの Effect / Event 契約を追加する。

## 検討した選択肢

コアと UI の Effect / Event 境界については次の2案を比較した。

- 案A（`gledit-core` に純同期の LSP セッション状態機械と JSON-RPC 型を置き、`gledit-ui` が常駐プロセスと stdio 読み書きを管理する）: `gledit-core` は `serde_json` によるメッセージ表現・フレーミング処理・状態機械のみを持ち、`WorkspaceEffect::Lsp(LspCommand)` で起動・送信・停止を指示し、`gledit-ui` から `WorkspaceEvent::Lsp(LspEvent)` を受け取る。[0003](./0003-core-ui-separation.md)・[0009](./0009-async-effects-and-result-reconciliation.md) の純同期コアを維持したままハンドシェイク・世代照合・サーバー発リクエスト応答・再起動上限をすべて純同期テストで検証できる一方、`gledit-core` に `serde_json` 依存が増える。
- 案B（外部 LSP クライアントごと `gledit-ui` に置き、高レベルイベントだけコアへ渡す）: コアに JSON-RPC 型を持たずに済む一方、状態機械や世代照合が UI 層へ漏れ、純 Rust テストが書けなくなる。

サーバーの起動単位・世代管理・終了・クラッシュ再起動方針については次の2案を比較した。

- 案A（「言語キー × LSP プロジェクトルート」ごとに遅延起動し、`ServerGeneration(u64)` で世代照合、終了時は `shutdown` / `exit`、クラッシュ時は短時間 3 回まで自動再起動する）: モノレポの複数ルートで衝突せず、再起動直後の古いメッセージ混入や無限再起動ループを防げる一方、言語×ルート単位の管理テーブルと世代管理が必要になる。
- 案B（言語ごとにワークスペース全体で 1 プロセス固定にし、クラッシュ時は再起動しない）: 管理テーブルが単純な一方、モノレポの別プロジェクトルートを扱えず、一時的なクラッシュのたびに再起動が必要になる。

サーバー発の通知・リクエストへの最小応答ルールについては次の2案を比較した。

- 案A（`workspace/configuration`・`client/registerCapability`・`window/workDoneProgress/create` 等へ最小正常応答し、未対応リクエストには `-32601 MethodNotFound` を返す）: `gopls`・`clangd`・`rust-analyzer`・`nil` で初期化直後の応答待ちハングを防げる一方、最小応答ハンドラのテーブルを保守する必要がある。
- 案B（サーバー発リクエストをすべて無視する）: 実装量が減る一方、`workspace/configuration` 等の応答待ちで `gopls` や `rust-analyzer` が停止・エラーになる。

言語サーバー未導入・起動失敗時のフォールバックについては次の2案を比較した。

- 案A（編集を妨げず、その「言語 × ルート」の自動再起動を抑止してステータスバーへ 1 回だけ案内し、`:lsp-restart` または `:reload-config` で再試行可能にする）: 未導入言語のファイルを開くたびにエラーが連発するのを防ぎつつ、導入・設定変更後に即座に接続できる一方、抑止状態と `:lsp-restart` コマンドの管理が必要になる。
- 案B（ファイルを開くたびに起動を再試行して毎回エラーを表示する）: 抑止状態の管理が不要な一方、未導入言語でタブを開くたびにステータスバーがエラーで埋まる。

## 決定

すべての論点で案Aを選ぶ。具体的な仕様は次の通りである。

- コア／UI 間の常駐通信契約（ADR-0009 拡張）:
  - `gledit-core` はプロセス・スレッド・非同期ランタイムを持たず、`serde_json` を使った JSON-RPC 2.0 メッセージ型・`Content-Length` フレーミングエンコード／デコード・純同期の `LspManager` 状態機械を提供する。
  - `WorkspaceEffect::ResolveLspRoot { request, document, language, path }`（文書パスから [0017](./0017-project-scope-jumps-and-jump-list.md) のマーカー規則でルートを非同期解決）および `WorkspaceEffect::Lsp(LspCommand)`（`StartServer { server, generation, program, args, root }` / `SendMessage { server, generation, message }` / `StopServer { server, generation }`）を定義する。`WorkspaceEffect::run()` は常駐プロセスを起動しない（`Lsp` コマンドは `None` を返す）。
  - `gledit-ui` は `LspHost` でサーバーごとに子プロセス・stdin 送信チャネル・stdout 読み取りループ（`Content-Length` パース）・stderr 読み捨て（パイプ詰まり防止）を管理し、`WorkspaceEvent::Lsp(LspEvent)`（`Started` / `Message` / `Exited` / `StartFailed`）を UI スレッドへ返す。
- 起動単位・世代管理・ライフサイクル:
  - サーバー識別キーは `(language_key, root_path)` とし、既定コマンドは `go` → `gopls`、`cpp` → `clangd`、`rust` → `rust-analyzer`、`nix` → `nil` とする（[0018](./0018-user-config-and-language-settings.md) の `config.toml` で上書き・`enabled = false` 無効化が可能）。
  - 起動ごとに単調増加する `ServerGeneration(u64)` を割り当て、古い世代の `LspEvent` はすべて破棄する。
  - 状態遷移は `Starting` → `Initializing`（`initialize` 送信・応答受信で `initialized` 通知送信）→ `Ready` → `Stopping`（`shutdown` 応答後に `exit` 通知、タイムアウトで強制終了）→ `Stopped` / `Failed` とする。
  - 該当 `(language_key, root_path)` を参照するタブが開かれたときに遅延起動し、参照タブが 0 になったときおよびアプリ終了時に停止する。予期しないクラッシュ時は直近の短時間（例: 60 秒以内）で 3 回まで再起動し、上限超過時は `Failed` として停止・ステータスバー通知する。
- サーバー発リクエスト・通知の最小応答:
  - `workspace/configuration` → 要求された `items` と同数の `null` 配列で正常応答する。
  - `client/registerCapability` / `client/unregisterCapability` / `window/workDoneProgress/create` → `null` で正常応答する。
  - その他のサーバー発リクエスト → JSON-RPC エラー `-32601`（`MethodNotFound`）を返す。
  - `window/showMessage`（Error / Warning）→ ステータスバーへ表示する。`textDocument/publishDiagnostics` は後続 Issue 向けの内部フックへ渡し、現段階では安全に受理する。未知の通知は無視する。
- 未導入・失敗時のフォールバックと再接続:
  - 実行ファイル未検出（`ENOENT`）や起動失敗時はその `(language_key, root_path)` を `Failed` にして自動再起動を抑止し、ステータスバーへ 1 回だけ案内を表示する。
  - `:lsp-restart` コマンドまたは `:reload-config`（該当言語の LSP 設定が変わった場合）で抑止を解除し、現在のアクティブ言語サーバーを再起動できる。

選んだ理由は、純同期コアと UI 非同期実行の原則を崩さずに、後続の LSP 文書同期・診断下線・`gd` 定義ジャンプが安全に載る常駐 JSON-RPC 基盤を確立できるためである。

他の選択肢を選ばなかった理由は次の通りである。

- 外部 LSP クライアントごと `gledit-ui` に置く案: 状態機械や世代照合が UI 層へ漏れ、純 Rust テストが書けなくなるため。
- 言語ごとに 1 プロセス固定・再起動なし案: モノレポの複数プロジェクトルートを扱えず、一時的なクラッシュでも再起動が必要になるため。
- サーバー発リクエストを無視する案: `workspace/configuration` 等の応答待ちで `gopls` や `rust-analyzer` が停止・エラーになるため。
- 毎回起動を再試行する案: サーバー未導入言語でタブを開くたびにステータスバーがエラーで埋まるため。

## 影響

- `gopls`・`clangd`・`rust-analyzer`・`nil` との起動・`initialize`/`initialized`・サーバー発リクエスト応答・クリーン終了・クラッシュ再起動上限が安定して動作し、後続の文書同期・診断・`gd` 定義ジャンプへそのまま接続できる。
- `gledit-core` に `serde_json` を追加するため、実装時は `nix build` で Nix サンドボックスビルドの通過を必ず検証する。
- `didOpen` / `didChange` / `didSave` / `didClose` による文書同期、診断下線描画、定義ジャンプ、ホバー、補完は本ADRの対象外とし、後続の LSP Issue で段階的に扱う。
