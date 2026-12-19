# 0002. Coverage merge granularity

- Status: Accepted
- Date: 2026-12-19

## Context

A single `barnacle analyze` invocation can receive several coverage reports
(`--coverage` globs), and a monorepo runs several jobs that each post their own
`JobSummary`. Those reports may cover overlapping lines of the same file (test
sharding), or the same file may appear in more than one job.

`barnacle_core` normalized every parsed file to aggregate counts at parse time,
discarding the covered line numbers. Merging two reports of the same file then
took the larger side, which both under-counts the true union (each shard covers
different lines) and, when a summary-only report is mixed with a per-file report,
double-counts.

The three coverage formats differ in what they expose. LCOV (`DA`) and Cobertura
carry per-line hit data; cargo llvm-cov `--json` reports only per-file summary
counts with no line numbers. A true union is possible only where line numbers
exist.

The embedded PR-comment state stores per-job aggregate counts. Carrying per-line
data across jobs would scale with the number of lines in the codebase, not the
number of files, so it cannot fit under GitHub's 65 KB comment limit on a large
repository.

## Decision

We will keep per-line hit data through the merge within a single `analyze`
invocation. `FileCoverage` holds `LineCoverage::Detailed` (a line -> hits map)
for LCOV and Cobertura, and `LineCoverage::Counts` for cargo llvm-cov JSON, LCOV
`LF`/`LH` summaries, and `<totals>` fallbacks. `summarize` unions by path when
both sides are `Detailed`, and takes the larger side otherwise. A `<totals>`
entry is folded in only when no per-file data exists, so a summary-only report
never inflates a per-file one. Branch coverage is merged by the larger side; an
exact union by branch identity is left for later.

Across jobs, the sticky PR comment stays count-based and assumes each flag covers
a disjoint set of files (`rust`, `ui`, `python`, `go`), which holds for real
monorepos. Sharded coverage of the same files must be merged before barnacle sees
it, or each shard must use a distinct flag. Accurate cross-run and cross-job
union of the same file is a control-plane capability, not a stateless-comment one.

## Consequences

- Within one invocation, coverage of the same file from multiple reports unions
  correctly, fixing both the under-count and the summary-only double-count.
- `barnacle_core` carries transient per-line maps during a merge; this never
  reaches the stored `CoverageSummary`, so PR comment state stays small.
- cargo llvm-cov JSON cannot be unioned (it reports no line numbers); two such
  reports of the same file still merge by the larger side.
- Branch union remains approximate (larger side), a conservative lower bound.
- Cross-job coverage accuracy for sharded same-file runs depends on the external
  control plane; the free tier documents the disjoint-files assumption.
