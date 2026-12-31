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

        gle = pkgs.callPackage ./package.nix {};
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
