//! Uploads a job's results to the Barnacle control plane (ADR-0004).

use std::io::Write as _;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use barnacle_core::model::{
    CacheStatus, CoverageFormat, CoverageSummary, JobSummary, JobTiming, KnownFlaky, StepTiming,
    TestCase, TestStatus, short_message,
};
use barnacle_proto::ingest::v1 as proto;
use barnacle_proto::prost_types;
use barnacle_report::{Baseline, LineCoverage};
use flate2::Compression;
use flate2::write::GzEncoder;
use prost::Message;
use serde::Deserialize;

use crate::retry::{self, Failure, Policy};

pub const DEFAULT_API_URL: &str = "https://api.barnacleci.dev";
const CONTENT_TYPE: &str = "application/x-protobuf";
const USER_AGENT: &str = concat!("barnacle/", env!("CARGO_PKG_VERSION"));
/// A failed upload leaves the PR comment to the job, so retries stay short.
const RETRY: Policy = Policy {
    max_retries: 2,
    backoff: Duration::from_secs(1),
    max_wait: Duration::from_secs(10),
};

/// What the job knows about itself: its runner, from `RUNNER_OS`,
/// `RUNNER_ENVIRONMENT` and `RUNNER_NAME`, and `${{ job.status }}` so far
/// (ADR-0006).
#[derive(Debug, Clone, Copy, Default)]
pub struct JobContext<'a> {
    pub os: Option<&'a str>,
    /// Sent even without job timing, so the ingest service can find the job
    /// when the token cannot read the Actions API.
    pub runner_name: Option<&'a str>,
    pub environment: Option<&'a str>,
    pub status: Option<&'a str>,
}

/// Builds the request for one job from its summary and every parsed test case.
/// With `defer_comment` the job leaves the PR comment to the App, so the
/// request also carries the failure messages the App comment shows
/// (ADR-0005). The job ID goes with every request, so the ingest service
/// can match the job to GitHub's record of it.
pub fn request(
    summary: &JobSummary,
    cases: &[TestCase],
    pr_number: Option<u64>,
    context: JobContext<'_>,
    defer_comment: bool,
) -> proto::IngestRequest {
    proto::IngestRequest {
        job_name: summary.job_name.clone(),
        flag: summary.flag.clone(),
        pr_number,
        tests: cases
            .iter()
            .map(|case| test_case(case, defer_comment))
            .collect(),
        coverage: summary.coverage.as_ref().map(coverage),
        job: summary.job.as_ref().map(|job| job_timing(job, context)),
        defer_comment,
        head_sha: summary.head_sha.clone(),
        runner_name: context.runner_name.map(Into::into),
    }
}

fn test_case(case: &TestCase, with_message: bool) -> proto::TestCase {
    let status = match case.status {
        TestStatus::Passed => proto::TestStatus::Passed,
        TestStatus::Failed => proto::TestStatus::Failed,
        TestStatus::Skipped => proto::TestStatus::Skipped,
    };
    proto::TestCase {
        suite: case.suite.clone(),
        name: case.name.clone(),
        status: status.into(),
        duration_ms: case.duration_ms,
        retries: case.retries,
        // Only failed tests, as the comment lists them (ADR-0005).
        message: case
            .message
            .as_deref()
            .filter(|_| with_message && case.status == TestStatus::Failed)
            .and_then(short_message),
    }
}

fn coverage(summary: &CoverageSummary) -> proto::Coverage {
    proto::Coverage {
        formats: summary
            .formats
            .iter()
            .map(|format| {
                let format = match format {
                    CoverageFormat::Lcov => proto::CoverageFormat::Lcov,
                    CoverageFormat::LlvmCovJson => proto::CoverageFormat::LlvmCovJson,
                    CoverageFormat::Cobertura => proto::CoverageFormat::Cobertura,
                };
                format.into()
            })
            .collect(),
        lines_covered: summary.lines_covered,
        lines_total: summary.lines_total,
        branches_covered: summary.branches_covered,
        branches_total: summary.branches_total,
    }
}

