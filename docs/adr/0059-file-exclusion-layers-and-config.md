# 0059: ファイル除外規則の3層分離とconfig.toml設定スキーマを採用する

- ステータス: 採用
- 日付: 2027-01-02

## 背景

[0011](./0011-file-picker-tabs-and-external-changes.md)でファイル名検索（`<Space>f`）の`ignore`走査を、[0018](./0018-user-config-and-language-settings.md)で`config.toml`によるユーザー設定を、[0019](./0019-project-grep-picker.md)でプロジェクトGrep（`<Space>/`）を定めた。また、[0026](./0026-file-tree-sidebar-and-deep-nesting-ux.md)でファイルツリー（`<Space>e`）を、[0058](./0058-project-wide-replace-preview-and-apply.md)でプロジェクト横断置換を定めた。

現在、`file_walk.rs`の検索走査では隠しファイルを含めつつ`.git`だけを除外する一方、ファイルツリーでは`.`で始まる項目を一律に非表示にしている。そのため、`.agents/`・`.github/`・`.gitignore`・`.envrc`のように開発で頻繁に参照するドットファイルやドットディレクトリが既定のファイルツリーに表示されない。また、`.DS_Store`や`.jj`のようなVCS・OS管理ファイルや、利用者が追加したい除外パターンを`config.toml`から統一して制御する手段がない。ファイルツリー・ファイル検索・Grep・横断置換の除外規則を整合させる設計を定める必要がある。なお、ファイルツリー上の薄文字表示・Compact Folders境界・`.`キーの挙動は後続の[0060](./0060-file-tree-ignored-display-and-toggle.md)で扱う。

## 検討した選択肢

ドットファイルと除外規則の扱いについては次の3案を比較した。

- 案A（Zed・VS Codeにならい、共通除外・ignore規則・表示/検索固有設定の3層へ分離し、`config.toml`で設定可能にする）: `.git`や`.DS_Store`のような管理ファイルだけを既定で共通除外し、`.agents/`や`.github/`などのドットファイルは既定で表示・検索できる。`.gitignore`対象は検索系から除外しつつ、ツリーでの扱いと利用者固有の追加除外を独立して設定できる。一方、`config.toml`の検証項目とツリー・検索・未保存文書で共通の除外評価器を追加する必要がある。
- 案B（設定項目を増やさず、`file_walk.rs`から`.`始まり一律非表示だけを外し、固定リストで`.git`と`.DS_Store`を除外する）: 実装が小さく済む。しかし、利用者がプロジェクトや環境に応じて除外パターンを調整できず、ツリーと検索の個別制御もできない。
- 案C（現状の`.`始まり一律非表示を維持し、ホワイトリストで`.agents`や`.github`だけを例外表示する）: 既存の見た目を大きく変更しない。しかし、`.cargo`・`.envrc`・`.vscode`・`.claude`などツールごとのドットディレクトリが増えるたびにホワイトリストの保守が必要になる。

## 決定

案Aを選ぶ。具体的な仕様は次の通りである。

- 除外規則の3層分離:
  - 第1層（共通除外 `[files].exclude`）: 既定値は`["**/.git", "**/.DS_Store", "**/.svn", "**/.hg", "**/.jj", "**/Thumbs.db"]`とする。ツリー・ファイル検索・Grep・プロジェクト横断置換のすべてで除外する。ただし、明示的な`:e`やCLI引数からのファイルオープンは禁止しない。
  - 第2層（ignore規則）: 既存の`ignore`クレートによる`.gitignore`・`.ignore`・グローバル除外を適用する。ファイル検索・Grep・プロジェクト横断置換では除外し、ファイルツリーでは[0060](./0060-file-tree-ignored-display-and-toggle.md)に従い除外属性付きで列挙する。
  - 第3層（表示・検索固有設定）: `[file_tree]`に`show_dotfiles`（既定`true`）・`show_ignored`（既定`true`）・`exclude`（既定`[]`）を、`[search]`に`exclude`（既定`[]`、ファイル検索・Grep・横断置換で共有）を設ける。
- `config.toml`のスキーマと解決規則（[0018](./0018-user-config-and-language-settings.md)準拠）:
  - `[files].exclude`に`"..."`を含めた場合は既定リストを展開して結合し、`"..."`を含めない場合は指定配列で既定リストを置き換える。
  - globパターンの基準ディレクトリは検索ルート（ワークスペースルート）とする。不正なglobパターンが含まれる場合は[0018](./0018-user-config-and-language-settings.md)に従い警告して該当パターンを無視し、プロジェクト横断置換（[0058](./0058-project-wide-replace-preview-and-apply.md)）では不完全な除外での誤置換を防ぐため、設定由来の不正パターンが残る場合は計画を拒否する。
  - `:reload-config`で設定が更新されたときは、開いているファイルツリーを再読み込みし、次回のファイル検索・Grep・横断置換へ即時反映する。
- 評価器の共通化:
  - `gledit-core`に共通の除外評価境界を置き、ディスク走査と未保存開中文書の判定（既存の`grep.rs`および`project_replace.rs`の未保存文書フィルタ）の両方へ同じ規則を適用する。
  - 既存の[0011](./0011-file-picker-tabs-and-external-changes.md)・[0018](./0018-user-config-and-language-settings.md)・[0019](./0019-project-grep-picker.md)・[0058](./0058-project-wide-replace-preview-and-apply.md)を置き換えるのではなく、除外規則の層と設定スキーマを拡張する。

選んだ理由は、`.agents/`や`.github/`などの実務で必要なドットファイルを既定で扱えるようにしつつ、VCS・OSのノイズ除外と`.gitignore`・利用者設定の責務を明確に分離できるためである。

他の選択肢を選ばなかった理由は次の通りである。

- 固定リストのみで設定を持たない案: 環境やリポジトリ固有のノイズ除外を利用者が調整できず、ツリーと検索の差分も表現できないため。
- ドットディレクトリのホワイトリスト案: ツールごとに増え続けるドットディレクトリ名を追従し続ける保守負担が大きいため。

## 影響

- `.agents/`・`.github/`・`.gitignore`・`.envrc`などがファイルツリーと検索の両方で既定表示され、`.git`や`.DS_Store`は常に除外される。
- `config.toml`の`[files].exclude`・`[file_tree]`・`[search].exclude`で、プロジェクトや好みに応じた除外調整ができる。
- プロジェクトごとの`.gledit.toml`によるリポジトリ内設定ファイル読み込みは本ADRの対象外とする。
