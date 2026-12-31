# 0022: サーバー能力に応じたインクリメンタルLSP文書同期・デバウンス送信・Ready時再同期を採用する

- ステータス: 採用
- 日付: 2027-01-01

## 背景

[0004](./0004-text-buffer-and-positions.md)で UTF-16 位置変換、[0005](./0005-edit-transactions-and-history.md)で `AppliedEdit` による編集履歴と IME 未確定文字の本文分離、[0020](./0020-lsp-process-and-jsonrpc-transport.md)で純同期 `LspManager` と UI 常駐 `LspHost` による双方向 JSON-RPC 基盤を定めた。

後続の LSP 診断下線描画と定義ジャンプ（`gd`）を正確かつ低遅延に動かすため、Gledit の文書編集・外部再読み込み・`:fmt`・Undo/Redo・`:w`・タブ閉鎖・サーバークラッシュ再起動と、LSP の `didOpen` / `didChange` / `didSave` / `didClose` および文書バージョン番号を破綻なく同期する仕様を決める必要がある。なお、本ADRは [0020](./0020-lsp-process-and-jsonrpc-transport.md) の上に文書同期プロトコルを積み上げるものであり、診断表示や定義ジャンプ自体は後続 Issue で扱う。

## 検討した選択肢

`didChange` の同期方式とバージョン管理については次の2案を比較した。

- 案A（`initialize` 応答の `capabilities.textDocumentSync` を判定し、インクリメンタル対応なら UTF-16 範囲のインクリメンタル `didChange`、未対応ならフルテキスト `didChange` へフォールバックする）: `gopls`・`clangd`・`rust-analyzer`・`nil` すべてで大きなファイルでも低遅延に同期でき、フル同期専用サーバーでも安全に動く一方、編集前後の UTF-16 範囲変換とサーバー能力判定が必要になる。
- 案B（常にフルテキスト同期のみを送る）: UTF-16 範囲変換が不要な一方、大きなファイルで入力のたびに全文を JSON 送信するため遅延と負荷が高くなる。

デバウンスとリクエスト前のフラッシュ順序保証については次の2案を比較した。

- 案A（連続編集中の `didChange` は 80ms 程度のデバウンスでまとめて送り、`didSave`・`didClose`・将来のリクエスト直前には未送信変更を即時フラッシュする）: 入力中の送信回数を抑えつつ `didChange` → `didSave` / リクエストの順序を厳密に保て、タイマーも UI 側へ分離してコアの純同期性を維持できる一方、デバウンス用の Effect / Event が 1 経路増える。
- 案B（編集のたびに毎回即時 `didChange` を送る）: デバウンス用タイマーが不要な一方、連続入力で 1 文字ごとにサーバー再解析が走り負荷が増える。

再読み込み・`:fmt`・Undo/Redo・名前変更・閉鎖時の同期手順については次の2案を比較した。

- 案A（Undo/Redo・`:fmt` は通常の編集差分 `didChange`、外部再読み込みはフルテキスト置換 `didChange`、`:w <new_path>` は旧 URI を `didClose` して新 URI を `didOpen`、保存完了は `didSave`、文書の最後のビュー閉鎖時のみ `didClose` とする）: すべての操作経路で本文とサーバーの状態が一致し、画面分割（同一文書の複数ビュー）とも整合する一方、境界ケースのテストを丁寧に書く必要がある。
- 案B（外部再読み込みや `:fmt` では毎回 `didClose` → `didOpen` で開き直す）: フルテキスト置換の分岐が減る一方、`didClose` で一時的に診断が消えてちらつき、サーバーキャッシュも失われやすい。

`Ready` 遷移時およびクラッシュ再起動時の再同期手順については次の2案を比較した。

- 案A（サーバーが `Ready` へ遷移した時点で、その `(language_key, root_path)` に属する開いている全名前付き文書を最新本文で `didOpen` 自動送信し、それ以前の未送信変更キューをクリアする）: 初回起動・クラッシュ自動再起動・`:lsp-restart` がすべて同一ロジックへ統一され、再接続後に診断や定義ジャンプが即座に復活する一方、`Ready` 遷移時に該当言語のタブ数分の `didOpen` がまとめて送られる。
- 案B（再起動時はアクティブタブのみ `didOpen` し、非表示タブは切替時に `didOpen` する）: 再起動直後の送信量が最小な一方、非表示タブの未保存編集がサーバーから見えずファイル間の定義ジャンプや診断が不整合になる。

## 決定

すべての論点で案Aを選ぶ。具体的な仕様は次の通りである。

- `file://` URI 変換とサーバー能力判定:
  - `gledit-core/src/lsp/uri.rs` に、絶対パスと `file://` URI を相互変換（パーセントエンコード・デコード含む）する純粋関数を置き、日本語や空白を含むパスでも有効な URI を生成する。
  - `initialize` 応答の `capabilities.textDocumentSync`（数値形式 `0 | 1 | 2` とオブジェクト形式 `{ openClose, change, save }` の両方）をパースし、`change == 2` ならインクリメンタル同期、`change == 1` ならフルテキスト同期、`change == 0` なら変更通知なしとする。`save` 設定（`bool` または `{ includeText }`）も保持する。
