set windows-shell := ["powershell"]
set shell := ["bash", "-cu"]

alias dt := t-run
alias ued := update-esbuild-diff
alias update-submodule := setup-submodule

_default:
  just --list -u

setup:
  just setup-vite-plus
  vp install
  cargo install cargo-binstall
  cargo binstall cargo-insta cargo-deny cargo-shear@1.12.4 typos-cli -y
  just setup-submodule
  just setup-bench
  @echo "✅✅✅ Setup complete!"

setup-submodule:
  git submodule update --init

setup-bench:
  node --import @oxc-node/core/register ./scripts/misc/setup-benchmark-input/index.js


[unix]
setup-vite-plus:
    #!/bin/sh
    if command -v vp >/dev/null 2>&1; then
        echo "vp is already installed, skipping."
        exit 0
    fi
    curl -fsSL https://vite.plus | bash

[windows]
setup-vite-plus:
    #!powershell
    if (Get-Command vp -ErrorAction SilentlyContinue) {
        Write-Host "vp is already installed, skipping."
        exit 0
    }
    irm https://viteplus.dev/install.ps1 | iex

# --- `roll` series commands will run all relevant commands in one go.

# Run all relevant commands.
roll: roll-rust roll-node roll-repo update-esbuild-diff

# Run all relevant commands for Rust.
roll-rust: test-rust lint-rust

# Run all relevant commands for Node.js.
roll-node: test-node lint-node

# Run all relevant commands for the repository.
roll-repo: lint-repo

update-esbuild-diff *args="":
  vp run --filter=scripts esbuild-snap-diff {{ args }}

# --- `test` series commands aim to run tests and update snapshots automatically.
test: test-rust test-node update-generated-code

# Update snapshots both for Rust and Node.js tests.
test-update:
  just test-rust # Rust tests will update snapshots automatically.
  just test-node --update

# Update snapshots for Node.js tests.
test-update-node:
  just test-node --update

# Run Rust tests.
test-rust:
  cargo test --workspace --exclude rolldown_binding

# Run Node.js tests for Rolldown.
test-node-rolldown *args="": build-rolldown
  just t-node-rolldown {{ args }}

# Run Node.js tests for Rolldown without building Rolldown.
# This command is still useful until we have advanced caching util.
test-node-rolldown-only  *args="":
  just t-node-rolldown {{ args }}

# Run Rollup's test suite to check Rolldown's behaviors.
test-node-rollup *args="": build-rolldown
  just t-node-rollup {{ args }}

# Run both Rolldown's tests and Rollup's test suite.
test-node *args="": build-rolldown build-rolldown-test-dev-server
  just test-node-rolldown {{ args }}
  just test-node-rollup

# Run Rolldown's tests against the WASI binding, mirroring the WASI CI lane. Replaces any native `dist`, so run `just build-rolldown` afterwards.
test-wasi *args="": build-rolldown-wasi build-rolldown-test-dev-server
  vp run --filter rolldown-tests test:wasi {{ args }}

test-node-hmr *args: build build-test-dev-server
  just test-node-hmr-only {{ args }}

test-node-hmr-only *args:
  vp run --filter @rolldown/test-dev-server-tests test {{ args }}

# Run Vite's test suite to check Rolldown's behaviors.
test-vite: # We don't use `test-node-vite` because it's not expected to run in `just test-node`.
  vp run --filter vite-tests test

# Build the WASI artifacts and smoke test them inside a WebContainer. Opt-in only, needs network.
test-webcontainer:
  vp run --filter browser-tests test:webcontainer

# Install the packed `rolldown` with no binding at all and check that its WebContainer fallback loads the packed WASI binding. Plain Node, no WebContainer.
test-webcontainer-fallback:
  vp run --filter browser-tests test:webcontainer-fallback

# Build `@rolldown/browser` and smoke test the packed artifact inside a real browser page.
test-browser:
  vp run --filter browser-tests test:browser

# Test `@rolldown/workerd` against its built artifacts, then inside real workerd.
# Requires `just build-workerd` first.
test-workerd:
  vp run --filter rolldown-tests test:workerd
  vp run --filter workerd-tests test:suite

# Run the async-runtime unit tests in the N-API binding. This recipe is their
# CI home: the workspace-wide `test-rust` recipe excludes `rolldown_binding`.
test-async-runtime-binding:
  cargo test -p rolldown_binding --lib async_runtime::tests::
  cargo test -p rolldown_binding --lib classic_bundler::tests::
  cargo test -p rolldown_binding --lib env_config::tests::

