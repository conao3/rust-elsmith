{
  description = "Elsmith: an Emacs Lisp language server";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
    flake-parts.url = "github:hercules-ci/flake-parts";
    treefmt-nix.url = "github:numtide/treefmt-nix";
    leanfran.url = "github:conao3/lean-leanfran/38b96a4350d38eb51ec69a645f816be766859970";
    leanfran.inputs.nixpkgs.follows = "nixpkgs";
    touchstone.url = "github:conao3/rust-lsp-touchstone/b47561b63e0826ef1fb095f0a3bf8d619eb6d637";
    touchstone.inputs.nixpkgs.follows = "nixpkgs";
  };

  outputs =
    inputs:
    inputs.flake-parts.lib.mkFlake { inherit inputs; } {
      imports = [ inputs.treefmt-nix.flakeModule ];
      systems = [
        "x86_64-linux"
        "aarch64-darwin"
      ];
      perSystem =
        { pkgs, system, ... }:
        {
          packages.default = pkgs.rustPlatform.buildRustPackage {
            pname = "elsmith";
            version = "0.1.0";
            src = pkgs.lib.cleanSource ./.;
            cargoLock.lockFile = ./Cargo.lock;
            meta = {
              mainProgram = "elsmith";
              license = pkgs.lib.licenses.asl20;
              platforms = pkgs.lib.platforms.unix;
            };
          };
          devShells.default = pkgs.mkShell {
            packages = with pkgs; [
              cargo
              clippy
              emacs-nox
              gcc
              gnumake
              lean4
              python3
              rust-analyzer
              rustc
              rustfmt
              inputs.leanfran.packages.${system}.leanfran
              inputs.touchstone.packages.${system}.default
            ];
            LEANFRAN_CLI = "${inputs.leanfran.packages.${system}.leanfran}/bin/leanfran";
            LEAN_SYSROOT = "${pkgs.lean4}";
          };
          treefmt.programs.nixfmt.enable = true;
          treefmt.programs.rustfmt.enable = true;
        };
    };
}
