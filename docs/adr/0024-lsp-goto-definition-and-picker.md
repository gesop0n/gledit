# 0024: LSP定義ジャンプ（gd）のリクエスト前フラッシュ・3形式正規化・複数候補ピッカーを採用する

- ステータス: 採用
- 日付: 2027-01-01

## 背景

[0017](./0017-project-scope-jumps-and-jump-list.md)で座標系別の共通ジャンプ型 `TargetPosition::Utf16` とペイン単位の `JumpList`（`Ctrl+o` / `Ctrl+i`）を、[0020](./0020-lsp-process-and-jsonrpc-transport.md)で純同期 `LspManager` と UI 常駐 `LspHost` の双方向 JSON-RPC 基盤を、[0022](./0022-lsp-document-sync-and-reconnection.md)で `file://` URI 変換・UTF-16 同期・`flush_lsp_changes` によるリクエスト前同期を整備した。

Go・C++・Rust・Nix のコード読解と手書き編集で、カーソル位置のシンボルから `gd` で定義箇所へ移動し、複数候補があればキーボードのみで選択して `Ctrl+o` で戻れるようにするため、`textDocument/definition` の送信条件、応答正規化、複数候補 UI、エラー・タイムアウト通知の仕様を決める必要がある。なお、参照一覧（`gr`）・型定義・実装ジャンプ・ホバー（`K`）・補完は本ADRの対象外とする。

## 検討した選択肢

`textDocument/definition` の送信前条件と古い応答（stale）の破棄については次の2案を比較した。

- 案A（`gd` 実行時に `flush_lsp_changes(document)` で未送信 `didChange` を即時送信した直後にリクエストを送り、`RequestId` と要求時の `(pane, view, document, revision, head)` を保持して、応答前にカーソル移動・編集・タブ／ペイン切替・別 `gd` が起きたら応答を破棄する）: サーバーと本文バージョンが必ず一致し、応答遅延時に別作業中へ突然ジャンプする事故を防げる一方、待機中の定義要求状態を管理する必要がある。
- 案B（最新 `RequestId` のみで判定し、カーソル移動や編集後も応答が届いたらジャンプする）: 状態項目が少し減る一方、応答が遅れたときに別の場所を編集中でも突然ジャンプが起きて操作を妨げる。

レスポンス形式の正規化と座標変換については次の2案を比較した。

- 案A（`Location` / `Location[]` / `LocationLink[]` の 3 形式すべてを共通型へ正規化し、`LocationLink` は `targetSelectionRange.start`（未指定なら `targetRange.start`）を採用し、`path_from_file_uri` でローカルパスへ変換して重複を省き、既存の `open_at(path, TargetPosition::Utf16 { .. })` と `JumpList` へ渡す）: `gopls`・`clangd`・`rust-analyzer`・`nil` すべての応答形式に対応でき、`Ctrl+o` / `Ctrl+i` も自動連携する一方、3 形式のパース処理とテストが必要になる。
- 案B（`Location` / `Location[]` のみ対応し `LocationLink[]` は無視する）: パース分岐が減る一方、`LocationLink[]` を返すサーバー（`rust-analyzer` など）で定義ジャンプできない。

単一候補時と複数候補時の UI については次の2案を比較した。

- 案A（有効候補が 1 件なら即座に `open_at` でジャンプし、2 件以上なら既存ピッカー基盤の `Overlay` を拡張した定義候補ピッカー（`相対パス:行番号`＋絞り込み入力＋`Ctrl+j`/`Ctrl+k`/`Enter`/`Esc`、プレビューなし）を表示する）: `<Space>f` / `<Space>/` と操作が統一され、[0010](./0010-focus-routing-and-key-dispatch.md)のフォーカス優先順と `Esc` 復帰にそのまま収まる一方、ピッカー種別が 1 つ増える。
- 案B（複数候補時も常に先頭候補へ即ジャンプする）: UI 追加が不要な一方、インターフェース実装や同名オーバーロードで目的の定義を選べない。

未検出・未起動・非対応・タイムアウト時の通知については次の2案を比較した。

- 案A（候補 0 件・サーバー未設定／未準備・`definitionProvider` 非対応・エラー応答・5 秒タイムアウトをそれぞれステータスバーへ通知し、タイムアウト計時は UI 側 `BackgroundExecutor` の `TaskSlot` で行う）: `gd` が効かなかった原因が分かり、コアの純同期性も保てる一方、タイムアウト用の Effect / Event 経路が 1 つ増える。
- 案B（タイムアウトを設けず、未検出時も通知を出さない）: 実装量が少ない一方、サーバー応答待ちか未検出か判断できない。

## 決定

すべての論点で案Aを選ぶ。具体的な仕様は次の通りである。

