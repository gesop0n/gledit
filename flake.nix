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
        gleWithLsp = pkgs.callPackage ./package-with-lsp.nix {inherit gle;};
        appFor = package: {
          type = "app";
          program = lib.getExe package;
          meta = {
            inherit (package.meta) description;
          };
        };
      in {
        packages = {
          inherit gle;
          gle-with-lsp = gleWithLsp;
          default = gle;
        };

        apps = {
          gle = appFor gle;
          gle-with-lsp = appFor gleWithLsp;
          default = appFor gle;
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
        gle-with-lsp = self.packages.${final.stdenv.hostPlatform.system}.gle-with-lsp;
      };
    };
}