fn job_timing(job: &JobTiming, context: JobContext<'_>) -> proto::JobTiming {
    let cache_status = match job.cache_status {
        CacheStatus::Hit => proto::CacheStatus::Hit,
        CacheStatus::Partial => proto::CacheStatus::Partial,
        CacheStatus::Miss => proto::CacheStatus::Miss,
        CacheStatus::Unknown => proto::CacheStatus::Unspecified,
    };
    proto::JobTiming {
        duration_ms: job.duration_ms,
        started_at_ms: job.started_at_ms,
        queue_ms: job.queue_ms,
        runner_os: context.os.unwrap_or_default().to_owned(),
        complete: job.complete,
        conclusion: conclusion(context.status),
        cache_status: cache_status.into(),
        cache_restore_ms: job.cache_restore_ms,
        cache_save_ms: job.cache_save_ms,
        slowest_steps: job.slowest_steps.iter().map(step_timing).collect(),
        job_id: job.url.as_deref().and_then(job_id),
        runner_environment: runner_environment(context.environment).into(),
    }
}

/// The conclusion a job will have, known before it ends only when it already
/// failed or was cancelled: `success` can still turn into a failure.
fn conclusion(status: Option<&str>) -> Option<String> {
    status
        .filter(|status| matches!(*status, "failure" | "cancelled"))
        .map(Into::into)
}

fn runner_environment(value: Option<&str>) -> proto::RunnerEnvironment {
    match value {
        Some("github-hosted") => proto::RunnerEnvironment::GithubHosted,
        Some("self-hosted") => proto::RunnerEnvironment::SelfHosted,
        _ => proto::RunnerEnvironment::Unspecified,
    }
}

/// The job ID at the end of a job page URL, `.../actions/runs/<run>/job/<id>`.
fn job_id(url: &str) -> Option<u64> {
    url.rsplit_once("/job/")?.1.parse().ok()
}

fn step_timing(step: &StepTiming) -> proto::StepTiming {
    proto::StepTiming {
        name: step.name.clone(),
        duration_ms: step.duration_ms,
        conclusion: step.conclusion.clone(),
    }
}

/// Where the runner issues OIDC tokens. GitHub sets these only when the job
/// has `id-token: write`, and never for pull requests from forks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenSource {
    pub url: String,
    pub token: String,
}

impl TokenSource {
    pub fn new(url: Option<String>, token: Option<String>) -> Option<Self> {
        Some(Self {
            url: url?,
            token: token?,
        })
    }
}

#[derive(Deserialize)]
struct IdToken {
    value: String,
}

pub struct Client {
    agent: ureq::Agent,
    api_url: String,
    retry: Policy,
}

impl Client {
    pub fn new(api_url: &str) -> Self {
        // Read error bodies: the API explains a rejection in plain text.
        let agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .build()
            .into();
        Self {
            agent,
            api_url: api_url.trim_end_matches('/').to_owned(),
            retry: RETRY,
        }
    }

    #[cfg(test)]
    fn with_backoff(mut self, backoff: Duration) -> Self {
        self.retry.backoff = backoff;
        self
    }

    /// Requests an OIDC token whose audience is the API URL.
    pub fn id_token(&self, source: &TokenSource) -> Result<String> {
        let mut response = self.send("OIDC token request", || {
            self.agent
                .get(&source.url)
                .query("audience", &self.api_url)
                .header("Authorization", &format!("Bearer {}", source.token))
                .header("User-Agent", USER_AGENT)
                .call()
        })?;
        let status = response.status().as_u16();
        if status != 200 {
            bail!("OIDC token request returned HTTP {status}");
        }
        let token: IdToken = response
            .body_mut()
            .read_json()
            .context("invalid OIDC token response")?;
        Ok(token.value)
    }

