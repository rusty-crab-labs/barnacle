# 0005. The App owns the PR comment

- Status: Accepted
- Date: 2026-12-24

## Context

Each job keeps one sticky PR comment up to date by reading it, merging its
own results, and writing it back ([ADR-0001](./0001-stateless-pr-comment-aggregation.md)).
Parallel jobs that read before either writes drop each other's results, and
GitHub rejects conditional comment updates, so the CLI can only check its
write afterwards and rewrite it.

For repositories with the Barnacle GitHub App, the hosted control plane
will be the only writer of the comment: after each upload to
`POST /v1/ingest`, it renders the comment from the pull request's stored
results and writes it through the App, one write at a time per pull request.
Without the App, the race is accepted and the CLI keeps writing the comment.

This ADR decides the client side: how the CLI hands the comment to the App,
what the contract gains, and which rendering code the CLI and the control plane share.

Facts from the code:

- `run` uploads before it writes the comment, so the ingest response can
  decide whether the CLI writes it.
- `SummaryView::build` turns `JobSummary` values into a view model of
  formatted rows and lists; `SummaryView::to_document` turns the view into
  Markdown through the block AST in `markdown.rs`. Only `build` depends on
  `barnacle_core`.
- The comment shows the first line of each failure message, at most 300
  characters (`short_message`), and links each job by its `html_url`. Neither
  is sent to the API ([ADR-0003](./0003-public-ingest-contract.md)).
- Pinned Action releases keep their behavior: a CLI that does not know about
  the App keeps writing its own comment.

## Decision

### Handing the comment to the App

The CLI defers the comment when it would write it itself: `--comment` is on,
`--ingest` is on, and the job runs on a pull request. A job that leaves the
comment to a fan-in `barnacle comment` job does not defer, so the fan-in job
stays the only writer there.

After the upload, the CLI reads `comment_writer` from the response:

- `APP`: it skips the comment and logs that the Barnacle App writes it.
- `CLI_PERMISSION_MISSING`: it writes the comment as today and logs a notice
  that approving Pull requests write for the Barnacle App moves the comment
  to the App.
- Unspecified (an API that predates this field, or a request that did not
  defer), or a failed upload: it writes the comment as today.

### Contract changes

Additive fields in `barnacle.ingest.v1`:

```proto
message IngestRequest {
  // Set when the job would write the PR comment and leaves it to the App.
  bool defer_comment = 7;
  // The pull request's head commit, which the OIDC token does not carry
  // (it has the merge commit), so the App groups and links by it.
  optional string head_sha = 8;
}

message TestCase {
  // First line of the failure message, at most 300 characters. Only for
  // failed tests, and only when the request sets `defer_comment`.
  optional string message = 6;
}

message JobTiming {
  // GitHub job ID, for the job link in the comment.
  optional uint64 job_id = 11;
}

message IngestResponse {
  CommentWriter comment_writer = 4;
}

enum CommentWriter {
  // The CLI writes the comment.
  COMMENT_WRITER_UNSPECIFIED = 0;
  COMMENT_WRITER_APP = 1;
  // The CLI writes the comment because the App lacks Pull requests write.
  COMMENT_WRITER_CLI_PERMISSION_MISSING = 2;
}
```

This amends ADR-0003: failure messages leave CI only when the App writes the
comment, and only the text the comment shows. The job ID comes from the jobs
API response the CLI already reads for job timing.

### Shared rendering in `barnacle_report`

We will move the Markdown step of the comment into a new public crate,
`barnacle_report`, released in lockstep with the other crates:

- the block AST and its escaping (`markdown.rs`);
- `SummaryView`, its row and list types, and `to_document`;
- the builder of the view, `summary_view`, from plain job results
  (`JobResult`): totals, wall time, and tests grouped across jobs;
- the value formatting: durations, coverage, test counts, cache status.

It has no I/O and no dependency on `barnacle_core` or `barnacle_proto`, so
the control plane can build the same view from its own data and render it.
`to_document` takes the marker and an optional state footer, so the CLI keeps
its marker and embedded state and the App uses its own marker without state.
Sections only the control plane can fill, such as duration and coverage baselines and
the jobs that still write their own comment, are optional fields of the view.

`barnacle_cli` converts `JobSummary` values to `JobResult` and keeps the
state encoding and the merging; the control plane converts its stored rows.
This amends ADR-0001: presentation lives in `barnacle_report`, and
`barnacle_cli` keeps the comment I/O and state.

## Consequences

- With the App installed and the permission granted, jobs no longer write
  the comment, so parallel jobs cannot drop each other's results.
- A failed upload falls back to the CLI comment, so a control plane outage
  still never breaks the comment. The App comment then misses that job until
  its next upload, and the App removes the CLI comment on its next write.
- Both comments share one layout. A layout change needs a release before the
  App comment picks it up.
- `barnacle_report` needs a one-time manual `cargo publish` before trusted
  publishing can release it, as `barnacle_proto` did.
- Order of work: `barnacle_report` extraction (no behavior change) and the
  contract fields, then a release; the control plane side; then the CLI
  switch to `defer_comment`, released after the control plane supports it.
