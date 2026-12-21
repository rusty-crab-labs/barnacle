//! Builds a typed summary view across one or more [`JobSummary`] inputs,
//! renders it via [`crate::markdown`], and encodes deflate-compressed state for
//! sticky pull request comments.

use std::collections::BTreeMap;
use std::io::{Read as _, Write as _};

use barnacle_core::model::{
    CacheStatus, JobSummary, KnownFlaky, SCHEMA_VERSION, SLOWEST_TESTS, TestRef, ratio,
};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD_NO_PAD;
use flate2::Compression;
use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use serde::{Deserialize, Serialize};

use crate::markdown::{Block, Document, bold, code, italic, link};

pub const SUMMARY_MARKER: &str = "barnacle:summary";
pub const COMMENT_MARKER: &str = "<!-- barnacle:summary -->";
const STATE_TAG: &str = "barnacle:state:z1:";
const STATE_COMMENT_PREFIX: &str = "<!-- barnacle:state:z1:";
const STATE_COMMENT_SUFFIX: &str = " -->";
/// Above 32 KB of raw JSON we drop per-test/step lists from stored state so
/// compressed sticky comments stay far below GitHub's 65,536-byte ceiling.
const COMPACT_RAW_JSON_BYTES: usize = 32_768;
const MAX_DECOMPRESSED_STATE_BYTES: u64 = 256 * 1024;

#[derive(Debug, Default, Serialize, Deserialize)]
struct EmbeddedState {
    schema: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    head_sha: Option<String>,
    jobs: Vec<JobSummary>,
}

