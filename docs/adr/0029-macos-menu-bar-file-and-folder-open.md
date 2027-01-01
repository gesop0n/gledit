# 0029: macOSネイティブメニューバーからのファイル・フォルダ選択ダイアログを採用する

- ステータス: 採用
- 日付: 2027-01-01

## 背景

`Gledit.app` を Finder や Spotlight から直接起動した直後は、空の無名バッファが開かれた状態になる。キーボード主体のファイル検索（`<Space>f` / `Cmd+P`）や `:e <path>` は作業ディレクトリが決まってから威力を発揮するため、起動直後や別プロジェクトへ移りたい場面で macOS 画面上部のメニューバーからファイルやプロジェクトフォルダを選べると操作が途切れない。

GPUI 0.3.0 が提供するネイティブメニューバー（`App::set_menus`）と macOS 標準選択ダイアログ（`App::prompt_for_paths`）を使い、[0006](./0006-vim-model-ime-and-mouse-boundary.md)のマウス境界、[0007](./0007-file-io-external-changes-and-cli.md)・[0008](./0008-workspace-documents-views-and-lifecycle.md)の単一ウィンドウ・未保存保護、[0009](./0009-async-effects-and-result-reconciliation.md)の純同期コアと整合する仕様を決める必要がある。なお、複数ウィンドウ起動・`Save As…` ダイアログ・メニューからの Vim 編集操作は本ADRの対象外とする。

## 検討した選択肢

メニューバーの構成とショートカットについては次の2案を比較した。

- 案A（macOS メニューバーに `Gledit`（`Quit Gledit` `Cmd+Q`）と `File`（`Open File…` `Cmd+O`、`Open Folder…` `Cmd+Shift+O`、`Save` `Cmd+S`）を配置する）: Finder 起動直後でも macOS 標準の操作感でファイル・フォルダを開け、既存の `Cmd+P` や Vim の `Ctrl+o` とも競合しない一方、OS ショートカットが 2 つ増える。
- 案B（ショートカットを割り当てずメニュー項目のみにする）: キーバインドは増えない一方、キーボードから選択ダイアログを呼び出せない。

`Open File…` で選択するファイル数と開き方については次の2案を比較した。

- 案A（複数ファイル選択を許可し、既存の `Workspace::open_from_os` 経路へ渡して順次開く）: 重複オープン防止・順次読み込み・操作中の後ろタブ展開をそのまま再利用でき、複数ファイルをまとめて開ける一方、キャンセル時や読み込み失敗時の扱いを既存経路と揃える必要がある。
- 案B（単一ファイル選択専用にする）: 処理が少し短い一方、複数ファイルを一度に開けない。

`Open Folder…` でフォルダを選んだときの挙動については次の2案を比較した。

- 案A（すでにファイルを開いている・作業ディレクトリが設定済みであっても、開いているタブや未保存編集は閉じずに維持したまま、`working_directory` だけを選択フォルダへ切り替え、ファイルツリーが開いていれば新ルートで再読み込みする）: 未保存編集を失う危険がなく、いつでも別プロジェクトフォルダへ切り替えられる一方、明示的なフォルダ切替用の公開メソッドをコアへ 1 つ追加する必要がある。
- 案B（既存の `open_from_os` と同じく、作業ディレクトリ設定済みや編集済みタブがある場合は拒否する）: 既存分岐を増やさずに済む一方、メニューから `Open Folder…` を選んでも切り替わらず利用者の意図に反する。

[0006](./0006-vim-model-ime-and-mouse-boundary.md)との境界整理については、エディタ本文・キャンバス内のクリック／ドラッグによるカーソル・選択・ペインフォーカス移動を引き続き禁止とし、macOS メニューバーと標準ダイアログは `Cmd+Q`・`Cmd+S`・`on_open_urls` と同じ OS アプリ境界（`gledit-ui`）として位置づける。

## 決定

すべての論点で案Aを選ぶ。具体的な仕様は次の通りである。

