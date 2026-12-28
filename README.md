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
  <a href="#quick-start">Quick Start</a> |
  <a href="#features">Features</a> |
  <a href="#performance">Performance</a> |
  <a href="#install-and-editor-setup">Install</a> |
  <a href="#documentation">Docs</a> |
  <a href="#development">Development</a>
</p>

# elsmith

An Emacs package can call a function missing from its declared minimum Emacs release, or one from a file it never requires. Both work in the author's session and break for users. `elsmith` catches them statically while you type and in CI without evaluating your code.

## Quick Start

Install from crates.io (or run directly with Nix) and check a file or project:

```bash
cargo install elsmith --locked
elsmith --output text check check-file --file foo.el
```

Or without installing via Nix flakes:

```bash
nix run github:conao3/rust-elsmith -- --output text check check-file --file foo.el
```

### Before and After

**Before**: `foo.el` declares Emacs 26.1 and calls a helper from `foo-lib.el` without requiring it.

```elisp
;;; foo.el --- Demo package -*- lexical-binding: t; -*-
;; Version: 1.0
;; Package-Requires: ((emacs "26.1"))
;; URL: https://example.com/foo
;;; Commentary:
;; Paths for foo.
;;; Code:
(defun foo-path (dir file)
  "Return the path of FILE in DIR."
  (file-name-concat dir (foo-lib-title file)))
(provide 'foo)
;;; foo.el ends here
```

```text
foo.el:10:4: warning: `file-name-concat` needs Emacs 28.1, but Package-Requires declares 26.1 [emacs-version-requirement]
foo.el:10:26: warning: `foo-lib-title` comes from feature `foo-lib` [missing-require]
```

**After**: update `Package-Requires` and accept the editor quick fix to insert `(require 'foo-lib)`. Diagnostics drop to zero.

```elisp
;;; foo.el --- Demo package -*- lexical-binding: t; -*-
;; Version: 1.0
;; Package-Requires: ((emacs "28.1"))
;; URL: https://example.com/foo
;;; Commentary:
;; Paths for foo.
;;; Code:
(require 'foo-lib)
(defun foo-path (dir file)
  "Return the path of FILE in DIR."
  (file-name-concat dir (foo-lib-title file)))
(provide 'foo)
;;; foo.el ends here
```

## Features

`elsmith` parses Emacs Lisp into a lossless syntax tree, resolves Lisp-2 bindings, and serves LSP over stdio. Core protocol, position, lexical-binding, and Lisp-2 resolution rules are proved in Lean 4 and compiled to Rust with [leanfran](https://github.com/conao3/lean-leanfran).

| Feature | What `elsmith` provides |
|---|---|
| Navigation | Definitions, declarations, references across open buffers, workspace files, and the Emacs catalog; document symbols, highlights, folding, and selection ranges |
| Completion and help | Context-aware completion (with `additionalTextEdits` auto-`require` and `read-symbol-shorthands` support), hover docstrings, and signature help |
| Semantic display | Full, delta, and range semantic tokens based on Emacs 31.1 `elisp-scope`, parameter-name inlay hints, and workspace symbol search |
| Diagnostics and fixes | Static diagnostics (`syntax`, `arity`, `unbound-symbol`, `missing-require`, `unused-local`, `emacs-version-requirement`), Emacs Lisp [convention checks](docs/reference.md#conventions) for keys, names, package headers, loading, modes, options and style, quick fixes, SARIF/baseline CI checks, plus optional trusted-workspace byte-compile, Checkdoc, `package-lint`, and macro expansion |
| Rename and calls | Capture-checked lexical renames, workspace function renames, and incoming/outgoing call hierarchy |
| Formatting | Document, range, and on-type indentation matching Emacs 31.1 rules and static `(declare (indent N))` |

The binary runs without an Emacs or Lean installation. Adding Emacs enables the cached standard-library catalog and optional trusted-workspace checks.

## Performance

Measured over stdio on x86_64 Linux (Intel Core i5-8400, GNU Emacs 31.1) against the 23-file `vowls.el` workspace (25 samples per metric):

| Measurement | Statistic | Time | Target |
|---|---|---:|---:|
| Cached `initialize` | Median | 1.7 ms | < 30 ms |
| Edit to static diagnostics | p95 | 4.9 ms | < 5 ms |
| Hover / Definition (idle) | p95 | 0.3 ms | < 10 ms |
| Completion (idle) | p95 | 0.7 ms | < 10 ms |
| Trusted save to byte-compile | p95 | 336.2 ms | < 400 ms |

![Measured response times across 12 benchmarks in two panels (Rust core 0-6 ms and batch Emacs 0-2,000 ms). All 12 measurements met their targets.](docs/assets/slo.svg)

## Install and Editor Setup

```bash
# crates.io
cargo install elsmith --locked

# Nix flakes (x86_64 Linux, aarch64 macOS)
nix profile add github:conao3/rust-elsmith
```

Point your LSP client at `elsmith server run-server`. For Emacs Eglot:

```elisp
(with-eval-after-load 'eglot
  (add-to-list 'eglot-server-programs
               '((emacs-lisp-mode :language-id "emacs-lisp")
                 . ("elsmith" "server" "run-server"))))
```

See [docs/editors.md](docs/editors.md) for VS Code, Neovim, Vim, Emacs (`vowls.el`, Eglot, `lsp-mode`), and Helix configurations.

## Documentation

- [Reference](docs/reference.md): Emacs catalog caching, project load-path resolution, full CLI (`check`, baselines, SARIF, exit codes), workspace trust, diagnostic suppression, and release workflow.
- [Editor Setup](docs/editors.md): setup snippets for VS Code, Neovim, Vim, Emacs, and Helix.
- [Verification and Benchmarks](docs/verification-and-benchmarks.md): Lean 4 proof scope, `leanassay` mutation table (zero holes), full SLO benchmark table, and test targets.

## Development

```bash
nix develop --command make check
nix develop --command make audit
nix flake check
```

## License

GPL-3.0-or-later. See [LICENSE](LICENSE). Bundled `package-lint` release data in [`data/package-lint/`](data/package-lint/README.md) is GPL-3.0-or-later.
