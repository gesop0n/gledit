# 0060: ファイルツリーのignore対象薄文字表示・Compact Folders境界・除外理由確認を採用する

- ステータス: 採用
- 日付: 2027-01-02

## 背景

[0026](./0026-file-tree-sidebar-and-deep-nesting-ux.md)で独立左サイドバーの遅延非同期ファイルツリー・Compact Folders・`.`キーによる隠しファイル切替を、[0033](./0033-file-tree-git-status-and-focus-refresh.md)でGit変更状態の色分けを、[0040](./0040-ui-design-system-chrome-and-motion.md)と[0042](./0042-sidebar-material-icons-and-git-view-styling.md)でサイドバーの配色とコントラスト基準を定めた。また、[0059](./0059-file-exclusion-layers-and-config.md)で除外規則の3層分離と`[file_tree]`設定を定めた。

現在、ファイルツリーは`ignore`の走査結果から除外項目を落としているため、`.gitignore`対象の`target/`や`.env`をツリー上で薄文字表示できない。また、`.`キーはドットファイルと`.gitignore`対象と`.git`をまとめて切り替える仕様になっており、`.agents/`のような通常のドットファイルを表示しつつ`target/`だけを折り畳んで見分けたい用途に合わない。さらに、Compact Foldersが`.gitignore`対象ディレクトリ配下まで自動展開すると大量の生成物を不要に走査する恐れがある。ファイルツリーの薄文字表示・Compact Folders境界・`.`キーの意味・除外理由確認の仕様を定める必要がある。なお、本ADRは[0026](./0026-file-tree-sidebar-and-deep-nesting-ux.md)のファイルツリー全体ではなく、隠しファイル表示と`.`キーの切替規則を更新する。

## 検討した選択肢

`.gitignore`対象のファイルツリー表示方式と`.`キーの役割については次の2案を比較した。

- 案A（既定で`.gitignore`対象を薄文字表示し、`.`キーでignore対象の表示と非表示を切り替える。ツリーは`read_dir`とignore評価で列挙し、Compact Folders境界と除外理由確認も組み込む）: `.agents/`などのドットファイルと`.env`などのignore済みファイルを両方見失わず、遅延1階層読み込みのため`target/`や`node_modules/`も展開しない限り負荷が増えない。`.`キー1回でignore対象を隠してツリーを簡潔にもできる。一方、`DirectoryEntry`・`FileTreeRow`への除外属性追加と、薄文字色のコントラスト設計が必要になる。
- 案B（既定で`.gitignore`対象を非表示のままにし、`.`キーで全件表示に切り替える）: 既定のツリー行数が少ない。しかし、`.gitignore`された`.env`や生成物の有無を確認するたびに`.`で切り替える必要があり、ZedやVS Codeの既定体験とも異なる。

## 決定

案Aを選ぶ。具体的な仕様は次の通りである。

- ディレクトリ列挙とignore属性の付与:
  - ファイルツリーの1階層読み込みは`std::fs::read_dir`で直下を列挙し、[0059](./0059-file-exclusion-layers-and-config.md)の共通除外（`[files].exclude`）と`[file_tree].exclude`に一致する項目を落とす。`show_dotfiles = false`のときは`.`始まりの項目も落とす。
  - 残った項目に対し、ディレクトリ単位で読み込んだignore規則（`.gitignore`・`.ignore`・グローバル除外）を評価し、`DirectoryEntry`と`FileTreeRow`へ`ignored`状態と除外元（`.gitignore`・グローバル除外・`[search].exclude`等）を保持する。
  - `show_ignored = false`（または`.`キーで非表示へ切替中）のときは`ignored`項目を列挙から除く。
- `.`キーの切替規則と選択位置の保護:
  - `.`キーはファイルツリーの`show_ignored`（ignore対象の表示/非表示）をトグルして再読み込みする。`[files].exclude`による共通除外（`.git`・`.DS_Store`等）は`.`キーでも解除しない。
  - トグルによって選択中の行が非表示になった場合は、表示されている最寄りの親ディレクトリへ選択を移す。
  - `.`キーでツリー表示を切り替えても、ファイル検索・Grep・プロジェクト横断置換の対象は変化させない。
- Compact Foldersの境界（[0026](./0026-file-tree-sidebar-and-deep-nesting-ux.md)拡張）:
  - 単一子フォルダの連結判定は表示対象の子だけを対象とする。
  - 通常ディレクトリと`ignored`ディレクトリの境界では連結を止め、`ignored`ディレクトリ配下への自動展開は抑止する。
- 配色・コントラストと除外理由の確認:
  - 行の文字色の優先順位は、Git変更色（[0033](./0033-file-tree-git-status-and-focus-refresh.md)）→`ThemeColor::IgnoredFile`（薄文字色）→通常色とする。`ignored`状態は親ディレクトリへ集約しない。
  - `ThemeColor::IgnoredFile`は[0040](./0040-ui-design-system-chrome-and-motion.md)と既存の`contrast.rs`の基準に従い、Mocha・Latteの通常行・選択行・非アクティブ選択行のすべてで4.5:1以上のコントラストを確保する。
  - ツリーフォーカス中に選択行が検索対象から除外される項目である場合は、下部ステータスバーの相対パス表示に除外理由の短い注記（例:`[ignored: .gitignore]`・`[excluded: search]`）を添えて確認できるようにする。

選んだ理由は、遅延1階層読み込みの軽さを保ったまま`.agents/`や`.env`の見落としを防ぎ、Compact Foldersの誤展開防止とWCAG AA基準の視認性まで一貫して実現できるためである。

他の選択肢を選ばなかった理由は次の通りである。

- `.gitignore`対象を既定非表示にする案: `.env`やビルド成果物の存在確認のたびに`.`トグルが必要になり、ZedやVS Codeと比べて探索の手間が増えるため。

## 影響

- ファイルツリーで`.agents/`や`.github/`が通常色で、`.direnv/`や`target/`やgitignore済みの`.env`が薄文字で表示され、`.`キーでignore対象を素早く隠せる。
- `target/`などの巨大ディレクトリへCompact Foldersが自動展開される事態を防げる。
- 検索結果に出ないファイルを選択したとき、`.gitignore`由来か`[search].exclude`由来かをステータスバーで即座に判別できる。
- ツリー上で`[files].exclude`を一時解除して`.git`内部を閲覧する機能は本ADRの対象外とする。
