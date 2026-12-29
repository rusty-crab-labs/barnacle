# Multiple jobs

## Job names

Without `job-name`, a job is named by the API, or without `actions: read` by
its key (`github.job`) followed by its matrix values, as GitHub shows it:
`test (ubuntu-latest, stable)`. Set `job-name` to choose another name; give
each matrix leg a different one.

## One comment for many jobs

Multiple jobs in the same workflow (`rust`, `ui`, `python`, `go`) merge their
results into a single `<!-- barnacle:summary -->` sticky PR comment keyed by
`(job_name, flag)`, resetting automatically when a new commit is pushed.

Each job reads the comment, merges its results, and writes it back. GitHub
has no conditional update for comments, so two jobs that finish within about a
second of each other can overwrite each other's results. To recover, each job
waits 3 seconds after writing, reads the comment again, and writes it again
if its results are missing. That makes the overwrite rare, but not
impossible. For an exact comment, use a
[downstream summary job](#a-downstream-summary-job) or
[the Barnacle App](../README.md#using-the-barnacle-app), which writes the
comment itself.

## A downstream summary job

For large parallel matrices, one job after the test jobs writes the comment,
so no two jobs edit it:

1. In each test job, set `comment: false` and
   `summary-out: barnacle-<name>.json`, and upload the file with
   `actions/upload-artifact`.
2. In a final job with `needs:` on the test jobs and `if: always()`, download
   the files, then run `barnacle refresh --summary "summaries/**/*.json"` and
   `barnacle comment --summary "summaries/**/*.json"`.

`refresh` rewrites the summary files from the run's jobs (`--run-id` defaults
to `$GITHUB_RUN_ID`): every job that has completed gets its exact duration and
save-step time in place of the lower bound it measured while still running.
