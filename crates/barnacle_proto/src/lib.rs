//! Protobuf contract between the `barnacle` CLI and the Barnacle control
//! plane, generated from `proto/barnacle/ingest/v1/ingest.proto`.
//!
//! After editing the schema, regenerate with `just proto-gen` (`buf
//! generate`); CI fails while the committed code is stale.

/// Ingest API messages.
pub mod ingest {
    /// `barnacle.ingest.v1`: one CI job's results and the comparisons
    /// returned for it.
    pub mod v1 {
        include!("gen/barnacle.ingest.v1.rs");
    }
}

#[cfg(test)]
mod tests {
    use prost::Message;

    use crate::ingest::v1::{IngestRequest, TestCase, TestStatus};

    #[test]
    fn request_round_trips() {
        let request = IngestRequest {
            job_name: "test (ubuntu-latest)".into(),
            flag: "rust".into(),
            pr_number: Some(42),
            tests: vec![TestCase {
                suite: "parser".into(),
                name: "parses_empty_input".into(),
                status: TestStatus::Passed.into(),
                duration_ms: 12,
                retries: 1,
            }],
            ..Default::default()
        };
        let decoded = IngestRequest::decode(request.encode_to_vec().as_slice()).unwrap();
        assert_eq!(decoded, request);
    }
}
