{
  description = "Gledit - lightweight editor written in Rust";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
    flake-utils.url = "github:numtide/flake-utils";
  };

  outputs = {
    self,
    nixpkgs,
    flake-utils,
    ...
  }:
    flake-utils.lib.eachDefaultSystem (
      system: let
        pkgs = nixpkgs.legacyPackages.${system};
        inherit (pkgs) lib;
        cargoToml = builtins.fromTOML (builtins.readFile ./Cargo.toml);

        gle = pkgs.rustPlatform.buildRustPackage {
          pname = "gledit";
          version = cargoToml.workspace.package.version;

          src = lib.fileset.toSource {
            root = ./.;
            fileset = lib.fileset.unions [
              ./Cargo.toml
              ./Cargo.lock
              ./crates
            ];
          };

          cargoLock.lockFile = ./Cargo.lock;

          # gpui_platform_apple's build.rs looks for ../gpui first and otherwise runs
          # `cargo metadata` inside the vendored crate directory, which fails in the
          # Nix sandbox due to the relative vendor directory path.
          postPatch = lib.optionalString pkgs.stdenv.hostPlatform.isDarwin ''
            vendor_dir="$(dirname "$cargoDepsCopy/gpui_platform_apple-"*/Cargo.toml)/.."
            gpui_dirs=("$vendor_dir"/gpui-[0-9]*)
            if [ "''${#gpui_dirs[@]}" -ne 1 ] || [ ! -f "''${gpui_dirs[0]}/src/gpui.rs" ]; then
              echo "expected a single vendored gpui crate in $vendor_dir" >&2
              exit 1
            fi
            ln -s "$(basename "''${gpui_dirs[0]}")" "$vendor_dir/gpui"
          '';

          meta = {
            description = "Lightweight Vim-first GUI code editor written in Rust and GPUI";
            homepage = "https://github.com/gesop0n/gledit";
            mainProgram = "gle";
            platforms = lib.platforms.darwin;
          };
        };
        gleApp = {
          type = "app";
          program = lib.getExe gle;
          meta = {
            inherit (gle.meta) description;
          };
        };
      in {
        packages = {
          inherit gle;
          default = gle;
        };

        apps = {
          gle = gleApp;
          default = gleApp;
        };

        devShells.default = pkgs.mkShell {
          packages = with pkgs; [
            rustc
            cargo
            rustfmt
            clippy
            rust-analyzer
          ];

          RUST_SRC_PATH = "${pkgs.rustPlatform.rustLibSrc}";
        };
      }
    )
    // {
      overlays.default = final: _prev: {
        gle = self.packages.${final.stdenv.hostPlatform.system}.gle;
      };
    };
}
