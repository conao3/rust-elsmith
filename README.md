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
  <a href="#emacs-catalog">Emacs catalog</a> |
  <a href="#project-environment">Project environment</a> |
  <a href="#install-and-run">Install and run</a> |
  <a href="#cli">CLI</a> |
  <a href="#workspace-trust">Workspace trust</a> |
  <a href="#development">Development</a> |
  <a href="AGENTS.md">Proofs and mutation audit</a>
</p>

# Elsmith

Elsmith implements milestone M4. It parses Emacs Lisp into a lossless syntax tree, analyzes Lisp-2 scopes and indexes the workspace. It answers these requests over stdio:

- `textDocument/completion` and `completionItem/resolve` offer local bindings, workspace definitions and the Emacs catalog. The candidates depend on the context: a function, a variable, a keyword, a quoted symbol or a feature after `require`. Resolving a workspace definition whose feature the file does not require yet adds `(require 'FEATURE)` when the client lists `additionalTextEdits` in `completionItem.resolveSupport.properties`.
- `textDocument/hover` shows the argument list, the role of the symbol, where it is defined and the docstring as Markdown or plain text.
- `textDocument/signatureHelp` marks the active parameter across `&optional`, `&rest` and `&key`.
- `textDocument/semanticTokens/full`, `full/delta` and `range` classify symbols with the roles of Emacs 31.1 `elisp-scope`.
- `textDocument/inlayHint` and `inlayHint/resolve` label call arguments with parameter names.
- `workspace/symbol` searches definitions in open buffers and indexed files.
- `textDocument/definition`, `declaration` and `references` cross files. The text of an open buffer, saved or not, takes precedence over the file on disk. Standard library definitions open from a decompressed copy of the `.el.gz` file. A C primitive or variable opens at its definition when the C source of that Emacs is installed. Otherwise the definition result is empty, and hover still shows the argument list, the C file name and the docstring.
- `textDocument/documentSymbol`, `documentHighlight`, `foldingRange` and `selectionRange` work within one file.
- `textDocument/prepareRename` and `rename` update lexical bindings and uniquely defined workspace functions. Local renames use the Lean capture check. Workspace renames require an editable definition and statically resolved references with round-trippable source ranges.
- `textDocument/formatting`, `rangeFormatting` and `onTypeFormatting` indent code using the Emacs 31.1 table and static `(declare (indent N))` declarations. Edits affect leading whitespace. The formatter preserves comment and string contents and skips forms with function indenters or unclosed strings.
- `textDocument/prepareCallHierarchy` and `callHierarchy/incomingCalls` and `outgoingCalls` trace direct calls and statically named higher-order calls between workspace and local functions.

The parser reads the full Emacs reader syntax, recovers from broken input and preserves every byte of the source. It re-parses edits incrementally and stops at the first unchanged top-level form.

