# Barnacle CI

[![Quality](https://img.shields.io/github/actions/workflow/status/rusty-crab-labs/barnacle/ci-quality.yml?branch=main&style=flat-square&label=Quality)](https://github.com/rusty-crab-labs/barnacle/actions/workflows/ci-quality.yml)
[![Rust](https://img.shields.io/github/actions/workflow/status/rusty-crab-labs/barnacle/ci-rust.yml?branch=main&style=flat-square&label=Rust)](https://github.com/rusty-crab-labs/barnacle/actions/workflows/ci-rust.yml)
[![Coverage](https://img.shields.io/codecov/c/github/rusty-crab-labs/barnacle?style=flat-square)](https://codecov.io/gh/rusty-crab-labs/barnacle)
[![Barnacle](https://api.barnacleci.dev/badge/rusty-crab-labs/barnacle.svg?style=flat-square)](https://app.barnacleci.dev/rusty-crab-labs/barnacle)
[![crates.io](https://img.shields.io/crates/v/barnacle_cli?style=flat-square)](https://crates.io/crates/barnacle_cli)
[![docs.rs](https://img.shields.io/docsrs/barnacle_core?style=flat-square)](https://docs.rs/barnacle_core)
[![License](https://img.shields.io/badge/license-Apache--2.0-blue?style=flat-square)](./LICENSE)
[![Discord](https://img.shields.io/badge/chat-Discord-5865f2?style=flat-square&logo=discord&logoColor=white)](https://rustycrablabs.dev/discord)

The CI report for GitHub Actions, on any runner. One quiet pull request
comment, minimal permissions, and an open source CLI and Action.

Rust CLI (`barnacle`) and GitHub Action that summarizes CI test runs, code
coverage, workflow job timings, and cache hits into a single multi-job sticky
comment on pull requests. It runs as a step in your job, so it works the same
on GitHub-hosted, self-hosted, and third-party runners, and it never edits the
pull request description or adds checks.

There are two ways to run it:

- **The Action alone.** Each job writes its results into the sticky comment
  through the GitHub API. Nothing is sent anywhere else.
- **The Action with the Barnacle GitHub App** from
  [barnacleci.dev](https://barnacleci.dev). Jobs also upload their results to
  the hosted Barnacle API, which keeps history for duration, coverage, and
  flaky-test baselines, and the App writes the PR comment itself, so parallel
  jobs never race to update it. See
  [Using the Barnacle App](#using-the-barnacle-app).

## What it looks like

The sticky pull request comment, written by the Action, or by the App when it
is installed: the overall result first, as an alert when tests failed or were
flaky, then one row per job, the failed and flaky tests, and the slowest tests
and job steps:

![The sticky PR comment with the overall result and tests, coverage, duration, and cache columns](docs/assets/barnacle-comment.png)

The same summary on the workflow run page when `step-summary` is on:

![A workflow run page showing the barnacle summary table](docs/assets/barnacle-ci-summary.png)

## Quickstart (GitHub Action)

Grant `pull-requests: write` (post the comment) and `actions: read` (read job
timing) to the workflow or job, and add `rusty-crab-labs/barnacle@v0` at the
end of each test job with `if: always()`:

```yaml
permissions:
  contents: read
  pull-requests: write
  actions: read # job timing, step durations, and cache signals

jobs:
  rust:
    name: Run Rust tests
    runs-on: ubuntu-latest
    steps:
      - name: Check out repository
        uses: actions/checkout@v4

      - name: Set up Rust cache
        id: cache
        uses: Swatinem/rust-cache@v2

      - name: Run nextest and coverage
        run: cargo llvm-cov nextest --lcov --output-path coverage/lcov.info --profile ci

      - name: Audit Rust CI
        if: always()
        uses: rusty-crab-labs/barnacle@v0
        with:
          flag: rust
          junit: target/nextest/ci/junit.xml
          coverage: coverage/lcov.info
          cache-hit: ${{ steps.cache.outputs.cache-hit }}
```

`actions: read` lets barnacle read its job from the Actions API: the job's
duration so far, its step durations, and its cache steps, which fill the
Duration and Cache columns. Without it the jobs API returns 403: Duration falls
back to the total time of the job's tests, marked `(tests)`, or `-` without
tests, and Cache shows `-`. The Barnacle App comment can later replace the
test time with GitHub's duration; see
[Using the Barnacle App](#using-the-barnacle-app). Omit `actions: read` only if
you set `job-timing: false`.

`@v0` tracks the latest `0.x` release. Pin an exact tag (`@v0.1.4`) or a commit
SHA instead if you need immutable, reproducible runs.

Running several jobs or a matrix, or writing the comment from one downstream
job: see [Multiple jobs](./docs/multiple-jobs.md).

## Supported Formats

Barnacle reads report formats, not specific tools: any test runner or coverage
tool that writes one of these formats works, in any language. The tools named
below are examples, not a complete list.

- **Tests:** JUnit XML (for example `cargo nextest`, `pytest`, `vitest`,
  `jest-junit`, `gotestsum`, Maven Surefire / Gradle) and `cargo test` output
  (human-readable stdout and libtest JSON).
- **Coverage:** LCOV (for example `cargo llvm-cov --lcov`, `vitest`/`jest`,
  `pytest-cov`), `cargo llvm-cov --json`, and Cobertura XML (for example
  `pytest-cov`, `gocover-cobertura`, Java Cobertura).
- **Workflow timing & cache signals:** Reads step durations, queue wait, and
  cache restore/save steps from the GitHub Actions API (plus optional explicit
  `cache-hit` input from `actions/cache` or `Swatinem/rust-cache`).

To use another tool, have it write one of these formats and pass the file to
the Action:

```yaml
- name: Run tests
  run: <your-test-command> # writes reports/junit.xml and coverage/lcov.info

- name: Audit CI
  if: always()
  uses: rusty-crab-labs/barnacle@v0
  with:
    flag: unit
    junit: reports/**/*.xml
    coverage: coverage/lcov.info
```

`junit` takes JUnit XML only. `tests` takes JUnit XML or `cargo test` output,
and `coverage` takes any coverage format; both pick the format from the first
character of each file (`<` is XML, `{` is JSON). Each input takes a path or
newline-separated globs. [Report formats](./docs/report-formats.md) lists
what Barnacle reads from each format, so you can check a tool's output against
it.

## Using the Barnacle App

Install the Barnacle GitHub App from [barnacleci.dev](https://barnacleci.dev)
on the repository owner, then set `ingest: true` and add `id-token: write` to
the Quickstart permissions. Each job uploads its results to the hosted
Barnacle API, which keeps 14 days of history for duration, coverage, and
flaky-test baselines. The job authenticates with a GitHub Actions OIDC token
instead of a stored secret:

```yaml
permissions:
  contents: read
  pull-requests: write
  actions: read
  id-token: write # authenticates the upload

steps:
  - name: Audit Rust CI
    if: always()
    uses: rusty-crab-labs/barnacle@v0
    with:
      junit: target/nextest/ci/junit.xml
      ingest: true
```

A `permissions` block turns off every permission it does not list, so keep
`actions: read`: as in the Quickstart, it lets the job read its duration, step
durations, and cache steps, and upload them. Without it the upload has none of
them, and the App comment shows `-` for Cache. For Duration it shows the total
time of the job's tests, marked `(tests)`, or `-` without tests; once the job
completes, if the org has granted the App Actions read, GitHub's duration of
the job replaces it.

Ingest is off by default, is skipped for pull requests from forks (GitHub
issues them no OIDC token), and never fails the job: failures and errors
become warnings. The `barnacle ingest` subcommand does the same outside the
Action.

Only repositories the App is installed on can upload. Removing a repository
from the installation, or uninstalling the App, stops its uploads. Its history
is kept until it ages out, and adding the repository back within that time
restores it.

[The Barnacle App](./docs/barnacle-app.md) covers what a job uploads, who
writes the PR comment, and how flaky tests are marked.

## CLI Usage

Install the `barnacle` binary from crates.io (or with `cargo-binstall`):

```shell
cargo install barnacle_cli --locked
# or
cargo binstall barnacle_cli
```

```shell
# Parse test and coverage reports into a JobSummary JSON file
barnacle analyze \
  --flag rust \
  --job-timing false \
  --junit target/nextest/ci/junit.xml \
  --coverage coverage/lcov.info \
  --out rust-summary.json

# In a downstream job: replace lower-bound timings with exact ones
barnacle refresh --summary "*-summary.json" --repo owner/repo --run-id 123456

# Render Markdown locally from one or more JobSummary files
barnacle render --summary "*-summary.json"

# Upsert the sticky comment on pull request #42
barnacle comment --repo owner/repo --pr 42 --summary "*-summary.json"
```

## Documentation

- [Docs](./docs/README.md): report formats, reading the PR comment, multiple
  jobs, and the Barnacle App.
- [Architecture Decision Records](./adr/README.md): design decisions.
- [Contributing](./CONTRIBUTING.md): repository layout and local development.

## Community

- **Questions and help:** `#help` on the
  [Rusty Crab Labs Discord](https://rustycrablabs.dev/discord).
- **Ideas and longer discussions:**
  [GitHub Discussions](https://github.com/rusty-crab-labs/barnacle/discussions).
- **Bugs:** [GitHub issues](https://github.com/rusty-crab-labs/barnacle/issues).
