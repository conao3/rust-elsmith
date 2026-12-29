# Verification and Benchmarks

## Lean verification

Lean proves the rules for position and edit boundaries, document replacement, lifecycle transitions and response claims, capability negotiation, the `lexical-binding` cookie, Lisp-2 resolution and capture checks, the active signature parameter and diagnostic snapshot acceptance. [leanfran](https://github.com/conao3/lean-leanfran) generates the Rust implementations. The syntax tree, JSON and stdio transport, the atomic response claim and filesystem integration run in Rust and have integration tests.

`make audit` runs [leanassay](https://github.com/conao3/lean-leanassay/tree/4cae4b77005175b03a18331412d5cf8cf6374286)'s `#assay` against the generated functions that Rust calls and against selected helpers. Lake treats audit warnings as errors. Equivalent mutants match the original on the inputs tested. Lean's type checker rejects the untyped mutants.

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

See [the proof details](../AGENTS.md#lean-proofs) and [audit inputs](../audit/Audit/).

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

`make check` runs formatting, Clippy, the Lean proof build, leankeel proof hygiene for `lean/LeanRustGen/Embed/elsmith` using `leankeel.toml`, Rust tests and stdio tests for rename, call hierarchy and formatting. The formatting test compares a supported fixture with Emacs `indent-region` and checks idempotence. Stage the generated `lean/`, `.leanfran/rust/cache/` and `leanfran.manifest.json` files before this check. The Rust tests parse every `.el` and `.el.gz` file of the devShell Emacs. `make corpus` prints the corpus statistics. `make audit` checks for gaps in the theorems with leanassay. `make check-protocol` records a strict-client session and two proxy sessions in `test-out/`. One proxy session declares only push diagnostic support. The other exercises pull diagnostics, UTF-8 positions, Markdown and resolve support. Every report must have zero errors and zero warnings. `make scope-oracle` regenerates `tests/fixtures/scope/expected.json` with Emacs `elisp-scope`, and `make lexical-oracle` regenerates the `lexical-binding` fixtures.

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

![Measured response times across 12 benchmarks in two panels (Rust core 0-6 ms and batch Emacs 0-2,000 ms). All 12 measurements met their targets.](assets/slo.svg)

To repeat the benchmark with the built package, use `nix develop --command python3 tests/slo_bench.py --binary result/bin/elsmith`. The raw samples and targets are written to `test-out/slo.json`.
