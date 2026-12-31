# 0016: git CLIの非同期実行による2ペイン変更一覧・読み取り専用差分ビューと本文ガター差分を採用する

- ステータス: 採用
- 日付: 2026-12-31

## 背景

[0009](./0009-async-effects-and-result-reconciliation.md)で純同期の Effect / Event 駆動と `BackgroundExecutor` 上の非同期実行・最新 `RequestId` 照合、[0010](./0010-focus-routing-and-key-dispatch.md)で `PaneFocus::GitChanges` / `PaneFocus::DiffView` を含むフォーカスモデル・IME 無効化・`Esc` 復帰順序、[0012](./0012-rendering-layers-and-horizontal-scroll.md)で `DiffLineKind`（`Added` / `Modified` / `DeletedBelow`）と `Decorations.line_diffs` の描画契約を定めた。

T3 Code と併用する際、エージェントが変更したファイル一覧をキーボードだけで確認し、差分を読みながら該当行を開いて編集へ移る導線が必要である。あわせて、Nix Flake のビルド負荷を増やさずに Git 情報を取得する方式と、画面構成・更新タイミングを決める必要がある。なお、本ADRは既存ADRを置き換えるものではなく、読み取り専用の Git 閲覧機能と本文ガター差分の仕様を具体化する。

## 検討した選択肢

Git 情報の取得方式と非同期 Effect 設計については次の3案を比較した。

- 案A（`gledit-ui` の `BackgroundExecutor` 上で `git` CLI を非同期実行し、`gledit-core` は要求生成と出力パースのみ担う）: [0014](./0014-indent-brackets-and-external-formatter.md) の外部フォーマッタと同じ責務分担にし、機械可読オプション（`git status --porcelain=v1 -z -uall`・`git diff --no-color --no-ext-diff -U3` 等）をタイムアウト付きで実行する。新規 C ライブラリ依存が増えず Nix ビルドが軽いままローカルの `git`（worktree や `.gitconfig` を含む）と挙動が一致し、パース処理と状態遷移を純同期テストで検証できる一方、`git` 未導入環境では動かず出力パーサの実装とテストが必要になる。
- 案B（`git2` / `libgit2` クレートを使う）: サブプロセス起動なしで Rust API から取得できる一方、C ライブラリ依存が増えて Nix ビルドと保守負荷が重くなり、worktree や一部 Git 設定で `git` CLI と結果が食い違うことがある。
- 案C（`gix` / gitoxide クレートを使う）: C ライブラリもサブプロセスも不要な一方、依存クレート数が大きくコンパイル時間が大幅に増え、作業ツリー差分周りの API 変更頻度も高い。

変更ファイル一覧と読み取り専用差分ビューの画面構成・遷移については次の2案を比較した。

- 案A（左に `PaneFocus::GitChanges`、右に `PaneFocus::DiffView` を並べる 2 ペイン構成）: `<Space>g` で 2 ペインの Git ビューを開き、一覧を `j`/`k` でなぞるだけで右ペインの差分を確認でき、`Tab` / `l` / `h` で左右を往復、`Enter` で該当ファイルまたは該当行を本文で開き、`q` / `Esc` で本文へ戻れる。変更全体の見通しが良く [0010](./0010-focus-routing-and-key-dispatch.md) のフォーカス設計と整合する一方、1 ペイン切替より左右分割のレイアウト計算が増える。
- 案B（全画面 1 ペイン切替）: レイアウト計算が単純な一方、複数ファイルの差分を順に確認するたびに一覧と差分を行き来する打鍵が増え、変更全体の見通しが下がる。

差分表示の形式と本文ガターの差分マーカー表示については次の2案を比較した。

