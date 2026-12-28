//! Protobuf contract between the `barnacle` CLI and the Barnacle control
//! plane, generated from `proto/barnacle/ingest/v1/ingest.proto`.
//!
//! After editing the schema, regenerate with `just proto-gen` (`buf
//! generate`); CI fails while the committed code is stale.

/// Well-known types used in the messages, such as `Timestamp`, so clients
/// need not depend on `prost-types` themselves.
pub use prost_types;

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

    use crate::ingest::v1::{FlakyTest, IngestRequest, IngestResponse, TestCase, TestStatus};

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
                message: None,
            }],
            defer_comment: true,
            runner_name: Some("GitHub Actions 7".into()),
            ..Default::default()
        };
        let decoded = IngestRequest::decode(request.encode_to_vec().as_slice()).unwrap();
        assert_eq!(decoded, request);
    }

    #[test]
    fn flaky_test_keeps_its_last_flaky_time() {
        let response = IngestResponse {
            flaky_tests: vec![FlakyTest {
                suite: "parser".into(),
                name: "retries".into(),
                last_flaky_at: Some(prost_types::Timestamp {
                    seconds: 1_798_000_000,
                    nanos: 0,
                }),
                ..Default::default()
            }],
            ..Default::default()
        };
        let decoded = IngestResponse::decode(response.encode_to_vec().as_slice()).unwrap();
        assert_eq!(decoded, response);
    }
}
