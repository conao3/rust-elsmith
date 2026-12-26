<p align="center">
  <img src="docs/assets/banner.png" alt="elsmith: A fast Emacs Lisp language server written in Rust" width="880">
</p>

<p align="center"><strong>A fast Emacs Lisp language server written in Rust</strong></p>

<p align="center">
  <a href="https://crates.io/crates/elsmith"><img src="https://img.shields.io/crates/v/elsmith" alt="crates.io"></a>
  <a href="https://github.com/conao3/rust-elsmith/releases"><img src="https://img.shields.io/github/v/release/conao3/rust-elsmith" alt="GitHub release"></a>
  <a href="https://github.com/conao3/rust-elsmith/actions/workflows/ci.yml"><img src="https://github.com/conao3/rust-elsmith/actions/workflows/ci.yml/badge.svg?branch=master" alt="CI"></a>
  <a href="LICENSE"><img src="https://img.shields.io/github/license/conao3/rust-elsmith" alt="License: GPL-3.0-or-later"></a>
  <a href="Cargo.toml"><img src="https://img.shields.io/badge/Rust-edition%202024-orange" alt="Rust edition 2024"></a>
  <a href="audit/lean-toolchain"><img src="https://img.shields.io/badge/Lean-v4.35.0-blue" alt="Lean v4.35.0"></a>
  <a href="https://github.com/conao3/rust-elsmith/stargazers"><img src="https://img.shields.io/github/stars/conao3/rust-elsmith?style=flat" alt="GitHub stars"></a>
</p>

<p align="center">
  <a href="#features">Features</a> |
  <a href="#emacs-catalog">Emacs catalog</a> |
  <a href="#project-environment">Project environment</a> |
  <a href="#install-and-run">Install and run</a> |
  <a href="#cli">CLI</a> |
  <a href="#workspace-trust">Workspace trust</a> |
  <a href="#diagnostics-and-code-actions">Diagnostics and code actions</a> |
  <a href="#editor-setup">Editor setup</a> |
  <a href="#lean-verification">Lean verification</a> |
  <a href="#development">Development</a> |
  <a href="#performance">Performance</a> |
  <a href="#release">Release</a>
</p>

# elsmith

An Emacs package can call a function that its declared minimum Emacs lacks, or one from a file it never requires. Both work in the author's session and fail in the user's. elsmith finds them while you type and in CI, without running your code.

Check a file with one command:

```bash
nix run github:conao3/rust-elsmith -- --output text check check-file --file foo.el
```

