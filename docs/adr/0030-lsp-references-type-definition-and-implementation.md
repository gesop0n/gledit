# 0030: LSP参照・型定義・実装ジャンプ（gr/gy/gI）と共通位置候補ピッカーを採用する

- ステータス: 採用
- 日付: 2027-01-01

## 背景

[0024](./0024-lsp-goto-definition-and-picker.md)で `gd`（定義ジャンプ）を、[0028](./0028-shared-lsp-cursor-requests-and-capabilities.md)でカーソル起点 LSP リクエストの単一待機管理（`PendingLspRequest`）と 5 能力の統一解析（`ServerCapabilities`）を整備した。

Go・C++・Rust・Nix のコード読解では、定義ジャンプに加えて参照箇所一覧（`gr`）・型定義（`gy`）・インターフェース実装（`gI`）の移動頻度が高い。ADR-0028 の共通管理と既存の定義候補ピッカーを拡張し、4 種の位置ジャンプを統一された操作感で提供する必要がある。なお、コール階層・インレイヒント・ピッカー内の本文プレビューペインは本ADRの対象外とする。

## 検討した選択肢

キー割り当てと `textDocument/references` の `includeDeclaration` については次の2案を比較した。

- 案A（Normal モードに `gr`（`references`、`includeDeclaration: true`）・`gy`（`typeDefinition`）・`gI`（`implementation`）を追加し、ADR-0028 の `request_at_cursor` へ接続する）: `gd` を含む `g` プレフィックス体系と一貫し、`includeDeclaration: true` により宣言位置と参照箇所を一覧上でまとめて確認できる一方、宣言行自身も常に結果に含まれる。
- 案B（`includeDeclaration: false` にする）: 宣言行が一覧に出ないため、宣言と利用箇所を一覧上で見比べにくい。

候補選択ピッカーの構成については次の2案を比較した。

- 案A（既存の定義候補ピッカーを汎用位置候補ピッカーへ一般化し、見出しを `Definitions` / `References` / `Type Definitions` / `Implementations` とする。既存の 3 形式正規化・重複除去・狭い幅での `fit_path` 省略を共用し、候補上限を 2,000 件とする）: UI とコアの実装重複を防ぎ、全ジャンプ種別で同じ操作・省略規則になる一方、既存ピッカーの名称と見出しを一般化する必要がある。
- 案B（種別ごとに個別の `Overlay` ピッカーを作る）: 実装とテストが重複し保守コストが増える。

単一候補時と 0 件時の挙動については次の2案を比較した。

- 案A（`gy`・`gI` は `gd` と同じく 1 件なら即座に `open_at` と `JumpList` 記録でジャンプし、2 件以上ならピッカーを開く。`gr` は参照一覧として 1 件でもピッカーを開く。0 件時は種別ごとの `No <kind> found` を表示する）: 宣言位置で `gr` を押して参照が自分自身 1 件だけのときも一覧で件数を確認でき、無反応に見えない一方、`gr` で 1 件しか参照がないときも `Enter` が 1 回必要になる。
- 案B（`gr` も 1 件なら無条件に即ジャンプする）: 宣言位置で `gr` を押して参照が自分自身 1 件だけの場合、カーソルが動かず参照 0 件なのか自分だけなのか分かりにくい。

## 決定

すべての論点で案Aを選ぶ。具体的な仕様は次の通りである。

- キー割り当てとリクエスト送信:
  - Normal モードの `gr` → `EditorCommand::GoToReferences`、`gy` → `EditorCommand::GoToTypeDefinition`、`gI` → `EditorCommand::GoToImplementation` を `vim.rs` に追加する（既存の `gd`・`gg`・`gt`・`gT` 等と干渉しない）。
  - いずれも ADR-0028 の `request_at_cursor(kind)` 共通パイプライン（直前要求の取り消し・能力確認・`flush_lsp_changes`・UTF-16 変換・5 秒タイムアウト・`Origin` / `is_idle()` による stale 破棄）を使う。
  - `LspRequestKind::References` 送信時は LSP 仕様に従い、`params` に `"context": { "includeDeclaration": true }` を含める。
  - サーバー非対応時は `LSP: references is not supported` / `LSP: type definition is not supported` / `LSP: implementation is not supported`（`LspRequestKind::label()` 基準）を通知する。
- レスポンス正規化と候補上限:
  - 既存の 3 形式正規化（`null`・`Location`・`Location[]`・`LocationLink[]`、`path_from_file_uri` 変換、無効 URI 除外、先着順重複除去）を 4 種別すべてで共用する。
  - 巨大プロジェクトでの `gr` に備え、保持する候補は先着 2,000 件で打ち切り、`truncated` 状態（`2000+` 等の件数表示）をピッカーへ伝える。
- 単一候補・複数候補・0 件時の振る舞い:
  - 0 件なら `No definition found` / `No references found` / `No type definition found` / `No implementation found` を表示する（`showing_save_error` を保護する）。
  - `Definition`・`TypeDefinition`・`Implementation` は 1 件なら即座に `open_at(path, TargetPosition::Utf16 { .. })`（`JumpList` 記録・保存エラー保護）でジャンプし、2 件以上なら位置候補ピッカーを開く。
  - `References` は 1 件以上であれば常に位置候補ピッカーを開く。
- 共通位置候補ピッカー（`Overlay`・`gledit-ui/src/picker.rs`）:
  - 既存の定義候補ピッカーを汎用位置候補ピッカー（見出し `Definitions` / `References` / `Type Definitions` / `Implementations`）へ一般化する。
  - 絞り込み入力、`Ctrl+j` / `Ctrl+k`（上下矢印）、`Enter` での `open_at` ジャンプ（`JumpList` 記録）、`Esc` キャンセル、狭いウィンドウ幅での `fit_path` 左側省略をすべて共用する。

選んだ理由は、ADR-0028 の共通要求管理と既存ピッカー基盤をそのまま活かすことで、`gd`・`gr`・`gy`・`gI` の 4 操作を一貫した操作感と安全な stale 破棄のもとで提供できるためである。

他の選択肢を選ばなかった理由は次の通りである。

- `includeDeclaration: false` にする案: 宣言と利用箇所を一覧上で見比べにくいため。
- 種別ごとに個別の `Overlay` ピッカーを作る案: 実装とテストが重複し保守コストが増えるため。
- `gr` も 1 件なら無条件に即ジャンプする案: 宣言位置で `gr` を押して参照が自分自身 1 件だけのとき画面が動かず分かりにくいため。

## 影響

- `gopls`・`clangd`・`rust-analyzer`・`nil` で `gd` に加えて `gr`（参照一覧）・`gy`（型定義）・`gI`（実装ジャンプ）が使え、いずれも `Ctrl+o` / `Ctrl+i` で元の位置へ往復できる。
- 共通位置候補ピッカーと 2,000 件上限が整うため、後続の診断一覧ピッカーとも表示方針を揃えやすい。
- `gr`/`gy`/`gI` のリクエスト送信・`includeDeclaration`・3 形式正規化・2,000 件上限・1 件時/複数件時/0 件時/非対応時/stale 破棄を `gledit-core` の純同期テストで検証し、E2E でモックサーバー経由の動作を検証できる。
- コール階層・インレイヒント・ピッカー内の本文プレビューペインは本ADRの対象外とする。
