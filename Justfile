# Justfile (https://github.com/casey/just)
# Run `just` or `just -l` to see available recipes.

set shell := ["bash", "-uc"]

# List available recipes
default:
    @just -l

# Install local git hooks
setup:
    prek install

# Format all code and docs
fmt:
    dprint fmt
    cargo fmt --all

# Run all quality checks, linters, tests, and coverage gate (>= 90%)
verify: verify-quality verify-proto verify-rust

# Check formatting and spelling
verify-quality:
    typos
    dprint check

# Lint and format-check the Protobuf schemas
verify-proto:
    buf lint proto
    buf format --diff --exit-code proto

# Regenerate barnacle_proto's Rust code from proto/
proto-gen:
    cd proto && buf generate

# Run rustfmt check, clippy, and tests with >= 90% line coverage (generated code excluded)
verify-rust:
    cargo fmt --all --check
    cargo clippy --workspace --all-targets --locked -- -D warnings
    cargo llvm-cov --workspace --locked --ignore-filename-regex 'barnacle_proto/src/gen/' --fail-under-lines 90

# Build the workspace
build:
    cargo build --workspace

# Run tests without coverage instrumentation
test:
    cargo test --workspace --locked

# Print per-file test coverage summary
coverage:
    cargo llvm-cov --workspace --locked --ignore-filename-regex 'barnacle_proto/src/gen/' --summary-only

# Run the barnacle CLI
run *args:
    cargo run -q -p barnacle_cli -- {{args}}

# Render the Markdown summary for the bundled fixtures (offline smoke test)
demo:
    #!/usr/bin/env bash
    set -euo pipefail
    fixtures=crates/barnacle_cli/tests/fixtures
    out="$(mktemp)"
    trap 'rm -f "$out"' EXIT
    cargo run -q -p barnacle_cli -- analyze --flag rust --job-timing false \
        --tests "$fixtures/nextest-junit.xml" --coverage "$fixtures/lcov.info" --out "$out"
    cargo run -q -p barnacle_cli -- render --summary "$out"
