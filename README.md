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
  <a href="#emacs-catalog">Emacs catalog</a> |
  <a href="#cli">CLI</a> |
  <a href="#workspace-trust">Workspace trust</a> |
  <a href="#development">Development</a> |
  <a href="AGENTS.md">Proofs and mutation audit</a>
</p>

# Elsmith

Elsmith implements milestone M2. It parses Emacs Lisp into a lossless syntax tree, analyzes Lisp-2 scopes and indexes the workspace. It answers these requests over stdio:

- `textDocument/completion` and `completionItem/resolve` offer local bindings, workspace definitions and the Emacs catalog. The candidates depend on the context: a function, a variable, a keyword, a quoted symbol or a feature after `require`. A resolved item can insert the missing `(require 'FEATURE)`, but only when the client lists `additionalTextEdits` in `completionItem.resolveSupport.properties`.
- `textDocument/hover` shows the argument list, the role of the symbol, where it is defined and the docstring as Markdown or plain text.
- `textDocument/signatureHelp` marks the active parameter across `&optional`, `&rest` and `&key`.
- `textDocument/semanticTokens/full`, `full/delta` and `range` classify symbols with the roles of Emacs 31.1 `elisp-scope`.
- `textDocument/inlayHint` and `inlayHint/resolve` label call arguments with parameter names.
- `workspace/symbol` searches definitions in open buffers and indexed files.
- `textDocument/definition`, `declaration` and `references` cross files. An open buffer always replaces the file on disk, even while unsaved. Standard library definitions open from a decompressed copy of the `.el.gz` file. A C primitive opens the C source when that version is installed; otherwise the definition is empty and hover shows the built-in name, argument list and docstring.
- `textDocument/documentSymbol`, `documentHighlight`, `foldingRange` and `selectionRange` work within one file.

The parser reads the full Emacs reader syntax, recovers from broken input and preserves every byte of the source. It re-parses edits incrementally and stops at the first unchanged top-level form. Diagnostics, code actions, rename and formatting belong to later milestones.

