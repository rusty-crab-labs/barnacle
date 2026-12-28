# 0007. Name matrix legs from the matrix

- Status: Accepted
- Date: 2026-12-28

## Context

A job is keyed by `(job_name, flag)` (ADR-0001). Without `job-name`, the CLI
takes the name from the Actions API, which gives GitHub's display name, for
example `test (ubuntu-latest, stable)`. A job without `actions: read` gets a
403 and falls back to `$GITHUB_JOB`, the job's key in the workflow. Every
leg of a matrix job has the same key, so the legs share one name: the PR
comment shows only the leg that reported last, and ingest keeps only that
leg's results.

A probe workflow without `actions: read` showed that a composite action's
steps can read `toJSON(matrix)` (the leg's values in the order the workflow
defines them, `null` outside a matrix), `strategy.job-index`, and
`job.check_run_id`.

## Decision

The Action passes `${{ toJSON(matrix) }}` to the CLI as `--matrix`. When the
name falls back to `$GITHUB_JOB` and the matrix is a non-empty object, the
CLI appends the matrix values to it in definition order, in parentheses and
separated by commas, as GitHub does: `test (ubuntu-latest, stable)`. A
string value is used as is; any other value is written as compact JSON.
`serde_json` enables `preserve_order` so the values keep the workflow's
order.

`job-name` and the API name still take precedence. Invalid `--matrix` JSON
is a warning and leaves the name unchanged.

We did not use `strategy.job-index` (`test (1)`): it keeps legs apart but
matches no name GitHub shows.

## Consequences

- Matrix legs stay apart without `actions: read`, under the name GitHub
  shows for the usual matrix of scalar values.
- `refresh`, which finds a job by name, matches the leg's display name
  exactly instead of the first job whose name contains `$GITHUB_JOB`.
- A job with a custom `name:` still falls back to `$GITHUB_JOB` plus the
  matrix values, not to its display name. A matrix with object or array
  values may be named differently from GitHub, but its legs stay apart.