    /// Sends the request, gzip-compressed, and decodes the baselines the
    /// API returns.
    pub fn upload(
        &self,
        id_token: &str,
        request: &proto::IngestRequest,
    ) -> Result<proto::IngestResponse> {
        let url = format!("{}/v1/ingest", self.api_url);
        let mut gzip = GzEncoder::new(Vec::new(), Compression::default());
        gzip.write_all(&request.encode_to_vec())?;
        let body = gzip.finish()?;
        // Repeating an upload is safe: the API keys what it stores by run,
        // attempt, job, and flag.
        let mut response = self.send(&format!("POST {url}"), || {
            self.agent
                .post(&url)
                .header("Authorization", &format!("Bearer {id_token}"))
                .header("Content-Type", CONTENT_TYPE)
                .header("Content-Encoding", "gzip")
                .header("User-Agent", USER_AGENT)
                .send(&body[..])
        })?;
        let status = response.status().as_u16();
        if status != 200 {
            let message = response.body_mut().read_to_string().unwrap_or_default();
            let hint = if status == 403 {
                " (install the Barnacle GitHub App on the repository owner)"
            } else {
                ""
            };
            bail!(
                "POST {url} returned HTTP {status}{hint}: {}",
                message.trim()
            );
        }
        let bytes = response.body_mut().read_to_vec()?;
        proto::IngestResponse::decode(bytes.as_slice()).context("invalid ingest response")
    }

    /// Sends the request `call` makes, retrying rate limits, server errors,
    /// and broken connections. Returns the last response, whatever its
    /// status, for the caller to check.
    fn send(
        &self,
        name: &str,
        call: impl Fn() -> Result<ureq::http::Response<ureq::Body>, ureq::Error>,
    ) -> Result<ureq::http::Response<ureq::Body>> {
        let mut attempt = 0;
        loop {
            let wait = match call() {
                Ok(response) => match response_failure(&response)
                    .and_then(|failure| self.retry.retry_wait(failure, attempt))
                {
                    Some(wait) => wait,
                    None => return Ok(response),
                },
                Err(err) => match self
                    .retry
                    .retry_wait(retry::transport_failure(&err), attempt)
                {
                    Some(wait) => wait,
                    None => return Err(anyhow::Error::new(err).context(format!("{name} failed"))),
                },
            };
            std::thread::sleep(wait);
            attempt += 1;
        }
    }
}

/// A response worth retrying, or `None` to return it as is.
fn response_failure(response: &ureq::http::Response<ureq::Body>) -> Option<Failure> {
    let status = response.status().as_u16();
    if status == 429 {
        let named = retry::retry_after(response.headers()).map(Duration::from_secs);
        Some(Failure::RateLimited(named))
    } else if retry::is_server_error(status) {
        Some(Failure::Transient)
    } else {
        None
    }
}

/// Marks the summary's failed and retried tests that the API classifies as
/// flaky.
/// The baselines the API returned, for the comment's `when` to compare
/// with. A job that did not succeed has no duration baseline: the median
/// counts successful runs only, and a job that fails early reads as faster.
pub fn baseline(job_status: Option<&str>, response: &proto::IngestResponse) -> Baseline {
    let succeeded = !matches!(job_status, Some("failure" | "cancelled"));
    Baseline {
        window_days: response.duration.as_ref().map_or(0, |d| d.window_days),
        duration_ms: response
            .duration
            .as_ref()
            .map(|d| d.p50_ms)
            .filter(|_| succeeded),
        coverage: response.coverage.as_ref().map(|c| LineCoverage {
            covered: c.lines_covered,
            total: c.lines_total,
        }),
        ..Baseline::default()
    }
}

pub fn mark_known_flaky(summary: &mut JobSummary, response: &proto::IngestResponse) {
    let Some(tests) = summary.tests.as_mut() else {
        return;
    };
    for failure in tests.failures.iter_mut().chain(&mut tests.flaky_tests) {
        failure.known_flaky = response
            .flaky_tests
            .iter()
            .find(|t| t.suite == failure.suite && t.name == failure.name)
            .map(|t| KnownFlaky {
                flaky_failures: t.flaky_failures,
                runs: t.runs,
                last_flaky_on: t.last_flaky_at.as_ref().and_then(utc_date),
            });
    }
}

