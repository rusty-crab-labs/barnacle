//! Builds a [`SummaryView`] from one or more [`JobSummary`] inputs, renders it
//! with `barnacle_report`, and encodes deflate-compressed state for sticky pull
//! request comments.

use std::collections::BTreeMap;
use std::io::{Read as _, Write as _};

use barnacle_core::config::{Columns, Problem};
use barnacle_core::model::{CacheStatus, JobSummary, KnownFlaky, SCHEMA_VERSION, TestRef};
use barnacle_report::format::{self, Cache};
use barnacle_report::markdown::{AlertKind, Block, Document, code};
use barnacle_report::{
    JobResult, LineCoverage, MessageCount, SummaryView, TestEntry, TestResults, Timing,
};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD_NO_PAD;
use flate2::Compression;
use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use serde::{Deserialize, Serialize};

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

/// The comment's columns and the notes under its table, from the config's
/// `comment` section.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Layout {
    pub columns: Columns,
    pub notes: Vec<Block>,
}

/// The note under the comment's table when the config does not parse: the
/// comment is then written as without the file.
pub fn config_note(path: &str, problems: &[Problem]) -> Block {
    let listed: Vec<String> = problems
        .iter()
        .map(|p| format!("{}: {}", code(&p.at), p.message))
        .collect();
    Block::Alert {
        kind: AlertKind::Warning,
        text: format!(
            "{} has problems, so this comment uses its defaults until they are fixed: {}",
            code(path),
            listed.join("; ")
        ),
    }
}

/// The view of `jobs`, the same for the step summary and the PR comment.
pub fn summary_view(jobs: &[JobSummary], repo_url: Option<&str>, columns: Columns) -> SummaryView {
    let results: Vec<JobResult> = jobs.iter().map(job_result).collect();
    barnacle_report::summary_view(&results, repo_url, columns)
}

pub fn job_result(job: &JobSummary) -> JobResult {
    JobResult {
        job_name: job.job_name.clone(),
        flag: job.flag.clone(),
        head_sha: job.head_sha.clone(),
        run_id: job.run_id,
        run_attempt: job.run_attempt,
        tests: job.tests.as_ref().map(|t| TestResults {
            passed: t.passed,
            failed: t.failed,
            skipped: t.skipped,
            flaky: t.flaky,
            duration_ms: t.duration_ms,
            failures: t.failures.iter().map(test_entry).collect(),
            flaky_tests: t.flaky_tests.iter().map(test_entry).collect(),
            slowest: t.slowest.iter().map(test_entry).collect(),
            failure_messages: t
                .failure_messages
                .iter()
                .map(|m| MessageCount {
                    message: m.message.clone(),
                    count: m.count,
                })
                .collect(),
        }),
        coverage: job.coverage.as_ref().map(|c| LineCoverage {
            covered: c.lines_covered,
            total: c.lines_total,
        }),
        timing: job.job.as_ref().map(|j| Timing {
            duration_ms: j.duration_ms,
            started_at_ms: j.started_at_ms,
            queue_ms: Some(j.queue_ms),
            cache: cache_label(j.cache_status),
            cache_restore_ms: j.cache_restore_ms,
            cache_save_ms: j.cache_save_ms,
            slowest_steps: j
                .slowest_steps
                .iter()
                .map(|s| (s.name.clone(), s.duration_ms))
                .collect(),
            url: j.url.clone(),
        }),
        // Only the App comment compares with a baseline branch
        // (barnacle-hq ADR-0012).
        baseline: None,
    }
}

fn test_entry(test: &TestRef) -> TestEntry {
    TestEntry {
        name: test.display_name(),
        duration_ms: test.duration_ms,
        message: test.message.clone(),
        known_flaky: test.known_flaky.as_ref().and_then(known_flaky_note),
    }
}

fn known_flaky_note(verdict: &KnownFlaky) -> Option<String> {
    format::known_flaky(
        verdict.flaky_failures,
        verdict.runs,
        verdict.last_flaky_on.as_deref(),
    )
}

