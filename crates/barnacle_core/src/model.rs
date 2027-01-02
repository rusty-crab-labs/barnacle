//! Data model shared by the parsers, the report renderer, and the JSON
//! summary that each CI job emits.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Bumped when [`JobSummary`] changes incompatibly. Summaries embedded in
/// older PR comments with a different version are dropped on merge.
pub const SCHEMA_VERSION: u32 = 1;
/// Cap on failed and flaky tests listed per job, to keep PR comments well
/// under GitHub's 65536 character limit.
pub const MAX_LISTED_TESTS: usize = 20;
pub const SLOWEST_TESTS: usize = 5;
pub const SLOWEST_STEPS: usize = 3;
/// Cap on the shared failure messages counted per job (ADR-0008).
pub const MAX_FAILURE_MESSAGES: usize = 5;
/// Failed tests of one job that must share a message for the report to
/// group them (ADR-0008).
pub const MIN_GROUPED_FAILURES: u64 = 5;
/// Listed failures of a grouped message: the tests its group names.
pub const GROUPED_TESTS_LISTED: usize = 3;
const MESSAGE_MAX_CHARS: usize = 300;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TestStatus {
    Passed,
    Failed,
    Skipped,
}

/// One test result as reported by a test runner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestCase {
    pub suite: String,
    pub name: String,
    pub status: TestStatus,
    pub duration_ms: u64,
    /// Attempts before the one that decided `status`, 0 when the first
    /// attempt did.
    pub retries: u32,
    pub message: Option<String>,
}

impl TestCase {
    pub fn new(suite: impl Into<String>, name: impl Into<String>, status: TestStatus) -> Self {
        Self {
            suite: suite.into(),
            name: name.into(),
            status,
            duration_ms: 0,
            retries: 0,
            message: None,
        }
    }

    /// Passed only after one or more retries within the same run.
    pub fn is_flaky(&self) -> bool {
        self.retries > 0 && self.status == TestStatus::Passed
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestRef {
    pub suite: String,
    pub name: String,
    pub duration_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// Set on a failed test that the Barnacle API classifies as flaky from
    /// its history.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub known_flaky: Option<KnownFlaky>,
}

/// The Barnacle API's flaky verdict for a test.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnownFlaky {
    /// Flaky failures and runs in the API's detection window; both 0 when
    /// the API knows the test only from its longer memory.
    pub flaky_failures: u32,
    pub runs: u32,
    /// UTC date of the last flaky classification, as `YYYY-MM-DD`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_flaky_on: Option<String>,
}

impl TestRef {
    pub fn display_name(&self) -> String {
        // GoogleTest/ctest JUnit puts the full `Suite.Test` id in both
        // `classname` and `name`; prefixing it again would double it.
        let qualified = self
            .name
            .strip_prefix(self.suite.as_str())
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(['.', ':']));
        if self.suite.is_empty() || qualified {
            self.name.clone()
        } else {
            format!("{}::{}", self.suite, self.name)
        }
    }
}

