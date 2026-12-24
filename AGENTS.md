# AGENTS.md

Guidance for AI coding agents in this repo. Keep it short; defer to subsystem
README files for detail. Human contributors: see [CONTRIBUTING.md](./CONTRIBUTING.md).

## Project

Barnacle (`rusty-crab-labs/barnacle`): Rust CLI (`barnacle`) and composite
GitHub Action (`action.yml`) that parses test reports (JUnit XML, `cargo test`),
coverage reports (LCOV, `cargo llvm-cov --json`, Cobertura XML), and GitHub
Actions job timings into multi-job sticky pull request summaries.

- `crates/barnacle_core`: pure parsers and data models (`JobSummary`, etc.) with
  zero filesystem I/O, network I/O, or presentation code.
- `crates/barnacle_report`: summaries from plain job results (view model and
  its builder, value formatting, GFM block AST), with no I/O and no dependency
  on the parsers.
- `crates/barnacle_cli`: `barnacle` CLI binary, GitHub REST client, conversion
  of job summaries to `barnacle_report` results, and deflate-compressed sticky
  comment state merging.
- `proto/`: Protobuf schemas (`buf`) for the control-plane ingest API, the
  source of truth for `crates/barnacle_proto`.
- `crates/barnacle_proto`: Rust types generated from `proto/` with `buf generate`.
  The generated code is committed; regenerate it with `just proto-gen`, never
  edit it by hand. A new field is wire compatible but breaks Rust code that
  builds the message as a struct literal, so mark the commit breaking
  (`feat(proto)!:`). knope then bumps the minor version, and dependents built
  against an older `barnacle_proto` keep resolving to it.

## Workflow

- Clarify the design before implementing. For anything non-trivial, agree on the
  approach first; prefer a short design note or an [ADR](./adr/README.md) over
  jumping to code.
- Diagnose before fixing. When a problem is reported, lay out the options and let
  the user choose; do not silently invent and apply a fix.
- One unit of change per commit. Never mix unrelated changes. Present the change
  for review before committing.
- Every change ships with tests and maintains >= 90% workspace line coverage.
  Run local verification before calling it done, and do not claim it passes
  without running it.
- Verify against the code and the tools: read before you answer, run before you
  assert.

Local verification (runs all quality checks, clippy, tests, and the 90% line
coverage gate):

```shell
just verify
```

## Writing: code, comments, docs, commits

- Concise and to the point. No fluff. Explain the non-obvious; do not narrate the
  obvious.
- Write performant code when relevant; write idiomatic code.
- ASCII only. No em-dash and no `--`; write `-`. Write `->` for the right arrow,
  `!=` for not-equal, straight quotes for curly ones, and the same for every other
  non-ASCII glyph. Applies everywhere, including this file.
- Comments justify _why_, not _what_. Delete any comment that restates the code.
- Do not use the word "seam"; say boundary, interface, or extension point. Do not
  use "bespoke"; say custom. Do not use "mint"; say create or issue. Do not use
  "speaks" for code or protocols; say uses, takes, or expects. Code does not "ask
  questions"; it checks.
- Do not use "lands", "load-bearing", and other common AI generated jargon.
- Use "etc.", not "...", when a list trails off.
- Describe mechanics literally, not figuratively.

## Commits

- Conventional Commits (see [CONTRIBUTING.md](./CONTRIBUTING.md)). Write the subject
  in the present tense, imperative mood: `feat: add cobertura parser`, not `added`
  or `adds`.
- Allowed types: `build`, `chore`, `ci`, `docs`, `feat`, `fix`, `perf`, `refactor`,
  `revert`, `style`, `test`.
- Scopes: `crates/<name>`, `proto`, `action`, `ci`, `docs`, `adr`.
- Keep the body minimal. The subject alone is often enough; add body lines only for
  the non-obvious _why_. Do not restate the diff or enumerate every file changed.
- Subject <= 50 characters. Wrap body lines at 72 columns and keep the body to a
  few lines. The `convcommit` hook and CI enforce these limits and imperative mood.
- A commit that addresses a tracked issue ends its body with `Closes #X.` (before
  the trailer), so merging to main closes the issue.
- Mandatory trailer: disclose AI assistance with an `Assisted-by: <Assistant>:<model>`
  trailer, whatever the assistant and model. Never `Co-Authored-By`, and never add
  a human's `Signed-off-by`.

## CI Workflows

- GitHub Actions live in `.github/workflows`. Write the workflow `name:`, every
  job name, and every named step in Sentence case.
- Keep workflows minimal and scoped to one purpose.
