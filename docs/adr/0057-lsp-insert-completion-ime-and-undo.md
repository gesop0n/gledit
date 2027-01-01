# 0057: InsertモードLSP補完と日本語IME・Undo・ポップアップ制御を採用する

- ステータス: 採用
- 日付: 2027-01-01

## 背景

[0005](./0005-edit-transactions-and-history.md)でInsertモードの1回UndoとIME未確定文字の分離を、[0006](./0006-vim-model-ime-and-mouse-boundary.md)でIME経路とキー境界を、[0010](./0010-focus-routing-and-key-dispatch.md)で段階的`Esc`復帰と単一IME窓口を、[0052](./0052-lsp-request-scopes-and-capabilities.md)でInsert補完スコープと`trigger_characters`・`resolve_provider`保持を定めた。

現在、InsertモードでLSPの入力補完（`textDocument/completion`）を利用できない。しかし、補完UIを既存のモーダルピッカーと同じ仕組みで作ると本文フォーカスが奪われ、連続タイプや日本語IMEの変換確定が壊れる。また、macOSでは`Ctrl+Space`が入力ソース切替ショートカットと競合する環境があり、スニペット記法（`$1`・`${1:foo}`）をそのまま本文へ挿入すると壊れたコードが残る。日本語IMEとUndo整合性を完全に保ちながらInsert補完を提供する仕様を定める必要がある。なお、複数タブストップを巡回するスニペット展開エンジンや自動インポート以外の複雑な`command`実行は本ADRの対象外とする。

## 検討した選択肢

補完ポップアップのフォーカス管理・IME連携・スニペット扱いについては次の2案を比較した。

- 案A（InsertモードかつIME未確定文字なしのときのみ、トリガー文字・`Ctrl+Space`・`Ctrl+n`で補完を要求する。補完ポップアップは本文フォーカスを保つ専用オーバーレイとし、IME変換開始で即座に閉じて`$/cancelRequest`を送る。`Esc`は1回目で補完閉鎖・2回目でNormal復帰とし、確定と`additionalTextEdits`は進行中のInsert 1回Undoへ統合し、スニペットはプレーン展開する）: 連続入力と日本語IMEの候補選択を一切妨げず、補完確定後の`u`も1回のInsert操作として自然に戻る。macOSで`Ctrl+Space`がOSに奪われても`Ctrl+n`で確実に呼び出せる。一方、本文フォーカス維持の専用オーバーレイ描画とスニペット簡易展開の実装が必要になる。
- 案B（既存のピッカーオーバーレイを流用してフォーカスを移し、スニペット文字列を加工せずそのまま本文へ挿入する）: 既存UIを流用できる。しかし、タイプ継続や日本語IME変換と衝突し、生の`$0`や`${1:arg}`が本文へ残ってコードが壊れる。

## 決定

案Aを選ぶ。具体的な仕様は次の通りである。

- 起動条件とキー入力（`input.rs`拡張含む）:
  - Insertモードかつ本文フォーカスかつIME未確定文字（preedit）がない状態でのみ動作する。
  - 自動起動は、サーバーの`completion.trigger_characters`に含まれる文字の入力時に実行する。
  - 手動起動は`Ctrl+Space`（`crates/gledit-ui/src/input.rs`へ`"space"`のキー変換を追加）およびmacOSの入力切替と競合しない代替キー`Ctrl+n`とする。
  - 要求は[0052](./0052-lsp-request-scopes-and-capabilities.md)のInsert補完スコープ（`LspRequestSlot::Completion`）で管理し、直前の`didChange`をフラッシュしたうえで送信する。
- 日本語IME保護とポップアップ制御:
  - 補完ポップアップは本文フォーカスを維持する専用オーバーレイとし、カーソル位置基準（[0032](./0032-readonly-popup-and-lsp-hover.md)のアンカー計算を共用）で描画する。候補の配色とコントラストは[0040](./0040-ui-design-system-chrome-and-motion.md)および[0041](./0041-popup-and-picker-semantic-styling.md)に従い、Mocha・Latte両方で4.5:1以上を満たす。
  - IME未確定変換が始まった時点（preedit発生）で、表示中の補完ポップアップを即座に閉じ、待機中の要求へ`$/cancelRequest`を送信する。未確定変換中は`Tab`・`Enter`・`Ctrl+n`・`Ctrl+p`・`↑`・`↓`・`Esc`を一切横取りしない。
  - 補完表示中の操作は、`↓`/`Ctrl+n`で次候補、`↑`/`Ctrl+p`で前候補、`Tab`/`Enter`で確定とする。通常の文字入力や`Backspace`は本文へそのまま通しつつ候補を再絞り込み（または再要求・閉鎖）する。
  - 段階的`Esc`: 補完表示中に`Esc`を押すと補完だけを閉じてInsertモードを継続する。次の`Esc`でNormalモードへ戻る。
- 候補の確定・スニペット展開・Undo統合:
  - 確定時に`completionItem/resolve`対応かつ詳細や`additionalTextEdits`の解決が必要な場合は解決してから適用する（待機中に本文やカーソルが変われば破棄する）。
  - 適用する文字列は`textEdit`（`InsertReplaceEdit`は`insert`範囲を使用）を優先し、なければ`insertText`、それもなければ`label`を用いる。
  - `insertTextFormat == 2`（Snippet）の候補は、タブストップ（`$1`・`$0`）やプレースホルダ（`${1:default}`）をプレーンテキストへ安全に展開し、生のLSPスニペット構文を本文へ残さない。
  - 確定テキストの置換と`additionalTextEdits`（自動インポート等）は、UTF-16境界を厳密検証したうえで進行中のInsertトランザクションへ統合し、Normal復帰後の`u`1回でまとめて元に戻せるようにする。

選んだ理由は、日本語IMEの快適さとVimの1回Undo契約を一切損なわず、macOS環境でも確実に使えるLSP補完を実現できるためである。

他の選択肢を選ばなかった理由は次の通りである。

- 既存ピッカーを流用してスニペットをそのまま挿入する案: Insertの連続入力とIME変換が破綻し、未展開のスニペット記号が本文を壊すため。

## 影響

- `gopls`・`rust-analyzer`・`clangd`などでInsertモード中にトリガー文字・`Ctrl+Space`・`Ctrl+n`から軽快に補完できる。
- 日本語入力の変換候補選択と衝突せず、補完確定後の`u`で自動インポートを含めて1回で元に戻せる。
- タブストップ間を`Tab`で移動し続ける対話型スニペットセッションは本ADRの対象外とする。
