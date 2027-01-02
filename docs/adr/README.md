# ADR

Gleditの設計判断を記録するディレクトリである。

## 運用ルール

- 1つの設計判断を1ファイル（`0001-title.md` のような4桁連番）で記録する。
- 新規作成時は [0000-template.md](./0000-template.md) をコピーして使う。
- 一度「採用」にしたADRは書き換えない。方針を変更するときは新しいADRを追加し、古い方のステータスを「000Xにより置き換え」に更新する。
- 調査や選択肢の整理にAIを使っても、最終的な選択理由と不採用の理由は自分の言葉で書く。

## 一覧

| 番号 | タイトル | ステータス | 日付 |
| --- | --- | --- | --- |
| [0001](./0001-use-rust.md) | 実装言語にRustを採用する | 採用 | 2026-12-31 |
| [0002](./0002-use-gpui.md) | GUIフレームワークにGPUIを採用する | 採用 | 2026-12-31 |
| [0003](./0003-core-ui-separation.md) | エディタコアを純RustクレートとしてGPUI層から分離する | 採用 | 2026-12-31 |
| [0004](./0004-text-buffer-and-positions.md) | テキストバッファにcrop（Rope）を採用し、UTF-8バイト基準の位置型とSelectionで管理する | 採用 | 2026-12-31 |
| [0005](./0005-edit-transactions-and-history.md) | 編集操作をトランザクションと差分履歴で管理し、IME未確定文字を本文から分離する | 採用 | 2026-12-31 |
| [0006](./0006-vim-model-ime-and-mouse-boundary.md) | Vimコマンドを純Rust状態機械で解釈し、IME経路とマウス禁止範囲を明文化する | 採用 | 2026-12-31 |
| [0007](./0007-file-io-external-changes-and-cli.md) | ファイルI/Oはアトミック保存と外部変更検知を標準とし、Zed互換のCLI引数で起動する | 採用 | 2026-12-31 |
| [0008](./0008-workspace-documents-views-and-lifecycle.md) | Workspaceが文書とビューをIDマップで所有し、重複オープン防止とタブ基準の終了操作を採用する | 採用 | 2026-12-31 |
| [0009](./0009-async-effects-and-result-reconciliation.md) | コアを純同期のEffect/Event駆動に保ち、GPUI Executorでの非同期実行と保存直列化を採用する | 採用 | 2026-12-31 |
| [0010](./0010-focus-routing-and-key-dispatch.md) | コア側でPaneFocusとOverlayを一元管理し、段階的なEsc復帰と単一IME窓口を採用する | 採用 | 2026-12-31 |
| [0011](./0011-file-picker-tabs-and-external-changes.md) | ファイル名検索にignoreとnucleo-matcherを採用し、タブ操作と非表示タブの外部変更保護を定める | 採用 | 2026-12-31 |
| [0012](./0012-rendering-layers-and-horizontal-scroll.md) | 横スクロールを表示列単位でコア管理し、可視行描画データ境界と装飾レイヤー優先順を定める | 採用 | 2026-12-31 |
| [0013](./0013-in-document-search-and-clipboard.md) | 非同期の固定文字列スマートケース検索と、ヤンクのみ自動同期するクリップボード連携を採用する | 採用 | 2026-12-31 |
| [0014](./0014-indent-brackets-and-external-formatter.md) | 拡張子ごとのインデント設定・自動インデント・括弧操作と:fmtによる非同期gofmt連携を採用する | 採用 | 2026-12-31 |
| [0015](./0015-tree-sitter-syntax-highlighting.md) | tree-sitterによる非同期インクリメンタル構文ハイライトとLanguageRegistry境界を採用する | 採用 | 2026-12-31 |
| [0016](./0016-git-changes-and-readonly-diff-view.md) | git CLIの非同期実行による2ペイン変更一覧・読み取り専用差分ビューと本文ガター差分を採用する | 採用 | 2026-12-31 |
| [0017](./0017-project-scope-jumps-and-jump-list.md) | 座標系別の共通ジャンプ型・ペイン所属の移動履歴・用途別プロジェクトルートを採用する | 採用 | 2026-12-31 |
| [0018](./0018-user-config-and-language-settings.md) | XDG準拠のTOMLユーザー設定・フォールバック警告・言語設定の統一解決を採用する | 採用 | 2026-12-31 |
| [0019](./0019-project-grep-picker.md) | ignore走査と純Rustスマートケース照合による非同期プロジェクトGrepピッカーを採用する | 採用 | 2026-12-31 |
| [0020](./0020-lsp-process-and-jsonrpc-transport.md) | 純同期LSP状態機械とUI常駐プロセス管理による双方向JSON-RPC基盤を採用する | 採用 | 2026-12-31 |
| [0021](./0021-pane-tree-and-split-lifecycle.md) | 二分木PaneTree・ペイン単位のタブと移動履歴・3段階終了操作を採用する | 採用 | 2027-01-01 |
| [0022](./0022-lsp-document-sync-and-reconnection.md) | サーバー能力に応じたインクリメンタルLSP文書同期・デバウンス送信・Ready時再同期を採用する | 採用 | 2027-01-01 |
| [0023](./0023-split-pane-ui-and-ime-bounds.md) | ペイン別描画・ポインタ位置ホイール・アクティブペイン基準のIME候補座標を採用する | 採用 | 2027-01-01 |
| [0024](./0024-lsp-goto-definition-and-picker.md) | LSP定義ジャンプ（gd）のリクエスト前フラッシュ・3形式正規化・複数候補ピッカーを採用する | 採用 | 2027-01-01 |
| [0025](./0025-lsp-diagnostics-underline-and-navigation.md) | 文書単位のLSP診断保持・バイト追従・可視行下線描画・]d/[d移動を採用する | 採用 | 2027-01-01 |
| [0026](./0026-file-tree-sidebar-and-deep-nesting-ux.md) | 独立左サイドバーの遅延非同期ファイルツリー・深い階層対策・基本ファイル操作を採用する | 採用 | 2027-01-01 |
| [0027](./0027-gui-launch-path-and-command-env.md) | Finder起動時の非同期ログインシェルPATH解決と外部コマンド共通環境を採用する | 採用 | 2027-01-01 |
| [0028](./0028-shared-lsp-cursor-requests-and-capabilities.md) | カーソル起点LSPリクエストの単一待機管理とサーバー能力保持の共通化を採用する | 採用 | 2027-01-01 |
| [0029](./0029-macos-menu-bar-file-and-folder-open.md) | macOSネイティブメニューバーからのファイル・フォルダ選択ダイアログを採用する | 採用 | 2027-01-01 |
| [0030](./0030-lsp-references-type-definition-and-implementation.md) | LSP参照・型定義・実装ジャンプ（gr/gy/gI）と共通位置候補ピッカーを採用する | 採用 | 2027-01-01 |
| [0031](./0031-shared-git-state-and-status-bar-branch.md) | Git状態の共有保持とステータスバーの現在ブランチ表示を採用する | 採用 | 2027-01-01 |
| [0032](./0032-readonly-popup-and-lsp-hover.md) | 本文フォーカス維持の読み取り専用ポップアップとLSPホバー表示（K）を採用する | 採用 | 2027-01-01 |
| [0033](./0033-file-tree-git-status-and-focus-refresh.md) | ファイルツリーのGit状態表示とフォーカス復帰時の自動リフレッシュを採用する | 採用 | 2027-01-01 |
| [0034](./0034-open-buffer-diagnostics-picker.md) | 開いている全文書の診断一覧ピッカー（<Space>d）を採用する | 採用 | 2027-01-01 |
| [0035](./0035-document-hunks-and-gutter-diff.md) | 本文ハンク情報の共通抽出・保持と編集追従を採用する | 採用 | 2027-01-01 |
| [0036](./0036-literal-substitute-parser-and-matcher.md) | 固定文字列置換（:s / :%s）の構文解析と非同期全件照合エンジンを採用する | 採用 | 2027-01-01 |
| [0037](./0037-editor-hunk-navigation-and-preview.md) | 本文でのGitハンク移動（]c / [c）とハンクプレビュー（<Space>hp）を採用する | 採用 | 2027-01-01 |
| [0038](./0038-substitute-confirm-apply-and-undo.md) | 固定文字列置換（:s / :%s）の確認操作・一括適用・1回Undo統合を採用する | 採用 | 2027-01-01 |
| [0039](./0039-adr-doc-lint-tool.md) | 独立Rustクレート（tools/doc-lint）によるADR構造・文章検証を採用する | 採用 | 2027-01-01 |
| [0040](./0040-ui-design-system-chrome-and-motion.md) | UIデザイン基盤・テーマ色継承・クローム刷新と非ブロッキングモーションを採用する | 採用 | 2027-01-01 |
| [0041](./0041-popup-and-picker-semantic-styling.md) | ポップアップの意味種別モデルとピッカーの視覚統一を採用する | 採用 | 2027-01-01 |
| [0042](./0042-sidebar-material-icons-and-git-view-styling.md) | サイドバーのMaterial内蔵SVGアイコン・インデントガイドとGitビュー視覚統一を採用する | 採用 | 2027-01-01 |
| [0043](./0043-editor-viewport-and-paragraph-motions.md) | 本文の画面移動（Ctrl+d/Ctrl+u・zz/zt/zb）と段落移動（{/}）を採用する | 採用 | 2027-01-01 |
| [0044](./0044-vim-editing-shortcuts-and-comment-toggle.md) | Vim基本編集ショートカット（D/C/S・r・J・~）とコメントトグル（gcc/gc）を採用する | 採用 | 2027-01-01 |
| [0045](./0045-document-lsp-requests-and-symbol-picker.md) | 文書単位LSPリクエスト分離とドキュメント内シンボルピッカー（<Space>s）を採用する | 採用 | 2027-01-01 |
| [0046](./0046-command-history-and-visual-substitute.md) | コマンドライン・検索履歴とVisual選択範囲からの置換（:'<,'>s）を採用する | 採用 | 2027-01-01 |
| [0047](./0047-git-hunk-revert-and-lossless-diff.md) | Gitハンク差し戻し（<Space>hr）と無損失復元データの取得を採用する | 採用 | 2027-01-01 |
| [0048](./0048-git-index-staging-and-view-sync.md) | Gitビューでのステージング操作（s/u）と状態分離・再同期を採用する | 採用 | 2027-01-01 |
| [0049](./0049-format-on-save-and-save-lifecycle.md) | 保存時自動フォーマット（format_on_save）と保存・終了状態管理を採用する | 採用 | 2027-01-01 |
| [0050](./0050-command-history-disk-persistence.md) | Ex・検索履歴のXDG永続化とロック付き差分統合を採用する | 採用 | 2027-01-01 |
| [0051](./0051-multi-file-text-edit-plan-and-safe-apply.md) | 多ファイルテキスト編集計画と安全な適用基盤を採用する | 採用 | 2027-01-01 |
| [0052](./0052-lsp-request-scopes-and-capabilities.md) | LSPリクエスト対象範囲の拡張と詳細なサーバー能力保持を採用する | 採用 | 2027-01-01 |
| [0053](./0053-workspace-symbol-picker.md) | ワークスペース全体シンボル検索ピッカー（<Space>S）を採用する | 採用 | 2027-01-01 |
| [0054](./0054-regex-search-and-capture-substitute.md) | 明示切替の正規表現照合とキャプチャ展開置換を採用する | 採用 | 2027-01-01 |
| [0055](./0055-macos-unified-titlebar.md) | OS標準ドラッグ領域を活かしたmacOS統合タイトルバーを採用する | 採用 | 2027-01-01 |
| [0056](./0056-lsp-rename-code-actions-and-workspace-edit.md) | LSPリネーム（<Space>rn）・コードアクション（<Space>ca）とWorkspaceEdit変換を採用する | 採用 | 2027-01-01 |
| [0057](./0057-lsp-insert-completion-ime-and-undo.md) | InsertモードLSP補完と日本語IME・Undo・ポップアップ制御を採用する | 採用 | 2027-01-01 |
| [0058](./0058-project-wide-replace-preview-and-apply.md) | プロジェクト横断置換の全件計画プレビューと安全適用を採用する | 採用 | 2027-01-01 |
| [0059](./0059-file-exclusion-layers-and-config.md) | ファイル除外規則の3層分離とconfig.toml設定スキーマを採用する | 採用 | 2027-01-02 |
| [0060](./0060-file-tree-ignored-display-and-toggle.md) | ファイルツリーのignore対象薄文字表示・Compact Folders境界・除外理由確認を採用する | 採用 | 2027-01-02 |
| [0061](./0061-lsp-diagnostics-info-and-nix-bundle.md) | :lsp-info起動診断とNix選択式LSP同梱パッケージを採用する | 採用 | 2027-01-02 |
| [0062](./0062-rust-workspace-lsp-root-resolution.md) | Cargoワークスペース判定によるRustのLSPプロジェクトルート解決を採用する | 採用 | 2027-01-02 |
| [0063](./0063-project-env-and-opt-in-direnv.md) | オプトインdirenvによるプロジェクト別外部コマンド環境解決を採用する | 採用 | 2027-01-02 |
