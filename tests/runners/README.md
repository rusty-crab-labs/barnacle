# Test runner projects

One small project per test runner, each with three tests: one that passes,
one that fails once and then passes on a retry, and one that fails every
attempt. They check which runners record a retry in their report, and that
Barnacle reads it, as the
[Report formats](https://docs.barnacleci.dev/report-formats#retries) page
says.

`run.sh <tool> [output directory]` runs one project with one retry and the
tool's latest release, and writes its reports there (`reports` by default).
It takes `nextest`, `maven`, `gradle`, `gotestsum`, `pytest`, `vitest` or
`jest`, and needs that tool's toolchain.

`crates/barnacle_core/tests/runners.rs` checks the counts Barnacle reads
from each report: from `crates/barnacle_core/tests/fixtures/runners`, or
from the directory in `RUNNER_REPORTS`. The
[Check test runner reports](../../.github/workflows/runner-reports.yml)
workflow runs every project each week and checks its reports. When a tool
changes what it writes, update the counts, the docs and the fixtures, with
the reports from the workflow's artifacts.