With Cargo, run `cargo install elsmith --locked` once, then `elsmith --output text check check-file --file foo.el`. To use the same checks in an editor, see [Editor setup](#editor-setup).

**Before.** `foo.el` declares Emacs 26.1 and calls a helper from `foo-lib.el` in the same repository.

```elisp
;;; foo.el --- Demo package -*- lexical-binding: t; -*-
;; Package-Requires: ((emacs "26.1"))
;;; Code:
(defun foo-path (dir file)
  "Return the path of FILE in DIR."
  (file-name-concat dir (foo-lib-title file)))
(provide 'foo)
;;; foo.el ends here
```

```text
foo.el:6:4: warning: `file-name-concat` needs Emacs 28.1, but Package-Requires declares 26.1 [emacs-version-requirement]
foo.el:6:26: warning: `foo-lib-title` comes from feature `foo-lib` [missing-require]
```

**After.** The header names the Emacs release that the code needs, and the file requires its helper. In an editor, a quick fix inserts the `require`. The report has zero diagnostics.

```elisp
;;; foo.el --- Demo package -*- lexical-binding: t; -*-
;; Package-Requires: ((emacs "28.1"))
;;; Code:
(require 'foo-lib)
(defun foo-path (dir file)
  "Return the path of FILE in DIR."
  (file-name-concat dir (foo-lib-title file)))
(provide 'foo)
;;; foo.el ends here
```

## Features

elsmith parses Emacs Lisp into a lossless syntax tree, resolves Lisp-2 bindings and indexes the workspace. It serves LSP over stdio and reuses unchanged forms after buffer edits.

| Feature | What elsmith supplies |
| --- | --- |
| Navigation | Definitions, declarations and references across open buffers, indexed files and the Emacs catalog. Open buffers take priority over disk. Document symbols, highlights, folding ranges and selection ranges work within a file. Top-level outline headings and comment folds use actual Lisp comments, not comment-like lines inside strings. |
| Completion and help | Context-aware completion, hover with argument lists and docstrings, and signature help for `&optional`, `&rest` and `&key`. Completion resolve can add a missing `require` when the client declares support for `additionalTextEdits`. In a file with `read-symbol-shorthands`, completion inserts the short form of a symbol, or the `#_` form when a shorthand would change the typed name. |
| Semantic display | Full, delta and range semantic tokens based on Emacs 31.1 `elisp-scope`, parameter-name inlay hints and workspace symbol search. |
| Diagnostics and fixes | Static findings during edits, push or pull delivery, and exact quick fixes. Trusted workspaces also get Emacs byte-compile, Checkdoc, optional package-lint and explicit macro expansion. |
| Rename and call hierarchy | Capture-checked lexical renames, renames of uniquely defined workspace functions, and incoming and outgoing calls for statically identifiable callees. |
| Formatting | Document, range and on-type indentation from the Emacs 31.1 table and static `(declare (indent N))` declarations. Edits affect leading whitespace and preserve comments and strings. Forms with function indenters or unclosed strings are skipped. |

The executable runs without an Emacs or Lean installation. Emacs adds the [catalog](#emacs-catalog) and the optional [trusted workspace features](#workspace-trust).

The name `elsmith` combines `el` (Emacs Lisp), `ls` (language server) and `smith` (craftsperson).

## Emacs catalog

The server finds Emacs in this order: `--emacs`, `emacs_path` in `$XDG_CONFIG_HOME/elsmith/config.toml`, then the absolute directories of `PATH`. `--emacs` and `emacs_path` must be absolute. The search skips relative `PATH` entries and any `PATH` entry whose directory or resolved binary lies inside a workspace root. For the `check` and `catalog` commands, these roots are the checked workspace, the current directory and every directory above it with `elsmith.toml`, `Keg`, `Eask`, `Cask` or `.git`. The filesystem root, the home directory and its parents do not count as roots for this search unless the client or `--workspace-root` names them. Project files never choose the Emacs binary.

On the first start for an Emacs binary, a background job runs `emacs -Q --batch` in an empty temporary directory. It clears the environment and sets only `HOME`, to that directory. The job records the function, macro, special form, variable and feature tables of that Emacs before it loads anything. Only then does it load `help-fns` to name the C files of primitives and C variables. It evaluates no project code. elsmith stores the result in `$XDG_CACHE_HOME/elsmith/catalog/KEY.json`. `KEY` is a hash of the catalog schema and the real path, modification time and size of the binary. The file also records the Emacs version and the `load-path` order. elsmith rebuilds the catalog when any of those `load-path` directories changes. Standard library sources from `.el.gz` files are written once, read-only, to `$XDG_CACHE_HOME/elsmith/stdlib/KEY/RELATIVE-PATH.el`.

When a file imports or references a non-preloaded built-in library (such as `eglot` via `require`, `with-eval-after-load`, `use-package`, `leaf` or `declare-function`), elsmith lazily indexes its `.el`, `.el.gz` or `.elc` file, same-prefix submodules and the libraries it loads with a literal `load` (such as `cl-loaddefs` from `cl-lib`) from the Emacs `load-path`, caching compact symbol summaries in memory. Non-autoloaded functions, macros and variables from those libraries are then available for diagnostics, arity checks, hover, completion and go-to-definition. For diagnostics, a function named by an `autoload` form in those libraries also counts as defined. A library that the file does not import stays unknown, as in `emacs -Q`: `cl-remove-if` is reported until the file has `(require 'cl-lib)`, and `dired-mode-map` until it has `(require 'dired)`.

```bash
elsmith catalog build-catalog [--emacs PATH] [--force]
elsmith catalog show-catalog [--emacs PATH]
```

On x86_64 Linux with Emacs 31.1 and a release build, the median of 7 runs from process start to the `initialize` response is 1.4 ms, with or without a cached catalog. The first hover that needs the catalog arrives after 1,384 ms when the catalog must be built and after 24.8 ms when it is cached. `make bench-startup` repeats the measurement and writes `test-out/startup.json`.

## Project environment

elsmith reads the project configuration as data and never evaluates it. The load path comes from these sources, in priority order:

1. `load_paths` in the user `config.toml`.
2. `load_paths` in `elsmith.toml` at the workspace root. `ignored_paths` excludes directories from the index, and `[diagnostics]` configures diagnostic suppression. Other keys, including `emacs_path`, are ignored and logged.
3. Installed packages in `.keg/VERSION/elpa/`, `.eask/VERSION/elpa/` and `.cask/VERSION/elpa/` when the matching `Keg`, `Eask` or `Cask` file exists, plus literal `load-path` and `load-paths` entries in `Eask`.
4. Literal strings for `elisp-flymake-byte-compile-load-path` or `load-path` in `.dir-locals.el`, then `lisp/`, `test/` and the root.
5. `EMACSLOADPATH`, only for a trusted workspace.

The index walks each root with `.gitignore` rules and keeps compact per-file symbol summaries in memory instead of full syntax trees for closed files. It also reads `.el`, `.el.gz` and `.elc` files directly inside each load path directory that lies outside the root or under `.keg`, `.eask` or `.cask`. It watches every indexed directory without recursion and also accepts `workspace/didChangeWatchedFiles`. When the client sends `workspace/didChangeWorkspaceFolders`, elsmith resolves the environment of the current folders again and rebuilds the index.

## Install and run

With Nix flakes enabled, run elsmith directly from GitHub or install it on your PATH.

```bash
nix run github:conao3/rust-elsmith -- server run-server
nix profile add github:conao3/rust-elsmith
```

The flake supports x86_64 Linux and aarch64 macOS. From a checkout, use `nix run . -- server run-server`.

Install elsmith from crates.io with Cargo.

```bash
cargo install elsmith --locked
```

To install the current source with Cargo, use `cargo install --git https://github.com/conao3/rust-elsmith --locked`. Cargo builds from the generated Rust checked into the repository.

Point your editor at `elsmith server run-server`. The server reserves stdout for LSP frames. If you installed elsmith somewhere outside the editor's PATH, use the absolute executable path in the corresponding example.

## CLI

```text
elsmith server run-server [--emacs PATH] [--log-file PATH] [--disable CODE]...
elsmith check DIR [--format json|text|table|sarif] [--baseline FILE | --write-baseline FILE] [--emacs PATH | --no-catalog] [--fail-on error|warning] [--disable CODE]...
elsmith check check-file --file PATH|- [--workspace-root DIR] [--emacs PATH | --no-catalog] [--fail-on error|warning] [--disable CODE]...
elsmith catalog build-catalog [--emacs PATH] [--force]
elsmith catalog show-catalog [--emacs PATH]
elsmith trust list-roots
elsmith trust add-root --path DIR [--force]
elsmith trust remove-root --path DIR
```

Use `--output json|text|table` for CLI reports. JSON is the default. `text` prints one tab-separated line per field, then one line per trusted root or one `FILE:LINE:COLUMN: SEVERITY: MESSAGE [CODE]` line per diagnostic. `table` prints the fields and then the roots or diagnostics as aligned tables. In both formats, a list field shows its number of entries, lines and columns start at one, and control characters are escaped. `--debug` logs to stderr when no server log file is selected. `--version` prints the version, and a trailing `help` shows command help.

### Project checks

Run these commands from the repository root to record existing warnings and check subsequent revisions in CI.

```sh
elsmith check . --no-catalog --write-baseline warnings.json
elsmith check . --no-catalog --baseline warnings.json --format sarif > results.sarif
```

`check DIR` uses DIR as the workspace root. It checks regular `.el` files recursively in sorted order, honoring nested `.gitignore` files and `ignored_paths` in `elsmith.toml`. It skips hidden entries, symlinks and compiled files. The workspace index includes resolved dependencies for symbol lookup. JSON reports contain a `Files` array of file reports with paths relative to DIR. Each source must be UTF-8 and at most 4 MiB.

Directory checks return 1 on any unsuppressed warning or error. Use `--fail-on error` to fail only on errors. Both check commands accept the following options.

- `--write-baseline FILE` atomically replaces FILE with a versioned JSON count of warning fingerprints after a complete scan. It prints all diagnostics and defaults to failing only on errors.
- `--baseline FILE` suppresses recorded warnings and defaults to failing on any remaining warning or error. A fingerprint includes the reported path, code, message and trimmed source line. Moving a line preserves its match. Duplicate warnings consume one match each. Errors always appear. Use the same check options when creating and applying the baseline. Regenerate it after fixing warnings to remove stale entries.
- `--format sarif` (also `--output sarif`) produces one SARIF 2.1.0 run with one-based UTF-16 columns and exclusive end positions. Use `check .` at the repository root for GitHub Code Scanning. The report is available even when findings cause exit status 1.

### Single-file checks

`check-file` reports `File`, `LexicalBinding`, `Lines`, `Bytes` and `Diagnostics`. `LexicalBinding` follows the cookie scanner of Emacs 31.1 `load`. The cookie must sit in a comment on the first line, or on the second line after a shebang. `nil` gives `false`, any other value gives `true`, and a missing cookie gives `null`. A `Local Variables:` entry for this setting produces a warning. In JSON, `Diagnostics` contains the static findings with zero-based UTF-16 positions.

The check resolves symbols against the workspace index and applies the `[diagnostics]` settings of the user `config.toml` and the workspace `elsmith.toml`. `--workspace-root` names the workspace. Without it, the workspace is the nearest directory above the file with `elsmith.toml`, `Keg`, `Eask`, `Cask` or `.git`, except the filesystem root, the home directory and its parents. A file outside every workspace is checked by itself. Ignored settings are reported on stderr. The check never reads `EMACSLOADPATH`.

`unbound-symbol` and the arity of built-in functions need the Emacs catalog. `check-file` finds Emacs as described in [Emacs catalog](#emacs-catalog) and builds the catalog when no valid cache exists. Without an Emacs installation, these checks are skipped. A failed catalog build is an error. For the same result on machines with and without Emacs, pass `--no-catalog`, which never starts Emacs.

Input must be UTF-8 and at most 4 MiB. A file in another encoding, such as one with an old `coding:` cookie, exits with 254. Convert it to UTF-8 first. Use `--file -` to check standard input; the report uses `-` as the file name, and the input belongs to a workspace only with `--workspace-root`. For a single file without baseline options, findings do not affect the default exit status. For CI, `--fail-on error` returns 1 for any error, and `--fail-on warning` returns 1 for any warning or error. The report is printed in either case. Repeat `--disable CODE` to suppress specific static diagnostic codes. The Emacs codes `byte-compile`, `checkdoc` and `package-lint` exit with 254 here because `check-file` never reports them.

`build-catalog` and `show-catalog` report the Emacs path, version, cache file, standard library cache directory and the number of functions, primitives, special forms, macros, autoloads, variables, features and libraries. `build-catalog` also reports whether it reused the cache and how long it took. `show-catalog` exits with 254 when no catalog is cached.

CLI exit codes are 0 for success, 252 for usage errors, 254 for rejected input, and 255 for other failures. The stdio process returns 0 on `exit` after `shutdown` and 1 on an early `exit` or EOF.

## Workspace trust

The user manages trust with `elsmith trust add-root` and `elsmith trust remove-root`. The list lives in `$XDG_CONFIG_HOME/elsmith/trusted-roots.toml` or `$HOME/.config/elsmith/trusted-roots.toml`. Set `ELSMITH_CONFIG_DIR` to an absolute directory to use a different list. `add-root` refuses the filesystem root, the home directory and its parents unless you pass `--force`.

Each workspace root must match a canonical directory in the list. Resolved file and dependency targets must also lie inside a trusted canonical root, including targets reached through symbolic links. The server tracks an epoch that advances when it observes a revocation. Changes to trust come exclusively from the user allowlist. Initialization options, configuration notifications, project files and execute commands have no trust authority.

Trust delegates permission to execute project code during byte compilation, linting and macro expansion. Grant it only to projects and dependencies you are willing to execute. Each job has its own temporary directory, a cleared environment and a ten-second time limit. Job code runs with the server user's OS permissions. Revocation stops running jobs and clears their diagnostics and macro expansions. On Unix, stopping or timing out a job kills its process group, and a job also stops when the server dies. On Linux, elsmith also kills every process that left the group, because it adopts them through `PR_SET_CHILD_SUBREAPER`. On macOS, it records the descendants of the job every 20 ms and kills the recorded ones, so a process that detaches and loses its parent between two records can survive. The catalog job uses only the user-chosen Emacs binary and standard libraries, so it runs in untrusted workspaces as well.

## Diagnostics and code actions

Syntax errors, arity mismatches, unused lexical locals, unknown symbols, footer-only `lexical-binding` and Emacs version requirements are checked as you edit. When a trusted document is saved, one disposable Emacs process runs the byte compiler, Checkdoc and package-lint if the package is available. The server waits for imported open buffers to match their saved files. Rapid saves are grouped and the newest eligible snapshot enters the queue. Pull-capable clients receive document and workspace diagnostic reports. Other clients receive push notifications, including an empty list when findings clear.

The `emacs-version-requirement` warning applies to a file whose own `Package-Requires` header, read like `lm-package-requires`, names an `emacs` version. It reports a free reference to a function or variable, or an unconditional `(require 'FEATURE)`, that first appears in a later Emacs release, for example "`file-name-concat` needs Emacs 28.1, but Package-Requires declares 26.1". A declared major version alone, such as `"25"`, means its first release, 25.1. For a name with multiple introductions, the warning uses the latest introduction. The check skips bindings, assignments, quoted data, arguments of macros defined in the file, quoted hook and variable names passed to functions such as `add-hook`, `bound-and-true-p`, and `(require 'FEATURE nil t)`. It also skips names defined in the file or the workspace, names provided by `compat` when it is a dependency, a dependency's own feature and `NAME-` prefix, the backport libraries known to package-lint and the file's own feature prefix. A test of `boundp`, `fboundp`, `functionp`, `macrop`, `featurep`, `bound-and-true-p` or `(require 'X nil t)` covers the same name in the guarded part of `if`, `when`, `and` and `cond`. With `not` or `null`, it covers the else branch of `if`, the body of `unless` and the later `cond` clauses. A comparison of `emacs-version`, `emacs-major-version` or `emacs-minor-version` covers every branch. A feature test does not cover the feature's functions. Other guard shapes, such as `or` with a positive test, `if-let`, `condition-case`, `ignore-errors` or a guard in a caller, are not recognized. While this check is active, package-lint findings of the form "You should depend on (emacs ...) if you need `NAME'." are dropped. The release data comes from package-lint's `data/stdlib-changes` and `data/compat-symbols`, bundled in [`data/package-lint/`](data/package-lint/README.md) under GPL-3.0-or-later, Copyright (C) 2014-2026 Steve Purcell, Fanael Linithien and contributors. The build compiles them into sorted tables.

Code actions can prefix an unused lexical local with `_` or insert a `require` for a uniquely resolved feature. Adding or moving a `lexical-binding` cookie is an explicit refactor because it can change how the file executes.

### Suppressing diagnostics

Static diagnostic codes (`syntax`, `footer-lexical-binding`, `unused-local`, `missing-require`, `unbound-symbol`, `arity`, `emacs-version-requirement`) and trusted Emacs diagnostic sources (`byte-compile` / `bytecomp` / `elsmith-bytecomp`, `checkdoc` / `elsmith-checkdoc`, `package-lint` / `elsmith-package-lint`) can be disabled in `$XDG_CONFIG_HOME/elsmith/config.toml`, in the workspace `elsmith.toml`, or through LSP `initializationOptions` and `workspace/didChangeConfiguration`. Settings in a `workspace/didChangeConfiguration` notification replace those of the previous one, and an object or `null` without a `diagnostics` section clears them. A `diagnostics` value that is not an object is logged and changes nothing. Later layers merge on top of earlier ones, and `enabled` re-enables an entry disabled by an earlier layer. Repeat `--disable CODE` on `server run-server` to suppress a code after every layer; `enabled` cannot re-enable it. An unknown code passed to `--disable` exits with 254. The key is `disabled`, not `disable`. Unknown keys of `config.toml`, of `elsmith.toml`, of their `[diagnostics]` tables and of the LSP `diagnostics` settings, and unknown codes in any of them, are ignored and written to the server log (`--log-file` or `--debug`).

```toml
# elsmith.toml or $XDG_CONFIG_HOME/elsmith/config.toml
[diagnostics]
disabled = ["missing-require", "checkdoc"]
# enabled = ["checkdoc"]
```

In LSP settings, pass `{"diagnostics": {"disabled": ["missing-require"]}}` (or nest it under `elsmith`). Disabling all three Emacs sources skips spawning the Emacs diagnostic job on save. Diagnostic filters never affect workspace trust.

To expand a project macro, call `workspace/executeCommand` with command `elsmith.expandMacro` and one argument containing `uri` and the LSP `position` of the macro name in a call. In a trusted workspace with saved dependencies, the result contains `once` and `all` with the expansions from `macroexpand-1` and `macroexpand-all`. elsmith caches the result until the diagnostic snapshot changes. An unknown command returns the error `-32602`.

## Editor setup

### VS Code

Create a local client extension with the two files below in a directory outside the workspace you want to edit. The selector attaches to local `.el` files. [VS Code language server guide](https://code.visualstudio.com/api/language-extensions/language-server-extension-guide)

`package.json`

```json
{
  "name": "elsmith-local",
  "version": "0.0.1",
  "publisher": "local",
  "engines": { "vscode": "^1.82.0" },
  "main": "./extension.js",
  "activationEvents": ["onLanguage:emacs-lisp"],
  "contributes": {
    "languages": [{ "id": "emacs-lisp", "aliases": ["Emacs Lisp"], "extensions": [".el"] }]
  },
  "capabilities": {
    "untrustedWorkspaces": {
      "supported": "limited",
      "description": "The language server starts when the workspace is trusted."
    },
    "virtualWorkspaces": false
  },
  "dependencies": { "vscode-languageclient": "9.0.1" }
}
```

`extension.js`

```javascript
const vscode = require("vscode");
const { LanguageClient } = require("vscode-languageclient/node");

let client;

async function startClient() {
  client = new LanguageClient(
    "elsmith",
    "elsmith",
    { command: "elsmith", args: ["server", "run-server"] },
    { documentSelector: [{ scheme: "file", language: "emacs-lisp", pattern: "**/*.el" }] },
  );
  await client.start();
}

exports.activate = async function (context) {
  if (vscode.workspace.isTrusted) {
    await startClient();
  } else {
    context.subscriptions.push(vscode.workspace.onDidGrantWorkspaceTrust(startClient));
  }
};

exports.deactivate = () => client?.stop();
```

From the extension directory, run `npm install`, then launch the Extension Development Host with `code --new-window --extensionDevelopmentPath="$PWD" /path/to/project`. Use VS Code's **Manage Workspace Trust** command to allow the extension in that folder, then open an `.el` file. Trust in VS Code allows client activation. Emacs jobs still require an entry in the elsmith allowlist. [VS Code Workspace Trust guide](https://code.visualstudio.com/api/extension-guides/workspace-trust)

### Neovim

Neovim uses the `lisp` filetype for both Emacs Lisp and Common Lisp. Match `*.el` when starting elsmith.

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

### Vim

With [vim-lsp](https://github.com/prabirshrestha/vim-lsp) installed, add this to `.vimrc`. The compound filetype keeps Vim's Lisp highlighting and activates elsmith only for `.el`. Use `:LspHover`, `:LspDefinition` and `:LspRename` from the buffer.

```vim
let g:markdown_fenced_languages = get(g:, 'markdown_fenced_languages', []) + ['elisp=lisp']

augroup elsmith_lsp
  autocmd!
  autocmd BufRead,BufNewFile *.el setlocal filetype=lisp.elsmith
  autocmd User lsp_setup call lsp#register_server({
        \ 'name': 'elsmith',
        \ 'cmd': {server_info -> ['elsmith', 'server', 'run-server']},
        \ 'allowlist': ['lisp.elsmith'],
        \ 'languageId': {server_info -> 'emacs-lisp'},
        \ })
augroup END
```

### Emacs

Choose one LSP client. For [vowls.el](https://github.com/conao3/vowls.el), use `M-x vowls-ensure` in an Emacs Lisp buffer or enable the hook below.

```elisp
(with-eval-after-load 'vowls
  (add-to-list 'vowls-server-programs
               '((emacs-lisp-mode :language-id "emacs-lisp")
                 . ("elsmith" "server" "run-server"))))
(add-hook 'emacs-lisp-mode-hook #'vowls-ensure)
```

For Eglot, use `M-x eglot` or enable `eglot-ensure` from the mode hook.

```elisp
(with-eval-after-load 'eglot
  (add-to-list 'eglot-server-programs
               '((emacs-lisp-mode :language-id "emacs-lisp")
                 . ("elsmith" "server" "run-server"))))
```

For [lsp-mode](https://emacs-lsp.github.io/lsp-mode/page/adding-new-language/), register an Emacs Lisp client and run `M-x lsp`.

```elisp
(with-eval-after-load 'lsp-mode
  (add-to-list 'lsp-language-id-configuration '(emacs-lisp-mode . "emacs-lisp"))
  (lsp-register-client
   (make-lsp-client :new-connection (lsp-stdio-connection '("elsmith" "server" "run-server"))
                    :activation-fn (lsp-activate-on "emacs-lisp")
                    :server-id 'elsmith
                    :priority 1)))
```

### Helix

Add this to `~/.config/helix/languages.toml`. It extends the built-in `elisp` language. Open an `.el` file and use `hx --health elisp` to check the configuration. [Helix language configuration](https://docs.helix-editor.com/master/languages.html)

```toml
[language-server.elsmith]
command = "elsmith"
args = ["server", "run-server"]

[[language]]
name = "elisp"
language-id = "emacs-lisp"
language-servers = ["elsmith"]
roots = ["elsmith.toml", ".git"]
```

## Lean verification

Lean proves the rules for position and edit boundaries, document replacement, lifecycle transitions and response claims, capability negotiation, the `lexical-binding` cookie, Lisp-2 resolution and capture checks, the active signature parameter and diagnostic snapshot acceptance. [leanfran](https://github.com/conao3/lean-leanfran) generates the Rust implementations. The syntax tree, JSON and stdio transport, the atomic response claim and filesystem integration run in Rust and have integration tests.

`make audit` runs [leanassay](https://github.com/conao3/lean-leanassay/tree/da091b2d76c449ecb2894de1e7f9650c5a2edb0f)'s `#assay` against the generated functions that Rust calls and against selected helpers. Lake treats audit warnings as errors. Equivalent mutants match the original on the inputs tested. Lean's type checker rejects the untyped mutants.

| Function | Mutants | Killed | Holes | Equivalent | Untyped |
| --- | ---: | ---: | ---: | ---: | ---: |
| `resolve` | 2 | 2 | 0 | 0 | 0 |
| `offset` | 4 | 4 | 0 | 0 | 0 |
| `replaceRange` | 3 | 3 | 0 | 0 | 0 |
| `transition` | 75 | 63 | 0 | 0 | 12 |
| `requestAllowed` | 3 | 3 | 0 | 0 | 0 |
| `completeOrCancel` | 6 | 6 | 0 | 0 | 0 |
| `negotiateSession` | 1 | 1 | 0 | 0 | 0 |
| `parseLexicalCookie` | 1 | 1 | 0 | 0 | 0 |
| `scanLoop` | 13 | 10 | 0 | 0 | 3 |
| `feed` | 90 | 62 | 0 | 0 | 28 |
| `readName` | 9 | 9 | 0 | 0 | 0 |
| `readValue` | 14 | 13 | 0 | 0 | 1 |
| `verdict` | 9 | 9 | 0 | 0 | 0 |
| `resolveSymbol` | 16 | 13 | 0 | 0 | 3 |
| `canLocalRename` | 5 | 5 | 0 | 0 | 0 |
| `declaredSpecial` | 11 | 8 | 0 | 0 | 3 |
| `renameSite` | 3 | 3 | 0 | 0 | 0 |
| `keepsResolution` | 7 | 7 | 0 | 0 | 0 |
| `activeParameter` | 3 | 3 | 0 | 0 | 0 |
| `activeFrom` | 23 | 12 | 0 | 0 | 11 |
| `keyIndex` | 16 | 13 | 0 | 0 | 3 |
| `governingKey` | 9 | 4 | 0 | 0 | 5 |
| `acceptDiagnostics` | 14 | 13 | 0 | 0 | 1 |

Every function has zero untested and zero timed-out mutants. Untyped mutants are reported by leanassay as stillborn.

See [the proof details](AGENTS.md#lean-proofs) and [audit inputs](audit/Audit/).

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
nix flake check
```

`nix flake check` builds the package with its tests and runs Clippy and the formatting check. CI also builds and tests on macOS, and runs `make audit` when `lean/` or `audit/` changes.

`make check` runs formatting, Clippy, the Lean proof build, leankeel proof hygiene for `lean/LeanRustGen/Embed/elsmith` using `leankeel.toml`, Rust tests and stdio tests for rename, call hierarchy and formatting. The formatting test compares a supported fixture with Emacs `indent-region` and checks idempotence. Stage the generated `lean/` and `.leanfran/cache/` files before this check. The Rust tests parse every `.el` and `.el.gz` file of the devShell Emacs. `make corpus` prints the corpus statistics. `make audit` checks for gaps in the theorems with leanassay. `make check-protocol` records a strict-client session and two proxy sessions in `test-out/`. One proxy session declares only push diagnostic support. The other exercises pull diagnostics, UTF-8 positions, Markdown and resolve support. Every report must have zero errors and zero warnings. `make scope-oracle` regenerates `tests/fixtures/scope/expected.json` with Emacs `elisp-scope`, and `make lexical-oracle` regenerates the `lexical-binding` fixtures.

`make check-editors` runs Emacs 31.1 with vowls and Eglot and Neovim 0.12.6 against elsmith through lsp-touchstone. The vowls session also opens a pinned copy of `vowls.el`, jumps to a definition in `vowls-server.el` and saves a lexical rename. It verifies diagnostics, completion and resolve, hover, the displayed definition and cursor in a decompressed standard-library file, rename, formatting and a zero server exit status. Logs and protocol reports are written to `test-out/editors/`. The vowls record requires zero errors and warnings on both ends. The Eglot 31.1 record includes client warnings for the `$streamingDiagnostics` extension and the empty object sent with `exit`.

`make bench-slo` measures a release build over stdio with the vowls source revision from the flake lock. It records one cold catalog build and 25 samples per latency metric. It measures requests both at idle and while a trusted save's Emacs job is in progress. The report in `test-out/slo.json` includes raw samples, startup median, nearest-rank p95 and whether each value meets its target.

To test the Nix package using those same sessions, run the following after `nix build`.

```bash
nix run . -- --version
nix develop --command make check-protocol check-editors ELSMITH_BINARY=result/bin/elsmith
```

## Performance

The stdio benchmark uses the Nix release build on x86_64 Linux with an Intel Core i5-8400 and GNU Emacs 31.1. The [pinned vowls source](https://github.com/conao3/vowls.el/tree/a1727c661ba1362c6bdcf86e2f157acf820c184e) contains 23 Emacs Lisp files. The edit and save probes run in a temporary copy of the 29,088-byte `vowls-server.el`. Each statistic uses 25 samples, with one sample for the cold catalog build. During-compile requests start and finish while the Emacs job is in progress.

| Measurement | Statistic | Time | Target | Result |
| --- | --- | ---: | ---: | --- |
| Cached initialize | Median | 1.7 ms | &lt; 30 ms | Met |
| Cold catalog build | Single run | 1,383 ms | &lt; 2,000 ms | Met |
| Edit to static diagnostics | p95 | 4.9 ms | &lt; 5 ms | Met |
| Completion (idle) | p95 | 0.7 ms | &lt; 10 ms | Met |
| Hover (idle) | p95 | 0.3 ms | &lt; 10 ms | Met |
| Definition (idle) | p95 | 0.3 ms | &lt; 10 ms | Met |
| Semantic tokens (idle) | p95 | 4.3 ms | &lt; 10 ms | Met |
| Completion (during compile) | p95 | 0.8 ms | &lt; 25 ms | Met |
| Hover (during compile) | p95 | 0.3 ms | &lt; 25 ms | Met |
| Definition (during compile) | p95 | 0.4 ms | &lt; 25 ms | Met |
| Semantic tokens (during compile) | p95 | 4.8 ms | &lt; 25 ms | Met |
| Trusted save to byte-compile diagnostics | p95 | 336.2 ms | &lt; 400 ms | Met |

![Measured response times across 12 benchmarks in two panels (Rust core 0-6 ms and batch Emacs 0-2,000 ms). All 12 measurements met their targets.](docs/assets/slo.svg)

To repeat the benchmark with the built package, use `nix develop --command python3 tests/slo_bench.py --binary result/bin/elsmith`. The raw samples and targets are written to `test-out/slo.json`.

## Release

For a new crate, the owner first publishes the current version with `cargo publish --locked` from a clean checkout using a short-lived crates.io API token. Once the crate exists, register GitHub repository `conao3/rust-elsmith` and workflow `release.yml` in the crate's Trusted Publishing settings. Leave the environment field blank. [crates.io Trusted Publishing](https://crates.io/docs/trusted-publishing)

Dispatch the release workflow on `master` and choose the version increment. It checks the Cargo package, pushes the version commit and tag atomically, publishes the crate through OIDC and creates the [GitHub Release](https://github.com/conao3/rust-elsmith/releases) with generated notes.

```bash
gh workflow run release.yml --repo conao3/rust-elsmith --ref master -f version_bump=patch
```