- `gd` コマンドとリクエスト送信・stale 破棄:
  - Normal モードの `gd` を `EditorCommand::GoToDefinition` として解釈する。
  - 実行時に対象文書のサーバー状態と `capabilities.definitionProvider`（`bool` またはオブジェクト）を確認する。サーバー未設定なら `No language server for this buffer`、起動中・再起動中・ルート解決中なら `LSP: language server is not ready`、失敗・停止中なら失敗状態メッセージ、非対応なら `LSP: definition is not supported` をステータスバーへ表示する。
  - `Ready` かつ対応サーバーであれば、まず `flush_lsp_changes(document)` で未送信 `didChange` を即時送信し、現在のカーソル位置を [0004](./0004-text-buffer-and-positions.md)の UTF-16 `(line, character)` へ変換して `textDocument/definition` リクエストを送る。
  - `LspManager` に汎用クライアント発リクエスト送信（JSON-RPC `id` 採番・応答／エラー応答を `LspNotice` としてコアへ返す仕組み）を追加する。
  - コアは待機中の定義要求として `(request_id, server, generation, pane, view, document, revision, head)` を保持し、応答到着前に文書編集（`revision` 変化）・カーソル移動（`head` 変化）・ビュー／ペイン切替・文書閉鎖・モード変更・別の `gd` 実行が起きた場合は待機要求を取り消して古い応答を破棄する。
  - タイムアウト（5 秒）は `WorkspaceEffect::ScheduleLspRequestTimeout { request }`（専用 `TaskSlot`）で UI 側 `BackgroundExecutor` に計時させ、`WorkspaceEvent::LspRequestTimedOut { request }` で最新要求に一致する場合のみ待機要求を取り消して `LSP: definition timed out` を表示する。
- レスポンス正規化とジャンプ実行:
  - `null` は 0 件、`Location` は 1 件、`Location[]`・`LocationLink[]` は配列各要素を `DefinitionTarget { path: PathBuf, line: usize, utf16_col: usize }` へ正規化する（`LocationLink` は `targetSelectionRange.start`、なければ `targetRange.start`）。
  - `file://` URI は既存の `path_from_file_uri` でローカルパスへ変換し、非 `file://` や無効 URI を除外したうえで同一 `(path, line, utf16_col)` の重複を先着順で除く。
  - 0 件なら `No definition found` を表示する。
  - 1 件なら即座に既存の `open_at(path, TargetPosition::Utf16 { line, column: utf16_col })` を呼び出す（[0017](./0017-project-scope-jumps-and-jump-list.md)の `JumpList` へ元の位置が自動記録され、`Ctrl+o` / `Ctrl+i` で往復できる）。
- 複数候補選択ピッカー（`Overlay` 拡張）:
  - 有効候補が 2 件以上なら、既存の `Overlay` ピッカー基盤を拡張した定義候補ピッカーを開く（[0010](./0010-focus-routing-and-key-dispatch.md)準拠）。
  - 各行にはワークスペース相対パス（外なら絶対パス）と 1 始まりの行番号（`path:line`、長ければ既存 `fit_path` で省略）を表示し、プレビューペインは設けない。
  - 絞り込み入力、`Ctrl+j` / `Ctrl+k`（上下矢印）による候補移動、`Enter` による確定（`open_at` でジャンプしてピッカーを閉じる）、`Esc` によるキャンセルを既存ピッカーと同じ操作で提供する。

選んだ理由は、リクエスト前の同期フラッシュ・厳格な stale 破棄・3 形式正規化・既存 `open_at` / `JumpList` / ピッカー基盤の再利用により、主要 4 サーバーすべてで安全かつキーボード完結の定義ジャンプを実現できるためである。

他の選択肢を選ばなかった理由は次の通りである。

- 最新 `RequestId` のみで stale 判定する案: 応答遅延時に別作業中へ突然ジャンプが起きて操作を妨げるため。
- `Location` / `Location[]` のみ対応する案: `LocationLink[]` を返すサーバーで定義ジャンプできないため。
- 複数候補時に先頭候補へ即ジャンプする案: インターフェース実装や同名オーバーロードで目的の定義を選べないため。
- タイムアウトや未検出通知を省く案: `gd` が効かない原因がサーバー応答待ちか未検出か判別できないため。

## 影響

- `gopls`・`clangd`・`rust-analyzer`・`nil` で `gd` による定義ジャンプ、複数候補のキーボード選択、`Ctrl+o` / `Ctrl+i` による元の位置への往復が動作する。
- `LspManager` にクライアント発 JSON-RPC リクエスト基盤が整うため、将来のホバー（`K`）や参照一覧（`gr`）もそのまま拡張できる。
- 単一ジャンプ・複数候補ピッカー・3 形式正規化・カーソル移動や編集による stale 破棄・タイムアウト通知をすべて `gledit-core` の純同期テストで検証できる。
- 参照一覧（`gr`）・型定義・実装ジャンプ・ホバー（`K`）・補完は本ADRの対象外とする。
