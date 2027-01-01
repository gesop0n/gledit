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

`overlays.default` を使うと、`pkgs.gle` として参照できる。

```nix
nixpkgs.overlays = [ inputs.gledit.overlays.default ];
home.packages = [ pkgs.gle ];
```

## 開発環境

Nix FlakeでRustの開発環境を用意している。

```sh
nix develop
```
