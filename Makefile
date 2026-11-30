# `make check` must pass before any story is `done`. Any failing step stops it
# with a non-zero exit.
export PATH := $(HOME)/.cargo/bin:$(PATH)
# S2.10: tests never make a live model call. Adapters refuse any non-loopback target under this.
export WORKBENCH_NO_LIVE_LLM := 1
# make looks up commands with the PATH it started with, so resolve cargo explicitly.
CARGO := $(or $(shell command -v cargo 2>/dev/null),$(HOME)/.cargo/bin/cargo)

.PHONY: check rust-check wasm-check ui-check

# The UI is built first: the server embeds ui/dist.
check: ui-check rust-check wasm-check

rust-check:
	$(CARGO) fmt --all -- --check
	$(CARGO) clippy --workspace --all-targets -- -D warnings
	$(CARGO) test --workspace

# R13: core must build for WASM.
wasm-check:
	$(CARGO) build -p core --target wasm32-unknown-unknown

# S13.1: `npm run layout` checks the built UI at 375 px and 1280 px in Chromium. Playwright is a dev
# dependency; on a fresh machine run `cd ui && npx playwright install chromium` once.
ui-check:
	cd ui && npm ci --no-audit --no-fund && npm run lint && npm run typecheck && npm test && npm run build && npm run layout
