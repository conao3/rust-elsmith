{
  description = "elsmith: an Emacs Lisp language server";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
    flake-parts.url = "github:hercules-ci/flake-parts";
    treefmt-nix.url = "github:numtide/treefmt-nix";
    crane.url = "github:ipetkov/crane";
    leanfran.url = "github:conao3/lean-leanfran";
    leanfran.inputs.nixpkgs.follows = "nixpkgs";
    leankeel = {
      url = "github:conao3/rust-leankeel";
      inputs.nixpkgs.follows = "nixpkgs";
      inputs.leanfran.follows = "leanfran";
    };
    touchstone.url = "github:conao3/rust-lsp-touchstone";
    touchstone.inputs.nixpkgs.follows = "nixpkgs";
    vow.url = "github:conao3/vow.el";
    vow.flake = false;
    vowls.url = "github:conao3/vowls.el";
    vowls.flake = false;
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
        let
          inherit (pkgs) lib;
          craneLib = inputs.crane.mkLib pkgs;
          commonArgs = {
            pname = "elsmith";
            version = (lib.importTOML ./Cargo.toml).package.version;
            src = lib.fileset.toSource {
              root = ./.;
              fileset = lib.fileset.unions [
                ./.leanfran
                ./Cargo.lock
                ./Cargo.toml
                ./build.rs
                ./data/package-lint
                ./lean
                ./src
                ./tests/fixtures
                (lib.fileset.fileFilter (file: file.hasExt "rs") ./tests)
              ];
            };
            strictDeps = true;
            LEANFRAN_OFFLINE = "1";
          };
        in
        {
          packages.default = craneLib.buildPackage (
            commonArgs
            // {
              cargoArtifacts = craneLib.buildDepsOnly commonArgs;
              meta = {
                mainProgram = "elsmith";
                license = lib.licenses.gpl3Plus;
                platforms = lib.platforms.unix;
              };
            }
          );
          devShells.default = pkgs.mkShell {
            packages = with pkgs; [
              cargo
              clippy
              emacs-nox
              gcc
              gnumake
              neovim
              lean4
              python3
              rust-analyzer
              rustc
              rustfmt
              inputs.leanfran.packages.${system}.leanfran
              inputs.leankeel.packages.${system}.default
              inputs.touchstone.packages.${system}.default
            ];
            LEANFRAN_CLI = "${inputs.leanfran.packages.${system}.leanfran}/bin/leanfran";
            LEAN_SYSROOT = "${pkgs.lean4}";
            ELSMITH_TEST_VOW = inputs.vow.outPath;
            ELSMITH_TEST_VOWLS = inputs.vowls.outPath;
          };
          treefmt.programs.nixfmt.enable = true;
          treefmt.programs.rustfmt.enable = true;
        };
    };
}