- 案A（差分ビューはユニファイド差分とし、本文ガターの行差分マーカーも今回あわせて接続する）: 差分ビューで旧・新行番号と `DiffLineKind` の背景色・マーカーを表示し、同じハンク解析ロジックで本文ガターの `Decorations.line_diffs`（`HEAD` 対保存済みファイル）も更新する。[0012](./0012-rendering-layers-and-horizontal-scroll.md) で用意済みの描画契約をそのまま活かせ、本文編集中も変更行が一目で分かる一方、アクティブ文書の行差分を非同期取得して保持する処理が加わる。
- 案B（差分ビューのみとし、本文ガターの差分マーカーは Phase 3 へ回す）: 対象範囲が Git ビュー内に閉じる一方、本文編集中に変更行の位置が見えず既存の `line_diffs` 描画経路が未接続のまま残る。

該当行ジャンプと Git 状態の再取得タイミングについては次の2案を比較した。

- 案A（各差分行の新ファイル行番号を保持して `Enter` でジャンプし、起動・フォーカス復帰・保存完了・手動 `r` で非同期再取得する）: T3 Code での変更後に Gledit へ戻るだけで変更一覧・差分・本文ガターが最新化され、常時ポーリングによる負荷もかからない。Gledit がアクティブなまま別端末で変更したときだけ手動 `r` が必要になる。
- 案B（`<Space>g` と手動 `r` のときだけ取得する）: `git` 実行回数が最小になる一方、T3 Code との往復や保存のたびに `r` を押す手間が発生し、本文ガター差分も古いまま残る。

## 決定

すべての論点で案Aを選ぶ。具体的な仕様は次の通りである。

- `git` CLI の非同期実行と責務分離（ADR-0009 / ADR-0014 準拠）:
  - `gledit-core` は外部プロセスを起動せず、`WorkspaceEffect::LoadGitStatus { request, root }`、`WorkspaceEffect::LoadGitDiff { request, root, path, kind }`、`WorkspaceEffect::LoadDocumentDiff { request, document, root, path }`（対応する `TaskSlot::GitStatus` / `GitDiff` / `DocumentDiff(DocumentId)`）を発行する。
  - `gledit-ui` は `BackgroundExecutor` 上で `git` サブプロセスをタイムアウト付き実行し、結果を `WorkspaceEvent::GitStatusLoaded` / `GitDiffLoaded` / `DocumentDiffLoaded` として返す。`gledit-core` は `git status --porcelain=v1 -z -uall` およびユニファイド差分出力をパースする純粋関数を持ち、最新 `RequestId`（かつ文書差分は対象文書の現在パス）と一致した結果だけを採用する。
  - Git リポジトリ外や `git` 未導入環境ではエラーで落とさず、Git ビューやステータスバーへ状態を案内する。
- 2 ペイン画面構成・フォーカス遷移・キー操作（ADR-0010 準拠）:
  - `PaneFocus` へ `GitChanges` と `DiffView` を追加する。両フォーカスでは `accepts_text_input()` を `false`（IME 無効）とする。
  - 本文（`PaneFocus::Editor` の待機状態）で `<Space>g` を押すと Git ビューが開き、初期フォーカスは `PaneFocus::GitChanges` になる（検索ルートまたはアクティブ文書の親ディレクトリから Git リポジトリルートを特定する）。
  - `PaneFocus::GitChanges`（左ペイン）: `j` / `k` / `↓` / `↑` / `gg` / `G` でファイル選択を移動し、選択変更のたびに右ペインの差分を非同期取得する。`l` / `→` / `Tab` で `PaneFocus::DiffView` へ移る。`Enter` で選択中ファイルを本文タブで開き `PaneFocus::Editor` へ戻る（削除済みファイルは開かず案内する）。`r` で再取得、`q` / `Esc` で閉じて `PaneFocus::Editor` へ戻る。
  - `PaneFocus::DiffView`（右ペイン）: `j` / `k` / `↓` / `↑` / `Ctrl+d` / `Ctrl+u` / `gg` / `G` で差分行を移動し、横スクロール操作で長い行を閲覧できる。`]c` / `[c` で次・前のハンクへ移動する。`h` / `←` / `Shift+Tab` / `Tab` で `PaneFocus::GitChanges` へ移る。`Enter` でカーソル行に対応する新ファイル行番号へジャンプして `PaneFocus::Editor` を開く。`r` で再取得、`q` / `Esc` で閉じて `PaneFocus::Editor` へ戻る。
