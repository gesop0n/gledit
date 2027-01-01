# 0038: 固定文字列置換（:s / :%s）の確認操作・一括適用・1回Undo統合を採用する

- ステータス: 採用
- 日付: 2027-01-01

## 背景

[0036](./0036-literal-substitute-parser-and-matcher.md)で `:s` / `:%s` の構文解析と非同期全件照合エンジン（安全上限 100,000 件）を定めた。また、[0005](./0005-edit-transactions-and-history.md)で 1 コマンド 1 Undo トランザクション、[0009](./0009-async-effects-and-result-reconciliation.md)で stale 結果の破棄、[0010](./0010-focus-routing-and-key-dispatch.md)でフォーカス優先順と IME 境界、[0021](./0021-pane-tree-and-split-lifecycle.md)で別ペイン追従、[0022](./0022-lsp-document-sync-and-reconnection.md)で LSP 同期を定めている。

先行エンジンを `Workspace` と UI へ接続し、一括置換と `c` フラグの対話確認置換を 1 回の `u`（Undo）で安全に戻せる形で実用化するため、確認モードのフォーカス・キー操作、編集適用タイミング、stale 破棄と通知の仕様を定める必要がある。なお、複数ファイル横断の一括置換と正規表現置換は本ADRの対象外とし、Phase 5 以降で扱う。

## 検討した選択肢

`c` フラグ確認モードのフォーカス・キー操作・表示については次の 2 案を比較した。

- 案A（`Focus` に確認モード専用状態（`accepts_text_input() == false`、優先順は `CommandLine`・`Pane` より上）を設け、既存の検索ハイライト層で候補を強調する）: 日本語 IME がオンのままでも `y` / `n` / `a` / `q` / `Esc` が確実に動作し、既存の `ActiveSearchMatch` / `SearchMatch` 描画層を流用でき、確認中に通常編集が割り込んで一致位置が壊れる事態も防げる一方、確認中は通常編集や別ペイン操作を一旦止める必要がある。
- 案B（`PaneFocus::Editor` のまま内部フラグでキーを横取りする）: `Focus` 列挙型を増やさずに済む一方、[0010](./0010-focus-routing-and-key-dispatch.md)の「フォーカスから入力先が一意に決まる」原則が崩れ、判定漏れが起きやすい。

編集適用のタイミングと Undo 単位については次の 2 案を比較した。

- 案A（一括置換・`c` 確認置換とも、確定時に採用された範囲を後ろのバイト範囲から 1 つのトランザクションで一括適用する）: 確認中に後続一致のバイト範囲がずれず、採用 0 件終了時の履歴汚染や異常終了時の未コミット状態が起きず、1 回の `u` でまとめて元に戻せる一方、`c` 確認中に `y` を押した直後は確定するまで本文テキスト自体は書き換わらない。
- 案B（`c` 確認中に `y` を押すたびに 1 件ずつ本文へ適用し、1 つのトランザクションを開いたままにする）: `y` を押した瞬間に本文が書き換わる一方、置換前後の長さ差に合わせて後続の未判定一致オフセットを毎回再計算する必要があり、途中で外部再読み込み等が起きた際のロールバック処理も複雑になる。

非同期照合中・確認中の stale 破棄と完了件数通知については次の 2 案を比較した。

- 案A（`RequestId`・`DocumentId`・`DocumentRevision` の 3 点で照合し、不一致や外部変更・文書編集・再読み込み・タブ閉鎖・作業ディレクトリ切替時は即座に破棄・中断する）: [0009](./0009-async-effects-and-result-reconciliation.md)の stale 破棄原則と完全に一致し、古いオフセットで本文を破壊する事故を防げる一方、照合待ち中に編集すると置換が取り消され再実行が必要になる。
- 案B（照合完了時に `DocumentRevision` が変わっていたら自動で再照合し直す）: 照合中に編集しても自動でやり直される一方、外部再読み込み後に意図しない内容へ置換が発動する危険があり、[0009](./0009-async-effects-and-result-reconciliation.md)の原則と反する。

## 決定

すべての論点で案Aを選ぶ。具体的な仕様は次の通りである。

- 非同期照合の開始と stale 破棄（`gledit-core/src/workspace/substitute.rs` 等）:
  - `:s` / `:%s` 実行時、構文エラーまたは範囲解決エラーなら照合を開始せずエラーメッセージをステータスバーへ表示する（`showing_save_error` 保護）。
  - 正常な置換コマンドならアクティブ文書の現在 `DocumentId`・`DocumentRevision`・`TextSnapshot` に対して `WorkspaceEffect::FindSubstituteMatches`（`TaskSlot::Substitute`、`AtomicBool` キャンセル付き）を発行する。新しい置換実行時は前の照合をキャンセルする。
  - `WorkspaceEvent::SubstituteMatchesFound` 受信時、`RequestId`・`DocumentId`・`DocumentRevision` のいずれかが一致しない場合、または対象文書がすでに閉じている場合は結果を破棄する。
  - 結果が 0 件一致なら `Pattern not found: <pattern>`、上限超過なら `Too many matches (limit: 100000); substitution aborted` を表示して終了する。
