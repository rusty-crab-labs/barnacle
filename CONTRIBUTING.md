# Contributing Guide

## Prerequisites

- Git
- Rust toolchain (1.100+, edition 2024) and [`cargo-llvm-cov`](https://github.com/taiki-e/cargo-llvm-cov)
- [just](https://github.com/casey/just) (`cargo install just` or `brew install just`)
- [prek](https://github.com/j178/prek) (`cargo install prek` or `brew install prek`)
- [dprint](https://dprint.dev) (`cargo install dprint`)
- [typos](https://github.com/crate-ci/typos) (`cargo install typos-cli` or `brew install typos-cli`)
- [buf](https://buf.build/docs/installation) (`brew install bufbuild/buf/buf`), for `proto/`

Initialize local git hooks once:

```shell
just setup
```

## Repository Layout

```text
barnacle/
  .github/workflows/       # Quality, Rust coverage, and release workflows
  .pre-commit-config.yaml  # prek hooks (typos, convcommit, dprint, rustfmt, clippy)
  Cargo.toml               # Single root Cargo workspace (lockstep versions via knope)
  action.yml               # Composite GitHub Action entrypoint
  crates/
    barnacle_core/         # Pure parsers and data models (zero I/O, zero presentation)
    barnacle_proto/        # Public ingest contract (protobuf messages)
    barnacle_report/       # PR comment layout and GFM AST renderer (zero I/O)
    barnacle_cli/          # `barnacle` CLI, GitHub API client, and ingest client
  adr/                     # Architecture Decision Records
  docs/                    # User and integration documentation
  runbooks/                # Operational runbooks
  Justfile                 # Developer recipe runner
```

## Commit Conventions

Commits follow [Conventional Commits](https://www.conventionalcommits.org/) enforced
by [convcommit.toml](./convcommit.toml):

```text
<type>(<scope>): <subject>

[optional body]

[optional footer(s)]
```

- **Subject:** Present tense, imperative mood, lowercase, <= 50 chars, no trailing period.
- **Body:** Wrapped at <= 72 columns.
- **Trailers:** AI-assisted commits must include `Assisted-by: <Assistant>:<model>`.
  Never use `Co-Authored-By`.

## Local Verification

Run all checks, tests, and the 90% line coverage gate before opening a pull request:

```shell
just verify
```

Run the offline fixture smoke demo:

```shell
just demo
```
