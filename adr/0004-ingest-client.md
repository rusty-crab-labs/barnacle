# 0004. Ingest client

- Status: Accepted
- Date: 2026-12-20

## Context

[ADR-0003](./0003-public-ingest-contract.md) defines the request the CLI sends
to the hosted control plane (`POST /v1/ingest`, an `IngestRequest` in
Protobuf). This ADR decides how the CLI sends it: when it runs, how it
authenticates, and what happens when the upload fails.

Some users will run the Action without installing the GitHub App. For them
the Action must behave exactly as it does today, with no extra network calls.

The control plane accepts `Content-Type: application/x-protobuf`, an optional
`Content-Encoding: gzip`, and a GitHub Actions OIDC token as the bearer token,
with the API URL as the audience (`https://api.barnacleci.dev`;
`https://api.staging.barnacleci.dev` on staging). It responds with an
`IngestResponse` holding duration, coverage, and flaky-test baselines.

## Decision

- Ingest is opt-in. The Action gets an `ingest` input (default `false`); `run`
  gets `--ingest`. A standalone `barnacle ingest` subcommand takes the same
  report arguments as `analyze`, for workflows that do not use the Action.
  `run` uploads from the reports it already parsed instead of parsing twice.
- `--barnacle-api-url` (env `BARNACLE_API_URL`, default
  `https://api.barnacleci.dev`) selects the control plane (`--api-url` is
  already the GitHub API URL). The same value is the OIDC audience, so a token
  for staging is rejected by production and the reverse.
- The OIDC token comes from the runner: a `GET` to
  `ACTIONS_ID_TOKEN_REQUEST_URL` with `audience=<api url>` added, authorized
  by `ACTIONS_ID_TOKEN_REQUEST_TOKEN`. When either variable is unset (fork
  pull requests, or a workflow without `id-token: write`), the CLI logs one
  notice and skips the upload.
- The body is the encoded `IngestRequest`, gzip-compressed.
- Ingest never fails the job. Every error (token request, network, non-2xx
  status) becomes one warning annotation; a 403 says to install the Barnacle
  GitHub App. There are no retries: a rerun of the job sends the data again,
  and the control plane replaces the earlier upload for the same run attempt,
  job, and flag.
- The request is built from these sources:
  - every parsed test case, with a retry count. `barnacle_core::TestCase`
    gains `retries`, counted from JUnit `flakyFailure`, `flakyError`,
    `rerunFailure`, and `rerunError` elements. `analyze` keeps the full case
    list alongside the summary; the list stays out of the JSON stored in the
    PR comment;
  - coverage totals per flag;
  - job timing from the Actions API, plus `runner_os` from `RUNNER_OS` and
    the runner environment from `RUNNER_ENVIRONMENT`. The job conclusion is
    left unset because the job is still running;
    [ADR-0006](./0006-job-conclusion.md) sends a failure known before the
    CLI runs;
  - the pull request number, detected as for the PR comment.
- In this first version the response baselines are only written to the job
  log. Showing them in the PR comment is a separate decision, because the
  comment merges results from many jobs.

## Consequences

- Users who do not set `ingest: true` see no change and send nothing.
- Fork pull requests are never uploaded, because GitHub does not issue OIDC
  tokens to them.
- A control plane outage cannot break anyone's CI, at the cost of a missed
  upload when the request fails.
- `barnacle_cli` depends on `barnacle_proto`.
- Workflows that enable ingest need `permissions: id-token: write`.