- インクリメンタル `didChange` とバージョン管理:
  - 文書ごとに LSP 同期状態（`uri`、`language_id`、`version: i32`、`opened_generation: Option<(LspServerId, ServerGeneration)>`、`pending_changes: Vec<LspContentChange>`、`pending_full: bool`）を管理する。
  - 文書編集（通常編集・Insert 確定・Undo/Redo・`:fmt`）の適用時、編集直前の `TextBuffer` から `AppliedEdit` の開始・旧終端を [0004](./0004-text-buffer-and-positions.md) の UTF-16 `(line, character)` へ変換した `LspContentChange` を `pending_changes` へ積む。IME 未確定文字（`Composition`）は `Document` へ入らないため送信しない。
  - 外部再読み込み（`FileReloaded`）時は `pending_changes` を破棄して `pending_full = true` とし、次回のフラッシュで全文置換の `didChange` を送る。
  - `didChange` 送信ごとに `version` を 1 増やし、サーバーがフル同期のみ対応の場合は `pending_changes` の代わりに全文 1 件の `contentChanges` を送る。
- デバウンスとリクエスト前フラッシュ（ADR-0009 準拠）:
  - 編集で未送信変更が積まれたとき、`WorkspaceEffect::ScheduleLspSync { request, document }`（`TaskSlot::LspSync(DocumentId)`）を発行する。`gledit-ui` は `BackgroundExecutor` 上で 80ms 待機して `WorkspaceEvent::LspSyncDue { request, document }` を返し、最新 `RequestId` のときのみ `flush_lsp_changes(document)` を実行する。
  - `didSave`・`didClose` および後続の定義ジャンプ等の LSP リクエスト送信直前には、デバウンスを待たず同期的に `flush_lsp_changes(document)` を呼んで未送信 `didChange` を先に送信する。
- ライフサイクル同期と `Ready` 時再同期:
  - サーバーが `Ready` へ遷移したとき、および `Ready` 状態のサーバーへ新しい名前付き文書が紐づいたとき、最新本文（未保存編集を含む現在バッファ内容）・`version = 1` で `textDocument/didOpen` を送信し、それ以前の未送信変更をクリアする（初回起動・クラッシュ再起動・`:lsp-restart` すべてで共通）。
  - 保存完了（`FileSaved`）時: 名前や言語が変わった（無名バッファの初回保存や `:w` 別名保存で自身のパスが変わった）場合は旧 URI の `didClose` 後に新しいサーバー・URI へ `didOpen` する。自身のファイル保存なら、未送信 `didChange` をフラッシュした後にサーバー能力に応じて `textDocument/didSave` を送る。
  - 文書破棄（最後のビュー閉鎖）時: 未送信変更を破棄して `textDocument/didClose` を送り、サーバーの参照タブが 0 になれば [0020](./0020-lsp-process-and-jsonrpc-transport.md) の停止手順へ進む。

選んだ理由は、インクリメンタル UTF-16 同期・デバウンス・リクエスト前フラッシュ・`Ready` 時全タブ再 `didOpen` を純同期コアへ集約することで、大きなファイルでも低遅延を保ちつつ、あらゆる編集・再起動経路でエディタと LSP サーバーの食い違いを防げるためである。

他の選択肢を選ばなかった理由は次の通りである。

- 常にフルテキスト同期のみを送る案: 大きなファイルで入力のたびに全文を JSON 送信するため遅延と負荷が高くなるため。
- 編集ごとにデバウンスなしで即時送信する案: 連続入力で 1 文字ごとにサーバー再解析が走り負荷が増えるため。
- 再読み込みや `:fmt` で `didClose` → `didOpen` する案: 一時的に診断が消えてちらつき、サーバーキャッシュも失われやすいため。
- 再起動時にアクティブタブだけ `didOpen` する案: 非表示タブの未保存編集がサーバーから見えず、ファイル間の定義ジャンプや診断が不整合になるため。

## 影響

- `gopls`・`clangd`・`rust-analyzer`・`nil` に対して、オープン・インクリメンタル編集・Undo/Redo・`:fmt`・外部再読み込み・保存・閉鎖・クラッシュ再起動のすべてで本文バージョンが一致する。
- `file://` URI 変換と `flush_lsp_changes` 基盤が整うため、後続の Issue #19（診断描画）と Issue #20（`gd` 定義ジャンプ）をそのまま積み上げられる。
- `didOpen` / `didChange`（UTF-16 サロゲートペア・日本語・CRLF 含む）/ `didSave` / `didClose` / デバウンス / リクエスト前フラッシュ / 再起動再同期をすべて `gledit-core` の純同期テストで検証できる。
- 診断の保持・表示、定義ジャンプ、ホバー、補完は本ADRの対象外とし、後続 Issue で扱う。
