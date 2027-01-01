# 0052: LSPリクエスト対象範囲の拡張と詳細なサーバー能力保持を採用する

- ステータス: 採用
- 日付: 2027-01-01

## 背景

[0020](./0020-lsp-process-and-jsonrpc-transport.md)でLSP状態機械を、[0028](./0028-shared-lsp-cursor-requests-and-capabilities.md)でカーソル起点リクエストの単一待機管理と能力保持を、[0045](./0045-document-lsp-requests-and-symbol-picker.md)で文書単位リクエストの分離を定めた。

現在、`workspace/lsp_request`はNormalモードかつオーバーレイ非表示を前提とする`is_idle()`で応答の有効性を判定し、`ServerCapabilities`も大半を真偽値のみで保持している。しかし、Phase 6で追加するワークスペースシンボル検索・Insert補完・リネーム・コードアクションはこの単一前提に収まらない。ピッカー表示中の再送信やIME変換なし条件、`prepareProvider`やトリガー文字の保持に対応するため、要求種別ごとの有効条件と詳細なサーバー能力表現を定める必要がある。なお、複数同時常駐する別種LSPリクエストの複雑なパイプライン化は本ADRの対象外とする。

## 検討した選択肢

LSPリクエストの有効条件とサーバー能力の管理構造については次の2案を比較した。

- 案A（要求種別ごとに有効スコープと失効・キャンセル規則を分離する。`ServerCapabilities`には`prepareProvider`・トリガー文字・resolve可否などの構造化情報を保持する）: ピッカー表示中の`workspace/symbol`やInsertモードの`completion`を本来の状態条件で自然に扱える。新機能ごとに既存Normalリクエストの失効規則を壊す恐れも少ない。一方、スコープごとのキャンセル遷移を明示的に設計する必要がある。
- 案B（既存の`is_idle()`にモードやオーバーレイ別の例外条件を積み増し、能力は真偽値フラグの追加だけで済ませる）: 初期の変更量は少ない。しかし、ピッカー中・Insert中・IME変換中の境界が条件分岐だらけになり、トリガー文字や`prepareProvider`の有無も表現できない。

## 決定

案Aを選ぶ。具体的な仕様は次の通りである。

- 要求スコープの分離と失効・キャンセル規則:
  - 既存のNormalカーソル起点（`gd`/`gr`/`gy`/`gI`/`K`）および文書単位（`<Space>s`）に加え、次の3スコープを`lsp_request/scope.rs`で明示的に定義する。
    - ワークスペース検索スコープ: シンボルピッカーが開いている間だけ有効とする。検索語変更に伴う新規要求で前の要求へ`$/cancelRequest`を送信し、世代番号で古い応答を破棄する。ピッカー閉鎖や作業ディレクトリ切替で失効する。
    - Insert補完スコープ: InsertモードかつIME未確定文字がない間だけ有効とする。文字入力・カーソル移動・Normal復帰・IME変換開始で前の要求をキャンセルし、古い世代の応答を破棄する。
    - 編集系スコープ（リネーム・コードアクション）: 要求開始時の文書・ビュー・`DocumentRevision`一致を必須とし、本文変更・フォーカス移動・保存中競合で失効する。
  - 各スコープの独立性を保ち、Insert補完やピッカー検索の待機状態が既存のNormal単一待機と誤干渉しない構造とする。
- `ServerCapabilities`の構造化拡張:
  - `workspace_symbol: bool`（`workspaceSymbolProvider`の`true`またはオブジェクト判定）を追加する。
  - `rename`を構造化し、対応可否に加えて`prepare_provider: bool`を保持する。
  - `code_action`を構造化し、対応可否に加えて`resolve_provider: bool`を保持する。
  - `completion`を構造化し、対応可否に加えて`trigger_characters: Vec<String>`と`resolve_provider: bool`を保持する。
  - 既存の要求前`didChange`フラッシュ、タイムアウト、サーバー世代不一致時の破棄、未対応時の明示通知は引き続き共通基盤で扱う。

選んだ理由は、Phase 6Aのワークスペースシンボル検索とPhase 6Bのリネーム・コードアクション・Insert補完を、条件分岐の肥大化なく一貫したキャンセル・失効規則の上へ構築できるためである。

他の選択肢を選ばなかった理由は次の通りである。

- 既存の`is_idle()`へ例外分岐を積み増す案: ピッカー・Insert・IMEの境界が崩れやすく、補完トリガー文字や`prepareProvider`などの構造化能力も保持できないため。

## 影響

- [0053](./0053-workspace-symbol-picker.md)の`<Space>S`およびPhase 6Bのリネーム・コードアクション・補完が共通の能力判定とキャンセル基盤を利用できる。
- `gledit-core`の純同期テストで、スコープ別の失効・`$/cancelRequest`発行・能力パースを網羅的に検証できる。
- 複数LSPサーバーへの同時ファンアウト集約は本ADRの対象外とする。
