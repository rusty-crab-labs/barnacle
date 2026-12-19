# barnacle_proto

Protobuf contract between the [barnacle](https://github.com/rusty-crab-labs/barnacle)
CLI and the Barnacle control plane: the request the CLI sends for each CI job
(`POST /v1/ingest`) and the comparisons it gets back.

The schema is [`proto/barnacle/ingest/v1/ingest.proto`](https://github.com/rusty-crab-labs/barnacle/blob/main/proto/barnacle/ingest/v1/ingest.proto).
The Rust types are generated with `buf generate` (prost plugin) and committed,
so building this crate needs neither `buf` nor `protoc`.
