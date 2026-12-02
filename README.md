<p align="center">
  <img src="docs/assets/banner.png" alt="Elsmith, an Emacs Lisp language server" width="880">
</p>

<p align="center"><strong>An Emacs Lisp language server with Lean-proved protocol and editing rules</strong></p>

<p align="center">
  <a href="https://github.com/conao3/rust-elsmith/actions/workflows/ci.yml"><img src="https://github.com/conao3/rust-elsmith/actions/workflows/ci.yml/badge.svg?branch=master" alt="CI"></a>
  <a href="LICENSE"><img src="https://img.shields.io/github/license/conao3/rust-elsmith" alt="License: Apache-2.0"></a>
  <a href="Cargo.toml"><img src="https://img.shields.io/badge/Rust-edition%202024-orange" alt="Rust edition 2024"></a>
  <a href="audit/lean-toolchain"><img src="https://img.shields.io/badge/Lean-v4.35.0-blue" alt="Lean v4.35.0"></a>
  <a href="https://github.com/conao3/rust-elsmith/stargazers"><img src="https://img.shields.io/github/stars/conao3/rust-elsmith?style=flat" alt="GitHub stars"></a>
</p>

<p align="center">
  <a href="#install-and-run">Install and run</a> |
  <a href="#cli">CLI</a> |
  <a href="#workspace-trust">Workspace trust</a> |
  <a href="#development">Development</a> |
  <a href="AGENTS.md">Proofs and mutation audit</a>
</p>

# Elsmith

Elsmith implements milestone M1. It parses Emacs Lisp into a lossless syntax tree and analyzes Lisp-2 scopes. It answers same-file navigation requests over stdio:

- `textDocument/documentSymbol` lists definitions under their `;;;` section headings.
- `textDocument/definition` and `textDocument/declaration` jump to local binders, definitions, `declare-function`, `autoload` and value-less `defvar` declarations.
- `textDocument/references` and `textDocument/documentHighlight` follow one symbol identity. A local value binding, a function and quoted data with the same spelling remain distinct.
- `textDocument/foldingRange` folds S-expressions, comment blocks and `;;;` sections.
- `textDocument/selectionRange` expands from a token through each enclosing form.

The parser reads the full Emacs reader syntax, recovers from broken input and preserves every byte of the source. It re-parses edits incrementally and stops at the first unchanged top-level form. Emacs evaluation, diagnostics, completion and cross-file navigation belong to later milestones.

The Rust executable runs with no Emacs or Lean installation. Lean proves the rules for positions, replacements, the lifecycle, capabilities, the `lexical-binding` cookie and symbol resolution. [leanfran](https://github.com/conao3/lean-leanfran) compiles these rules into the executable. Verification also relies on the code generator, Rust's parser, framing and JSON adapters, the atomic response claim, and filesystem canonicalization. Tests cover those integration points. They parse the Emacs 31.1 `lisp/` tree, apply random edits and run live sessions with [lsp-touchstone](https://github.com/conao3/rust-lsp-touchstone).

## Install and run

From a checkout with Nix flakes enabled:

```bash
nix profile add .
elsmith server run-server
```

Run directly from the checkout with `nix run . -- server run-server`. The flake targets x86_64 Linux and aarch64 macOS.

Configure an LSP client for Emacs Lisp to start `["elsmith", "server", "run-server"]`. The server reserves stdout for LSP frames.

## CLI

```text
elsmith server run-server [--emacs PATH] [--log-file PATH]
elsmith check check-file --file PATH [--emacs PATH]
elsmith trust list-roots
elsmith trust add-root --path DIR
elsmith trust remove-root --path DIR
```

Use `--output json|text|table` for CLI reports. JSON is the default. `--debug` logs to stderr when no server log file is selected. `--version` prints the version, and a trailing `help` shows command help. M0 accepts `--emacs` for later milestones and runs with zero external processes.

`check-file` reports `File`, `LexicalBinding`, `Lines`, `Bytes` and `Diagnostics`. `LexicalBinding` follows the cookie scanner of Emacs 31.1 `load`. The cookie must sit in a comment on the first line, or on the second line after a shebang. `nil` gives `false`, any other value gives `true`, and a missing cookie gives `null`. A `Local Variables:` block at the end of the file is ignored. M1 returns an empty diagnostics array.

CLI exit codes are 0 for success, 252 for usage errors, 254 for rejected input, and 255 for other failures. The stdio process returns 0 on `exit` after `shutdown` and 1 on an early `exit` or EOF.

## Workspace trust

The user manages trust with `elsmith trust add-root` and `elsmith trust remove-root`. The list lives in `$XDG_CONFIG_HOME/elsmith/trusted-roots.toml` or `$HOME/.config/elsmith/trusted-roots.toml`. Set `ELSMITH_CONFIG_DIR` to an absolute directory to use a different list.

Each workspace root must match a canonical directory in the list. Resolved file and dependency targets must also lie inside a trusted canonical root, including targets reached through symbolic links. The server tracks an epoch that advances when it observes a revocation. Changes to trust come exclusively from the user allowlist. Initialization options, configuration notifications, project files and execute commands have no trust authority.

Trust delegates permission to execute project code when a future evaluator is enabled. Grant it only to projects and dependencies you are willing to execute.

## Development

```bash
nix develop --command make build
nix fmt -- --ci
nix develop --command make check
nix develop --command make audit
nix develop --command make check-protocol
nix build
```

`make check` runs formatting, Clippy, Lean proof checking and Rust tests. Stage the generated `lean/` and `.leanfran/cache/` files before this check. The tests parse every `.el` and `.el.gz` file of the devShell Emacs, so the check requires Emacs. `make corpus` prints the corpus statistics. `make audit` checks for gaps in the theorems with leanassay. `make check-protocol` records a strict-client session and a proxy session in `test-out/`. Both reports must have zero errors and zero warnings.
