# `gle` に言語サーバーを同梱するパッケージ（ADR-0061）。
{
  lib,
  symlinkJoin,
  linkFarm,
  makeBinaryWrapper,
  gle,
  rust-analyzer,
  gopls,
  clang-tools,
  nil,
}: let
  # `clang-tools` のほかのコマンドまで `PATH` に追加しないように、言語サーバーだけを並べる。
  languageServers = linkFarm "gledit-language-servers" [
    {
      name = "rust-analyzer";
      path = "${rust-analyzer}/bin/rust-analyzer";
    }
    {
      name = "gopls";
      path = "${gopls}/bin/gopls";
    }
    {
      name = "clangd";
      path = "${clang-tools}/bin/clangd";
    }
    {
      name = "nil";
      path = "${nil}/bin/nil";
    }
  ];

  # 利用者の `PATH` を優先するため、末尾に追加する。アプリがログインシェルや `direnv` の環境を
  # 取り込んだ後も末尾に並べられるように、同じディレクトリを変数でも知らせる。
  wrapperArgs = lib.escapeShellArgs [
    "--suffix"
    "PATH"
    ":"
    "${languageServers}"
    "--set"
    "GLEDIT_BUNDLED_PATH"
    "${languageServers}"
  ];
in
  symlinkJoin {
    name = "gledit-with-lsp-${gle.version}";
    paths = [gle];
    # バンドルの実行ファイルはMach-Oにするため、シェルスクリプトではないラッパーを作る。
    nativeBuildInputs = [makeBinaryWrapper];

    # macOSがこのパッケージのバンドルとして扱うように、Info.plist、アイコン、実行ファイルは
    # リンクではなく複製にする。CLIの `gle` は、親の環境をそのまま使うことを知らせる
    # ラッパーにする。
    postBuild = ''
      contents="$out/Applications/Gledit.app/Contents"
      original="${gle}/Applications/Gledit.app/Contents"
      for file in Info.plist Resources/Gledit.icns; do
        rm "$contents/$file"
        cp "$original/$file" "$contents/$file"
      done
      rm "$contents/MacOS/gle" "$out/bin/gle"
      cp "$original/MacOS/gle" "$contents/MacOS/.gle-unwrapped"
      makeWrapper "$contents/MacOS/.gle-unwrapped" "$contents/MacOS/gle" ${wrapperArgs}
      makeWrapper "$contents/MacOS/.gle-unwrapped" "$contents/MacOS/gle-cli" ${wrapperArgs} \
        --set GLEDIT_CLI_LAUNCH 1
      ln -s ../Applications/Gledit.app/Contents/MacOS/gle-cli "$out/bin/gle"
    '';

    meta =
      gle.meta
      // {
        description = "Gledit bundled with rust-analyzer, gopls, clangd and nil";
      };
  }
