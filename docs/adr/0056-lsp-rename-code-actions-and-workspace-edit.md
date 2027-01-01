# 0056: LSPリネーム（<Space>rn）・コードアクション（<Space>ca）とWorkspaceEdit変換を採用する

- ステータス: 採用
- 日付: 2027-01-01

## 背景

[0020](./0020-lsp-process-and-jsonrpc-transport.md)でLSP状態機械を、[0025](./0025-lsp-diagnostics-underline-and-navigation.md)で診断保持を、[0051](./0051-multi-file-text-edit-plan-and-safe-apply.md)で多ファイルテキスト編集計画と安全適用基盤を、[0052](./0052-lsp-request-scopes-and-capabilities.md)で編集系LSPスコープと`rename`・`code_action`の構造化能力保持を定めた。

現在、LSP機能は定義ジャンプ・参照検索・ホバー・シンボル検索の閲覧系に留まり、複数ファイルにまたがるシンボル名変更（`<Space>rn`）や診断のクイックフィックス（`<Space>ca`）が実行できない。LSPサーバーが返す`WorkspaceEdit`は`changes`と`documentChanges`の2形式があり、ファイル作成や外部コマンド実行を伴う応答も混在する。安全性を維持しながらリネームとコードアクションを統合する仕様を定める必要がある。なお、ファイル作成・削除・リネーム（`ResourceOperation`）および`workspace/executeCommand`の実行は本ADRの対象外とする。

## 検討した選択肢

`WorkspaceEdit`の適用経路と未対応操作の扱いについては次の2案を比較した。

- 案A（`prepareRename`・`rename`・`codeAction`（`codeAction/resolve`対応）を実装し、`WorkspaceEdit`の両形式を[0051](./0051-multi-file-text-edit-plan-and-safe-apply.md)の`MultiFileEditPlan`へ変換してプレビュー確認後に適用する。テキスト編集のみに対応し、`ResourceOperation`・`edit`と`command`の同時返却・`workspace/executeCommand`は拒否通知する）: 外部変更検知・一時ファイル事前準備・文書ごとの1回Undoをすべて共用でき、意図しない外部コマンド実行も防げる。一方、ファイル移動を伴うリファクタリングやコマンド専用アクションは現段階では使えない。
- 案B（`WorkspaceEdit`専用の書き換え処理を新設して即時適用し、`command`も`workspace/executeCommand`で自動実行する）: 応答をそのまま適用できる。しかし、[0051](./0051-multi-file-text-edit-plan-and-safe-apply.md)と検証ロジックが二重化し、サーバーが返す任意コマンドの実行リスクと部分失敗時のデータ破損リスクが高まる。

## 決定

案Aを選ぶ。具体的な仕様は次の通りである。

- クライアント能力宣言と要求スコープ:
  - `initialize`のクライアント能力へ`textDocument.rename.prepareSupport: true`、`textDocument.codeAction`の`codeActionLiteralSupport`および`resolveSupport`（`edit`解決）を宣言する。
  - リネームとコードアクションの要求はすべて[0052](./0052-lsp-request-scopes-and-capabilities.md)の編集系スコープ（`LspRequestSlot::Edit`）で管理し、本文変更・フォーカス移動・保存中競合で自動失効させる。
- リネーム（`<Space>rn`）の操作フロー:
  - Normalモードの本文フォーカス中に`<Space>rn`を押すと、稼働中サーバーと`rename`対応を確認する。未対応や未起動なら理由を通知する。
  - サーバーが`prepare_provider`に対応していれば先に`textDocument/prepareRename`を送信する。リネーム不可の応答なら中止して通知し、取得したプレースホルダを初期値としてコマンドライン入力を開く。非対応時はカーソル位置の単語を初期値とする。
  - ユーザーが新しい名前を確定すると（空文字または旧名と同一なら中止）、`textDocument/rename`を送信する。IME未確定中は送信しない。
- コードアクション（`<Space>ca`）の操作フロー:
  - NormalまたはVisualモードの本文フォーカス中に`<Space>ca`を押すと、カーソル位置または選択範囲に重なる診断を添えて`textDocument/codeAction`を送信する。
  - 応答が0件なら`No code actions available`を通知する。1件以上なら[0041](./0041-popup-and-picker-semantic-styling.md)の共通ピッカーUIでタイトルと種別（`quickfix`/`refactor`等）を一覧表示する。
  - 選択した候補に`edit`がなく`resolve_provider`対応なら`codeAction/resolve`を送信して`edit`を解決する。`command`のみの候補、または`edit`と`command`の両方を持つ候補は安全のため拒否通知する。
- `WorkspaceEdit`変換とプレビュー適用:
  - `changes`および`documentChanges`のテキスト編集（`TextDocumentEdit`）をLSPプロジェクトルート（[0017](./0017-project-scope-jumps-and-jump-list.md)）基準の`SourceEdits::Utf16`へ変換し、[0051](./0051-multi-file-text-edit-plan-and-safe-apply.md)の`plan_multi_file_edit`へ渡す。
  - `documentChanges`内に`CreateFile`・`RenameFile`・`DeleteFile`（`ResourceOperation`）が含まれる場合、または`TextDocumentEdit`の`version`が開いている文書のLSPバージョンと不一致な場合は計画全体を拒否する。
  - 計画が成立したら対象ファイル数・変更件数・未オープンファイル有無（`u`不可の注記）をプレビュー確認し、ユーザーの確定後に[0051](./0051-multi-file-text-edit-plan-and-safe-apply.md)で安全適用する。

選んだ理由は、既存の安全適用基盤と編集系LSPスコープを活かし、データ破損や意図しない外部コマンド実行を防ぎながら実用的なリネームとクイックフィックスを提供できるためである。

他の選択肢を選ばなかった理由は次の通りである。

- `WorkspaceEdit`を専用処理で直接適用し`command`も自動実行する案: 検証処理が二重化し、外部コマンド実行や途中失敗による破壊リスクが大きいため。

## 影響

- `gopls`・`rust-analyzer`・`clangd`などで`<Space>rn`による安全なプロジェクト横断リネームと、`<Space>ca`によるクイックフィックスが使えるようになる。
- 開いている文書は文書ごとに1回Undoで戻せ、未オープンファイルはプレビュー確認後にアトミック保存される。
- `ResourceOperation`によるファイル作成・削除・移動、および`workspace/executeCommand`の実行は本ADRの対象外とする。
