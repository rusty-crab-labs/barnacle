# The Barnacle App

Details of the hosted mode. To install and enable it, see
[Using the Barnacle App](../README.md#using-the-barnacle-app).

## What a job uploads

Each test's suite, name, status, duration, and retry count, the coverage
totals, the job timing, and the pull request's head commit; never source code
(see [ADR-0003](../adr/0003-public-ingest-contract.md) and
[ADR-0004](../adr/0004-ingest-client.md)). A job that leaves the PR comment to
the App also uploads the first line of each failed test's message and the job
ID, which the App comment shows
([ADR-0005](../adr/0005-app-owned-pr-comment.md)).

The Action also sends the job's conclusion when a step before it failed or
the job was cancelled, so the run stays out of duration baselines for orgs
that have not granted the App Actions read. This is a lower bound: a job
that fails after the Barnacle step is sent without a conclusion
([ADR-0006](../adr/0006-job-conclusion.md)).

## Who writes the PR comment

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
  [Reading the duration column](./reading-the-comment.md#duration)). Without it,
  the comment shows the times the jobs measured.
- **Jobs on an Action release before v0.2.1** keep writing their own comment.
  The App comment names them; once they are upgraded, the pull request has
  one comment.

Only `barnacle run` with `comment` on leaves the comment to the App. A
downstream `barnacle comment` job keeps writing the comment itself.

## Flaky tests

The PR comment marks each failed or retried test that the API classifies as
flaky from its history, for example
`known flaky: 4 flaky failures in 20 runs`. The API remembers a flaky test for
90 days after it was last classified flaky, so a test it knows only from that
memory shows `known flaky: last flaky on 2026-11-30`.