fn utc_date(at: &prost_types::Timestamp) -> Option<String> {
    let at = jiff::Timestamp::new(at.seconds, at.nanos).ok()?;
    Some(at.strftime("%Y-%m-%d").to_string())
}

/// Log lines for the baselines the API returned.
pub fn describe(response: &proto::IngestResponse) -> Vec<String> {
    let mut lines = Vec::new();
    match &response.duration {
        Some(d) if d.samples > 0 => lines.push(format!(
            "duration baseline: p50 {:.1}s over {} runs in {} days",
            d.p50_ms as f64 / 1000.0,
            d.samples,
            d.window_days
        )),
        _ => lines.push("duration baseline: not enough history yet".to_owned()),
    }
    if let Some(c) = &response.coverage {
        let sha = c.head_sha.get(..7).unwrap_or(&c.head_sha);
        lines.push(format!(
            "coverage baseline: {} of {} lines at {sha}",
            c.lines_covered, c.lines_total
        ));
    }
    for test in &response.flaky_tests {
        lines.push(format!(
            "flaky: {}::{} ({} flaky failures in {} runs)",
            test.suite, test.name, test.flaky_failures, test.runs
        ));
    }
    lines
}

#[cfg(test)]
mod tests {
    use std::io::Read as _;
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::thread;

    use super::*;
    use barnacle_core::model::TestSummary;

    #[test]
    fn request_carries_every_case_and_the_job() {
        let mut summary = JobSummary::new("Test (ubuntu-latest)", "rust");
        summary.head_sha = Some("0123abc".into());
        summary.coverage = Some(CoverageSummary {
            formats: vec![
                CoverageFormat::Lcov,
                CoverageFormat::LlvmCovJson,
                CoverageFormat::Cobertura,
            ],
            files: 3,
            lines_covered: 80,
            lines_total: 100,
            branches_covered: 4,
            branches_total: 10,
        });
        summary.job = Some(JobTiming {
            name: "Test (ubuntu-latest)".into(),
            duration_ms: 90_000,
            started_at_ms: Some(1_000),
            queue_ms: 2_000,
            slowest_steps: vec![StepTiming {
                name: "Run tests".into(),
                duration_ms: 60_000,
                conclusion: Some("success".into()),
            }],
            cache_status: CacheStatus::Partial,
            complete: false,
            cache_restore_ms: 300,
            cache_save_ms: 0,
            url: None,
        });
        let mut flaky = TestCase::new("core", "net::retry", TestStatus::Passed);
        flaky.retries = 2;
        flaky.duration_ms = 40;
        flaky.message = Some("must not be sent".into());
        let cases = [
            flaky,
            TestCase::new("core", "breaks", TestStatus::Failed),
            TestCase::new("core", "ignored", TestStatus::Skipped),
        ];

        let request = request(
            &summary,
            &cases,
            Some(12),
            JobContext {
                os: Some("Linux"),
                runner_name: Some("GitHub Actions 7"),
                environment: Some("github-hosted"),
                status: Some("failure"),
            },
            false,
        );
        assert_eq!(
            request,
            proto::IngestRequest {
                job_name: "Test (ubuntu-latest)".into(),
                flag: "rust".into(),
                pr_number: Some(12),
                tests: vec![
                    proto::TestCase {
                        suite: "core".into(),
                        name: "net::retry".into(),
                        status: proto::TestStatus::Passed.into(),
                        duration_ms: 40,
                        retries: 2,
                        message: None,
                    },
                    proto::TestCase {
                        suite: "core".into(),
                        name: "breaks".into(),
                        status: proto::TestStatus::Failed.into(),
                        duration_ms: 0,
                        retries: 0,
                        message: None,
                    },
                    proto::TestCase {
                        suite: "core".into(),
                        name: "ignored".into(),
                        status: proto::TestStatus::Skipped.into(),
                        duration_ms: 0,
                        retries: 0,
                        message: None,
                    },
                ],
                coverage: Some(proto::Coverage {
                    formats: vec![
                        proto::CoverageFormat::Lcov.into(),
                        proto::CoverageFormat::LlvmCovJson.into(),
                        proto::CoverageFormat::Cobertura.into(),
                    ],
                    lines_covered: 80,
                    lines_total: 100,
                    branches_covered: 4,
                    branches_total: 10,
                }),
                job: Some(proto::JobTiming {
                    duration_ms: 90_000,
                    started_at_ms: Some(1_000),
                    queue_ms: 2_000,
                    runner_os: "Linux".into(),
                    complete: false,
                    conclusion: Some("failure".into()),
                    cache_status: proto::CacheStatus::Partial.into(),
                    cache_restore_ms: 300,
                    cache_save_ms: 0,
                    slowest_steps: vec![proto::StepTiming {
                        name: "Run tests".into(),
                        duration_ms: 60_000,
                        conclusion: Some("success".into()),
                    }],
                    job_id: None,
                    runner_environment: proto::RunnerEnvironment::GithubHosted.into(),
                }),
                defer_comment: false,
                head_sha: Some("0123abc".into()),
                runner_name: Some("GitHub Actions 7".into()),
            }
        );
    }