- 差分表示と本文ガター差分マーカー（ADR-0012 準拠）:
  - 差分ビューはユニファイド差分（ハンク見出し `@@ ... @@`・追加行・削除行・コンテキスト行）を旧・新行番号と [0012](./0012-rendering-layers-and-horizontal-scroll.md) の `DiffLineKind` 背景色・ガターマーカーで表示する。未追跡ファイルは内容を読み込んで全行追加として表示し、バイナリファイルや上限行数（10,000 行）を超える巨大差分は省略メッセージを表示する。初回コミット前リポジトリでも安全に差分を取得する。
  - 本文（`PaneFocus::Editor`）ではアクティブ文書の `HEAD` 対保存済みファイルの行差分をハンク解析し、既存の `Decorations.line_diffs`（`Added` / `Modified` / `DeletedBelow`）へ供給してガターへ表示する。
- 該当行ジャンプと再取得タイミング:
  - `DiffView` の `Enter` は、追加行・コンテキスト行ならその新ファイル行番号（1 始まり）へ、削除行・ハンク見出しならそのハンクの新ファイル側先頭行へジャンプして対象ファイルをタブで開く（既に開いているファイルならそのタブへ切り替えて移動する）。
  - Git 状態の再取得は、`<Space>g` 起動、手動 `r`、ウィンドウフォーカス復帰（Git ビュー表示中およびアクティブ文書のガター差分）、ファイル読み込み・再読み込み・保存完了（`FileLoaded` / `FileReloaded` / `FileSaved`）時に非同期実行する。再取得時は選択中ファイルパスをキーに選択位置を維持する。

選んだ理由は、Nix Flake の軽量ビルドと純同期コアのテスト容易性を維持しながら、T3 Code 併用時に最も頻度が高い「変更一覧の俯瞰 → 差分確認 → 該当行編集」をキーボードだけで高速に往復できるためである。

他の選択肢を選ばなかった理由は次の通りである。

- `git2`（`libgit2`）クレート案: C ライブラリ依存が増えて Nix ビルドと保守負荷が重くなり、worktree や一部 Git 設定で `git` CLI と食い違うことがあるため。
- `gix`（gitoxide）クレート案: 依存クレート数が大きくコンパイル時間が大幅に増え、作業ツリー差分周りの API 変更も頻繁なため。
- 全画面 1 ペイン切替案: 複数ファイルの差分を順に確認するたびに一覧と差分を行き来する打鍵が増え、一覧性が下がるため。
- 本文ガターの差分マーカーを Phase 3 へ回す案: 本文編集中に変更行の位置が見えず、[0012](./0012-rendering-layers-and-horizontal-scroll.md) で用意済みの `line_diffs` 描画経路が未接続のまま残るため。
- 手動更新のみにする案: T3 Code との往復や保存のたびに `r` を押す手間が発生し、本文ガター差分も古いまま残るため。

## 影響

- `<Space>g` からキーボードだけで変更ファイル一覧とユニファイド差分を確認し、`Enter` で該当行へ直接ジャンプして編集できるようになる。
- 本文ガターにも `HEAD` との差分マーカーが表示され、既存の構文ハイライト・検索ハイライト・対応括弧強調と [0012](./0012-rendering-layers-and-horizontal-scroll.md) のレイヤー規則に沿って共存する。
- `git` 出力のパース、ハンク移動、行番号ジャンプ、フォーカス遷移、IME 無効化、stale 結果破棄をすべて `gledit-core` の純同期単体テストで検証できる。
- 変更のステージング（`git add -p` 相当）・コミット・ブランチ切替・マージ競合解決 UI・編集中未保存バッファのリアルタイム行差分は本ADRの対象外とし、Phase 3 以降で扱う。
