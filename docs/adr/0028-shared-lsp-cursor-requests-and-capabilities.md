# 0028: カーソル起点LSPリクエストの単一待機管理とサーバー能力保持の共通化を採用する

- ステータス: 採用
- 日付: 2027-01-01

## 背景

[0020](./0020-lsp-process-and-jsonrpc-transport.md)で `LspManager` に汎用 JSON-RPC 通信基盤を、[0022](./0022-lsp-document-sync-and-reconnection.md)で文書同期と `flush_lsp_changes` を、[0024](./0024-lsp-goto-definition-and-picker.md)で `gd`（`textDocument/definition`）を導入した。現在、`LspManager` のリクエスト送信と応答待ち自体は汎用化されている一方、`Workspace` 側のサーバー能力判定・待機要求保持・応答振り分け・タイムアウト管理は定義ジャンプ専用になっている。

後続の参照・型定義・実装ジャンプ（`gr`・`gy`・`gI`）およびホバー表示（`K`）を個別実装すると、`gd` の応答待ち中に `K` や `gr` を押した際の応答取り違え・タイムアウト消失・stale 破棄漏れが起きる。これらを防ぐため、カーソル位置から起動する LSP リクエストの共通管理とサーバー能力保持を先行整備する必要がある。なお、Insert モード補完用の要求管理・`WorkspaceEdit`・サーバー発 `workspace/applyEdit` は本ADRの対象外とする。

## 検討した選択肢

カーソル起点リクエストの同時実行ポリシーについては次の2案を比較した。

- 案A（`gd`・`gr`・`gy`・`gI`・`K` 等のカーソル起点リクエストは共通の `PendingLspRequest` として同時に 1 件だけ保持し、新しい要求が来たら直前の待機要求を取り消して `LspManager::forget_request` で破棄する）: 既存の単一 `TaskSlot::LspRequestTimeout`（5 秒）をそのまま維持でき、応答の取り違えや遅延操作の競合が原理的に起きない一方、同時に複数種のカーソル起点要求を並走させることはできない。
- 案B（要求種別ごとに別々の待機スロットと別々のタイムアウト `TaskSlot` を持つ）: 複数要求を並走できる一方、`gd` と `K` を連続入力したときに古い方の応答が後から画面を書き換える競合制御が複雑になる。

`initialize` 応答から解析するサーバー能力の保持構造については次の2案を比較した。

- 案A（`ServerCapabilities` 構造体へ `sync: TextDocumentSync` とともに `definition`・`references`・`type_definition`・`implementation`・`hover` の対応可否をまとめて解析・保持し、`LspRequestKind` ごとの判定メソッドに統一する）: 後続機能が能力チェックを重複実装せずに済み、テストも 1 か所へ集約できる一方、初期実装で未接続の能力フィールドを先に保持する。
- 案B（各機能が `initialize` 応答の生 JSON `Value` を都度参照する）: 能力構造体のフィールドが減る一方、LSP の `bool` / `Object` 判定が各モジュールへ分散する。

待機管理と応答処理の共通化境界については次の2案を比較した。

- 案A（既存の `workspace/definition.rs` から待機管理・事前 `flush_lsp_changes`・`Origin` / `is_idle()` / サーバー世代照合・5 秒タイムアウト・エラー／未準備通知を共通モジュール `workspace/lsp_request.rs` へ抽出し、応答ペイロードの反映だけを `LspRequestKind` ごとに振り分ける）: 既存の `gd` 振る舞いを維持したまま後続の `gr`/`gy`/`gI`/`K` の実装重複とファイル競合を最小化できる一方、既存定義ジャンプの内部構造を整理する必要がある。
- 案B（`definition.rs` をそのまま残し、新機能ごとに待機・取り消し・タイムアウトを個別実装する）: 既存ファイルの変更が少ない一方、同じ stale 破棄漏れや保存エラー保護漏れが機能ごとに再発しやすい。

## 決定

すべての論点で案Aを選ぶ。具体的な仕様は次の通りである。

