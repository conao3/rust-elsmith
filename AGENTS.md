# Development

Elsmith is an Emacs Lisp language server. The M0 executable synchronizes text over stdio, inspects lexical-binding headers and manages the user trust list.

- Use English for code, tests, commit messages and documentation.
- Keep pure protocol and editing rules in Lean and call the generated Rust functions from the server.
- Keep JSON, stdio framing, document storage, the atomic response claim and filesystem operations in Rust.
- Stage `lean/` and `.leanfran/cache/` with any source change to a `lean!` block.
- Add a useful theorem and a leanassay test in the same change as a new Rust-called generated function.
- Preserve the user allowlist as the sole authority for workspace trust.

## Lean proofs

`src/position.rs` proves that position and offset round-trip at character boundaries, past-end positions clamp to the final boundary, and positions inside a character are identified exactly between the corresponding encoded boundaries. The tail-recursive traversals agree with the structural specification. The replacement theorems prove preservation of the prefix and suffix, insertion at the edit start, the resulting scalar length, identity on self-replacement and whole-buffer replacement. Rust tests compare sequential LSP edits with the Lean scalar-range specification.

`src/lifecycle.rs` proves the necessary and sufficient conditions for entering ready, running, stopped and exited states and for rejecting transitions. Ordinary requests require a running session. The reply theorems state when completion or cancellation can claim a response and show that two serialized claims yield exactly one response. Rust serializes the claims with an atomic swap and tests it with competing threads. M0's stdio requests are handled synchronously.

`src/capabilities.rs` proves that negotiation picks the first supported client preference, skips unknown encodings and defaults to UTF-16. The edit permission requires the declared property. The file-watcher and server progress declarations affect their associated permissions independently of the encoding and edit permission.

The position and replacement proofs adapt the structural models from [lsp-touchstone](https://github.com/conao3/rust-lsp-touchstone), distributed under Apache-2.0.

## Mutation audit

`audit/Audit/` runs `#assay` for every generated function called by Rust. The audit uses Lean 4.35.0 and the locked leanassay revision. `lake -d audit build --wfail` treats audit warnings as failures. Equivalent mutants are based on the inputs tested.

| Function | Mutants | Killed | Holes | Equivalent | Untyped |
| --- | ---: | ---: | ---: | ---: | ---: |
| `resolve` | 2 | 2 | 0 | 0 | 0 |
| `offset` | 4 | 4 | 0 | 0 | 0 |
| `replaceRange` | 3 | 3 | 0 | 0 | 0 |
| `transition` | 75 | 63 | 0 | 0 | 12 |
| `requestAllowed` | 3 | 3 | 0 | 0 | 0 |
| `completeOrCancel` | 6 | 6 | 0 | 0 | 0 |
| `negotiateSession` | 1 | 1 | 0 | 0 | 0 |

Every function has zero untested and zero timed-out mutants. Untyped mutants are reported by leanassay as stillborn.

## Verification

- `nix fmt -- --ci` checks formatting.
- `nix develop --command make check` runs format, lint, Lean proofs, generated-file checks and Rust tests.
- `nix develop --command make audit` checks proof coverage against mutations.
- `nix develop --command make check-protocol` scores the strict-client and proxy sessions.
- `nix build` builds the packaged CLI. `./result/bin/elsmith --version` checks the result.
- `gh actions-lock --verify` checks workflow action pins.