- ネイティブメニューバーとアクション登録（`gledit-ui`）:
  - 起動時に `App::set_menus` で macOS メニューバーへ `Gledit`（`Quit Gledit` → `Quit` / `Cmd+Q`）および `File`（`Open File…` → `OpenFileDialog` / `Cmd+O`、`Open Folder…` → `OpenFolderDialog` / `Cmd+Shift+O`、`Save` → `Save` / `Cmd+S`）を登録する。
  - 既存の `Cmd+Q`・`Cmd+S`・`Cmd+C`・`Cmd+V`・`Cmd+P` に加え、`cmd-o` と `cmd-shift-o` を OS レベルのアプリショートカットとしてバインドする（エディタ本文内のマウス操作禁止は [0006](./0006-vim-model-ime-and-mouse-boundary.md)どおり維持する）。
- `Open File…` の動作:
  - `App::prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: true, .. })` を非同期に開き、キャンセルまたは空選択なら何も変更しない。
  - 選択されたファイル群はバックグラウンドで種別・正規化を確認し、既存の `Workspace::open_from_os` 経路へ渡して開く。
- `Open Folder…` の動作:
  - `App::prompt_for_paths(PathPromptOptions { files: false, directories: true, multiple: false, .. })` を非同期に開き、キャンセルまたは空選択なら何も変更しない。
  - 選択されたディレクトリをバックグラウンドで `canonicalize` し、`gledit-core` の明示的なフォルダ切替メソッド（例: `Workspace::switch_working_directory(&mut self, directory: PathBuf)`）へ渡す。
  - `switch_working_directory` は開いているタブ・ペイン・未保存編集を一切破棄せず維持したまま `working_directory` を更新し、開いているファイルツリーがあれば新ルートへ切り替えて再読み込みし、開いているピッカー（ファイル検索・Grep）があればキャンセルして古いルートの候補が残らないようにする。さらに Git 状態／Git ビューが開いていれば新ルート基準で再取得し、ステータスバーへ切替先を表示する（`showing_save_error` 中は上書きしない）。
  - ダイアログを多重起動した場合は後発を無視するか進行中フラグでガードし、意図しない重複ダイアログ表示を防ぐ。
- 純同期コアの維持とテスト:
  - ダイアログ起動と `canonicalize` は `gledit-ui` に閉じ込め、`gledit-core` は純同期の `switch_working_directory` と既存 `open_from_os` のみを受け持つ。
  - `switch_working_directory` による作業ディレクトリ切替（未保存タブ維持・ファイルツリー再読み込み・ピッカー/Git 整合・保存エラー保護）を `gledit-core` の公開 API テストで検証し、メニュー・アクション接続を `gledit-ui` のテスト／E2E で検証する。

選んだ理由は、OS レベルのアプリ境界にネイティブメニューバーと `NSOpenPanel` を収めることで、Vim 主体の編集原則と未保存保護を一切崩さずに Finder / Spotlight 起動後の導線を完結できるためである。

他の選択肢を選ばなかった理由は次の通りである。

- ショートカットなしのメニュー項目のみにする案: キーボードから選択ダイアログを呼び出せないため。
- 単一ファイル選択専用にする案: 複数ファイルをまとめて開けないため。
- 作業ディレクトリ設定済みや編集済みタブがある場合にフォルダ切替を拒否する案: メニューから明示的に `Open Folder…` を選んでも切り替わらず利用者の意図に反するため。

## 影響

- macOS 画面上部の `File` メニューおよび `Cmd+O` / `Cmd+Shift+O` からファイルとプロジェクトフォルダをいつでも開ける。
- フォルダを切り替えても開いているタブや未保存編集は維持され、ファイル検索（`<Space>f`）・Grep（`<Space>/`）・ファイルツリー（`<Space>e`）・Git ビュー（`<Space>g`）が新しい作業ディレクトリを参照する。
- 複数ウィンドウの同時起動、`Save As…` ダイアログ、メニューからの Vim 編集操作は本ADRの対象外とする。
