# 0015: tree-sitterによる非同期インクリメンタル構文ハイライトとLanguageRegistry境界を採用する

- ステータス: 採用
- 日付: 2026-12-31

## 背景

[0003](./0003-core-ui-separation.md)でエディタコアを GPUI や具体的な色定義から分離し、[0005](./0005-edit-transactions-and-history.md)で編集差分（`TextEdit`）と `DocumentRevision`、[0009](./0009-async-effects-and-result-reconciliation.md)で純同期の Effect / Event とバックグラウンド非同期実行、[0012](./0012-rendering-layers-and-horizontal-scroll.md)で `TokenKind`（10種）・`Decorations.syntax`・`VisibleLine` の描画境界を定めた。

Go・C++（AtCoder 等）や Rust・Nix・設定ファイルの視認性を高めるため、tree-sitter による構文ハイライトを導入する。あわせて、Nix Flake の純粋ビルドとオフライン動作を維持しつつ、将来言語を追加するときの拡張境界を決める必要がある。なお、本ADRは既存ADRを置き換えるものではなく、構文解析とハイライト供給の仕様を具体化する。

## 検討した選択肢

言語文法とハイライトクエリ（`highlights.scm`）の持ち方については次の3案を比較した。

- 案A（`LanguageRegistry` 境界を分離し、初期は少数言語を Rust クレートで静的組み込みにする）: 拡張子・ファイル名から言語定義（文法とクエリ）を引く `LanguageRegistry` を設け、初期は静的組み込みクレートで提供する。Nix Flake での純粋ビルドとオフライン動作を維持でき、実行時の取得や ABI 管理が不要な一方、動的ローダーを追加するまでは新言語追加に再ビルドが必要になる。
- 案B（初回オープン時に文法をオンデマンド取得・ロードする Zed 方式）: バイナリを再ビルドせず未登録言語へ対応できる一方、Wasm ランタイムまたは実行時コンパイラ・ダウンロード・キャッシュ管理が必要になり、依存と複雑さが増えてオフライン動作や Nix の純粋ビルドと衝突する。
- 案C（外部共有ライブラリ `.dylib` / `.so` の動的ロードのみにする）: バイナリ本体へ文法を含めずに済む一方、`gle` 単体ではハイライトが動かず、文法ファイルの別途配布と ABI バージョン管理が必要になる。

初期対応言語の範囲とファイル種別判定については次の3案を比較した。

- 案A（単一文法で完結する Go・C++・Rust・Nix・JSON・TOML の6言語を初期組み込みにする）: AtCoder や普段使い（Go・C++）、Gledit 開発（Rust・Nix・TOML）、設定ファイル（JSON）をカバーでき、いずれも言語インジェクションなしで単一文法＋クエリとして扱える（C++ は C クエリを結合して補完する）。一方、複数文法のインジェクションを要する Markdown や JS/TS は初期段階では含まれない。
- 案B（まず Go のみ1言語を組み込む）: 依存クレート数と初期検証範囲が最小な一方、Gledit 開発で扱う Rust・Nix・TOML や C++ でハイライトが使えず、複数言語のクエリ差異を初期に検証できない。
- 案C（案A に Markdown のインジェクション対応と JS/TS も最初から含める）: 初期から対応言語が広い一方、親構文木と子構文木を結合するインジェクション機構が最初から必要になり、設計と検証の負荷が増える。

解析・インクリメンタル更新・非同期実行の責務分担については次の3案を比較した。

- 案A（編集時にキャッシュ済み `Tree` へ軽量な `Tree::edit` のみ同期反映し、インクリメンタル再解析は `WorkspaceEffect::ParseSyntax` で非同期実行する）: 入力直後に既存構文木のバイト位置だけを O(log N) で追従させて色ずれやちらつきを抑えつつ、再解析本体は `BackgroundExecutor` 上でデバウンス付き実行し、`DocumentRevision` が一致した結果だけを反映する。`gledit-core` はスレッドを持たず純同期テストを維持できる一方、`TextEdit` から tree-sitter の `InputEdit` への変換処理が必要になる。
- 案B（毎回 `TextSnapshot` からバックグラウンドでフル再解析する）: `InputEdit` 変換が不要な一方、大きなファイルで編集ごとにフル解析が走り負荷が増え、再解析完了まで直前スパンの位置がずれて入力中に色がちらつきやすい。
- 案C（UI スレッド上で同期的にインクリメンタル解析する）: Effect / Event の往復がない一方、大きなファイルの初回読み込みや `:fmt`・大量ペースト時に UI スレッドが停止し、[0009](./0009-async-effects-and-result-reconciliation.md) に反する。

キャプチャ名から `TokenKind` への対応付けとハイライト計算のキャッシュ粒度については次の2案を比較した。

- 案A（文書ごとに最新の `Tree` を保持し、描画時に可視行のバイト範囲だけクエリを実行して `TokenKind` へ変換する）: クエリ対象が常に画面内の可視行に限定されるため大きなファイルでも省メモリ・高速に動き（[0012](./0012-rendering-layers-and-horizontal-scroll.md) 準拠）、スクロール時も保持済み `Tree` から即座に描画される。再クエリを抑えるため必要に応じて `(DocumentRevision, 可視範囲)` の軽量キャッシュを併用できる。
- 案B（バックグラウンド解析時に文書全体の全トークン配列を計算して保持する）: 描画時は配列を切り出すだけで済む一方、大きなファイルで数十万トークンを保持し、編集のたびに文書全体のクエリを再実行することになる。

## 決定

すべての論点で案Aを選ぶ。具体的な仕様は次の通りである。