# Run the binding's async-runtime unit tests and the teardown probe, which needs the
# test-only runtime hooks. The regular node jobs run the rest of the suite on the same
# runtime, and `test-rust` runs the `rolldown_utils` tests.
# Requires `just build-rolldown-async-runtime` first.
[unix]
test-async-runtime:
  #!/usr/bin/env bash
  set -euo pipefail
  just test-async-runtime-binding
  ROLLDOWN_TEST_REQUIRE_SHARED_ASYNC_RUNTIME=1 vp run --filter rolldown-tests test:main async-runtime-worker-teardown.test.ts

# --- `t` series commands provide scenario-specific shortcut commands for testing compared to `test` series commands.

# Run both Rolldown's tests and Rollup's test suite without building Rolldown.
t-node: t-node-rolldown t-node-rollup

# Run Rolldown's tests without building Rolldown.
t-node-rolldown *args="":
  vp run --filter rolldown-tests test:main {{ args }}
  vp run --filter rolldown-tests test:watcher {{ args }}

# Run Rollup's test suite without building Rolldown.
t-node-rollup *args="":
  vp run --filter rollup-tests test {{ args }}

# Run specific rust test without enabling extended tests.
[unix]
t-run *args:
  NEEDS_EXTENDED=false cargo run-fixture {{ args }}

[windows]
t-run *args:
  $env:NEEDS_EXTENDED="false"; cargo run-fixture {{ args }}

# --- `fix` series commands aim to fix fixable issues.

# Fix formatting issues both for Rust, Node.js and all files in the repository
fix: fix-rust fix-node fix-repo

# Fix formatting, linting and code fixing issues for Rust files.
fix-rust:
  cargo fmt --all -- --emit=files
  -cargo shear --fix --check-test-targets # omit exit status with `-`
  cargo fix --allow-dirty --allow-staged

# Fix linting issues for Node.js files.
fix-node:
  vp lint --fix

# Fix formatting issues for all files except Rust files.
fix-repo:
  vp fmt

# --- `lint` series commands aim to catch linting and type checking issues.

lint: lint-rust lint-node lint-repo

# Linting formatting, syntax and linting issues for Rust files.
lint-rust: clippy
  cargo fmt --all --check
  cargo check --workspace --all-features --all-targets --locked

# For the most of the time, code is automatically formatted on save in the editor.
# Also, clippy already cover compiler error.
clippy:
  cargo clippy --workspace --all-targets -- --deny warnings

# Check that the shipped binding (every target) and the bench harness never reach
# tokio. `cargo tree -i tokio` printing nothing or failing with "did not match any
# packages" both count as tokio-free.
[unix]
check-no-tokio:
  #!/usr/bin/env bash
  set -euo pipefail
  check() {
    local out status=0
    out=$(cargo tree -i tokio "$@" 2>&1) || status=$?
    if [ "$status" -ne 0 ]; then
      if grep -q 'did not match any packages' <<<"$out"; then
        return 0
      fi
      printf '%s\n' "$out" >&2
      return "$status"
    fi
    if grep -q '^tokio ' <<<"$out"; then
      echo "error: tokio is reachable (cargo tree -i tokio $*):" >&2
      printf '%s\n' "$out" >&2
      return 1
    fi
    return 0
  }
  check -e no-dev -p rolldown_binding
  check -e no-dev -p rolldown_binding --target wasm32-wasip1
  check -e no-dev -p rolldown_binding --target wasm32-wasip1-threads
  check -p bench

lint-node:
  vp check
  vp run lint-knip
  vp run lint-publint

lint-repo:
  typos # Check if the spelling is correct.
  cargo ls-lint # Check if the file names are correct.
  vp fmt # Check if files are formatted correctly.

# --- `build` series commands aim to provide a easy way to build the project.

# Build rolldown
build: build-rolldown

# Build `@rolldown/debug` located in `packages/debug`.
build-rolldown-debug:
  vp run --filter "@rolldown/debug" build

# Only build `rolldown` located in `packages/rolldown` itself without triggering building binding `crates/rolldown_binding`.
build-glue:
  vp run --filter rolldown build-js-glue

# Only build `.node` binding located in `packages/rolldown`.
build-rolldown-binding:
  vp run --filter rolldown build-binding