impl From<&TestCase> for TestRef {
    fn from(case: &TestCase) -> Self {
        Self {
            suite: case.suite.clone(),
            name: case.name.clone(),
            duration_ms: case.duration_ms,
            message: case.message.clone(),
            known_flaky: None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestSummary {
    pub total: u64,
    pub passed: u64,
    pub failed: u64,
    pub skipped: u64,
    pub flaky: u64,
    /// Sum of per-test durations, not wall-clock time.
    pub duration_ms: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failures: Vec<TestRef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub flaky_tests: Vec<TestRef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub slowest: Vec<TestRef>,
    /// Messages shared by two or more failed tests, counted over every
    /// failure rather than only the listed ones, most common first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failure_messages: Vec<MessageCount>,
}

/// Failed tests of one job that share a message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageCount {
    pub message: String,
    pub count: u64,
}

impl TestSummary {
    pub fn from_cases(cases: &[TestCase]) -> Self {
        let mut summary = Self::default();
        for case in cases {
            summary.total += 1;
            summary.duration_ms += case.duration_ms;
            match case.status {
                TestStatus::Passed => summary.passed += 1,
                TestStatus::Failed => summary.failed += 1,
                TestStatus::Skipped => summary.skipped += 1,
            }
            if case.is_flaky() {
                summary.flaky += 1;
            }
        }
        let failure_messages = failure_messages(cases);
        summary.failures = listed_failures(cases, &failure_messages);
        summary.failure_messages = failure_messages;
        summary.flaky_tests = cases
            .iter()
            .filter(|c| c.is_flaky())
            .take(MAX_LISTED_TESTS)
            .map(TestRef::from)
            .collect();

        let mut timed: Vec<&TestCase> = cases
            .iter()
            .filter(|c| c.status != TestStatus::Skipped && c.duration_ms > 0)
            .collect();
        timed.sort_by(|a, b| {
            b.duration_ms
                .cmp(&a.duration_ms)
                .then_with(|| a.name.cmp(&b.name))
        });
        summary.slowest = timed
            .into_iter()
            .take(SLOWEST_TESTS)
            .map(|c| TestRef {
                message: None,
                ..TestRef::from(c)
            })
            .collect();
        summary
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CoverageFormat {
    Lcov,
    LlvmCovJson,
    Cobertura,
}

impl CoverageFormat {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Lcov => "lcov",
            Self::LlvmCovJson => "llvm-cov-json",
            Self::Cobertura => "cobertura",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileCoverage {
    pub path: String,
    pub lines: LineCoverage,
    pub branches_covered: u64,
    pub branches_total: u64,
}

/// Line coverage for one file. `Detailed` keeps per-line hit counts, so reports
/// covering overlapping lines of the same file union correctly. `Counts` holds
/// aggregate totals from formats that report no line numbers (cargo llvm-cov
/// JSON, LCOV `LF`/`LH` summaries, and `<totals>` fallbacks); without line
/// numbers those can only be merged by taking the larger side.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LineCoverage {
    Detailed(BTreeMap<u64, u64>),
    Counts { covered: u64, total: u64 },
}

impl Default for LineCoverage {
    fn default() -> Self {
        Self::Counts {
            covered: 0,
            total: 0,
        }
    }
}

impl LineCoverage {
    pub fn covered(&self) -> u64 {
        match self {
            Self::Detailed(lines) => lines.values().filter(|&&hits| hits > 0).count() as u64,
            Self::Counts { covered, .. } => *covered,
        }
    }

    pub fn total(&self) -> u64 {
        match self {
            Self::Detailed(lines) => lines.len() as u64,
            Self::Counts { total, .. } => *total,
        }
    }
}

/// Parsed coverage report, normalized to per-file totals.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoverageReport {
    pub format: CoverageFormat,
    pub files: Vec<FileCoverage>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoverageSummary {
    pub formats: Vec<CoverageFormat>,
    pub files: u64,
    pub lines_covered: u64,
    pub lines_total: u64,
    pub branches_covered: u64,
    pub branches_total: u64,
}

impl CoverageSummary {
    pub fn line_pct(&self) -> Option<f64> {
        ratio(self.lines_covered, self.lines_total)
    }

    pub fn branch_pct(&self) -> Option<f64> {
        ratio(self.branches_covered, self.branches_total)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CacheStatus {
    Hit,
    /// A fallback-key restore: stale but warm (`actions/cache` reports it via
    /// `cache-matched-key` differing from `cache-primary-key`).
    Partial,
    Miss,
    #[default]
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepTiming {
    pub name: String,
    pub duration_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conclusion: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobTiming {
    /// Job display name as shown in the GitHub UI (includes matrix values).
    pub name: String,
    /// Wall-clock time from job start until the report was generated.
    pub duration_ms: u64,
    /// Job start as Unix epoch milliseconds. With `duration_ms` it places
    /// the job on a timeline, so a rollup can compute elapsed wall-clock
    /// time across jobs that ran in parallel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at_ms: Option<u64>,
    pub queue_ms: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub slowest_steps: Vec<StepTiming>,
    #[serde(default)]
    pub cache_status: CacheStatus,
    /// Whether the job had finished when the timing was captured. False
    /// means `duration_ms` (and any save-step time) is a lower bound: a job
    /// analyzing itself cannot observe its own completion.
    #[serde(default)]
    pub complete: bool,
    /// Time spent restoring caches (cache-named steps other than save and
    /// post steps).
    #[serde(default)]
    pub cache_restore_ms: u64,
    /// Time spent saving caches (save/populate and post cache steps). Zero
    /// when the job was still running at analysis time: a job cannot observe
    /// its own save, which runs after every analysis step.
    #[serde(default)]
    pub cache_save_ms: u64,
    /// Direct link to this job's page in the GitHub UI (`html_url` from the
    /// jobs API). Absent when the jobs lookup did not run; callers fall back to
    /// the run-level URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// Everything one CI job reports. This is the unit that is serialized to
/// disk by `barnacle analyze`, embedded in the sticky PR comment, and later
/// sent to the ingest API.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JobSummary {
    pub schema: u32,
    /// Stable identity within a commit, used to replace a job's previous
    /// section on re-runs.
    pub key: String,
    pub flag: String,
    pub job_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_attempt: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_sha: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tests: Option<TestSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coverage: Option<CoverageSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<JobTiming>,
}

impl JobSummary {
    pub fn new(job_name: impl Into<String>, flag: impl Into<String>) -> Self {
        let job_name = job_name.into();
        let flag = flag.into();
        Self {
            schema: SCHEMA_VERSION,
            key: Self::key_for(&job_name, &flag),
            flag,
            job_name,
            workflow: None,
            run_id: None,
            run_attempt: None,
            head_sha: None,
            tests: None,
            coverage: None,
            job: None,
        }
    }

    pub fn key_for(job_name: &str, flag: &str) -> String {
        if job_name == flag {
            job_name.to_owned()
        } else {
            format!("{job_name} [{flag}]")
        }
    }

    /// Drops per-test and per-step lists, keeping only counts, the shared
    /// failure messages included.
    pub fn compact(&self) -> Self {
        let mut job = self.clone();
        if let Some(tests) = job.tests.as_mut() {
            tests.failures.clear();
            tests.flaky_tests.clear();
            tests.slowest.clear();
        }
        if let Some(timing) = job.job.as_mut() {
            timing.slowest_steps.clear();
        }
        job
    }
}

/// The failed tests to list: the first [`GROUPED_TESTS_LISTED`] of each
/// message the report groups, the tests its group displays, then other
/// failures in order up to [`MAX_LISTED_TESTS`].
fn listed_failures(cases: &[TestCase], shared: &[MessageCount]) -> Vec<TestRef> {
    let mut left: BTreeMap<&str, usize> = shared
        .iter()
        .filter(|m| m.count >= MIN_GROUPED_FAILURES)
        .map(|m| (m.message.as_str(), GROUPED_TESTS_LISTED))
        .collect();
    let failed: Vec<&TestCase> = cases
        .iter()
        .filter(|c| c.status == TestStatus::Failed)
        .collect();
    let grouped: Vec<bool> = failed
        .iter()
        .map(
            |c| match c.message.as_deref().and_then(|m| left.get_mut(m)) {
                Some(n) if *n > 0 => {
                    *n -= 1;
                    true
                }
                _ => false,
            },
        )
        .collect();
    let mut other_left = MAX_LISTED_TESTS.saturating_sub(grouped.iter().filter(|&&g| g).count());
    failed
        .into_iter()
        .zip(grouped)
        .filter(|(c, is_grouped)| {
            if *is_grouped {
                return true;
            }
            let shared = c.message.as_deref().is_some_and(|m| left.contains_key(m));
            if shared || other_left == 0 {
                return false;
            }
            other_left -= 1;
            true
        })
        .map(|(c, _)| TestRef::from(c))
        .collect()
}

fn failure_messages(cases: &[TestCase]) -> Vec<MessageCount> {
    let mut counts: BTreeMap<&str, u64> = BTreeMap::new();
    for case in cases.iter().filter(|c| c.status == TestStatus::Failed) {
        if let Some(message) = &case.message {
            *counts.entry(message).or_default() += 1;
        }
    }
    let mut shared: Vec<MessageCount> = counts
        .into_iter()
        .filter(|&(_, count)| count > 1)
        .map(|(message, count)| MessageCount {
            message: message.to_owned(),
            count,
        })
        .collect();
    // Stable, so equal counts keep the map's message order.
    shared.sort_by_key(|m| std::cmp::Reverse(m.count));
    shared.truncate(MAX_FAILURE_MESSAGES);
    shared
}

pub fn ratio(covered: u64, total: u64) -> Option<f64> {
    (total > 0).then_some(covered as f64 * 100.0 / total as f64)
}

pub fn seconds_to_ms(seconds: f64) -> u64 {
    if seconds.is_finite() && seconds > 0.0 {
        (seconds * 1000.0).round() as u64
    } else {
        0
    }
}

/// First non-empty line of `text`, truncated for display.
pub fn short_message(text: &str) -> Option<String> {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty())?;
    Some(truncate_chars(line, MESSAGE_MAX_CHARS))
}

/// Extracts `message (location)` from a Rust panic report.
pub(crate) fn panic_message(lines: &[String]) -> Option<String> {
    let lines: Vec<&str> = lines
        .iter()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .collect();
    for (idx, line) in lines.iter().enumerate() {
        let Some(pos) = line.find("panicked at ") else {
            continue;
        };
        let location = line[pos + "panicked at ".len()..].trim_end_matches(':');
        // Rust 1.73+ prints the panic message on the line after the location.
        return match lines.get(idx + 1) {
            Some(next) if !next.starts_with("note:") && !next.starts_with("stack backtrace") => {
                short_message(&format!("{next} ({location})"))
            }
            _ => short_message(location),
        };
    }
    lines.first().and_then(|l| short_message(l))
}

pub fn truncate_chars(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((idx, _)) => format!("{}...", &text[..idx]),
        None => text.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn case(name: &str, status: TestStatus, ms: u64) -> TestCase {
        TestCase {
            duration_ms: ms,
            ..TestCase::new("suite", name, status)
        }
    }

    #[test]
    fn summary_counts_and_orders_slowest() {
        let mut flaky = case("flaky", TestStatus::Passed, 5);
        flaky.retries = 1;
        let cases = vec![
            case("a", TestStatus::Passed, 10),
            case("b", TestStatus::Failed, 30),
            case("c", TestStatus::Skipped, 99),
            flaky,
        ];
        let s = TestSummary::from_cases(&cases);
        assert_eq!(
            (s.total, s.passed, s.failed, s.skipped, s.flaky),
            (4, 2, 1, 1, 1)
        );
        assert_eq!(s.duration_ms, 144);
        assert_eq!(s.failures.len(), 1);
        assert_eq!(s.flaky_tests[0].name, "flaky");
        let slowest: Vec<_> = s.slowest.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(slowest, ["b", "a", "flaky"]);
    }

    #[test]
    fn counts_shared_messages_of_every_failure() {
        let failed = |name: &str, message: Option<&str>| TestCase {
            message: message.map(Into::into),
            ..case(name, TestStatus::Failed, 0)
        };
        let mut cases: Vec<TestCase> = (0..30)
            .map(|i| failed(&format!("t{i}"), Some("download failed")))
            .collect();
        for (i, message) in ["b", "b", "a", "a", "c", "c", "d", "d", "e", "e"]
            .into_iter()
            .enumerate()
        {
            cases.push(failed(&format!("m{i}"), Some(message)));
        }
        cases.push(failed("once", Some("unique")));
        cases.push(failed("silent", None));
        cases.push(TestCase {
            message: Some("download failed".to_owned()),
            ..case("passed", TestStatus::Passed, 0)
        });

        let s = TestSummary::from_cases(&cases);
        let listed: Vec<&str> = s.failures.iter().map(|t| t.name.as_str()).collect();
        let mut expected = vec!["t0", "t1", "t2"];
        expected.extend(["m0", "m1", "m2", "m3", "m4", "m5", "m6", "m7", "m8", "m9"]);
        expected.extend(["once", "silent"]);
        assert_eq!(listed, expected);
        let counts: Vec<(&str, u64)> = s
            .failure_messages
            .iter()
            .map(|m| (m.message.as_str(), m.count))
            .collect();
        assert_eq!(
            counts,
            [
                ("download failed", 30),
                ("a", 2),
                ("b", 2),
                ("c", 2),
                ("d", 2)
            ]
        );

        let job = JobSummary {
            tests: Some(s),
            ..JobSummary::new("job", "flag")
        };
        let compact = job.compact();
        assert_eq!(
            compact.tests.as_ref().map(|t| t.failure_messages.len()),
            Some(MAX_FAILURE_MESSAGES)
        );
        let old: TestSummary = serde_json::from_str(
            r#"{"total":1,"passed":0,"failed":1,"skipped":0,"flaky":0,"duration_ms":0}"#,
        )
        .unwrap();
        assert!(old.failure_messages.is_empty());
    }

    #[test]
    fn lists_grouped_failures_ahead_of_later_ones() {
        let failed = |name: String, message: &str| TestCase {
            message: Some(message.to_owned()),
            ..case(&name, TestStatus::Failed, 0)
        };
        let mut cases: Vec<TestCase> = (0..25)
            .map(|i| failed(format!("u{i:02}"), &format!("mismatch {i}")))
            .collect();
        cases.extend((0..8).map(|i| failed(format!("oom{i}"), "out of memory")));

        let s = TestSummary::from_cases(&cases);
        let listed: Vec<&str> = s.failures.iter().map(|t| t.name.as_str()).collect();
        let mut expected: Vec<String> = (0..17).map(|i| format!("u{i:02}")).collect();
        expected.extend(["oom0", "oom1", "oom2"].map(String::from));
        assert_eq!(listed, expected);
    }

    #[test]
    fn reads_the_panic_after_other_output() {
        let lines = |text: &str| -> Vec<String> { text.lines().map(str::to_owned).collect() };
        assert_eq!(
            panic_message(&lines(
                "loading\nthread 'a' panicked at src/a.rs:1:2:\nboom"
            ))
            .as_deref(),
            Some("boom (src/a.rs:1:2)")
        );
        assert_eq!(
            panic_message(&lines(
                "thread 'a' panicked at src/a.rs:1:2:\nnote: run with"
            ))
            .as_deref(),
            Some("src/a.rs:1:2")
        );
        assert_eq!(
            panic_message(&lines("\nno panic here")).as_deref(),
            Some("no panic here")
        );
    }

    #[test]
    fn truncates_on_char_boundary() {
        assert_eq!(truncate_chars("abcdef", 3), "abc...");
        assert_eq!(truncate_chars("ab", 3), "ab");
        assert_eq!(
            truncate_chars("\u{e9}\u{e9}\u{e9}\u{e9}", 2),
            "\u{e9}\u{e9}..."
        );
    }

    #[test]
    fn short_message_skips_blank_lines() {
        assert_eq!(short_message("\n  boom  \nmore").as_deref(), Some("boom"));
        assert_eq!(short_message("  \n"), None);
    }

    #[test]
    fn key_includes_flag_only_when_different() {
        assert_eq!(JobSummary::key_for("rust", "rust"), "rust");
        assert_eq!(
            JobSummary::key_for("Test (ubuntu)", "rust"),
            "Test (ubuntu) [rust]"
        );
    }

    #[test]
    fn helpers_cover_edge_cases_and_compaction() {
        assert_eq!(CoverageFormat::Lcov.as_str(), "lcov");
        assert_eq!(CoverageFormat::LlvmCovJson.as_str(), "llvm-cov-json");
        assert_eq!(CoverageFormat::Cobertura.as_str(), "cobertura");

        let cov = CoverageSummary {
            formats: vec![CoverageFormat::Lcov],
            files: 1,
            lines_covered: 3,
            lines_total: 4,
            branches_covered: 0,
            branches_total: 0,
        };
        assert_eq!(cov.line_pct(), Some(75.0));
        assert_eq!(cov.branch_pct(), None);

        let bare = TestRef {
            suite: String::new(),
            name: "only_name".to_owned(),
            duration_ms: 0,
            message: None,
            known_flaky: None,
        };
        assert_eq!(bare.display_name(), "only_name");
        assert_eq!(
            TestRef {
                suite: "pkg".to_owned(),
                ..bare
            }
            .display_name(),
            "pkg::only_name"
        );
        let named = |suite: &str, name: &str| {
            TestRef {
                suite: suite.to_owned(),
                name: name.to_owned(),
                ..TestRef::default()
            }
            .display_name()
        };
        assert_eq!(named("Compute.Adds", "Compute.Adds"), "Compute.Adds");
        assert_eq!(named("Compute", "Compute.Adds"), "Compute.Adds");
        assert_eq!(named("mod", "mod::case"), "mod::case");
        // A shared prefix that is not a separator boundary is not qualified.
        assert_eq!(named("Compute", "ComputeAdds"), "Compute::ComputeAdds");

        assert_eq!(seconds_to_ms(-1.0), 0);
        assert_eq!(seconds_to_ms(f64::NAN), 0);
        assert_eq!(seconds_to_ms(0.125), 125);

        let mut job = JobSummary::new("rust", "rust");
        job.tests = Some(TestSummary::from_cases(&[case(
            "t",
            TestStatus::Failed,
            10,
        )]));
        job.job = Some(JobTiming {
            name: "rust".to_owned(),
            duration_ms: 100,
            started_at_ms: None,
            queue_ms: 0,
            slowest_steps: vec![StepTiming {
                name: "step".to_owned(),
                duration_ms: 50,
                conclusion: None,
            }],
            cache_status: CacheStatus::Hit,
            complete: true,
            cache_restore_ms: 0,
            cache_save_ms: 0,
            url: None,
        });
        let compacted = job.compact();
        assert!(compacted.tests.as_ref().unwrap().failures.is_empty());
        assert!(compacted.tests.as_ref().unwrap().slowest.is_empty());
        assert!(compacted.job.as_ref().unwrap().slowest_steps.is_empty());
        assert_eq!(compacted.tests.unwrap().failed, 1);
    }
}
