//! Builds a [`SummaryView`] from plain job results, so every writer of the
//! summary computes totals and lists the same way.

use std::collections::BTreeMap;

use crate::format::{self, Cache};
use crate::view::{CommitMeta, JobRow, JobSteps, ListedTest, SummaryView, TotalsRow};

/// Slowest tests listed in a summary.
pub const SLOWEST_TESTS: usize = 5;

/// What one job reported for one flag.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JobResult {
    pub job_name: String,
    pub flag: String,
    pub head_sha: Option<String>,
    pub run_id: Option<u64>,
    pub run_attempt: Option<u32>,
    pub tests: Option<TestResults>,
    pub coverage: Option<LineCoverage>,
    pub timing: Option<Timing>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TestResults {
    pub passed: u64,
    pub failed: u64,
    pub skipped: u64,
    pub flaky: u64,
    /// Summed test time, shown when the job has no timing.
    pub duration_ms: u64,
    /// May hold fewer entries than `failed`; the rest are counted as
    /// omitted.
    pub failures: Vec<TestEntry>,
    pub flaky_tests: Vec<TestEntry>,
    pub slowest: Vec<TestEntry>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TestEntry {
    /// Display name, including the suite where it adds information.
    pub name: String,
    pub duration_ms: u64,
    pub message: Option<String>,
    /// Formatted verdict from [`format::known_flaky`].
    pub known_flaky: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LineCoverage {
    pub covered: u64,
    pub total: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Timing {
    pub duration_ms: u64,
    pub started_at_ms: Option<u64>,
    pub cache: Cache,
    pub cache_restore_ms: u64,
    pub cache_save_ms: u64,
    /// `(step name, duration_ms)`, slowest first.
    pub slowest_steps: Vec<(String, u64)>,
    /// The job's page; without it the job links to its run.
    pub url: Option<String>,
}

/// The view of `jobs`. `repo_url` is the repository's web URL, for commit
/// and run links.
pub fn summary_view(jobs: &[JobResult], repo_url: Option<&str>) -> SummaryView {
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
    let mut failed_jobs = 0usize;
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
    let is_stale = |job: &JobResult| match (job.run_id, job.run_attempt) {
        (Some(run), Some(attempt)) => newest_attempt.get(&run).is_some_and(|&n| attempt < n),
        _ => false,
    };

    let mut failures = Vec::new();
    let mut flaky = Vec::new();
    let mut slowest_raw: Vec<(&JobResult, &TestEntry)> = Vec::new();
    let mut slowest_steps = Vec::new();

    for job in jobs {
        let tests = match &job.tests {
            Some(t) => {
                any_tests = true;
                sum_passed += t.passed;
                sum_failed += t.failed;
                sum_skipped += t.skipped;
                sum_flaky += t.flaky;
                failed_jobs += usize::from(t.failed > 0);
                failures.extend(t.failures.iter().map(|item| (job, item)));
                flaky.extend(t.flaky_tests.iter().map(|item| (job, item)));
                slowest_raw.extend(t.slowest.iter().map(|item| (job, item)));
                format::tests_summary(t.passed, t.failed, t.skipped, t.flaky)
            }
            None => "-".to_owned(),
        };

        let coverage = match &job.coverage {
            Some(c) if c.total > 0 => {
                any_cov = true;
                cov_hit += c.covered;
                cov_all += c.total;
                format::coverage(c.covered, c.total)
            }
            _ => "-".to_owned(),
        };

        let duration = match &job.timing {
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
                format::duration(j.duration_ms)
            }
            _ => match &job.tests {
                Some(t) if t.duration_ms > 0 => {
                    format!("{} (tests)", format::duration(t.duration_ms))
                }
                _ => "-".to_owned(),
            },
        };

        let cache = match &job.timing {
            Some(j) => format::cache(j.cache, j.cache_restore_ms, j.cache_save_ms),
            None => "-".to_owned(),
        };

        if let Some(timing) = &job.timing
            && !timing.slowest_steps.is_empty()
        {
            slowest_steps.push(JobSteps {
                job_name: job.job_name.clone(),
                steps: timing
                    .slowest_steps
                    .iter()
                    .map(|(name, ms)| (name.clone(), format::duration(*ms)))
                    .collect(),
            });
        }

        let url = job
            .timing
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

    let totals = multi_job.then(|| TotalsRow {
        job_count: jobs.len(),
        tests: any_tests
            .then(|| format::tests_summary(sum_passed, sum_failed, sum_skipped, sum_flaky)),
        coverage: any_cov.then(|| format::coverage(cov_hit, cov_all)),
        compute: any_duration.then(|| format::duration(sum_duration_ms)),
        wall: span.flatten().map(|(lo, hi)| format::duration(hi - lo)),
    });

    let omitted_failures = sum_failed.saturating_sub(failures.len() as u64);
    let failures = group_by_test(failures, multi_job, true);
    let flaky = group_by_test(flaky, multi_job, false);

    SummaryView {
        commit,
        rows,
        totals,
        total_passed: any_tests.then_some(sum_passed),
        total_failed: sum_failed,
        failed_jobs,
        failures,
        omitted_failures,
        total_flaky: sum_flaky,
        flaky,
        slowest_tests,
        slowest_steps,
    }
}

/// Lists each test once per flag and flaky verdict, with every job that
/// reported it; the verdict is per job, so a test marked in one job only
/// gets a bullet of its own there. The first occurrence keeps its duration
/// and message, so callers order `items` by priority (slowest first for the
/// slowest list).
fn group_by_test(
    items: Vec<(&JobResult, &TestEntry)>,
    name_jobs: bool,
    include_message: bool,
) -> Vec<ListedTest> {
    let mut listed: Vec<ListedTest> = Vec::new();
    for (job, entry) in items {
        let index = match listed.iter().position(|t| {
            t.flag == job.flag && t.name == entry.name && t.known_flaky == entry.known_flaky
        }) {
            Some(index) => index,
            None => {
                listed.push(ListedTest {
                    flag: job.flag.clone(),
                    name: entry.name.clone(),
                    jobs: Vec::new(),
                    duration: (entry.duration_ms > 0).then(|| format::duration(entry.duration_ms)),
                    message: include_message.then(|| entry.message.clone()).flatten(),
                    known_flaky: entry.known_flaky.clone(),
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

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, duration_ms: u64) -> TestEntry {
        TestEntry {
            name: name.to_owned(),
            duration_ms,
            ..TestEntry::default()
        }
    }

    fn job(name: &str, run_attempt: u32, started_at_ms: Option<u64>) -> JobResult {
        JobResult {
            job_name: name.to_owned(),
            flag: "rust".to_owned(),
            head_sha: Some("0123456789abcdef".to_owned()),
            run_id: Some(9),
            run_attempt: Some(run_attempt),
            tests: Some(TestResults {
                passed: 3,
                failed: 1,
                skipped: 0,
                flaky: 0,
                duration_ms: 0,
                failures: vec![TestEntry {
                    message: Some("boom".to_owned()),
                    ..entry("core::breaks", 5)
                }],
                flaky_tests: Vec::new(),
                slowest: vec![entry("core::slow", 2_000), entry("core::breaks", 5)],
            }),
            coverage: Some(LineCoverage {
                covered: 50,
                total: 100,
            }),
            timing: Some(Timing {
                duration_ms: 60_000,
                started_at_ms,
                cache: Cache::Hit,
                cache_restore_ms: 1_000,
                cache_save_ms: 0,
                slowest_steps: vec![("Run tests".to_owned(), 40_000)],
                url: None,
            }),
        }
    }

    #[test]
    fn totals_span_the_newest_attempt_and_tests_group_across_jobs() {
        let jobs = [
            job("a", 2, Some(0)),
            job("b", 2, Some(30_000)),
            // An older attempt would stretch the wall time to 1h.
            job("c", 1, Some(3_540_000)),
        ];
        let view = summary_view(&jobs, Some("https://github.com/o/r/"));
        let totals = view.totals.unwrap();
        assert_eq!(totals.job_count, 3);
        assert_eq!(totals.wall.as_deref(), Some("1m 30s"));
        assert_eq!(totals.compute.as_deref(), Some("3m 00s"));
        assert_eq!(totals.coverage.as_deref(), Some("50.0% (150/300)"));
        assert_eq!(view.total_passed, Some(9));
        assert_eq!(view.total_failed, 3);
        assert_eq!(view.failed_jobs, 3);
        assert_eq!(view.omitted_failures, 0);
        assert_eq!(view.failures.len(), 1);
        assert_eq!(view.failures[0].jobs, ["a", "b", "c"]);
        assert_eq!(view.failures[0].message.as_deref(), Some("boom"));
        assert_eq!(view.slowest_tests[0].name, "core::slow");
        assert!(view.slowest_tests.iter().all(|t| t.message.is_none()));
        assert_eq!(
            view.rows[0].url.as_deref(),
            Some("https://github.com/o/r/actions/runs/9")
        );
        assert_eq!(
            view.commit.unwrap().url.as_deref(),
            Some("https://github.com/o/r/commit/0123456789abcdef")
        );
    }

    #[test]
    fn single_job_without_timing_shows_test_time_and_no_totals() {
        let mut only = job("a", 1, None);
        only.timing = None;
        only.coverage = None;
        only.tests.as_mut().unwrap().duration_ms = 1_500;
        let view = summary_view(&[only], None);
        assert!(view.totals.is_none());
        assert_eq!(view.failed_jobs, 1);
        assert_eq!(view.rows[0].duration, "1.5s (tests)");
        assert_eq!(view.rows[0].coverage, "-");
        assert_eq!(view.rows[0].cache, "-");
        assert!(view.rows[0].url.is_none());
        assert!(view.failures[0].jobs.is_empty());
    }
}