The Rust executable runs with no Emacs or Lean installation. Without Emacs, static features use the open buffers and the workspace index. Lean proves the rules for positions, replacements, the lifecycle, capabilities, the `lexical-binding` cookie, symbol resolution, the active signature parameter and diagnostic snapshot acceptance. [leanfran](https://github.com/conao3/lean-leanfran) compiles these rules into the executable. Verification also relies on the code generator, Rust's parser, framing and JSON adapters, the atomic response claim, and filesystem canonicalization. Tests cover those integration points. They parse the Emacs 31.1 `lisp/` tree, apply random edits, compare symbol roles with Emacs `elisp-scope` and run live sessions with [lsp-touchstone](https://github.com/conao3/rust-lsp-touchstone).

## Emacs catalog

The server finds Emacs in this order: `--emacs`, `emacs_path` in `$XDG_CONFIG_HOME/elsmith/config.toml`, then the absolute directories of `PATH`. `--emacs` and `emacs_path` must be absolute. The search skips relative `PATH` entries and any `PATH` entry whose directory or resolved binary lies inside a workspace root. Project files never choose the Emacs binary.

On the first start for an Emacs binary, a background job runs `emacs -Q --batch` in an empty temporary directory. It clears the environment and sets only `HOME`, to that directory. The job records the function, macro, special form, variable and feature tables of that Emacs before it loads anything. Only then does it load `help-fns` to name the C files of primitives and C variables. It evaluates no project code. Elsmith stores the result in `$XDG_CACHE_HOME/elsmith/catalog/KEY.json`. `KEY` is a hash of the catalog schema and the real path, modification time and size of the binary. The file also records the Emacs version and the `load-path` order. Elsmith rebuilds the catalog when any of those `load-path` directories changes. Standard library sources from `.el.gz` files are written once, read-only, to `$XDG_CACHE_HOME/elsmith/stdlib/KEY/RELATIVE-PATH.el`.

```bash
elsmith catalog build-catalog [--emacs PATH] [--force]
elsmith catalog show-catalog [--emacs PATH]
```

On x86_64 Linux with Emacs 31.1 and a release build, the median of 7 runs from process start to the `initialize` response is 1.4 ms, with or without a cached catalog. The first hover that needs the catalog arrives after 1,384 ms when the catalog must be built and after 24.8 ms when it is cached. `make bench-startup` repeats the measurement and writes `test-out/startup.json`.

## Project environment

Elsmith reads the project configuration as data and never evaluates it. The load path comes from these sources, in priority order:

1. `load_paths` in the user `config.toml`.
2. `load_paths` in `elsmith.toml` at the workspace root. `ignored_paths` excludes directories from the index. Other keys, including `emacs_path`, are ignored and logged.
3. Installed packages in `.keg/VERSION/elpa/`, `.eask/VERSION/elpa/` and `.cask/VERSION/elpa/` when the matching `Keg`, `Eask` or `Cask` file exists, plus literal `load-path` and `load-paths` entries in `Eask`.
4. Literal strings for `elisp-flymake-byte-compile-load-path` or `load-path` in `.dir-locals.el`, then `lisp/`, `test/` and the root.
5. `EMACSLOADPATH`, only for a trusted workspace.

The index walks each root with `.gitignore` rules. It also reads the files directly inside each load path directory that lies outside the root or under `.keg`, `.eask` or `.cask`. It watches every indexed directory without recursion and also accepts `workspace/didChangeWatchedFiles`.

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

`check-file` reports `File`, `LexicalBinding`, `Lines`, `Bytes` and `Diagnostics`. `LexicalBinding` follows the cookie scanner of Emacs 31.1 `load`. The cookie must sit in a comment on the first line, or on the second line after a shebang. `nil` gives `false`, any other value gives `true`, and a missing cookie gives `null`. A `Local Variables:` entry for this setting produces a warning. `Diagnostics` contains the static findings with zero-based UTF-16 positions. Symbol checks also use the cached Emacs catalog when available.

`build-catalog` and `show-catalog` report the Emacs path, version, cache file, standard library cache directory and the number of functions, primitives, special forms, macros, autoloads, variables, features and libraries. `build-catalog` also reports whether it reused the cache and how long it took. `show-catalog` exits with 254 when no catalog is cached.

CLI exit codes are 0 for success, 252 for usage errors, 254 for rejected input, and 255 for other failures. The stdio process returns 0 on `exit` after `shutdown` and 1 on an early `exit` or EOF.

## Workspace trust

The user manages trust with `elsmith trust add-root` and `elsmith trust remove-root`. The list lives in `$XDG_CONFIG_HOME/elsmith/trusted-roots.toml` or `$HOME/.config/elsmith/trusted-roots.toml`. Set `ELSMITH_CONFIG_DIR` to an absolute directory to use a different list.

Each workspace root must match a canonical directory in the list. Resolved file and dependency targets must also lie inside a trusted canonical root, including targets reached through symbolic links. The server tracks an epoch that advances when it observes a revocation. Changes to trust come exclusively from the user allowlist. Initialization options, configuration notifications, project files and execute commands have no trust authority.

Trust delegates permission to execute project code during byte compilation, linting and macro expansion. Grant it only to projects and dependencies you are willing to execute. Each job has its own temporary directory, a cleared environment and a ten-second time limit. Revocation stops running jobs and clears their diagnostics and macro expansions. The catalog job uses only the user-chosen Emacs binary and standard libraries, so it runs in untrusted workspaces as well.

## Diagnostics and code actions

Syntax errors, arity mismatches, unused lexical locals, unknown symbols and footer-only `lexical-binding` are checked as you edit. When a trusted document is saved, one disposable Emacs process runs the byte compiler, Checkdoc and package-lint if the package is available. The server waits for imported open buffers to match their saved files. Rapid saves are grouped and the newest eligible snapshot enters the queue. Pull-capable clients receive document and workspace diagnostic reports. Other clients receive push notifications, including an empty list when findings clear.

Code actions can prefix an unused lexical local with `_` or insert a `require` for a uniquely resolved feature. Adding or moving a `lexical-binding` cookie is an explicit refactor because it can change how the file executes.

To expand a project macro, call `workspace/executeCommand` with command `elsmith.expandMacro` and one argument containing `uri` and the LSP `position` of the macro name in a call. In a trusted workspace with saved dependencies, the result contains `once` and `all` with the expansions from `macroexpand-1` and `macroexpand-all`. Elsmith caches the result until the diagnostic snapshot changes.

## Editor setup

Add the following entry to `eglot-server-programs` for Eglot.

```elisp
(add-to-list 'eglot-server-programs
             '(emacs-lisp-mode . ("elsmith" "server" "run-server")))
```

Add the equivalent entry to `vowls-server-programs` for vowls.

```elisp
(add-to-list 'vowls-server-programs
             '((emacs-lisp-mode :language-id "emacs-lisp")
               . ("elsmith" "server" "run-server")))
```

Neovim uses the `lisp` filetype for both Emacs Lisp and Common Lisp. Match `*.el` when starting Elsmith.

```lua
vim.api.nvim_create_autocmd({ "BufReadPost", "BufNewFile" }, {
  pattern = "*.el",
  callback = function(event)
    vim.lsp.start({
      name = "elsmith",
      cmd = { "elsmith", "server", "run-server" },
      root_dir = vim.fs.root(event.buf, { "elsmith.toml", ".git" })
        or vim.fs.dirname(vim.api.nvim_buf_get_name(event.buf)),
      get_language_id = function() return "emacs-lisp" end,
    }, { bufnr = event.buf })
  end,
})
```

## Development

```bash
nix develop --command make build
nix fmt -- --ci
nix develop --command make check
nix develop --command make audit
nix develop --command make check-protocol
nix develop --command make check-editors
nix develop --command make bench-slo
nix build
```

`make check` runs formatting, Clippy, Lean proof checking, Rust tests and stdio tests for rename, call hierarchy and formatting. The formatting test compares a supported fixture with Emacs `indent-region` and checks idempotence. Stage the generated `lean/` and `.leanfran/cache/` files before this check. The Rust tests parse every `.el` and `.el.gz` file of the devShell Emacs. `make corpus` prints the corpus statistics. `make audit` checks for gaps in the theorems with leanassay. `make check-protocol` records a strict-client session and two proxy sessions in `test-out/`. One proxy session declares only push diagnostic support. The other exercises pull diagnostics, UTF-8 positions, Markdown and resolve support. Every report must have zero errors and zero warnings. `make scope-oracle` regenerates `tests/fixtures/scope/expected.json` with Emacs `elisp-scope`, and `make lexical-oracle` regenerates the `lexical-binding` fixtures.

`make check-editors` runs Emacs 31.1 with vowls and Eglot and Neovim 0.12.6 against Elsmith through lsp-touchstone. It verifies diagnostics, completion and resolve, hover, the displayed definition and cursor in a decompressed standard-library file, rename, formatting and a zero server exit status. Logs and protocol reports are written to `test-out/editors/`. The vowls record requires zero errors and warnings on both ends. The Eglot 31.1 record includes client warnings for the `$streamingDiagnostics` extension and the empty object sent with `exit`.

`make bench-slo` measures a release build over stdio with the vowls source revision from the flake lock. It records one cold catalog build and 25 samples per latency metric. It measures requests both at idle and while a trusted save's Emacs job is in progress. The report in `test-out/slo.json` includes raw samples, startup median, nearest-rank p95 and whether each value meets its target.
