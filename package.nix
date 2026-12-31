{
  lib,
  stdenv,
  rustPlatform,
  writeText,
}: let
  cargoToml = lib.importTOML ./Cargo.toml;
  inherit (cargoToml.workspace.package) version;

  infoPlist = writeText "Info.plist" (lib.generators.toPlist {escape = true;} {
    CFBundleInfoDictionaryVersion = "6.0";
    CFBundleName = "Gledit";
    CFBundleDisplayName = "Gledit";
    CFBundleIdentifier = "io.github.gesop0n.gledit";
    CFBundleVersion = version;
    CFBundleShortVersionString = version;
    CFBundleExecutable = "gle";
    CFBundleIconFile = "Gledit";
    CFBundlePackageType = "APPL";
    NSHighResolutionCapable = true;
    LSApplicationCategoryType = "public.app-category.developer-tools";
    CFBundleDocumentTypes = [
      {
        CFBundleTypeName = "Text, source code, file or folder";
        CFBundleTypeRole = "Editor";
        # public.data と public.folder はほぼすべてが該当するため、Gleditが
        # 既定のアプリに選ばれないようにする。
        LSHandlerRank = "Alternate";
        LSItemContentTypes = [
          "public.text"
          "public.source-code"
          "public.data"
          "public.folder"
        ];
      }
    ];
  });
in
  rustPlatform.buildRustPackage {
    pname = "gledit";
    inherit version;

    src = lib.fileset.toSource {
      root = ./.;
      fileset = lib.fileset.unions [
        ./Cargo.toml
        ./Cargo.lock
        ./assets
        ./crates
      ];
    };

    cargoLock.lockFile = ./Cargo.lock;

    # gpui_platform_apple's build.rs looks for ../gpui first and otherwise runs
    # `cargo metadata` inside the vendored crate directory, which fails in the
    # Nix sandbox due to the relative vendor directory path.
    postPatch = lib.optionalString stdenv.hostPlatform.isDarwin ''
      vendor_dir="$(dirname "$cargoDepsCopy/gpui_platform_apple-"*/Cargo.toml)/.."
      gpui_dirs=("$vendor_dir"/gpui-[0-9]*)
      if [ "''${#gpui_dirs[@]}" -ne 1 ] || [ ! -f "''${gpui_dirs[0]}/src/gpui.rs" ]; then
        echo "expected a single vendored gpui crate in $vendor_dir" >&2
        exit 1
      fi
      ln -s "$(basename "''${gpui_dirs[0]}")" "$vendor_dir/gpui"
    '';

    # macOSがInfo.plistを適用するように実体はバンドル内に置き、CLIの `gle` は
    # シンボリックリンクで提供する。
    postInstall = lib.optionalString stdenv.hostPlatform.isDarwin ''
      contents="$out/Applications/Gledit.app/Contents"
      install -Dm644 ${infoPlist} "$contents/Info.plist"
      install -Dm644 assets/Gledit.icns "$contents/Resources/Gledit.icns"
      mkdir -p "$contents/MacOS"
      mv "$out/bin/gle" "$contents/MacOS/gle"
      ln -s ../Applications/Gledit.app/Contents/MacOS/gle "$out/bin/gle"
    '';

    meta = {
      description = "Lightweight Vim-first GUI code editor written in Rust and GPUI";
      homepage = "https://github.com/gesop0n/gledit";
      mainProgram = "gle";
      platforms = lib.platforms.darwin;
    };
  }