    #[test]
    fn the_runner_environment_is_github_hosted_or_self_hosted() {
        assert_eq!(
            runner_environment(Some("self-hosted")),
            proto::RunnerEnvironment::SelfHosted
        );
        for value in [None, Some(""), Some("other")] {
            assert_eq!(
                runner_environment(value),
                proto::RunnerEnvironment::Unspecified
            );
        }
    }

    #[test]
    fn only_a_deferring_request_carries_failure_messages() {
        let mut summary = JobSummary::new("test", "rust");
        summary.job = Some(JobTiming {
            url: Some("https://github.com/o/r/actions/runs/42/job/7".into()),
            ..JobTiming::default()
        });
        let mut failed = TestCase::new("core", "breaks", TestStatus::Failed);
        failed.message = Some("\n  assertion failed\nat src/lib.rs:3".into());
        let mut passed = TestCase::new("core", "retried", TestStatus::Passed);
        passed.message = Some("flaked once".into());
        let cases = [failed, passed];

        let deferred = request(&summary, &cases, Some(3), JobContext::default(), true);
        assert!(deferred.defer_comment);
        assert_eq!(
            deferred
                .tests
                .iter()
                .map(|t| t.message.as_deref())
                .collect::<Vec<_>>(),
            [Some("assertion failed"), None]
        );
        assert_eq!(deferred.job.unwrap().job_id, Some(7));

        let kept = request(&summary, &cases, Some(3), JobContext::default(), false);
        assert!(!kept.defer_comment);
        assert!(kept.tests.iter().all(|t| t.message.is_none()));
        assert_eq!(kept.job.unwrap().job_id, Some(7));
    }

    #[test]
    fn the_job_id_comes_from_the_job_page_url() {
        assert_eq!(
            job_id("https://github.com/o/r/actions/runs/42/job/7"),
            Some(7)
        );
        assert_eq!(job_id("https://github.com/o/r/actions/runs/42"), None);
        assert_eq!(job_id("https://github.com/o/r/actions/runs/42/job/x"), None);
    }

    #[test]
    fn only_a_failed_or_cancelled_job_has_a_conclusion() {
        let conclusion = |status| {
            let context = JobContext {
                status,
                ..JobContext::default()
            };
            job_timing(&JobTiming::default(), context).conclusion
        };
        assert_eq!(conclusion(Some("failure")), Some("failure".into()));
        assert_eq!(conclusion(Some("cancelled")), Some("cancelled".into()));
        assert_eq!(conclusion(Some("success")), None);
        assert_eq!(conclusion(Some("")), None);
        assert_eq!(conclusion(None), None);
    }