The Rust executable runs with no Emacs or Lean installation. Without Emacs, every request still works on the open buffers and the workspace index. Lean proves the rules for positions, replacements, the lifecycle, capabilities, the `lexical-binding` cookie, symbol resolution and the active signature parameter. [leanfran](https://github.com/conao3/lean-leanfran) compiles these rules into the executable. Verification also relies on the code generator, Rust's parser, framing and JSON adapters, the atomic response claim, and filesystem canonicalization. Tests cover those integration points. They parse the Emacs 31.1 `lisp/` tree, apply random edits, compare symbol roles with Emacs `elisp-scope` and run live sessions with [lsp-touchstone](https://github.com/conao3/rust-lsp-touchstone).

## Emacs catalog

The server finds Emacs in this order: `--emacs`, `emacs_path` in `$XDG_CONFIG_HOME/elsmith/config.toml`, then the absolute directories of `PATH`. Each path must be absolute, and an `emacs` inside a workspace root is skipped. Project files never choose the Emacs binary.

On the first start for an Emacs binary, a background job runs `emacs -Q --batch` in an empty temporary directory with an empty environment except `HOME`. The job records the function, macro, special form, variable and feature tables of that Emacs before it loads anything. Only then does it load `help-fns` to name the C files of primitives. It evaluates no project code. Elsmith stores the result in `$XDG_CACHE_HOME/elsmith/catalog/KEY.json`. `KEY` hashes the real path, modification time and size of the binary and the catalog schema. The file also records the Emacs version and the `load-path` order. Elsmith rebuilds the catalog when those load path directories change. Standard library sources from `.el.gz` files are written once, read-only, to `$XDG_CACHE_HOME/elsmith/stdlib/KEY/RELATIVE-PATH.el`.

```bash
elsmith catalog build-catalog [--emacs PATH] [--force]
elsmith catalog show-catalog [--emacs PATH]
```

Startup on x86_64 Linux with Emacs 31.1, release build, median of 7 runs (lower is better):

| Measurement | No catalog cache | With catalog cache |
| --- | ---: | ---: |
| Process start to `initialize` response | 1.4 ms | 1.4 ms |
| Process start to the first hover that needs the catalog | 1,384 ms | 24.8 ms |

`make bench-startup` repeats the measurement and writes `test-out/startup.json`.

## Project environment

Elsmith reads the project configuration as data and never evaluates it. The load path comes from these sources, in priority order:

1. `load_paths` in the user `config.toml`.
2. `load_paths` in `elsmith.toml` at the workspace root. `ignored_paths` excludes directories from the index. Other keys, including `emacs_path`, are ignored and logged.
3. Installed packages in `.keg/VERSION/elpa/`, `.eask/VERSION/elpa/` and `.cask/VERSION/elpa/`, plus literal `load-paths` entries in `Eask`.
4. Literal strings for `elisp-flymake-byte-compile-load-path` or `load-path` in `.dir-locals.el`, then `lisp/`, `test/` and the root.
5. `EMACSLOADPATH`, only for a trusted workspace.

The index walks each root with `.gitignore` rules and reads the load path directories outside it. It watches each directory without recursion and also accepts `workspace/didChangeWatchedFiles`.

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
elsmith catalog build-catalog [--emacs PATH] [--force]
elsmith catalog show-catalog [--emacs PATH]
elsmith trust list-roots
elsmith trust add-root --path DIR
elsmith trust remove-root --path DIR
```

Use `--output json|text|table` for CLI reports. JSON is the default. `--debug` logs to stderr when no server log file is selected. `--version` prints the version, and a trailing `help` shows command help.

`check-file` reports `File`, `LexicalBinding`, `Lines`, `Bytes` and `Diagnostics`. `LexicalBinding` follows the cookie scanner of Emacs 31.1 `load`. The cookie must sit in a comment on the first line, or on the second line after a shebang. `nil` gives `false`, any other value gives `true`, and a missing cookie gives `null`. A `Local Variables:` block at the end of the file is ignored. M2 returns an empty diagnostics array.

`build-catalog` and `show-catalog` report the Emacs path, version, cache file and the number of functions, primitives, special forms, macros, autoloads, variables, features and libraries. `show-catalog` fails with 254 when no catalog is cached.

CLI exit codes are 0 for success, 252 for usage errors, 254 for rejected input, and 255 for other failures. The stdio process returns 0 on `exit` after `shutdown` and 1 on an early `exit` or EOF.

## Workspace trust

The user manages trust with `elsmith trust add-root` and `elsmith trust remove-root`. The list lives in `$XDG_CONFIG_HOME/elsmith/trusted-roots.toml` or `$HOME/.config/elsmith/trusted-roots.toml`. Set `ELSMITH_CONFIG_DIR` to an absolute directory to use a different list.

Each workspace root must match a canonical directory in the list. Resolved file and dependency targets must also lie inside a trusted canonical root, including targets reached through symbolic links. The server tracks an epoch that advances when it observes a revocation. Changes to trust come exclusively from the user allowlist. Initialization options, configuration notifications, project files and execute commands have no trust authority.

Trust delegates permission to execute project code when a future evaluator is enabled. Grant it only to projects and dependencies you are willing to execute. The catalog job runs without trust because it uses only a user-chosen Emacs binary in an isolated directory and loads no project file.

## Development

```bash
nix develop --command make build
nix fmt -- --ci
nix develop --command make check
nix develop --command make audit
nix develop --command make check-protocol
nix build
```

`make check` runs formatting, Clippy, Lean proof checking and Rust tests. Stage the generated `lean/` and `.leanfran/cache/` files before this check. The tests parse every `.el` and `.el.gz` file of the devShell Emacs, so the check requires Emacs. `make corpus` prints the corpus statistics. `make audit` checks for gaps in the theorems with leanassay. `make check-protocol` records a strict-client session and two proxy sessions in `test-out/`. One proxy session declares no client capabilities, and the other declares UTF-8 positions, Markdown and resolve support. Every report must have zero errors and zero warnings. `make scope-oracle` regenerates `tests/fixtures/scope/expected.json` with Emacs `elisp-scope`, and `make lexical-oracle` regenerates the `lexical-binding` fixtures.
