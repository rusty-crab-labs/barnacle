# Documentation (`docs/`)

Integration guides and reference documentation for Barnacle.

## Multi-Job Aggregation Patterns

### 1. Direct per-job updates (zero setup)

Add `uses: rusty-crab-labs/barnacle@v0.1.1` at the end of each job (`if: always()`)
with a distinct `flag` (`rust`, `ui`, `python`, `go`). Each job reads the
existing `<!-- barnacle:summary -->` comment, merges its `JobSummary` into the
embedded state for the active commit SHA, and updates the table in place.

### 2. Fan-in summary job (recommended for 5+ parallel matrix jobs)

To eliminate concurrent `PATCH` edits across large matrices:

1. Run `barnacle` with `comment: 'false'` and `summary-out: barnacle-${{ matrix.target }}.json`,
   uploading the JSON file with `actions/upload-artifact@v4`.
2. In a final job with `needs: [...]` and `if: always()`, download all summary
   artifacts and run `barnacle comment --summary "summaries/**/*.json"`.