    #[test]
    fn cache_statuses_map_to_the_contract() {
        let status = |cache_status| {
            let job = JobTiming {
                cache_status,
                ..JobTiming::default()
            };
            job_timing(&job, JobContext::default()).cache_status
        };
        assert_eq!(status(CacheStatus::Hit), proto::CacheStatus::Hit as i32);
        assert_eq!(status(CacheStatus::Miss), proto::CacheStatus::Miss as i32);
        assert_eq!(
            status(CacheStatus::Unknown),
            proto::CacheStatus::Unspecified as i32
        );
    }

    #[test]
    fn request_without_tests_coverage_or_timing() {
        let summary = JobSummary::new("lint", "lint");
        let request = request(&summary, &[], None, JobContext::default(), false);
        assert!(request.tests.is_empty());
        assert_eq!(request.coverage, None);
        assert_eq!(request.job, None);
        assert_eq!(request.pr_number, None);
        assert_eq!(request.head_sha, None);
        assert_eq!(request.runner_name, None);
    }

    #[test]
    fn token_source_needs_both_variables() {
        let some = |s: &str| Some(s.to_owned());
        assert_eq!(
            TokenSource::new(some("https://t"), some("secret")),
            Some(TokenSource {
                url: "https://t".into(),
                token: "secret".into()
            })
        );
        assert_eq!(TokenSource::new(some("https://t"), None), None);
        assert_eq!(TokenSource::new(None, some("secret")), None);
    }

    fn token_source(base: &str) -> TokenSource {
        TokenSource {
            url: format!("{base}/token"),
            token: "runner-token".into(),
        }
    }

    fn client(base: &str) -> Client {
        Client::new(base).with_backoff(Duration::ZERO)
    }

    /// One reply for the first attempt and each retry.
    fn every_attempt(status: &'static str, body: &'static [u8]) -> Vec<Reply> {
        (0..=RETRY.max_retries)
            .map(|_| Reply::new(status, body))
            .collect()
    }