- `c` フラグ確認モードのフォーカス・キー操作・表示（`gledit-core`・`gledit-ui`）:
  - `Focus` へ `ConfirmSubstitute`（または同等の専用状態）を追加し、優先順は `Overlay` > `ConfirmSubstitute` > `CommandLine` > `Pane`、`accepts_text_input()` は `false` とする（[0006](./0006-vim-model-ime-and-mouse-boundary.md)・[0010](./0010-focus-routing-and-key-dispatch.md)）。
  - `c` フラグありの照合結果が 1 件以上あれば確認セッションを開始し、現在候補を `ActiveSearchMatch`、残りの未判定候補を `SearchMatch` として `Decorations` へ供給し、現在候補が見えるよう自動スクロールする。
  - 確認中のキー操作は次の通りとする。
    - `y`: 現在候補を採用して次の候補へ進む（末尾なら適用して終了）。
    - `n`: 現在候補をスキップして次の候補へ進む（末尾なら採用済み分を適用して終了）。
    - `a`: 現在候補と残り全候補を採用し、採用済み分をまとめて適用して終了する。
    - `q` / `Esc`: 残りをスキップし、そこまでに `y` で採用済みの分だけを適用して終了する（採用 0 件なら本文を変更せず終了する）。
  - ステータスバーには `Replace with '<replacement>'? (y/n/a/q) [current/total]`（長文は表示幅で省略）を表示する。
  - 確認中に外部再読み込み・文書変更・対象タブ閉鎖・作業ディレクトリ切替・オーバーレイ起動が発生した場合は確認セッションを即座に破棄し、部分適用を行わない。
- 一括適用と 1 回 Undo 統合（`gledit-core`）:
  - `c` なしの一括置換は照合完了直後に全一致を、`c` ありの確認置換は確定時に採用済みの一致だけを、後ろのバイト範囲から降順に 1 つの `begin_transaction()`〜`commit_transaction()` で適用する（[0005](./0005-edit-transactions-and-history.md)）。
  - 適用前に元位置を `JumpList` へ記録し、適用後は最後に置換した位置（先頭バイト）へカーソルを移動する。
  - `Document` の既存トランザクションと `record_splice` 経路を通すことで、別ペインのカーソル・スクロール追従（[0021](./0021-pane-tree-and-split-lifecycle.md)）、構文ハイライト再解析（[0015](./0015-tree-sitter-syntax-highlighting.md)）、診断位置追従（[0025](./0025-lsp-diagnostics-underline-and-navigation.md)）、LSP `didChange` 同期（[0022](./0022-lsp-document-sync-and-reconnection.md)）、および 1 回の `u` による完全 Undo をすべて満たす。
  - 適用完了時はステータスバーへ `<N> substitutions on <M> lines`（単数形 `1 substitution on 1 line` 等、採用 0 件終了時は `0 substitutions`）を表示する（`showing_save_error` 保護）。

選んだ理由は、確認中の採用記録と確定時の後ろからの一括トランザクション適用・専用非 IME フォーカス・3 点 stale 照合を組み合わせることで、日本語 IME 併用時の誤入力や途中破損を防ぎながら 1 回の Undo で安全に戻せる置換体験を実現できるためである。

他の選択肢を選ばなかった理由は次の通りである。

- `PaneFocus::Editor` のまま内部フラグでキーを横取りする案: [0010](./0010-focus-routing-and-key-dispatch.md)のフォーカス一元管理原則が崩れ、判定漏れが起きやすいため。
- `y` のたびに 1 件ずつ本文へ適用する案: 後続一致のバイト範囲再計算と途中異常時のロールバック処理が複雑になるため。
- `DocumentRevision` 不一致時に自動で再照合し直す案: 外部再読み込み後に意図しない内容へ置換が発動する危険があり、[0009](./0009-async-effects-and-result-reconciliation.md)の原則と反するため。

## 影響

- `:s/old/new/g`・`:%s/old/new/gc` 等による一括置換と対話確認置換が、日本語 IME オン時や複数ペイン表示中でも安全に動作し、1 回の `u` でまとめて元に戻せる。
- 一括置換・`c` 確認操作（`y`/`n`/`a`/`q`/`Esc`）・1 回 Undo・別ペイン/診断/LSP 追従・stale 結果破棄・確認中の外部再読み込み中断を `gledit-core` の純同期テストで検証し、確認ハイライトとステータス表示を E2E で検証できる。
- 複数ファイル横断の一括置換と正規表現置換は本ADRの対象外とする。
