# 0005: 編集操作をトランザクションと差分履歴で管理し、IME未確定文字を本文から分離する

- ステータス: 採用
- 日付: 2026-12-31

## 背景

[0003](./0003-core-ui-separation.md)で `Document` が本文・編集履歴・`DocumentRevision`・保存済み状態を持つ責務を決め、[0004](./0004-text-buffer-and-positions.md)で `TextBuffer`（`crop`）と位置型・`Selection` を決めた。次に、本文の変更をどの単位で適用し、Undo / Redo・ドットリピート（`.`）・IME未確定文字・保存済み判定をどう整合させるかを決める必要がある。

例えばVimの `ciw` → 日本語入力 → `Esc` のように複数の変更が連続する操作では、`u`（Undo）1回で元の単語へ戻り、変換途中の未確定文字が履歴へ混ざらず、将来の `.`（ドットリピート）やLSP・`tree-sitter` への差分通知とも破綻しない構造が求められる。

## 検討した選択肢

編集単位については次の2案を比較した。

- 案A（`TextEdit` ＋ `Transaction`）: 最小変更を `TextEdit { range, new_text }` とし、Insertモード1回分や1コマンドを1つの `Transaction` としてまとめる。
- 案B（都度書き換え＋時間間隔マージ）: 文字入力ごとに直接書き換え、一定時間でUndoをまとめる。

Undo / Redoの保持方式については次の3案を比較した。

- 案A（差分ベースの線形スタック）: 各トランザクションの順方向・逆方向の `TextEdit` と前後 `Selection` を線形スタックで持つ。
- 案B（`TextSnapshot` 丸ごと保存）: `crop::Rope` の O(1) クローンを履歴スタックへ積む。
- 案C（最初からUndo Tree）: 履歴を木構造で持ち、Undo後の別枝もすべて残す。

IME未確定文字の扱いについては、「`Document` 本文に入れず別の `Composition` 状態として保持する案」と「変換中も `TextBuffer` へ直接書き込み履歴から除外する案」を比較した。

## 決定

次の構成を選ぶ。

- 編集単位: すべての文書変更を `TextEdit` と `Transaction` へ統一する。Insertモードの開始から終了、または1つの編集コマンドを1トランザクションとして確定する。
- Undo / Redo: 差分（Delta）ベースの線形スタックを `EditHistory` に閉じ込めて実装する。各履歴状態には一意の `HistoryNodeId` を付け、将来のUndo Tree拡張時に `EditHistory` 内部だけを木構造へ差し替えられる形にしておく。
- ドットリピート（`.`）との分離: `Document` の履歴は具体的なバイト差分（Undo / Redo用）だけを持ち、将来のドットリピートに必要な抽象コマンドと確定入力は `VimState` 側へ分離する。
- IME未確定文字の分離: 変換中の未確定文字列は `Document` の本文へ入れず、別の `Composition` 状態として保持する。確定した文字列だけをトランザクションとして `Document` へ書き込む。
- 保存済み判定と `DocumentRevision` の分離: 非同期タスクの古い結果を破棄するための `DocumentRevision` はUndo / Redoでも単調増加させ、保存済み判定（`is_dirty`）は保存時点の `HistoryNodeId` との一致で判定する。

選んだ理由は、Vimの1操作を1回のUndoとして扱え、変更差分をそのまま将来の `tree-sitter` やLSPの `didChange` へ渡せるためである。また、未確定文字を本文から分離することで、変換キャンセル時に本文・履歴・`is_dirty`・`DocumentRevision` が汚れない。

他の選択肢を選ばなかった理由は次の通りである。

- 時間間隔マージ: Vimの「Insertモード1回分＝1 Undo」「`ciw`＝1 Undo」という操作感と噛み合わないため。
- `TextSnapshot` 丸ごと保存: Undo / Redo時に変更されたバイト範囲の差分が出ず、将来の構文解析やLSP同期で再計算や全文再送信が増えるため。
- 初期段階からのUndo Tree: AtCoder等で別案へ戻れる利点はあるが、分岐をたどる操作やノード管理まで最初から作ると最小エディタの完成が遅れるため、今後の拡張スコープとする。
- `TextBuffer` への未確定文字の直接書き込み: 変換キャンセル時の復元や、変換中の保存・LSP同期との衝突対策が増えるため。

## 影響

- 編集・Undo・Redoのすべてが `Vec<TextEdit>` を生み出すため、将来の `tree-sitter` インクリメンタル解析やLSP同期へそのまま接続できる。
- 1文字入力してすぐ `u` で戻したときに `is_dirty() == false` へ戻りつつ、非同期結果の破棄判定（`DocumentRevision`）も壊れない。
- `EditHistory` を `HistoryNodeId` ベースで隠蔽するため、後からUndo Treeを追加するときの変更範囲を履歴モジュール内へ抑えられる。
- 描画層とGPUIの `EntityInputHandler` 側では、本文と `Composition` の未確定文字列を合成して扱う実装が必要になる。