    #[test]
    fn token_request_rejects_error_statuses() {
        let (base, received) = serve(every_attempt("500 Internal Server Error", b"boom"));
        let err = client("https://api.example")
            .id_token(&token_source(&base))
            .unwrap_err();
        assert_eq!(err.to_string(), "OIDC token request returned HTTP 500");
        assert_eq!(received.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn token_request_retries_a_server_error() {
        let (base, received) = serve(vec![
            Reply::new("502 Bad Gateway", ""),
            Reply::new("200 OK", r#"{"value":"jwt"}"#),
        ]);
        let token = client("https://api.example")
            .id_token(&token_source(&base))
            .unwrap();
        assert_eq!(token, "jwt");
        assert_eq!(received.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn upload_reports_server_errors_without_the_app_hint() {
        let (base, _) = serve(every_attempt(
            "500 Internal Server Error",
            b"Internal Server Error\n",
        ));
        let err = client(&base)
            .upload("jwt", &proto::IngestRequest::default())
            .unwrap_err();
        assert_eq!(
            err.to_string(),
            format!("POST {base}/v1/ingest returned HTTP 500: Internal Server Error")
        );
    }

    #[test]
    fn upload_retries_server_errors_and_rate_limits() {
        let (base, received) = serve(vec![
            Reply::new("503 Service Unavailable", ""),
            Reply::new("429 Too Many Requests", "").with_headers("Retry-After: 0\r\n"),
            Reply::new("200 OK", proto::IngestResponse::default().encode_to_vec()),
        ]);
        client(&base)
            .upload("jwt", &proto::IngestRequest::default())
            .unwrap();
        assert_eq!(received.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn upload_does_not_retry_a_rejection() {
        let (base, received) = serve(vec![Reply::new("403 Forbidden", "no installation")]);
        let err = client(&base)
            .upload("jwt", &proto::IngestRequest::default())
            .unwrap_err();
        assert!(
            err.to_string().contains("install the Barnacle GitHub App"),
            "{err}"
        );
        assert_eq!(received.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn upload_fails_at_once_on_a_long_rate_limit() {
        let (base, received) = serve(vec![
            Reply::new("429 Too Many Requests", "slow down").with_headers("Retry-After: 60\r\n"),
        ]);
        let err = Client::new(&base)
            .upload("jwt", &proto::IngestRequest::default())
            .unwrap_err();
        assert!(err.to_string().contains("HTTP 429"), "{err}");
        assert_eq!(received.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn upload_reports_connection_failures() {
        // Bind and drop a listener to get a loopback port nothing listens on.
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let base = format!("http://127.0.0.1:{port}");
        let err = client(&base)
            .upload("jwt", &proto::IngestRequest::default())
            .unwrap_err();
        assert_eq!(err.to_string(), format!("POST {base}/v1/ingest failed"));
    }

    #[test]
    fn known_flaky_verdicts_mark_failed_tests() {
        let mut summary = JobSummary::new("test", "rust");
        let mut retried = TestCase::new("core", "retried", TestStatus::Passed);
        retried.retries = 1;
        summary.tests = Some(TestSummary::from_cases(&[
            TestCase::new("core", "flaky", TestStatus::Failed),
            TestCase::new("core", "remembered", TestStatus::Failed),
            TestCase::new("core", "broken", TestStatus::Failed),
            retried,
        ]));
        let response = proto::IngestResponse {
            flaky_tests: vec![
                proto::FlakyTest {
                    suite: "core".into(),
                    name: "flaky".into(),
                    flaky_failures: 3,
                    runs: 9,
                    last_flaky_at: Some(prost_types::Timestamp {
                        seconds: 1_798_502_400,
                        nanos: 0,
                    }),
                },
                proto::FlakyTest {
                    suite: "core".into(),
                    name: "remembered".into(),
                    last_flaky_at: Some(prost_types::Timestamp {
                        seconds: 1_796_428_800,
                        nanos: 0,
                    }),
                    ..proto::FlakyTest::default()
                },
                proto::FlakyTest {
                    suite: "core".into(),
                    name: "retried".into(),
                    flaky_failures: 4,
                    runs: 13,
                    last_flaky_at: None,
                },
            ],
            ..proto::IngestResponse::default()
        };
        mark_known_flaky(&mut summary, &response);

        let tests = summary.tests.unwrap();
        assert_eq!(
            tests.flaky_tests[0].known_flaky,
            Some(KnownFlaky {
                flaky_failures: 4,
                runs: 13,
                last_flaky_on: None,
            })
        );
        let marks: Vec<_> = tests
            .failures
            .into_iter()
            .map(|f| (f.name, f.known_flaky))
            .collect();
        assert_eq!(
            marks,
            [
                (
                    "flaky".to_owned(),
                    Some(KnownFlaky {
                        flaky_failures: 3,
                        runs: 9,
                        last_flaky_on: Some("2026-12-29".into()),
                    })
                ),
                (
                    "remembered".to_owned(),
                    Some(KnownFlaky {
                        last_flaky_on: Some("2026-12-05".into()),
                        ..KnownFlaky::default()
                    })
                ),
                ("broken".to_owned(), None),
            ]
        );

        let mut no_tests = JobSummary::new("lint", "rust");
        mark_known_flaky(&mut no_tests, &response);
        assert_eq!(no_tests.tests, None);
    }

    #[test]
    fn keeps_no_duration_baseline_for_a_job_that_failed() {
        let response = proto::IngestResponse {
            duration: Some(proto::DurationBaseline {
                p50_ms: 60_000,
                window_days: 14,
                samples: 9,
            }),
            coverage: Some(proto::CoverageBaseline {
                lines_covered: 80,
                lines_total: 100,
                head_sha: "0123456".into(),
            }),
            ..proto::IngestResponse::default()
        };
        let coverage = Some(LineCoverage {
            covered: 80,
            total: 100,
        });
        let passed = baseline(Some("success"), &response);
        assert_eq!(passed.duration_ms, Some(60_000));
        assert_eq!(passed.window_days, 14);
        assert_eq!(passed.coverage, coverage);
        let failed = baseline(Some("failure"), &response);
        assert_eq!(failed.duration_ms, None);
        assert_eq!(failed.coverage, coverage);
        assert_eq!(
            baseline(None, &proto::IngestResponse::default()),
            Baseline::default()
        );
    }

    #[test]
    fn describes_the_baselines() {
        let response = proto::IngestResponse {
            duration: Some(proto::DurationBaseline {
                p50_ms: 61_500,
                window_days: 14,
                samples: 9,
            }),
            coverage: Some(proto::CoverageBaseline {
                lines_covered: 80,
                lines_total: 100,
                head_sha: "0123456789abcdef".into(),
            }),
            flaky_tests: vec![proto::FlakyTest {
                suite: "core".into(),
                name: "net::retry".into(),
                flaky_failures: 3,
                runs: 9,
                last_flaky_at: None,
            }],
            comment_writer: proto::CommentWriter::Unspecified.into(),
        };
        assert_eq!(
            describe(&response),
            [
                "duration baseline: p50 61.5s over 9 runs in 14 days",
                "coverage baseline: 80 of 100 lines at 0123456",
                "flaky: core::net::retry (3 flaky failures in 9 runs)",
            ]
        );
        assert_eq!(
            describe(&proto::IngestResponse::default()),
            ["duration baseline: not enough history yet"]
        );
    }

    struct Reply {
        status: &'static str,
        headers: &'static str,
        body: Vec<u8>,
    }

    impl Reply {
        fn new(status: &'static str, body: impl Into<Vec<u8>>) -> Self {
            Self {
                status,
                headers: "",
                body: body.into(),
            }
        }

        /// `headers` is raw header lines, each ending in CRLF.
        fn with_headers(mut self, headers: &'static str) -> Self {
            self.headers = headers;
            self
        }
    }

    /// Answers one request per reply, in order, on a loopback port; returns
    /// the base URL and the number of requests received so far. A request
    /// counts before its reply is written, so a client that has read a
    /// reply always sees it counted.
    fn serve(replies: Vec<Reply>) -> (String, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let received = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&received);
        thread::spawn(move || {
            for reply in replies {
                let (mut stream, _) = listener.accept().unwrap();
                // Read the whole request: closing with unread bytes resets
                // the connection before the client reads the response.
                let mut request = Vec::new();
                let mut chunk = [0u8; 8192];
                while !request_complete(&request) {
                    let n = stream.read(&mut chunk).unwrap();
                    assert!(n > 0, "connection closed mid-request");
                    request.extend_from_slice(&chunk[..n]);
                }
                count.fetch_add(1, Ordering::SeqCst);
                let head = format!(
                    "HTTP/1.1 {}\r\n{}Content-Length: {}\r\nConnection: close\r\n\r\n",
                    reply.status,
                    reply.headers,
                    reply.body.len()
                );
                stream.write_all(head.as_bytes()).unwrap();
                stream.write_all(&reply.body).unwrap();
            }
        });
        (base, received)
    }

    fn request_complete(request: &[u8]) -> bool {
        let Some(end) = request.windows(4).position(|w| w == b"\r\n\r\n") else {
            return false;
        };
        let head = String::from_utf8_lossy(&request[..end]).to_ascii_lowercase();
        let length = head
            .lines()
            .find_map(|line| line.strip_prefix("content-length:"))
            .map_or(0, |v| v.trim().parse::<usize>().unwrap());
        request.len() >= end + 4 + length
    }
}
