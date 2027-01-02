# 0062: Cargoワークスペース判定によるRustのLSPプロジェクトルート解決を採用する

- ステータス: 採用
- 日付: 2027-01-02

## 背景

[0017](./0017-project-scope-jumps-and-jump-list.md)で言語ごとのルートマーカー（Rustは`Cargo.toml`）によるLSPプロジェクトルート決定を、[0020](./0020-lsp-process-and-jsonrpc-transport.md)で`(language_key, root_path)`単位のサーバー管理を、[0051](./0051-multi-file-text-edit-plan-and-safe-apply.md)と[0056](./0056-lsp-rename-code-actions-and-workspace-edit.md)でLSPプロジェクトルートを複数ファイル編集の許可範囲とする安全境界を定めた。

現在、`ProjectScope::lsp_root`は文書から最も近い`Cargo.toml`を選ぶ。そのため、Gledit自身のようなマルチクレート構成（`crates/gledit-core/Cargo.toml`と`crates/gledit-ui/Cargo.toml`がルート`Cargo.toml`のワークスペースに属する構成）では、クレートごとに別ルートと判定されて`rust-analyzer`が二重起動し、クレートをまたぐ定義参照や`<Space>rn`リネームもLSPルート外として拒否される。一方で、`tools/doc-lint`のように親ワークスペースに含まれない独立クレートを誤って親ルートへ束ねるのも避けなければならない。Cargo自身の所属判定に基づくRustのLSPルート解決仕様を定める必要がある。なお、GoやC++など他言語のルート解決規則は[0017](./0017-project-scope-jumps-and-jump-list.md)のまま維持し、本ADRの対象外とする。

## 検討した選択肢

Rustワークスペースのルート解決方法については次の3案を比較した。

- 案A（`gledit-ui`の非同期`ResolveLspRoot`で`cargo locate-project --workspace --message-format plain`をタイムアウト付きで実行し、返された`Cargo.toml`の親ディレクトリをLSPルートとする。`cargo`未導入・失敗・タイムアウト時は[0017](./0017-project-scope-jumps-and-jump-list.md)の最寄りマーカー判定へ戻す）: `workspace.members`・`exclude`・`package.workspace`を含めてCargo本体と完全に一致する判定が得られ、`tools/doc-lint`のような独立ワークスペースも正しく分離できる。コアは純同期のまま保てる。一方、初回解決に非同期コマンド実行とディレクトリ単位キャッシュが必要になる。
- 案B（親ディレクトリを遡って最上位の`Cargo.toml`を無条件に選ぶ）: 外部コマンドを呼ばずに済む。しかし、`tools/doc-lint`のように意図的に分離された独立クレートまで親ワークスペースへ吸収してしまい、`rust-analyzer`が認識できないルートを選ぶ。
- 案C（`gledit-core`で`Cargo.toml`の`[workspace]`と`members`/`exclude`のglobを自前解析する）: 外部コマンドに依存しない。しかし、`package.workspace`・デフォルトメンバー・glob展開・仮想マニフェストの仕様をCargoと一致させ続ける保守負担が大きい。

## 決定

案Aを選ぶ。具体的な仕様は次の通りである。

- 非同期ルート解決とキャッシュ:
  - Rust文書（`language_key == "rust"`）のLSPルート解決時、`gledit-ui`のバックグラウンド処理で`cargo locate-project --workspace --message-format plain`を対象文書の親ディレクトリを作業ディレクトリとして実行する（[0027](./0027-gui-launch-path-and-command-env.md)の`CommandEnv`を適用し、タイムアウトは3秒とする）。
  - 正常終了し有効な`Cargo.toml`パスが得られた場合は、その親ディレクトリを正規化してLSPルートとしてコアへ返す。
  - `cargo`が未検出・異常終了・タイムアウト・不正パスを返した場合は、既存の[0017](./0017-project-scope-jumps-and-jump-list.md)の最寄り`Cargo.toml`→`.git`マーカー判定へフォールバックする。
  - 同一ディレクトリに対する重複実行を避けるため、解決結果は親ディレクトリ単位でキャッシュし、`:lsp-restart`・`:reload-config`・`Cargo.toml`の保存時にキャッシュを破棄する。
- サーバー管理および複数ファイル編集境界との一貫性:
  - 解決されたワークスペースルートを[0020](./0020-lsp-process-and-jsonrpc-transport.md)のサーバー識別キー`(language_key, root_path)`と、[0051](./0051-multi-file-text-edit-plan-and-safe-apply.md)・[0056](./0056-lsp-rename-code-actions-and-workspace-edit.md)の`WorkspaceEdit`許可ルートの両方に適用する。
  - 解決結果は[0061](./0061-lsp-diagnostics-info-and-nix-bundle.md)の`:lsp-info`にも表示する。
  - 本ADRは[0017](./0017-project-scope-jumps-and-jump-list.md)のRust向けLSPルート解決を拡張するものであり、他言語やワークスペースルート・Gitルートの規則は変更しない。

選んだ理由は、Cargo自身の所属判定を使うことでマルチクレートワークスペースの統合と独立サブワークスペースの分離を両方正確に満たしつつ、失敗時の安全なフォールバックとコアの純同期性を維持できるためである。

他の選択肢を選ばなかった理由は次の通りである。

- 最上位の`Cargo.toml`を無条件に選ぶ案: `tools/doc-lint`のような独立クレートが親ワークスペースに誤吸収され、`rust-analyzer`が正常に動作しなくなるため。
- `Cargo.toml`を自前解析する案: Cargoの`members`・`exclude`・`package.workspace`の仕様を追い続ける保守負担が大きいため。

## 影響

- Gledit自身を含むRustマルチクレートリポジトリで、`rust-analyzer`がワークスペース単位で1プロセスだけ起動し、クレートをまたぐ定義ジャンプ・参照・`<Space>rn`リネームが動作する。
- `tools/doc-lint`のような独立クレートは引き続き別ルートとして正しく扱われる。
- `cargo`コマンドが存在しない環境でも既存の最寄りマーカー方式へフォールバックして動作を継続する。
- 非Rust言語（Goの`go.work`等）の外部コマンドによるルート解決は本ADRの対象外とする。