- サーバー能力の統一解析と保持（`gledit-core/src/lsp.rs`・`sync.rs`）:
  - `ServerCapabilities` に `sync: TextDocumentSync` および `definition: bool`・`references: bool`・`type_definition: bool`・`implementation: bool`・`hover: bool` を持たせる。
  - 各プロバイダ能力は LSP 仕様に従い、JSON が `Value::Bool(true)` または `Value::Object(_)` のとき対応（`true`）、それ以外（未指定・`false`・`null`）は非対応（`false`）と解析する。
- カーソル起点リクエストの単一待機管理（`gledit-core/src/workspace/lsp_request.rs`）:
  - 要求種別を表す `LspRequestKind`（初期は `Definition` を実行対象とし、後続 Wave で `References`・`TypeDefinition`・`Implementation`・`Hover` を追加できる構成）と、共通の待機状態 `PendingLspRequest { request, server, generation, kind, origin }` を導入する。
  - `Workspace` はカーソル起点の待機要求を同時に 1 件だけ保持する。新しい要求を開始するときは直前の待機要求を必ず取り消し、`LspManager::forget_request` でクライアント側待機表からも削除する。
  - 要求送信の共通手順は次の順序に統一する:
    1. 直前の待機要求を取り消し、`interrupt_pending_open()` と `sync_language_servers()` を実行する。
    2. 対象文書のサーバー状態と `LspRequestKind` に対応する能力を確認し、未設定・未準備・失敗・非対応なら保存エラー保護（`showing_save_error`）を保ちつつステータス通知して終了する。
    3. `flush_lsp_changes(origin.document)` で未送信 `didChange` を即時送信し、現在カーソルの UTF-16 `(line, character)` を生成して `LspManager::request` を発行する。
    4. `PendingLspRequest` を登録し、`WorkspaceEffect::ScheduleLspRequestTimeout { request }`（既存 `TaskSlot::LspRequestTimeout`・5 秒）を発行する。
  - stale 破棄と応答振り分け:
    - 編集・カーソル移動・ビュー／ペイン切替・文書閉鎖・モード変更・オーバーレイ／Git ビュー／ファイルツリー起動・履歴移動・オープン開始・サーバー世代交代を検知したら待機要求を取り消す（サーバー停止・再起動時は `LSP_NOT_READY` を既存メッセージがない場合のみ表示）。
    - `Workspace::on_lsp_response` および `on_lsp_request_timed_out` は待機中の `PendingLspRequest` と `(request, server, generation)` および `is_idle()` / `origin` を照合し、一致した場合のみ `kind` に応じたハンドラへ渡す（エラー応答・タイムアウトは `kind` の表示名を使って通知し、`showing_save_error` 中は上書きしない）。
- 既存 `gd` との互換:
  - 既存の `gd`（[0024](./0024-lsp-goto-definition-and-picker.md)）の公開振る舞い・メッセージ・テストをすべて維持したまま、新しい共通管理の上で動作させる。

選んだ理由は、カーソル起点の LSP 要求を単一待機・単一能力表・単一タイムアウト経路へ集約することで、後続の `gr`/`gy`/`gI`/`K` を追加しても応答取り違えや stale 破棄漏れが起きず、並行 Worktree での変更競合も抑えられるためである。

他の選択肢を選ばなかった理由は次の通りである。

- 要求種別ごとに別々の待機スロットとタイムアウトスロットを持つ案: 連続入力時に古い応答が後から画面を書き換える競合制御が複雑になるため。
- 各機能が `initialize` 応答の生 JSON を都度参照する案: 能力判定のパース処理が各モジュールへ分散するため。
- 新機能ごとに待機・取り消し・タイムアウトを個別実装する案: 同じ stale 破棄漏れや保存エラー保護漏れが機能ごとに再発しやすいため。

## 影響

- `gd` が共通のカーソル起点リクエスト管理の上で動作し、Wave 2（`gr`/`gy`/`gI`）と Wave 3（`K` ホバー）はそれぞれの要求種別・パラメータ・応答ハンドラを追加するだけで安全に実装できる。
- `ServerCapabilities` の 5 種別解析、待機要求の上書き取り消し、stale 破棄、エラー・タイムアウト通知を `gledit-core` の純同期テストで一括検証できる。
- Insert モード補完用の要求管理・`WorkspaceEdit`・サーバー発 `workspace/applyEdit` は本ADRの対象外とする。
