# Barnacle CI

[![Quality](https://img.shields.io/github/actions/workflow/status/rusty-crab-labs/barnacle/ci-quality.yml?branch=main&style=flat-square&label=Quality)](https://github.com/rusty-crab-labs/barnacle/actions/workflows/ci-quality.yml)
[![Rust](https://img.shields.io/github/actions/workflow/status/rusty-crab-labs/barnacle/ci-rust.yml?branch=main&style=flat-square&label=Rust)](https://github.com/rusty-crab-labs/barnacle/actions/workflows/ci-rust.yml)
[![Coverage](https://img.shields.io/codecov/c/github/rusty-crab-labs/barnacle?style=flat-square)](https://codecov.io/gh/rusty-crab-labs/barnacle)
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

Without `job-name`, a job is named by the API, or without `actions: read` by
its key (`github.job`) followed by its matrix values, as GitHub shows it:
`test (ubuntu-latest, stable)`. Set `job-name` to choose another name; give
each matrix leg a different one.

`@v0` tracks the latest `0.x` release. Pin an exact tag (`@v0.1.4`) or a commit
SHA instead if you need immutable, reproducible runs.

Multiple jobs in the same workflow (`rust`, `ui`, `python`, `go`) merge their
results into a single `<!-- barnacle:summary -->` sticky PR comment keyed by
`(job_name, flag)`, resetting automatically when a new commit is pushed.

Each job reads the comment, merges its results, and writes it back. GitHub
has no conditional update for comments, so two jobs that finish within about a
second of each other can overwrite each other's results. To recover, each job
waits 3 seconds after writing, reads the comment again, and writes it again
if its results are missing. That makes the overwrite rare, but not
impossible. For an exact comment, use a single downstream summary job (below)
or [the Barnacle App](#using-the-barnacle-app), which writes the comment
itself.

For large parallel build matrices, each job can write a `summary-out` artifact
and a single downstream summary job can run `barnacle refresh` followed by
`barnacle comment --summary "summaries/**/*.json"`. `refresh` rewrites the
summary files from the run's jobs (`--run-id` defaults to `$GITHUB_RUN_ID`):
every job that has completed gets its exact duration and save-step time,
replacing the lower-bound snapshot an in-job analyze records
to avoid concurrent comment edits.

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

### What a job uploads

Each test's suite, name, status, duration, and retry count, the coverage
totals, the job timing, and the pull request's head commit; never source code
(see [ADR-0003](./adr/0003-public-ingest-contract.md) and
[ADR-0004](./adr/0004-ingest-client.md)). A job that leaves the PR comment to
the App also uploads the first line of each failed test's message and the job
ID, which the App comment shows
([ADR-0005](./adr/0005-app-owned-pr-comment.md)).

The Action also sends the job's conclusion when a step before it failed or
the job was cancelled, so the run stays out of duration baselines for orgs
that have not granted the App Actions read. This is a lower bound: a job
that fails after the Barnacle step is sent without a conclusion
([ADR-0006](./adr/0006-job-conclusion.md)).

### Who writes the PR comment

The App writes the comment when the org has granted it Pull requests read and
write. An org that installed the App before it required that permission
approves it from the App's installation settings on GitHub.

- **With the permission,** each job uploads and logs
  `barnacle: the Barnacle App writes the PR #N comment` instead of writing the
  comment. A few seconds after the last upload, the App writes one
  `<!-- barnacle:app-summary -->` comment, and it removes the jobs' earlier
  `<!-- barnacle:summary -->` comment once every job of a push leaves the
  comment to it.
- **Without it,** each job writes the comment as before and logs a notice to
  approve the permission.
- **With Actions read too,** the App comment shows the job and run times
  GitHub shows once the jobs complete (see
  [Reading the duration column](#reading-the-duration-column)). Without it,
  the comment shows the times the jobs measured.
- **Jobs on an Action release before v0.2.1** keep writing their own comment.
  The App comment names them; once they are upgraded, the pull request has
  one comment.

Only `barnacle run` with `comment` on leaves the comment to the App. A
downstream `barnacle comment` job keeps writing the comment itself.

### Flaky tests

The PR comment marks each failed or retried test that the API classifies as
flaky from its history, for example
`known flaky: 4 flaky failures in 20 runs`. The API remembers a flaky test for
90 days after it was last classified flaky, so a test it knows only from that
memory shows `known flaky: last flaky on 2026-11-30`.

## Reading the coverage column

Barnacle counts the unique `DA` line records in an LCOV file, which is how
the LCOV format defines line coverage and how codecov reads the same file.
`cargo llvm-cov report` prints higher totals for the same code: its summaries
(and the `LF`/`LH` totals it exports) also count each generic and macro
instantiation of a line, beyond the `DA` records it writes. A difference of a
percent or two between the PR comment and the llvm-cov summary comes from
that counting difference, not from a parsing bug.

## Reading the duration column

A job's duration runs from its start until barnacle looked. A job that
analyzes itself has not finished yet: its duration is the time until the
barnacle step, without the rest of that step and the post-job steps, so it is
a lower bound until `refresh` rewrites it.

When the Barnacle App writes the comment and the org has granted it Actions
read, each job's duration is GitHub's once the job completes, and the wall
time runs from when the first job was queued to when the last one completed.
The run's page on GitHub also counts the few seconds before the first job is
queued, so its total can be slightly longer. Until a job completes, it keeps
the time it measured. A job without `actions: read` uploads no duration of its
own, so it shows the total time of its tests, marked `(tests)`, until GitHub's
duration replaces it, a few minutes after the job completes.

The Total row shows two numbers. **wall** is the elapsed time from the
earliest job start to the latest job end, so parallel jobs count once and a
job re-run later stretches it. **compute** is the sum of every job's duration:
the machine time the pull request used, which is larger than the wall time
whenever jobs run in parallel. Summaries written before barnacle recorded job
start times have no wall time, and the row then shows only compute.

## Reading the cache column

The numbers are trustworthy when their semantics are known:

- `hit` means an **exact primary-key match** as reported by the `cache-hit`
  input. With only that boolean (`Swatinem/rust-cache` exposes nothing richer),
  a fallback-key restore (stale but mostly warm) reports as `miss`, so a miss
  streak after a lockfile or toolchain bump is expected, not broken caching.
- Plain `actions/cache` can do better: pass its `cache-primary-key` and
  `cache-matched-key` outputs and the column becomes three-state - `hit`
  (exact), `partial` (fallback-key restore), `miss` (nothing restored).
- `restore` is the cache restore step's duration. `save` is the save/post
  step's duration - visible only for jobs that had completed when barnacle
  looked. The job barnacle runs inside cannot observe its own save (it happens
  after every analysis step), so its `save` is absent there; running `refresh`
  in a downstream job fills it in.
- Branch scoping: pull request branches read the base branch's caches but
  write their own, so the first run after a merge rebuilds the base-scope
  cache.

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

## Community

- **Questions and help:** `#help` on the
  [Rusty Crab Labs Discord](https://rustycrablabs.dev/discord).
- **Ideas and longer discussions:**
  [GitHub Discussions](https://github.com/rusty-crab-labs/barnacle/discussions).
- **Bugs:** [GitHub issues](https://github.com/rusty-crab-labs/barnacle/issues).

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

## Local Development

```shell
# Install local git hooks
just setup

# Run the offline fixture smoke demo
just demo

# Run all quality checks, clippy, tests, and the 90% line coverage gate
just verify
```