/// Pure view model computed from `[JobSummary]` before touching any Markdown
/// formatting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SummaryView {
    pub commit: Option<CommitMeta>,
    pub rows: Vec<JobRow>,
    pub totals: Option<TotalsRow>,
    pub total_failed: u64,
    pub failures: Vec<ListedTest>,
    pub omitted_failures: u64,
    pub total_flaky: u64,
    pub flaky: Vec<ListedTest>,
    pub slowest_tests: Vec<ListedTest>,
    pub slowest_steps: Vec<JobSteps>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitMeta {
    pub short_sha: String,
    pub url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobRow {
    pub job_name: String,
    pub flag: String,
    pub tests: String,
    pub coverage: String,
    pub duration: String,
    pub cache: String,
    /// Link target for the job name: the exact job page when known, else the
    /// run page, else `None` (no repo URL available).
    pub url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TotalsRow {
    pub job_count: usize,
    pub tests: Option<String>,
    pub coverage: Option<String>,
    /// Sum of job durations: machine time, not elapsed time.
    pub compute: Option<String>,
    /// Earliest job start to latest job end. Absent when any timed job has
    /// no recorded start (older summaries).
    pub wall: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedTest {
    pub flag: String,
    pub name: String,
    /// Jobs that reported the test, in summary order; empty when the summary
    /// has a single job, where naming it adds nothing.
    pub jobs: Vec<String>,
    pub duration: Option<String>,
    pub message: Option<String>,
    /// The API's flaky verdict, such as `known flaky: 4 flaky failures in
    /// 20 runs`.
    pub known_flaky: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobSteps {
    pub job_name: String,
    pub steps: Vec<(String, String)>,
}

impl SummaryView {
    pub fn build(jobs: &[JobSummary], repo_url: Option<&str>) -> Self {
        let base_url = repo_url
            .map(|u| u.trim().trim_end_matches('/'))
            .filter(|u| !u.is_empty());

        let commit = jobs
            .iter()
            .find_map(|j| j.head_sha.as_deref())
            .map(|sha| CommitMeta {
                short_sha: sha.chars().take(7).collect(),
                url: base_url.map(|u| format!("{u}/commit/{sha}")),
            });

        let mut rows = Vec::with_capacity(jobs.len());
        let mut sum_passed = 0u64;
        let mut sum_failed = 0u64;
        let mut sum_skipped = 0u64;
        let mut sum_flaky = 0u64;
        let mut any_tests = false;

        let mut cov_hit = 0u64;
        let mut cov_all = 0u64;
        let mut any_cov = false;

        let mut sum_duration_ms = 0u64;
        let mut any_duration = false;
        // (earliest start, latest end) across timed jobs; None once any
        // timed job lacks a start, since the span would then be a guess.
        let mut span: Option<Option<(u64, u64)>> = None;
        // A job kept from an earlier attempt of the same run (a rerun, or a
        // comment update that lost a race) would stretch the span across
        // both attempts, so only the newest attempt of each run counts.
        let mut newest_attempt: BTreeMap<u64, u32> = BTreeMap::new();
        for job in jobs {
            if let (Some(run), Some(attempt)) = (job.run_id, job.run_attempt) {
                let newest = newest_attempt.entry(run).or_insert(attempt);
                *newest = (*newest).max(attempt);
            }
        }
        let is_stale = |job: &JobSummary| match (job.run_id, job.run_attempt) {
            (Some(run), Some(attempt)) => newest_attempt.get(&run).is_some_and(|&n| attempt < n),
            _ => false,
        };

        let mut failures = Vec::new();
        let mut flaky = Vec::new();
        let mut slowest_raw: Vec<(&JobSummary, &TestRef)> = Vec::new();
        let mut slowest_steps = Vec::new();

        for job in jobs {
            let tests = match &job.tests {
                Some(t) => {
                    any_tests = true;
                    sum_passed += t.passed;
                    sum_failed += t.failed;
                    sum_skipped += t.skipped;
                    sum_flaky += t.flaky;
                    failures.extend(t.failures.iter().map(|item| (job, item)));
                    flaky.extend(t.flaky_tests.iter().map(|item| (job, item)));
                    for item in &t.slowest {
                        slowest_raw.push((job, item));
                    }
                    format_tests_summary(t.passed, t.failed, t.skipped, t.flaky)
                }
                None => "-".to_owned(),
            };

            let coverage = match &job.coverage {
                Some(c) if c.lines_total > 0 => {
                    any_cov = true;
                    cov_hit += c.lines_covered;
                    cov_all += c.lines_total;
                    format_coverage(c.lines_covered, c.lines_total)
                }
                _ => "-".to_owned(),
            };

            let duration = match &job.job {
                Some(j) if j.duration_ms > 0 => {
                    any_duration = true;
                    sum_duration_ms += j.duration_ms;
                    if !is_stale(job) {
                        span = Some(span.unwrap_or(Some((u64::MAX, 0))).and_then(|(lo, hi)| {
                            let start = j.started_at_ms?;
                            let end = start.saturating_add(j.duration_ms);
                            Some((lo.min(start), hi.max(end)))
                        }));
                    }
                    format_duration(j.duration_ms)
                }
                _ => match &job.tests {
                    Some(t) if t.duration_ms > 0 => {
                        format!("{} (tests)", format_duration(t.duration_ms))
                    }
                    _ => "-".to_owned(),
                },
            };

            let cache = match &job.job {
                Some(j) => format_cache(j.cache_status, j.cache_restore_ms, j.cache_save_ms),
                None => "-".to_owned(),
            };

            if let Some(timing) = &job.job
                && !timing.slowest_steps.is_empty()
            {
                slowest_steps.push(JobSteps {
                    job_name: job.job_name.clone(),
                    steps: timing
                        .slowest_steps
                        .iter()
                        .map(|s| (s.name.clone(), format_duration(s.duration_ms)))
                        .collect(),
                });
            }

            let url = job
                .job
                .as_ref()
                .and_then(|j| j.url.clone())
                .filter(|u| !u.is_empty())
                .or_else(|| match (base_url, job.run_id) {
                    (Some(base), Some(run_id)) => Some(format!("{base}/actions/runs/{run_id}")),
                    _ => None,
                });

            rows.push(JobRow {
                job_name: job.job_name.clone(),
                flag: job.flag.clone(),
                tests,
                coverage,
                duration,
                cache,
                url,
            });
        }

        slowest_raw.sort_by(|a, b| {
            b.1.duration_ms
                .cmp(&a.1.duration_ms)
                .then_with(|| a.1.name.cmp(&b.1.name))
        });
        let multi_job = jobs.len() > 1;
        let mut slowest_tests = group_by_test(slowest_raw, multi_job, false);
        slowest_tests.truncate(SLOWEST_TESTS);

        let totals = (jobs.len() > 1).then(|| TotalsRow {
            job_count: jobs.len(),
            tests: any_tests
                .then(|| format_tests_summary(sum_passed, sum_failed, sum_skipped, sum_flaky)),
            coverage: any_cov.then(|| format_coverage(cov_hit, cov_all)),
            compute: any_duration.then(|| format_duration(sum_duration_ms)),
            wall: span.flatten().map(|(lo, hi)| format_duration(hi - lo)),
        });

        let omitted_failures = sum_failed.saturating_sub(failures.len() as u64);
        let failures = group_by_test(failures, multi_job, true);
        let flaky = group_by_test(flaky, multi_job, false);

        Self {
            commit,
            rows,
            totals,
            total_failed: sum_failed,
            failures,
            omitted_failures,
            total_flaky: sum_flaky,
            flaky,
            slowest_tests,
            slowest_steps,
        }
    }

    pub fn to_document(&self, state_token: Option<&str>) -> Document {
        let mut doc = Document::new();
        doc.push(Block::HtmlComment(SUMMARY_MARKER.to_owned()));
        doc.push(Block::Heading {
            level: 2,
            text: "Barnacle CI".to_owned(),
        });

        if let Some(meta) = self.meta_paragraph() {
            doc.push(Block::Paragraph(meta));
        }

        if self.rows.is_empty() {
            doc.push(Block::Paragraph(italic("No job summaries recorded.")));
            return doc;
        }

        let mut table_rows: Vec<Vec<String>> = self
            .rows
            .iter()
            .map(|r| {
                let job_cell = match &r.url {
                    Some(url) => link(&code(&r.job_name), url),
                    None => code(&r.job_name),
                };
                vec![
                    job_cell,
                    code(&r.flag),
                    r.tests.clone(),
                    r.coverage.clone(),
                    r.duration.clone(),
                    r.cache.clone(),
                ]
            })
            .collect();

        if let Some(totals) = &self.totals {
            table_rows.push(vec![
                bold(&format!("Total ({} jobs)", totals.job_count)),
                "-".to_owned(),
                totals.tests.as_deref().map_or_else(|| "-".to_owned(), bold),
                totals
                    .coverage
                    .as_deref()
                    .map_or_else(|| "-".to_owned(), bold),
                match (&totals.wall, &totals.compute) {
                    (Some(wall), Some(compute)) => {
                        format!("{} wall, {compute} compute", bold(wall))
                    }
                    (None, Some(compute)) => format!("{} compute", bold(compute)),
                    _ => "-".to_owned(),
                },
                "-".to_owned(),
            ]);
        }

        doc.push(Block::Table {
            headers: vec!["Job", "Flag", "Tests", "Coverage", "Duration", "Cache"],
            rows: table_rows,
        });

        if self.total_failed > 0 {
            doc.push(Block::Heading {
                level: 3,
                text: format!("Failed tests ({})", self.total_failed),
            });
            let mut items: Vec<String> = self
                .failures
                .iter()
                .map(ListedTest::render_bullet)
                .collect();
            if self.omitted_failures > 0 {
                items.push(italic(&format!(
                    "({} more failed tests omitted)",
                    self.omitted_failures
                )));
            }
            doc.push(Block::BulletList(items));
        }

        if self.total_flaky > 0 {
            doc.push(Block::Heading {
                level: 3,
                text: format!("Flaky tests ({} passed on retry)", self.total_flaky),
            });
            let items = self.flaky.iter().map(ListedTest::render_bullet).collect();
            doc.push(Block::BulletList(items));
        }

        let mut details_body = Vec::new();
        if !self.slowest_tests.is_empty() {
            details_body.push(Block::Paragraph(bold("Slowest tests")));
            let items = self
                .slowest_tests
                .iter()
                .map(ListedTest::render_slowest_bullet)
                .collect();
            details_body.push(Block::BulletList(items));
        }
        if !self.slowest_steps.is_empty() {
            details_body.push(Block::Paragraph(bold("Slowest steps")));
            let items = self
                .slowest_steps
                .iter()
                .map(|js| {
                    let steps: Vec<String> = js
                        .steps
                        .iter()
                        .map(|(name, dur)| format!("{} ({dur})", code(name)))
                        .collect();
                    format!("{}: {}", code(&js.job_name), steps.join(", "))
                })
                .collect();
            details_body.push(Block::BulletList(items));
        }
        if !details_body.is_empty() {
            doc.push(Block::Details {
                summary: "Slowest tests and job steps".to_owned(),
                body: details_body,
            });
        }

        if let Some(token) = state_token {
            doc.push(Block::HtmlComment(format!("{STATE_TAG}{token}")));
        }

        doc
    }

    fn meta_paragraph(&self) -> Option<String> {
        let mut parts = Vec::new();
        if let Some(commit) = &self.commit {
            let short = code(&commit.short_sha);
            match &commit.url {
                Some(url) => parts.push(format!("Commit: {}", link(&short, url))),
                None => parts.push(format!("Commit: {short}")),
            }
        }
        (!parts.is_empty()).then(|| parts.join(" | "))
    }
}

/// Lists each test once per flag and flaky verdict, with every job that
/// reported it; the verdict is per job, so a test the API marks in one job
/// only gets a bullet of its own there. The first occurrence keeps its
/// duration and message, so callers order `items` by priority (slowest
/// first for the slowest list).
fn group_by_test(
    items: Vec<(&JobSummary, &TestRef)>,
    name_jobs: bool,
    include_message: bool,
) -> Vec<ListedTest> {
    let mut listed: Vec<ListedTest> = Vec::new();
    for (job, r) in items {
        let name = r.display_name();
        let known_flaky = r.known_flaky.as_ref().and_then(known_flaky_note);
        let index = match listed
            .iter()
            .position(|t| t.flag == job.flag && t.name == name && t.known_flaky == known_flaky)
        {
            Some(index) => index,
            None => {
                listed.push(ListedTest {
                    flag: job.flag.clone(),
                    name,
                    jobs: Vec::new(),
                    duration: (r.duration_ms > 0).then(|| format_duration(r.duration_ms)),
                    message: include_message.then(|| r.message.clone()).flatten(),
                    known_flaky,
                });
                listed.len() - 1
            }
        };
        let jobs = &mut listed[index].jobs;
        if name_jobs && !jobs.contains(&job.job_name) {
            jobs.push(job.job_name.clone());
        }
    }
    listed
}

fn known_flaky_note(verdict: &KnownFlaky) -> Option<String> {
    if verdict.runs > 0 {
        let failures = verdict.flaky_failures;
        let plural = if failures == 1 { "" } else { "s" };
        return Some(format!(
            "known flaky: {failures} flaky failure{plural} in {} runs",
            verdict.runs
        ));
    }
    verdict
        .last_flaky_on
        .as_ref()
        .map(|date| format!("known flaky: last flaky on {date}"))
}

impl ListedTest {
    fn render_bullet(&self) -> String {
        let dur = self
            .duration
            .as_deref()
            .map_or_else(String::new, |d| format!(" ({d})"));
        let mut head = format!("{}{dur}{}", self.label(), self.in_jobs());
        if let Some(note) = &self.known_flaky {
            head = format!("{head} - {note}");
        }
        match &self.message {
            Some(msg) => format!("{head} - {}", code(msg)),
            None => head,
        }
    }

    fn render_slowest_bullet(&self) -> String {
        let dur = self.duration.as_deref().unwrap_or("0ms");
        format!("{} - {dur}{}", self.label(), self.in_jobs())
    }

    fn label(&self) -> String {
        format!("{} {}", code(&format!("[{}]", self.flag)), code(&self.name))
    }

    fn in_jobs(&self) -> String {
        if self.jobs.is_empty() {
            return String::new();
        }
        let names: Vec<String> = self.jobs.iter().map(|j| code(j)).collect();
        format!(" in {}", names.join(", "))
    }
}

/// Renders human-facing Markdown without an embedded state footer (used for
/// `barnacle render`, `just demo`, and `$GITHUB_STEP_SUMMARY`).
pub fn render_markdown(jobs: &[JobSummary], repo_url: Option<&str>) -> String {
    SummaryView::build(jobs, repo_url)
        .to_document(None)
        .render()
}

/// Renders sticky PR comment Markdown including the deflate-compressed,
/// base64-encoded state comment used for stateless multi-job rollups.
pub fn render_sticky_comment(jobs: &[JobSummary], repo_url: Option<&str>) -> String {
    let view = SummaryView::build(jobs, repo_url);
    let state = (!jobs.is_empty()).then(|| encode_state(jobs));
    view.to_document(state.as_deref()).render()
}

/// Extracts previously embedded [`JobSummary`] entries from a sticky PR comment
/// body. Corrupt or incompatible state returns an empty Vec rather than failing
/// the comment update.
pub fn extract_summaries(comment_body: &str) -> Vec<JobSummary> {
    let Some(start) = comment_body.find(STATE_COMMENT_PREFIX) else {
        return Vec::new();
    };
    let rest = &comment_body[start + STATE_COMMENT_PREFIX.len()..];
    let Some(end) = rest.find(STATE_COMMENT_SUFFIX) else {
        return Vec::new();
    };
    let encoded = rest[..end].trim();
    let Ok(compressed) = STANDARD_NO_PAD
        .decode(encoded)
        .or_else(|_| base64::engine::general_purpose::STANDARD.decode(encoded))
    else {
        return Vec::new();
    };
    let mut decoder = DeflateDecoder::new(compressed.as_slice()).take(MAX_DECOMPRESSED_STATE_BYTES);
    let mut json = Vec::new();
    if decoder.read_to_end(&mut json).is_err() {
        return Vec::new();
    }
    let Ok(state) = serde_json::from_slice::<EmbeddedState>(&json) else {
        return Vec::new();
    };
    if state.schema != SCHEMA_VERSION {
        return Vec::new();
    }
    state
        .jobs
        .into_iter()
        .filter(|j| j.schema == SCHEMA_VERSION)
        .collect()
}

/// Merges `existing` summaries (from an earlier PR comment) with `incoming`
/// summaries. Pushing a new `head_sha` discards summaries from older commits.
pub fn merge_summaries(existing: Vec<JobSummary>, incoming: Vec<JobSummary>) -> Vec<JobSummary> {
    let active_sha = incoming
        .iter()
        .rev()
        .find_map(|j| j.head_sha.as_deref())
        .map(str::to_owned);

    let mut by_key: BTreeMap<String, JobSummary> = BTreeMap::new();
    for job in existing {
        if job.schema != SCHEMA_VERSION {
            continue;
        }
        if let (Some(active), Some(prev)) = (active_sha.as_deref(), job.head_sha.as_deref())
            && active != prev
        {
            continue;
        }
        by_key.insert(job.key.clone(), job);
    }
    for job in incoming {
        by_key.insert(job.key.clone(), job);
    }
    by_key.into_values().collect()
}

fn encode_state(jobs: &[JobSummary]) -> String {
    let head_sha = jobs
        .iter()
        .find_map(|j| j.head_sha.as_deref())
        .map(str::to_owned);
    let full_state = EmbeddedState {
        schema: SCHEMA_VERSION,
        head_sha: head_sha.clone(),
        jobs: jobs.to_vec(),
    };
    let mut raw = serde_json::to_vec(&full_state).unwrap_or_default();
    if raw.len() > COMPACT_RAW_JSON_BYTES {
        let compact_state = EmbeddedState {
            schema: SCHEMA_VERSION,
            head_sha,
            jobs: jobs.iter().map(JobSummary::compact).collect(),
        };
        raw = serde_json::to_vec(&compact_state).unwrap_or_default();
    }

    let mut encoder = DeflateEncoder::new(Vec::new(), Compression::best());
    let _ = encoder.write_all(&raw);
    let compressed = encoder.finish().unwrap_or_default();
    STANDARD_NO_PAD.encode(compressed)
}

fn format_tests_summary(passed: u64, failed: u64, skipped: u64, flaky: u64) -> String {
    let mut parts = Vec::new();
    if failed > 0 {
        parts.push(format!("FAIL {failed} failed"));
        parts.push(format!("{passed} passed"));
    } else {
        parts.push(format!("PASS {passed} passed"));
    }
    if skipped > 0 {
        parts.push(format!("{skipped} skipped"));
    }
    if flaky > 0 {
        parts.push(format!("{flaky} flaky"));
    }
    parts.join(", ")
}

fn format_coverage(covered: u64, total: u64) -> String {
    match ratio(covered, total) {
        Some(pct) => format!("{pct:.1}% ({covered}/{total})"),
        None => "-".to_owned(),
    }
}

fn format_cache(status: CacheStatus, restore_ms: u64, save_ms: u64) -> String {
    let label = match status {
        CacheStatus::Hit => "hit",
        CacheStatus::Partial => "partial",
        CacheStatus::Miss => "miss",
        CacheStatus::Unknown if restore_ms + save_ms > 0 => "ran",
        CacheStatus::Unknown => return "-".to_owned(),
    };
    let mut parts = Vec::new();
    if restore_ms > 0 {
        parts.push(format!("restore {}", format_duration(restore_ms)));
    }
    if save_ms > 0 {
        parts.push(format!("save {}", format_duration(save_ms)));
    }
    if parts.is_empty() {
        label.to_owned()
    } else {
        format!("{label} ({})", parts.join(", "))
    }
}

pub fn format_duration(ms: u64) -> String {
    if ms < 1_000 {
        format!("{ms}ms")
    } else if ms < 60_000 {
        format!("{:.1}s", ms as f64 / 1_000.0)
    } else {
        let total_secs = ms / 1_000;
        let mins = total_secs / 60;
        let secs = total_secs % 60;
        format!("{mins}m {secs:02}s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use barnacle_core::model::{
        CoverageFormat, CoverageSummary, JobTiming, StepTiming, TestCase, TestStatus, TestSummary,
    };

    fn sample_job(flag: &str, sha: &str, failed: bool) -> JobSummary {
        let mut job = JobSummary::new(format!("test-{flag}"), flag);
        job.head_sha = Some(sha.to_owned());
        job.run_id = Some(99);
        job.workflow = Some("Verify workspace".to_owned());

        let mut ok = TestCase::new("suite", "fast_ok", TestStatus::Passed);
        ok.duration_ms = 120;
        let mut flaky = TestCase::new("suite", "flaky_retry", TestStatus::Passed);
        flaky.duration_ms = 350;
        flaky.retries = 1;
        let mut skipped = TestCase::new("suite", "ignored", TestStatus::Skipped);
        skipped.duration_ms = 0;

        let mut cases = vec![ok, flaky, skipped];
        if failed {
            let mut bad = TestCase::new("suite", "breaks", TestStatus::Failed);
            bad.duration_ms = 450;
            bad.message = Some("assertion `left == right` --> tricky".to_owned());
            cases.push(bad);
        }
        job.tests = Some(TestSummary::from_cases(&cases));
        job.coverage = Some(CoverageSummary {
            formats: vec![CoverageFormat::Lcov],
            files: 3,
            lines_covered: 90,
            lines_total: 100,
            branches_covered: 0,
            branches_total: 0,
        });
        job.job = Some(JobTiming {
            name: format!("test-{flag}"),
            complete: true,
            duration_ms: 65_000,
            started_at_ms: None,
            queue_ms: 2_000,
            slowest_steps: vec![StepTiming {
                name: "Run tests".to_owned(),
                duration_ms: 40_000,
                conclusion: Some("success".to_owned()),
            }],
            cache_status: CacheStatus::Hit,
            cache_restore_ms: 2_500,
            cache_save_ms: 0,
            url: Some(format!("https://example.test/actions/runs/99/job/{flag}")),
        });
        job
    }

    #[test]
    fn render_markdown_omits_state_while_sticky_round_trips_deflated_state() {
        let rust_job = sample_job("rust", "abcdef1234567", true);

        let clean = render_markdown(std::slice::from_ref(&rust_job), None);
        assert!(clean.starts_with(COMMENT_MARKER));
        assert!(!clean.contains("barnacle:state:"));
        assert!(clean.contains("``assertion `left == right` --> tricky``"));
        assert!(clean.is_ascii());

        let sticky = render_sticky_comment(
            std::slice::from_ref(&rust_job),
            Some("https://github.com/rusty-crab-labs/barnacle"),
        );
        assert!(sticky.contains(STATE_COMMENT_PREFIX));
        assert!(sticky.is_ascii());

        let extracted = extract_summaries(&sticky);
        assert_eq!(extracted, vec![rust_job]);

        let ui_job = sample_job("ui", "abcdef1234567", false);
        let merged = merge_summaries(extracted, vec![ui_job]);
        let view = SummaryView::build(&merged, None);
        assert_eq!(view.rows.len(), 2);
        let totals = view.totals.as_ref().unwrap();
        assert_eq!(totals.job_count, 2);
        assert_eq!(totals.coverage.as_deref(), Some("90.0% (180/200)"));
        assert_eq!(totals.compute.as_deref(), Some("2m 10s"));
        assert_eq!(totals.wall, None, "fixtures record no job start");
    }

    #[test]
    fn totals_report_wall_clock_span_beside_summed_compute() {
        let timed = |flag: &str, start: Option<u64>| {
            let mut job = sample_job(flag, "abc1234", false);
            let timing = job.job.as_mut().unwrap();
            timing.started_at_ms = start;
            timing.duration_ms = 60_000;
            job
        };
        // Two parallel jobs overlapping by 30s: 2m of compute in 1m 30s.
        let jobs = [timed("rust", Some(1_000)), timed("ui", Some(31_000))];
        let view = SummaryView::build(&jobs, None);
        let totals = view.totals.as_ref().unwrap();
        assert_eq!(totals.compute.as_deref(), Some("2m 00s"));
        assert_eq!(totals.wall.as_deref(), Some("1m 30s"));
        assert!(render_markdown(&jobs, None).contains("| **1m 30s** wall, 2m 00s compute |"));

        let jobs = [timed("rust", Some(1_000)), timed("ui", None)];
        let view = SummaryView::build(&jobs, None);
        assert_eq!(view.totals.as_ref().unwrap().wall, None);
        assert!(render_markdown(&jobs, None).contains("| **2m 00s** compute |"));
    }

    #[test]
    fn wall_clock_span_ignores_jobs_from_older_attempts() {
        let timed = |flag: &str, attempt: u32, start: u64| {
            let mut job = sample_job(flag, "abc1234", false);
            job.run_id = Some(7);
            job.run_attempt = Some(attempt);
            let timing = job.job.as_mut().unwrap();
            timing.started_at_ms = Some(start);
            timing.duration_ms = 30_000;
            job
        };
        // A stale attempt-1 job five minutes earlier must not stretch the span.
        let jobs = [
            timed("coverage", 1, 0),
            timed("rust", 2, 300_000),
            timed("ui", 2, 310_000),
        ];
        let totals = SummaryView::build(&jobs, None).totals.unwrap();
        assert_eq!(totals.wall.as_deref(), Some("40.0s"));
        assert_eq!(totals.compute.as_deref(), Some("1m 30s"));

        // Jobs from other workflow runs still count toward the span.
        let mut other_run = timed("go", 1, 250_000);
        other_run.run_id = Some(8);
        let jobs = [timed("rust", 2, 300_000), other_run];
        let totals = SummaryView::build(&jobs, None).totals.unwrap();
        assert_eq!(totals.wall.as_deref(), Some("1m 20s"));
    }

    #[test]
    fn lists_a_test_once_with_the_jobs_that_reported_it() {
        let on = |job_name: &str| {
            let mut job = sample_job("rust", "abc1234", true);
            job.job_name = job_name.to_owned();
            job.key = JobSummary::key_for(job_name, "rust");
            job
        };
        let jobs = [on("Test (macos)"), on("Test (ubuntu)")];
        let view = SummaryView::build(&jobs, None);

        assert_eq!(view.total_failed, 2);
        assert_eq!(view.failures.len(), 1);
        assert_eq!(view.failures[0].jobs, ["Test (macos)", "Test (ubuntu)"]);
        assert_eq!(view.flaky.len(), 1);
        let names: Vec<&str> = view.slowest_tests.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(
            names,
            ["suite::breaks", "suite::flaky_retry", "suite::fast_ok"]
        );

        let md = render_markdown(&jobs, None);
        assert!(md.contains(
            "- `[rust]` `suite::breaks` (450ms) in `Test (macos)`, `Test (ubuntu)` - ``assertion"
        ));
        assert!(md.contains(
            "- `[rust]` `suite::flaky_retry` (350ms) in `Test (macos)`, `Test (ubuntu)`\n"
        ));
        assert!(
            md.contains("- `[rust]` `suite::breaks` - 450ms in `Test (macos)`, `Test (ubuntu)`")
        );
    }

    #[test]
    fn known_flaky_failures_are_marked_in_their_jobs() {
        let on = |job_name: &str, verdict: Option<KnownFlaky>| {
            let mut job = sample_job("rust", "abc1234", true);
            job.job_name = job_name.to_owned();
            job.key = JobSummary::key_for(job_name, "rust");
            let tests = job.tests.as_mut().unwrap();
            tests.failures[0].known_flaky = verdict.clone();
            tests.flaky_tests[0].known_flaky = verdict;
            job
        };
        let jobs = [
            on(
                "Test (macos)",
                Some(KnownFlaky {
                    flaky_failures: 3,
                    runs: 12,
                    last_flaky_on: Some("2026-12-21".into()),
                }),
            ),
            on("Test (ubuntu)", None),
            on(
                "Test (windows)",
                Some(KnownFlaky {
                    last_flaky_on: Some("2026-11-30".into()),
                    ..KnownFlaky::default()
                }),
            ),
        ];
        let md = render_markdown(&jobs, None);
        for bullet in [
            "- `[rust]` `suite::flaky_retry` (350ms) in `Test (macos)` - known flaky: 3 flaky \
             failures in 12 runs\n",
            "- `[rust]` `suite::flaky_retry` (350ms) in `Test (ubuntu)`\n",
            "- `[rust]` `suite::breaks` (450ms) in `Test (macos)` - known flaky: 3 flaky \
             failures in 12 runs - ``assertion",
            "- `[rust]` `suite::breaks` (450ms) in `Test (ubuntu)` - ``assertion",
            "- `[rust]` `suite::breaks` (450ms) in `Test (windows)` - known flaky: last flaky \
             on 2026-11-30 - ``assertion",
        ] {
            assert!(md.contains(bullet), "{bullet}\n{md}");
        }
    }

    #[test]
    fn known_flaky_notes() {
        let note = |flaky_failures, runs, last_flaky_on: Option<&str>| {
            known_flaky_note(&KnownFlaky {
                flaky_failures,
                runs,
                last_flaky_on: last_flaky_on.map(Into::into),
            })
        };
        assert_eq!(
            note(1, 5, None).as_deref(),
            Some("known flaky: 1 flaky failure in 5 runs")
        );
        assert_eq!(note(0, 0, None), None);
    }

    #[test]
    fn single_job_summary_does_not_name_the_job() {
        let jobs = [sample_job("rust", "abc1234", true)];
        let md = render_markdown(&jobs, None);
        assert!(md.contains("- `[rust]` `suite::breaks` (450ms) - ``assertion"));
        assert!(!md.contains(" in `test-rust`"));
    }

    #[test]
    fn job_cell_links_exact_job_then_falls_back_to_run() {
        let base = Some("https://github.com/o/r");

        // Exact job URL from the jobs API wins and renders as a linked code span.
        let exact = sample_job("rust", "abcdef1", false);
        let view = SummaryView::build(std::slice::from_ref(&exact), base);
        assert_eq!(
            view.rows[0].url.as_deref(),
            Some("https://example.test/actions/runs/99/job/rust")
        );
        let md = render_markdown(std::slice::from_ref(&exact), base);
        assert!(
            md.contains("[`test-rust`](https://example.test/actions/runs/99/job/rust)"),
            "{md}"
        );
        assert!(!md.contains("Run:"), "the Run: line is gone");

        // No job URL: fall back to the run page from run_id + repo URL.
        let mut no_url = sample_job("go", "abcdef1", false);
        no_url.job.as_mut().unwrap().url = None;
        let view = SummaryView::build(std::slice::from_ref(&no_url), base);
        assert_eq!(
            view.rows[0].url.as_deref(),
            Some("https://github.com/o/r/actions/runs/99")
        );

        // No repo URL and no job URL: no link.
        let mut bare = sample_job("py", "abcdef1", false);
        bare.job.as_mut().unwrap().url = None;
        let view = SummaryView::build(std::slice::from_ref(&bare), None);
        assert_eq!(view.rows[0].url, None);
    }

    #[test]
    fn drops_previous_commit_jobs_and_rejects_corrupt_state() {
        let old_job = sample_job("rust", "1111111", true);
        let mut wrong_schema = sample_job("old", "2222222", false);
        wrong_schema.schema = 999;
        let new_job = sample_job("ui", "2222222", false);
        let merged = merge_summaries(vec![old_job, wrong_schema], vec![new_job]);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].flag, "ui");

        assert!(extract_summaries("no state here").is_empty());
        assert!(extract_summaries("<!-- barnacle:state:z1:not-base64!!! -->").is_empty());
        assert!(extract_summaries("<!-- barnacle:state:z1:AAAA -->").is_empty());
        assert!(render_markdown(&[], None).contains("_No job summaries recorded._"));
    }

    #[test]
    fn compacts_oversized_state_and_formats_cache_variants() {
        let mut jobs = Vec::new();
        for idx in 0..80 {
            let mut j = sample_job(&format!("job-{idx:02}"), "abcdef1", true);
            j.job.as_mut().unwrap().cache_status = if idx % 2 == 0 {
                CacheStatus::Miss
            } else {
                CacheStatus::Unknown
            };
            jobs.push(j);
        }
        let sticky = render_sticky_comment(&jobs, None);
        assert!(sticky.len() < 65_536);
        let extracted = extract_summaries(&sticky);
        assert_eq!(extracted.len(), 80);
        // Compaction strips failure details while keeping counts intact.
        assert!(extracted[0].tests.as_ref().unwrap().failures.is_empty());
        assert_eq!(extracted[0].tests.as_ref().unwrap().failed, 1);
    }

    #[test]
    fn cache_cell_labels_restore_and_save() {
        assert_eq!(
            format_cache(CacheStatus::Hit, 3_100, 0),
            "hit (restore 3.1s)"
        );
        assert_eq!(
            format_cache(CacheStatus::Miss, 4_000, 4_200),
            "miss (restore 4.0s, save 4.2s)"
        );
        assert_eq!(
            format_cache(CacheStatus::Unknown, 0, 2_000),
            "ran (save 2.0s)"
        );
        assert_eq!(
            format_cache(CacheStatus::Partial, 3_000, 0),
            "partial (restore 3.0s)"
        );
        assert_eq!(format_cache(CacheStatus::Hit, 0, 0), "hit");
        assert_eq!(format_cache(CacheStatus::Unknown, 0, 0), "-");
    }

    #[test]
    fn short_sha_truncates_by_char_not_byte() {
        // A multi-byte head_sha must truncate on a char boundary, not panic on a
        // byte slice that splits a codepoint.
        let mut job = JobSummary::new("rust", "rust");
        job.head_sha = Some("\u{e9}".repeat(8));
        let view = SummaryView::build(std::slice::from_ref(&job), None);
        assert_eq!(view.commit.unwrap().short_sha, "\u{e9}".repeat(7));
    }
}
