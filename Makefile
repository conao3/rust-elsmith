.PHONY: build check audit check-protocol

build:
	cargo build

check:
	nix fmt -- --ci
	cargo clippy --all-targets -- -D warnings
	lake -d lean build --wfail
	git diff --exit-code -- .leanfran lean
	@test -z "$$(git ls-files --others --exclude-standard -- .leanfran lean)"
	cargo test

audit:
	lake -d audit build --wfail

check-protocol: build
	mkdir -p test-out
	rm -f test-out/strict.ndjson test-out/proxy.ndjson
	lsp-touchstone check check-server --record-file test-out/strict.ndjson --open-file tests/fixtures/sample.el --language-id emacs-lisp --server-command-args target/debug/elsmith server run-server > test-out/strict.json
	python3 tests/protocol_proxy.py
	lsp-touchstone check check-record --target both --record-file test-out/proxy.ndjson > test-out/proxy.json
	python3 tests/protocol_report.py test-out/strict.json test-out/proxy.json