- `LanguageRegistry` と静的組み込みの初期6言語:
  - `gledit-core` に `LanguageRegistry`（拡張子・ファイル名から言語ID・tree-sitter `Language`・コンパイル済み `Query` を引く境界）を置く。将来的に外部共有ライブラリ（`.dylib` / `.so`）や外部 `highlights.scm` を追加するときは、この境界の裏側を拡張する。
  - 初期組み込み対象は **Go**（`.go`）、**C++**（`.cpp`・`.cc`・`.cxx`・`.hpp`・`.hh`・`.hxx`・`.h`・`.c`、C のハイライトクエリと C++ のハイライトクエリを結合する）、**Rust**（`.rs`）、**Nix**（`.nix`）、**JSON**（`.json`）、**TOML**（`.toml`、`Cargo.lock` 等）の6言語とする。未対応拡張子・無名バッファはハイライトなし（デフォルト文字色）とする。
- 非同期インクリメンタル解析（ADR-0005 / ADR-0009 準拠）:
  - 文書ごとに最新の構文木（`tree_sitter::Tree`）と言語IDを保持する。
  - 文書が編集されたとき、キャッシュ済み `Tree` があれば適用された `TextEdit` を tree-sitter の `InputEdit`（開始バイト・旧終端バイト・新終端バイトと各行・バイト列位置）へ変換して `Tree::edit` を同期適用する。
  - ファイル読み込み・再読み込み・タブ切替で未解析の文書を開いたとき、および文書編集後に `WorkspaceEffect::ParseSyntax { request, document, revision, language, snapshot, old_tree, debounce, cancel }` を発行する（`TaskSlot::SyntaxParse(DocumentId)` で同一文書の古い要求を置き換える）。初回オープン・タブ切替・リロード時は `debounce: false` で即時実行し、連続入力中は `debounce: true`（25〜50ms 程度）で間引く。
  - 呼び出し側（`gledit-ui`）は `BackgroundExecutor` 上で `old_tree` を渡したインクリメンタル解析を実行し、`WorkspaceEvent::SyntaxParsed { request, document, revision, tree }` を返す。`gledit-core` はスレッドや非同期ランタイムを持たず、`WorkspaceEffect::run()` で同期実行できるようにして純同期テストを維持する。
  - `Workspace` は `DocumentId` と `DocumentRevision` が一致し、かつ同一言語の最新要求である場合だけ `Tree` を採用し、古い結果は破棄する。
- 可視範囲クエリと `TokenKind` 対応付け（ADR-0012 準拠）:
  - `Workspace::visible_lines` で可視行のバイト範囲（`start..end`）に対し `QueryCursor::set_byte_range` でクエリを実行し、`Decorations.syntax` を組み立てて既存の `normalize_style_spans` へ渡す。
  - キャプチャ名から [0012](./0012-rendering-layers-and-horizontal-scroll.md) の `TokenKind`（10種）への変換は、ドット区切りの階層フォールバック（例: `function.method` → `function` → `TokenKind::Function`、`keyword.control` → `keyword` → `TokenKind::Keyword`、`string.escape` → `string` → `TokenKind::String`）で統一テーブル化し、未対応キャプチャ名は無視する。具体的な色割り当ては引き続き `gledit-ui` の `theme.rs` が担う。
  - IME 変換中の文字は既存の `TextStyleKind::Composition` 優先規則で構文色より優先される。

選んだ理由は、Nix Flake の純粋ビルドとオフライン動作を保ちながら普段使う6言語をすぐ快適にハイライトでき、さらに同期 `Tree::edit` と非同期インクリメンタル再解析・可視範囲クエリを組み合わせることで、大きなファイルでも UI を止めず色ずれも抑えられるためである。

他の選択肢を選ばなかった理由は次の通りである。

- オンデマンド取得（Zed 方式）: Wasm ランタイムや実行時ダウンロード・キャッシュ管理が複雑化し、オフライン動作と Nix の純粋ビルドに反するため。
- 動的ロードのみにする案: `gle` 単体で構文ハイライトが動かず、文法ファイルの別途配布と ABI 管理が必要になるため。
- Go のみ1言語にする案: C++ や Gledit 開発で扱う Rust・Nix・TOML でハイライトが使えず、複数言語のクエリ差異も初期検証できないため。
- Markdown インジェクションと JS/TS を最初から含める案: インジェクション機構の設計・検証負荷が増え、初期実装が重くなるため。
- `Tree::edit` なしのフル再解析案: 大きなファイルで負荷が増え、再解析完了まで色ずれ・ちらつきが起きやすいため。
- UI スレッドでの同期解析案: 大きなファイルの読み込みや一括編集で UI が停止し、[0009](./0009-async-effects-and-result-reconciliation.md) に反するため。
- 文書全体の全トークン配列を保持する案: 大きなファイルでメモリと再計算コストがファイル全体へ比例するため。

## 影響

- Go・C++・Rust・Nix・JSON・TOML のコードが [0012](./0012-rendering-layers-and-horizontal-scroll.md) の `TokenKind` と `theme.rs` を通じて色分けされ、IME 変換や検索ハイライト・対応括弧強調とも既存レイヤー規則のまま共存する。
- `LanguageRegistry` が分離されるため、将来の Markdown（インジェクション）・JS/TS 追加や外部共有ライブラリ動的ロードを既存コア構造を壊さず追加できる。
- C 文法クレートのコンパイルが増えるため、`Cargo.toml` 更新時は `nix build` で Nix サンドボックス上のビルド成功を必ず検証する。
- tree-sitter を使ったコード折り畳み、構文ベーステキストオブジェクト、ユーザー定義カラーテーマ設定ファイルは本ADRの対象外とし、Phase 3 以降で扱う。
