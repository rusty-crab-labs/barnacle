# 0003. Public Protobuf ingest contract

- Status: Accepted
- Date: 2026-12-19

## Context

The hosted Barnacle control plane (`rusty-crab-labs/barnacle-hq`, private)
stores CI history. A repository opts in by installing the Barnacle GitHub App;
from then on each job that runs the Action sends its results to
`POST /v1/ingest`, authenticated by a GitHub Actions OIDC token.

The CLI is the client, so the request format has to be buildable from this
public repository. Users pin the Action to a major version (`@v1`), so old
clients keep sending the same format for years. Teams evaluating the Action
also need to see exactly which data leaves their CI.

## Decision

- The contract is defined in Protocol Buffers in `proto/barnacle/ingest/v1/`
  and generated into the public crate `barnacle_proto` (prost), released in
  lockstep with the other crates. The control plane depends on it from
  crates.io.
- Code is generated with `buf generate` (the BSR prost plugin, pinned) and
  committed, so the crate builds without `buf` or `protoc`. CI regenerates it
  and fails when the committed code is stale; `just proto-gen` rewrites it.
- `buf lint` and `buf breaking` (`FILE` rules, against `main`) run in CI. A
  breaking change creates `barnacle.ingest.v2` instead of editing `v1`.
- The request does not repeat what the signed OIDC token already provides
  (repository, run ID and attempt, commit, ref, workflow); it contains the
  job's results.
  Every test case is sent, without failure messages, which can contain
  secrets or personal data. Coverage is sent as per-flag totals.
- `barnacle_proto` does not depend on `barnacle_core`; the CLI converts
  `barnacle_core` models into the contract types.

## Consequences

- Anyone can read what the Action sends, and the control plane can be
  replaced without changing the client.
- `barnacle_proto` needs a one-time manual `cargo publish` before trusted
  publishing can release it.
- Generated code is excluded from the coverage gate; the CI freshness check
  covers it instead.
- Reflection descriptors are not generated. If reflection is needed (gRPC
  server reflection, `prost-reflect`), enable the prost plugin's
  `file_descriptor_set` option, which embeds the encoded descriptor set as
  `FILE_DESCRIPTOR_SET`. If the plugin lacks something we need, contribute it
  upstream or move generation to a `prost-build` generator crate (the
  `api_gen` approach in `monorepo-project-layout`).
