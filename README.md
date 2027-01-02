<div align="center">
  <img src="assets/icon.png" alt="Gledit icon" width="128" height="128" />
  <h1>Gledit</h1>
  <p>Rust 製自分用の軽量な GUI エディタ</p>
</div>

## 作成理由

普段はT3 Codeで開発しながら、コードの確認や編集にZedを使っている。
ZedはVimモード中でもマウス操作が混ざるため、完全にVim操作へ振り切れておらず使いにくいと感じている。

ターミナルのNeovimを使う選択肢もあるが、T3 Codeから直接開きにくく、Neovim自体にもとても馴染み深いわけではない。
そのため、余計な機能を省いてVim操作に振り切ったエディタを自作する。

## ビルドと実行

Nix Flakeで `gle` バイナリをビルドして起動できる（現在はmacOS向け）。

```sh
nix build
./result/bin/gle README.md
```

直接起動するときは `nix run` を使う。

```sh
nix run -- README.md
```

### 言語サーバーを同梱するパッケージ

`gle-with-lsp` は `rust-analyzer`、`gopls`、`clangd`、`nil` を同梱する。

```sh
nix build .#gle-with-lsp
./result/bin/gle README.md
```

同梱した言語サーバーは `PATH` の末尾に追加されるため、`nix develop`、`direnv`、`rustup`、Homebrewなどで用意した言語サーバーがあれば、そちらが使われる。
RustとGoのツールチェーン（`cargo`、`rustc`、`go`）は同梱しないため、別に導入する。

言語サーバーが起動しないときは、`:lsp-info` で実行ファイル、環境の取得元、失敗の理由を確認する。

### direnvの環境を使う

`config.toml` に次の指定を追加すると、`.envrc` があるプロジェクトでは `direnv` の環境で言語サーバーとフォーマッタを起動する。
`direnv allow` は自動では実行されないため、先に端末で許可する。

```toml
[env]
direnv = true
```

`.envrc` を許可または変更した後は、`:reload-config` を実行する。
環境が評価し直され、起動に失敗した言語サーバーは再試行し、環境が変わった言語サーバーは再起動する。

## Home Managerでの導入

`flake.nix` の `inputs` にこのリポジトリを追加し、`home.packages` へ渡す。

```nix
# flake.nix
{
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
    home-manager.url = "github:nix-community/home-manager";
    gledit.url = "github:gesop0n/gledit";
  };
}
```

```nix
# home.nix
{
  pkgs,
  inputs,
  ...
}: {
  home.packages = [
    inputs.gledit.packages.${pkgs.stdenv.hostPlatform.system}.default
  ];
}
```

言語サーバーを同梱する場合は、`default` の代わりに `gle-with-lsp` を指定する。

```nix
# home.nix
home.packages = [
  inputs.gledit.packages.${pkgs.stdenv.hostPlatform.system}.gle-with-lsp
];
```

`overlays.default` を使うと、`pkgs.gle` と `pkgs.gle-with-lsp` として参照できる。

```nix
nixpkgs.overlays = [ inputs.gledit.overlays.default ];
home.packages = [ pkgs.gle-with-lsp ];
```

## 開発環境

Nix FlakeでRustの開発環境を用意している。

```sh
nix develop
```