# Build `rolldown` located in `packages/rolldown` itself and its `.node` binding.
#
# Native builds never refresh either WASI `.d.cts`; after binding-surface changes
# run `just build-rolldown-wasi` and `just build-rolldown-wasi-single`, in any
# order, then this recipe last (`wasi-declaration-consistency.test.ts` catches
# drift). See
# internal-docs/async-runtime/implementation.md, "Declaration regen order".
build-rolldown:
  vp run --filter rolldown build-native:debug

# Build `@rolldown/test-dev-server` itself.
build-rolldown-test-dev-server:
  vp run --filter @rolldown/test-dev-server build

# Build `rolldown` located in `packages/rolldown` itself and its `.wasm` binding for WASI.
build-rolldown-wasi:
  vp run --filter rolldown build-wasi:debug

# Build `rolldown` and its native `.node` binding with the lifecycle regression
# probe (`--features runtime-submission-failure-test`) turned on.
# Preserve every generated text artifact byte-for-byte while building that test
# binary, then build the package glue from the restored production sources.
build-rolldown-async-runtime:
  vp run --filter rolldown build-binding --preserve-generated-sources --features runtime-submission-failure-test
  vp run --filter rolldown build-js-glue

# Build `rolldown` with the non-threaded `.wasm` binding
# (`rolldown-binding.wasm32-wasip1.wasm` + `rolldown-binding.wasip1.*`
# loaders; the dist is wired to the single-thread flavor).
[env('TARGET', 'rolldown-wasi-single')]
build-rolldown-wasi-single:
  vp run --filter rolldown build-binding:wasi-single
  vp run --filter rolldown build-node

# Build `rolldown` located in `packages/rolldown` itself and its `.node` binding in release mode.
build-rolldown-release:
  vp run --filter rolldown build-native:release

# Same as `build-rolldown-release`, plus the tracking allocator, so benchmarks can record Rust-side memory usage. Costs ~1-2% build time.
build-rolldown-release-tracking:
  vp run --filter rolldown build-binding:release --features tracking_allocator
  vp run --filter rolldown build-js-glue

# Build `rolldown` located in `packages/rolldown` itself and its `.node` binding in profile mode.
build-rolldown-profile:
  vp run --filter rolldown build-native:profile

build-rolldown-memory-profile:
  vp run --filter rolldown build-native:memory-profile

# Build `@rolldown/browser` located in `packages/browser` itself and its `.wasm` binding.
build-browser:
  vp run --filter "@rolldown/browser" build:debug

# Build `@rolldown/browser` located in `packages/browser` itself and its `.wasm` binding in release mode.
build-browser-release:
  vp run --filter "@rolldown/browser" build:release

# Build `@rolldown/workerd` located in `packages/workerd` and its single-thread `.wasm` binding.
build-workerd:
  vp run --filter "@rolldown/workerd" build:debug

# Build `@rolldown/workerd` located in `packages/workerd` and its single-thread `.wasm` binding in release mode.
build-workerd-release:
  vp run --filter "@rolldown/workerd" build:release

# Build `@rolldown/test-dev-server` located in `packages/test-dev-server`.
build-test-dev-server:
  vp run --filter @rolldown/test-dev-server build

# Set up the Vite checkout at `vite/` (clone vitejs/vite rolldown-canary
# rebased onto main, link the workspace rolldown into it, install + build
# vite). It backs the `@rolldown/test-dev-server` browser tests, and
# `packages/vite-tests` clones the same checkout. Requires
# `just build-rolldown` first.
setup-vite:
  vp run --filter @rolldown-internal/scripts setup-vite

# --- `bench` series commands aim to provide a easy way to run benchmarks.

bench-rust:
  cargo bench -p bench

bench-node:
  vp --filter bench run bench

# --- Misc

bump-packages *args:
  node --import @oxc-node/core/register ./scripts/misc/bump-version.js {{ args }}

# Regenerate auto-generated code files from templates (must run after core changes).
# This generates:
# - Runtime helper definitions (crates/rolldown_common/src/generated/runtime_helper.rs)
# - Check options (crates/rolldown_common/src/generated/checks_options.rs + TypeScript equivalents)
# - Hook usage tracking (crates/rolldown_plugin/src/generated/hook_usage.rs + TypeScript equivalent)
# - Event kind switching logic (crates/rolldown_error/src/generated/event_kind_switcher.rs)
update-generated-code:
  cargo run --bin generator

# Update the allocation-count snapshot (tasks/track_memory_allocations/allocs.snap).
# Run after changes to `rolldown_sourcemap` if the allocs CI gate fails.
allocs:
  cargo allocs

# Run the `rolldown` cli using node.
run *args:
  ./node_modules/.bin/rolldown {{ args }}