/// Renders human-facing Markdown without an embedded state footer (used for
/// `barnacle render`, `just demo`, and `$GITHUB_STEP_SUMMARY`).
pub fn render_markdown(jobs: &[JobSummary], repo_url: Option<&str>) -> String {
    summary_view(jobs, repo_url, Columns::default())
        .to_document(SUMMARY_MARKER)
        .render()
}

/// The step summary's list of the config's problems. Until they are fixed,
/// Barnacle does not apply the file's rules.
pub fn render_config_problems(path: &str, problems: &[Problem]) -> String {
    let mut doc = Document::new();
    doc.push(Block::Alert {
        kind: AlertKind::Warning,
        text: format!(
            "{} has problems, so Barnacle does not apply its rules until they are fixed:",
            code(path)
        ),
    });
    doc.push(Block::BulletList(
        problems
            .iter()
            .map(|p| format!("{}: {}", code(&p.at), p.message))
            .collect(),
    ));
    doc.render()
}

/// Renders sticky PR comment Markdown including the deflate-compressed,
/// base64-encoded state comment used for stateless multi-job rollups.
pub fn render_sticky_comment(
    jobs: &[JobSummary],
    repo_url: Option<&str>,
    layout: &Layout,
) -> String {
    let mut view = summary_view(jobs, repo_url, layout.columns);
    view.notes.extend(layout.notes.iter().cloned());
    let mut doc = view.to_document(SUMMARY_MARKER);
    if !jobs.is_empty() {
        doc.push(Block::HtmlComment(format!(
            "{STATE_TAG}{}",
            encode_state(jobs)
        )));
    }
    doc.render()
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

fn cache_label(status: CacheStatus) -> Cache {
    match status {
        CacheStatus::Hit => Cache::Hit,
        CacheStatus::Partial => Cache::Partial,
        CacheStatus::Miss => Cache::Miss,
        CacheStatus::Unknown => Cache::Unknown,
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
            url: Some(format!("https://github.com/o/r/actions/runs/99/job/{flag}")),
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
            &Layout::default(),
        );
        assert!(sticky.contains(STATE_COMMENT_PREFIX));
        assert!(sticky.is_ascii());

        let extracted = extract_summaries(&sticky);
        assert_eq!(extracted, vec![rust_job]);

        let ui_job = sample_job("ui", "abcdef1234567", false);
        let merged = merge_summaries(extracted, vec![ui_job]);
        let view = summary_view(&merged, None, Columns::default());
        assert_eq!(view.rows.len(), 2);
        assert_eq!(view.rows[0].queue.as_deref(), Some("<sub>2.0s</sub>"));
        let totals = view.totals.as_ref().unwrap();
        assert_eq!(totals.job_count, 2);
        assert_eq!(totals.coverage.as_deref(), Some("90.0% (180/200)"));
        assert_eq!(totals.compute.as_deref(), Some("2m 10s"));
        assert_eq!(totals.wall, None, "fixtures record no job start");
    }

    #[test]
    fn groups_failures_by_message_after_a_state_round_trip() {
        let cases: Vec<TestCase> = (0..70)
            .map(|i| TestCase {
                message: Some("download failed: 404".to_owned()),
                ..TestCase::new("suite", format!("t{i:02}"), TestStatus::Failed)
            })
            .collect();
        let mut job = JobSummary::new("test", "rust");
        job.tests = Some(TestSummary::from_cases(&cases));

        let sticky = render_sticky_comment(std::slice::from_ref(&job), None, &Layout::default());
        let extracted = extract_summaries(&sticky);
        assert_eq!(extracted, [job]);
        let md = render_markdown(&extracted, None);
        assert!(
            md.contains(
                "- **70 tests failed with the same message** - `download failed: 404`: \
                 `[rust]` `suite::t00`, `[rust]` `suite::t01`, `[rust]` `suite::t02` \
                 and 67 more\n"
            ),
            "{md}"
        );
        assert!(!md.contains("omitted"), "{md}");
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
        let view = summary_view(&jobs, None, Columns::default());
        let totals = view.totals.as_ref().unwrap();
        assert_eq!(totals.compute.as_deref(), Some("2m 00s"));
        assert_eq!(totals.wall.as_deref(), Some("1m 30s"));
        assert!(render_markdown(&jobs, None).contains("| **1m 30s** wall, 2m 00s compute |"));

        let jobs = [timed("rust", Some(1_000)), timed("ui", None)];
        let view = summary_view(&jobs, None, Columns::default());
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
        let totals = summary_view(&jobs, None, Columns::default())
            .totals
            .unwrap();
        assert_eq!(totals.wall.as_deref(), Some("40.0s"));
        assert_eq!(totals.compute.as_deref(), Some("1m 30s"));

        // Jobs from other workflow runs still count toward the span.
        let mut other_run = timed("go", 1, 250_000);
        other_run.run_id = Some(8);
        let jobs = [timed("rust", 2, 300_000), other_run];
        let totals = summary_view(&jobs, None, Columns::default())
            .totals
            .unwrap();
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
        let view = summary_view(&jobs, None, Columns::default());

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
        let view = summary_view(std::slice::from_ref(&exact), base, Columns::default());
        assert_eq!(
            view.rows[0].url.as_deref(),
            Some("https://github.com/o/r/actions/runs/99/job/rust")
        );
        let md = render_markdown(std::slice::from_ref(&exact), base);
        assert!(
            md.contains("[`test-rust`](https://github.com/o/r/actions/runs/99/job/rust)"),
            "{md}"
        );
        assert!(!md.contains("Run:"), "the Run: line is gone");

        // No job URL: fall back to the run page from run_id + repo URL.
        let mut no_url = sample_job("go", "abcdef1", false);
        no_url.job.as_mut().unwrap().url = None;
        let view = summary_view(std::slice::from_ref(&no_url), base, Columns::default());
        assert_eq!(
            view.rows[0].url.as_deref(),
            Some("https://github.com/o/r/actions/runs/99")
        );

        // No repo URL and no job URL: no link.
        let mut bare = sample_job("py", "abcdef1", false);
        bare.job.as_mut().unwrap().url = None;
        let view = summary_view(std::slice::from_ref(&bare), None, Columns::default());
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
    fn lists_as_many_slowest_tests_as_a_summary_keeps() {
        assert_eq!(
            barnacle_core::model::SLOWEST_TESTS,
            barnacle_report::SLOWEST_TESTS
        );
    }

    #[test]
    fn maps_every_cache_status() {
        assert_eq!(cache_label(CacheStatus::Hit), Cache::Hit);
        assert_eq!(cache_label(CacheStatus::Partial), Cache::Partial);
        assert_eq!(cache_label(CacheStatus::Miss), Cache::Miss);
        assert_eq!(cache_label(CacheStatus::Unknown), Cache::Unknown);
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
        let sticky = render_sticky_comment(&jobs, None, &Layout::default());
        assert!(sticky.len() < 65_536);
        let extracted = extract_summaries(&sticky);
        assert_eq!(extracted.len(), 80);
        // Compaction strips failure details while keeping counts intact.
        assert!(extracted[0].tests.as_ref().unwrap().failures.is_empty());
        assert_eq!(extracted[0].tests.as_ref().unwrap().failed, 1);
    }

    #[test]
    fn short_sha_truncates_by_char_not_byte() {
        // A multi-byte head_sha must truncate on a char boundary, not panic on a
        // byte slice that splits a codepoint.
        let mut job = JobSummary::new("rust", "rust");
        job.head_sha = Some("\u{e9}".repeat(8));
        let view = summary_view(std::slice::from_ref(&job), None, Columns::default());
        assert_eq!(view.commit.unwrap().short_sha, "\u{e9}".repeat(7));
    }
}
