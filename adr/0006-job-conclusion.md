# 0006. Report a failed job from `job.status`

- Status: Accepted
- Date: 2026-12-28
- Builds on [ADR-0004](./0004-ingest-client.md)

## Context

The CLI reports from within the job, before it ends, so it sent no
conclusion (ADR-0004). The control plane learns a job's outcome only from
GitHub's `workflow_job` event, and only for orgs that grant the App Actions
read. Without it, failed runs count toward duration baselines, and a job
that fails early looks fast.

A job that has a failed step before the Barnacle step will fail. Two
sources were checked with a probe workflow (a `continue-on-error` step that
fails, then a step that fails):

- The jobs REST API reports the `continue-on-error` step as `success`, but
  lags: when the steps after the failure ran, the failed step was still
  `pending`.
- `${{ job.status }}` in a composite action's step is the status of the job
  so far: `success` after the `continue-on-error` step, `failure` after the
  failed step. It is `cancelled` for a cancelled job.

## Decision

The Action passes `${{ job.status }}` to the CLI as `--job-status`. `run`
and `ingest` send it as `JobTiming.conclusion` when it is `failure` or
`cancelled`, and leave it unset otherwise, since later steps can still
fail. The CLI reads no conclusion from the jobs API.

Failed tests do not set the conclusion: a test step that failed the job is
already in `job.status`, and one with `continue-on-error` leaves the job
able to succeed.

The control plane already stores the CLI's conclusion and replaces it with
GitHub's when the `workflow_job` event arrives.

## Consequences

- Orgs without Actions read keep failed runs out of duration baselines when
  a step before Barnacle failed, which is the usual case for a Barnacle step
  with `if: always()`.
- The conclusion is a lower bound: unset does not mean success. A job that
  fails after the Barnacle step is still sent without one.
- A CLI run outside the Action sends no conclusion unless the workflow passes
  `--job-status`.
