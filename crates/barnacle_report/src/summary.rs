//! Builds a [`SummaryView`] from plain job results, so every writer of the
//! summary computes totals and lists the same way.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use barnacle_core::config::Columns;

use crate::format::{self, Cache};
use crate::markdown::code;
use crate::view::{CommitMeta, FailureGroup, JobRow, JobSteps, ListedTest, SummaryView, TotalsRow};

/// Slowest tests listed in a summary.
pub const SLOWEST_TESTS: usize = 5;
/// Cap on the shared failure messages a job reports (ADR-0008).
pub const MAX_FAILURE_MESSAGES: usize = 5;
/// Failed tests of one job that must share a message for it to be grouped.
pub const MIN_GROUPED_FAILURES: u64 = 5;
/// Tests a group's bullet displays. A writer lists no more failures of a
/// grouped message, so the rest of its list goes to other failures.
pub const GROUPED_TESTS_LISTED: usize = 3;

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
    /// The values of the branch the job is compared with, when known.
    pub baseline: Option<Baseline>,
}

/// A job's values on the branch it is compared with, such as the default
/// branch or a pull request's base. Each value is compared only when the job
/// reports it too.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Baseline {
    /// The branch, such as `main`.
    pub branch: String,
    /// The pull request's base, when the job compares with `branch` because
    /// the base had no runs of it.
    pub fell_back_from: Option<String>,
    /// The days the duration median covers.
    pub window_days: u32,
    /// The median duration, measured the same way as the job's
    /// [`Timing::duration_ms`].
    pub duration_ms: Option<u64>,
    /// The median of [`Timing::queue_ms`].
    pub queue_ms: Option<u64>,
    /// The runs a median needs, when `duration_ms` is unset because `branch`
    /// had fewer within the window.
    pub min_runs: Option<u32>,
    pub coverage: Option<LineCoverage>,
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
    /// Messages shared by two or more failed tests, counted over every
    /// failure rather than only `failures`; see [`count_messages`]. Without
    /// it, groups count only the listed failures.
    pub failure_messages: Vec<MessageCount>,
}

/// Failed tests of one job that share a message.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MessageCount {
    pub message: String,
    pub count: u64,
}

/// The messages of a job's failed tests that two or more share, most
/// common first, at most [`MAX_FAILURE_MESSAGES`].
pub fn count_messages<'a>(messages: impl IntoIterator<Item = &'a str>) -> Vec<MessageCount> {
    let mut counts: BTreeMap<&str, u64> = BTreeMap::new();
    for message in messages {
        *counts.entry(message).or_default() += 1;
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
    /// The time the job waited for a runner, when known.
    pub queue_ms: Option<u64>,
    pub cache: Cache,
    pub cache_restore_ms: u64,
    pub cache_save_ms: u64,
    /// `(step name, duration_ms)`, slowest first.
    pub slowest_steps: Vec<(String, u64)>,
    /// The job's page; without it the job links to its run.
    pub url: Option<String>,
}

/// Whether `url` is safe to link from a job cell: job URLs can come from
/// state embedded in a PR comment, so only `https` links into the repository
/// (any `https` link without `base_url`) that cannot end the Markdown link
/// early are kept.
fn is_repo_link(url: &str, base_url: Option<&str>) -> bool {
    let in_repo = match base_url {
        Some(base) => url
            .strip_prefix(base)
            .is_some_and(|path| path.starts_with('/')),
        None => true,
    };
    in_repo
        && url.starts_with("https://")
        && url
            .bytes()
            .all(|b| b.is_ascii_graphic() && !b"()[]<>\"'`\\".contains(&b))
}

/// The view of `jobs`, laid out in `columns`. `repo_url` is the
/// repository's web URL, for commit and run links. The notes under the table
/// name only the values of the columns it shows.
pub fn summary_view(jobs: &[JobResult], repo_url: Option<&str>, columns: Columns) -> SummaryView {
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

    let mut compared = Compared::default();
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

        let baseline = job.baseline.as_ref();
        let coverage = match &job.coverage {
            Some(c) if c.total > 0 => {
                any_cov = true;
                cov_hit += c.covered;
                cov_all += c.total;
                let against = baseline.and_then(|b| Some((b, b.coverage?)));
                let change = against.and_then(|(b, base)| {
                    let change =
                        format::coverage_change(c.covered, c.total, (base.covered, base.total));
                    if columns.coverage {
                        compared.add(job, b, Value::Coverage, change.is_some());
                    }
                    change
                });
                match change {
                    Some(change) => format::coverage_with_change(c.covered, c.total, &change),
                    None => format::coverage(c.covered, c.total),
                }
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
                let change = baseline.and_then(|b| match (b.duration_ms, b.min_runs) {
                    (Some(median), _) => {
                        let change = format::duration_change(j.duration_ms, median);
                        if columns.duration {
                            compared.add(job, b, Value::Duration, change.is_some());
                        }
                        change
                    }
                    (None, Some(_)) => {
                        if columns.duration {
                            compared.add(job, b, Value::TooFewRuns, false);
                        }
                        None
                    }
                    (None, None) => None,
                });
                match change {
                    Some(change) => format!("{} ({change})", format::duration(j.duration_ms)),
                    None => format::duration(j.duration_ms),
                }
            }
            _ => match &job.tests {
                Some(t) if t.duration_ms > 0 => {
                    format!("{} (tests)", format::duration(t.duration_ms))
                }
                _ => "-".to_owned(),
            },
        };

        let queue = job.timing.as_ref().and_then(|j| j.queue_ms).map(|ms| {
            if Duration::from_millis(ms) < format::SHORT_QUEUE {
                return format::short_queue(ms);
            }
            let change = baseline
                .and_then(|b| Some((b, b.queue_ms?)))
                .and_then(|(b, median)| {
                    let change = format::duration_change(ms, median);
                    if columns.queue {
                        compared.add(job, b, Value::Queue, change.is_some());
                    }
                    change
                });
            match change {
                Some(change) => format!("{} ({change})", format::duration(ms)),
                None => format::duration(ms),
            }
        });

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
            .and_then(|j| j.url.as_deref())
            .filter(|u| is_repo_link(u, base_url))
            .map(str::to_owned)
            .or_else(|| match (base_url, job.run_id) {
                (Some(base), Some(run_id)) => Some(format!("{base}/actions/runs/{run_id}")),
                _ => None,
            });

        rows.push(JobRow {
            job_name: job.job_name.clone(),
            flag: job.flag.clone(),
            tests,
            coverage,
            queue,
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

    let failure_groups = group_by_message(jobs, &mut failures, multi_job);
    let grouped: u64 = failure_groups.iter().map(|g| g.count).sum();
    let omitted_failures = sum_failed
        .saturating_sub(grouped)
        .saturating_sub(failures.len() as u64);
    let failures = group_by_test(failures, multi_job, true);
    let flaky = group_by_test(flaky, multi_job, false);

    let baseline_notes = compared.notes();

    SummaryView {
        commit,
        rows,
        totals,
        total_passed: any_tests.then_some(sum_passed),
        baseline_notes,
        notes: Vec::new(),
        total_failed: sum_failed,
        failed_jobs,
        failure_groups,
        failures,
        omitted_failures,
        total_flaky: sum_flaky,
        flaky,
        slowest_tests,
        slowest_steps,
        columns,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Value {
    Duration,
    Queue,
    Coverage,
    /// No duration median: the branch had too few runs.
    TooFewRuns,
}

/// What the cells compare, by branch and the base it stands in for, for the
/// notes under the table.
#[derive(Default)]
struct Compared<'a> {
    groups: BTreeMap<(bool, &'a str), Group<'a>>,
    /// Whether any cell shows a change.
    changed: bool,
}

struct Group<'a> {
    fell_back_from: Option<&'a str>,
    window_days: u32,
    min_runs: u32,
    duration: bool,
    queue: bool,
    coverage: bool,
    jobs: BTreeSet<&'a str>,
    /// Jobs whose duration has no median for lack of runs.
    too_few_runs: BTreeSet<&'a str>,
}

impl<'a> Compared<'a> {
    fn add(&mut self, job: &'a JobResult, baseline: &'a Baseline, value: Value, changed: bool) {
        let fell_back_from = baseline.fell_back_from.as_deref();
        let group = self
            .groups
            .entry((fell_back_from.is_some(), &baseline.branch))
            .or_insert_with(|| Group {
                fell_back_from,
                window_days: baseline.window_days,
                min_runs: 0,
                duration: false,
                queue: false,
                coverage: false,
                jobs: BTreeSet::new(),
                too_few_runs: BTreeSet::new(),
            });
        match value {
            Value::Duration => group.duration = true,
            Value::Queue => group.queue = true,
            Value::Coverage => group.coverage = true,
            Value::TooFewRuns => {
                group.too_few_runs.insert(&job.job_name);
                group.min_runs = group.min_runs.max(baseline.min_runs.unwrap_or(0));
            }
        }
        group.jobs.insert(&job.job_name);
        self.changed |= changed;
    }

    /// One note per branch the cells compare with, the pull request's base
    /// first, when a cell shows a change or a duration lacks runs: each says
    /// what it compares and, for jobs that compare with another branch than
    /// their base, why.
    fn notes(&self) -> Vec<String> {
        let too_few_runs = self.groups.values().any(|g| !g.too_few_runs.is_empty());
        if !self.changed && !too_few_runs {
            return Vec::new();
        }
        let only_group = self.groups.len() == 1;
        self.groups
            .iter()
            .map(|((_, branch), group)| group.note(branch, only_group))
            .collect()
    }
}

impl Group<'_> {
    fn note(&self, branch: &str, only_group: bool) -> String {
        let branch = code(branch);
        let days = self.window_days;
        let mut note = match self.fell_back_from {
            // Another branch's note says what the cells compare.
            Some(base) if !only_group => {
                let (names, one) = names(&self.jobs);
                let (verb, them) = if one {
                    ("compares", "it")
                } else {
                    ("compare", "them")
                };
                return format!(
                    "{names} {verb} with {branch}: {} has no runs of {them} in {days} days.",
                    code(base)
                );
            }
            Some(base) => format!(
                "{} has no runs of these jobs in {days} days, so ",
                code(base)
            ),
            None => String::new(),
        };
        let medians: Vec<&str> = [(self.duration, "duration"), (self.queue, "queue time")]
            .into_iter()
            .filter_map(|(compared, value)| compared.then_some(value))
            .collect();
        let compares = match (medians.as_slice(), self.coverage) {
            ([], false) => format!("they compare with {branch}."),
            ([], true) => format!("coverage compares with the latest on {branch}."),
            (medians, true) => format!(
                "{} and coverage compare with {branch}: the median over {days} days and the \
                 latest.",
                medians.join(", ")
            ),
            ([one], false) => {
                format!("{one} compares with the median over {days} days on {branch}.")
            }
            (medians, false) => format!(
                "{} compare with the median over {days} days on {branch}.",
                medians.join(" and ")
            ),
        };
        let lead = !note.is_empty();
        if !medians.is_empty() || self.coverage || lead {
            note.push_str(&compares);
        }
        if !self.too_few_runs.is_empty() {
            if !note.is_empty() {
                note.push(' ');
            }
            let runs = self.min_runs;
            // Some durations already compare: name the ones that do not.
            note.push_str(&if self.duration {
                let (names, one) = names(&self.too_few_runs);
                let them = if one { "it" } else { "them" };
                format!(
                    "Durations of {names} compare once {branch} has {runs} runs of {them} in \
                     {days} days."
                )
            } else {
                format!("Durations compare once {branch} has {runs} runs in {days} days.")
            });
        }
        capitalize(&note)
    }
}

/// The job names as code, joined as `a`, `a and b` or `a, b and c`, and
/// whether there is one.
fn names(jobs: &BTreeSet<&str>) -> (String, bool) {
    let names: Vec<String> = jobs.iter().map(|name| code(name)).collect();
    let joined = match names.as_slice() {
        [] => String::new(),
        [only] => only.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    };
    (joined, names.len() == 1)
}

fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// Groups the failures whose message at least [`MIN_GROUPED_FAILURES`]
/// tests of one job share (ADR-0008), moving the listed ones out of
/// `failures`. A group's count adds up its jobs, as the failed total does.
/// A job's count of a message is the larger of its reported count and its
/// listed failures with it: the report may omit a message, such as one past
/// [`MAX_FAILURE_MESSAGES`] or one from an older writer.
fn group_by_message<'a>(
    jobs: &[JobResult],
    failures: &mut Vec<(&'a JobResult, &'a TestEntry)>,
    name_jobs: bool,
) -> Vec<FailureGroup> {
    // message -> (summed count, largest count in one job, job names)
    let mut totals: BTreeMap<&str, (u64, u64, Vec<&str>)> = BTreeMap::new();
    for job in jobs {
        let Some(tests) = &job.tests else { continue };
        let mut counts: BTreeMap<&str, u64> = BTreeMap::new();
        for message in tests.failures.iter().filter_map(|t| t.message.as_deref()) {
            *counts.entry(message).or_default() += 1;
        }
        for shared in &tests.failure_messages {
            let count = counts.entry(&shared.message).or_default();
            *count = (*count).max(shared.count);
        }
        for (message, count) in counts {
            let (sum, max, names) = totals.entry(message).or_default();
            *sum += count;
            *max = (*max).max(count);
            if !names.contains(&job.job_name.as_str()) {
                names.push(&job.job_name);
            }
        }
    }
    let mut shared: Vec<(&str, u64, Vec<&str>)> = totals
        .into_iter()
        .filter(|(_, (_, max, _))| *max >= MIN_GROUPED_FAILURES)
        .map(|(message, (sum, _, names))| (message, sum, names))
        .collect();
    shared.sort_by_key(|g| std::cmp::Reverse(g.1));

    shared
        .into_iter()
        .map(|(message, count, names)| {
            let (listed, rest): (Vec<_>, Vec<_>) = std::mem::take(failures)
                .into_iter()
                .partition(|(_, entry)| entry.message.as_deref() == Some(message));
            *failures = rest;
            let mut tests = group_by_test(listed.clone(), false, false);
            tests.truncate(GROUPED_TESTS_LISTED);
            let shown = listed
                .iter()
                .filter(|(job, entry)| {
                    tests
                        .iter()
                        .any(|t| t.flag == job.flag && t.name == entry.name)
                })
                .count() as u64;
            FailureGroup {
                message: message.to_owned(),
                count,
                jobs: if name_jobs {
                    names.into_iter().map(str::to_owned).collect()
                } else {
                    Vec::new()
                },
                tests,
                more: count.saturating_sub(shown),
            }
        })
        .collect()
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
                failure_messages: Vec::new(),
            }),
            coverage: Some(LineCoverage {
                covered: 50,
                total: 100,
            }),
            timing: Some(Timing {
                duration_ms: 60_000,
                started_at_ms,
                queue_ms: None,
                cache: Cache::Hit,
                cache_restore_ms: 1_000,
                cache_save_ms: 0,
                slowest_steps: vec![("Run tests".to_owned(), 40_000)],
                url: None,
            }),
            baseline: None,
        }
    }

    fn baseline(duration_ms: Option<u64>, coverage: Option<(u64, u64)>) -> Option<Baseline> {
        Some(Baseline {
            branch: "main".to_owned(),
            window_days: 14,
            duration_ms,
            coverage: coverage.map(|(covered, total)| LineCoverage { covered, total }),
            ..Baseline::default()
        })
    }

    /// `job` compared with `branch`, standing in for `base` when set.
    fn on(
        mut job: JobResult,
        branch: &str,
        base: Option<&str>,
        duration_ms: Option<u64>,
        coverage: Option<(u64, u64)>,
    ) -> JobResult {
        job.baseline = Some(Baseline {
            branch: branch.to_owned(),
            fell_back_from: base.map(Into::into),
            min_runs: duration_ms.is_none().then_some(5),
            ..baseline(duration_ms, coverage).unwrap()
        });
        job
    }

    fn notes(jobs: &[JobResult]) -> Vec<String> {
        summary_view(jobs, None, Columns::default()).baseline_notes
    }

    #[test]
    fn notes_name_only_the_values_the_table_shows() {
        let mut slower = job("a", 1, Some(0));
        slower.baseline = baseline(Some(56_500), Some((52, 100)));
        let shown = |coverage, duration| {
            let columns = Columns {
                coverage,
                duration,
                ..Columns::default()
            };
            summary_view(std::slice::from_ref(&slower), None, columns).baseline_notes
        };
        assert_eq!(
            shown(false, true),
            ["Duration compares with the median over 14 days on `main`."]
        );
        assert_eq!(
            shown(true, false),
            ["Coverage compares with the latest on `main`."]
        );
        assert!(shown(false, false).is_empty());

        // Too few runs for a median: a duration note only.
        let mut new_job = job("b", 1, Some(0));
        new_job.baseline = Some(Baseline {
            duration_ms: None,
            min_runs: Some(5),
            coverage: None,
            ..baseline(None, None).unwrap()
        });
        let hidden = Columns {
            duration: false,
            ..Columns::default()
        };
        assert!(
            summary_view(std::slice::from_ref(&new_job), None, hidden)
                .baseline_notes
                .is_empty()
        );
        assert!(
            !summary_view(&[new_job], None, Columns::default())
                .baseline_notes
                .is_empty()
        );
    }

    #[test]
    fn cells_show_the_change_from_the_baseline() {
        let mut slower = job("a", 1, Some(0));
        slower.baseline = baseline(Some(56_500), Some((52, 100)));
        let mut same = job("b", 1, Some(0));
        same.baseline = baseline(Some(60_000), Some((50, 100)));
        let none = job("c", 1, Some(0));
        let view = summary_view(&[slower, same, none], None, Columns::default());
        assert_eq!(view.rows[0].duration, "1m 00s (+3.5s)");
        assert_eq!(view.rows[0].coverage, "50.0% (50/100, -2.0 pts)");
        assert_eq!(view.rows[1].duration, "1m 00s");
        assert_eq!(view.rows[1].coverage, "50.0% (50/100)");
        assert_eq!(view.rows[2].duration, "1m 00s");
        assert_eq!(
            view.baseline_notes,
            ["Duration and coverage compare with `main`: the median over 14 days and the latest."]
        );
        // The totals compare with nothing.
        let totals = view.totals.unwrap();
        assert_eq!(totals.coverage.as_deref(), Some("50.0% (150/300)"));
        assert_eq!(totals.compute.as_deref(), Some("3m 00s"));
    }

    #[test]
    fn no_change_means_no_note() {
        let mut same = job("a", 1, Some(0));
        same.baseline = baseline(Some(60_000), None);
        let mut uncovered = job("b", 1, Some(0));
        uncovered.coverage = None;
        uncovered.timing = None;
        uncovered.baseline = baseline(Some(1_000), Some((90, 100)));
        let view = summary_view(&[same, uncovered], None, Columns::default());
        assert_eq!(view.rows[1].coverage, "-");
        assert_eq!(view.rows[1].duration, "-");
        assert!(view.baseline_notes.is_empty());

        // A coverage change alone is enough for the note.
        let mut covered = job("a", 1, Some(0));
        covered.baseline = baseline(None, Some((40, 100)));
        let view = summary_view(&[covered], None, Columns::default());
        assert_eq!(view.rows[0].duration, "1m 00s");
        assert_eq!(view.rows[0].coverage, "50.0% (50/100, +10.0 pts)");
        assert_eq!(
            view.baseline_notes,
            ["Coverage compares with the latest on `main`."]
        );
    }

    #[test]
    fn the_note_names_only_the_values_rows_compare() {
        // Coverage equal to the base still compares; the duration change
        // shows the note.
        let both = on(
            job("a", 1, Some(0)),
            "main",
            None,
            Some(50_000),
            Some((50, 100)),
        );
        assert_eq!(
            notes(&[both]),
            ["Duration and coverage compare with `main`: the median over 14 days and the latest."]
        );
        let mut untimed = on(job("a", 1, Some(0)), "main", None, Some(50_000), None);
        untimed.coverage = None;
        assert_eq!(
            notes(&[untimed]),
            ["Duration compares with the median over 14 days on `main`."]
        );
    }

    #[test]
    fn queue_times_are_muted_when_short_and_compare_when_long() {
        let queued = |name, queue_ms: Option<u64>, median: Option<u64>| {
            let mut job = job(name, 1, Some(0));
            job.timing.as_mut().unwrap().queue_ms = queue_ms;
            job.baseline = Some(Baseline {
                queue_ms: median,
                ..baseline(None, None).unwrap()
            });
            job
        };
        let jobs = [
            queued("a", Some(95_000), Some(60_000)),
            queued("b", Some(19_999), Some(60_000)),
            queued("c", Some(20_000), None),
            queued("d", None, Some(60_000)),
        ];
        let view = summary_view(&jobs, None, Columns::default());
        let cells: Vec<Option<&str>> = view.rows.iter().map(|r| r.queue.as_deref()).collect();
        assert_eq!(
            cells,
            [
                Some("1m 35s (+35.0s)"),
                Some("<sub>20.0s</sub>"),
                Some("20.0s"),
                None
            ]
        );
        assert_eq!(
            view.baseline_notes,
            ["Queue time compares with the median over 14 days on `main`."]
        );
        // A short wait compares with nothing, so it needs no note.
        let view = summary_view(&jobs[1..], None, Columns::default());
        assert!(view.baseline_notes.is_empty(), "{:?}", view.baseline_notes);
        let hidden = Columns {
            queue: false,
            ..Columns::default()
        };
        let view = summary_view(&jobs, None, hidden);
        assert!(view.baseline_notes.is_empty(), "{:?}", view.baseline_notes);
    }

    #[test]
    fn the_note_lists_every_value_compared() {
        let mut job = on(
            job("a", 1, Some(0)),
            "main",
            None,
            Some(50_000),
            Some((40, 100)),
        );
        job.timing.as_mut().unwrap().queue_ms = Some(90_000);
        job.baseline.as_mut().unwrap().queue_ms = Some(30_000);
        assert_eq!(
            notes(std::slice::from_ref(&job)),
            [
                "Duration, queue time and coverage compare with `main`: the median over 14 \
                 days and the latest."
            ]
        );
        job.coverage = None;
        assert_eq!(
            notes(&[job]),
            ["Duration and queue time compare with the median over 14 days on `main`."]
        );
    }

    #[test]
    fn the_note_says_when_durations_lack_runs() {
        let few = on(job("a", 1, Some(0)), "release", None, None, Some((40, 100)));
        assert_eq!(
            notes(std::slice::from_ref(&few)),
            [
                "Coverage compares with the latest on `release`. Durations compare once \
                 `release` has 5 runs in 14 days."
            ]
        );
        // Without any change, the missing runs still get the note.
        let mut same = few.clone();
        same.baseline.as_mut().unwrap().coverage = None;
        assert_eq!(
            notes(&[same]),
            ["Durations compare once `release` has 5 runs in 14 days."]
        );
        // Some durations compare: the others are named.
        let timed = on(job("b", 1, Some(0)), "release", None, Some(50_000), None);
        assert_eq!(
            notes(&[few, timed]),
            [
                "Duration and coverage compare with `release`: the median over 14 days and the \
                 latest. Durations of `a` compare once `release` has 5 runs of it in 14 days."
            ]
        );
    }

    #[test]
    fn the_note_says_why_jobs_compare_with_another_branch() {
        let fell_back = |name| {
            on(
                job(name, 1, Some(0)),
                "main",
                Some("hotfix"),
                Some(50_000),
                Some((40, 100)),
            )
        };
        // Every job fell back.
        assert_eq!(
            notes(&[fell_back("a"), fell_back("b")]),
            [
                "`hotfix` has no runs of these jobs in 14 days, so duration and coverage \
                 compare with `main`: the median over 14 days and the latest."
            ]
        );
        let mut no_runs = on(job("a", 1, Some(0)), "main", Some("hotfix"), None, None);
        no_runs.baseline.as_mut().unwrap().coverage = None;
        assert_eq!(
            notes(&[no_runs]),
            [
                "`hotfix` has no runs of these jobs in 14 days, so they compare with `main`. \
                 Durations compare once `main` has 5 runs in 14 days."
            ]
        );
        // Some fell back: the base's note first, then the jobs that did.
        let base = on(job("c", 1, Some(0)), "hotfix", None, Some(50_000), None);
        assert_eq!(
            notes(&[fell_back("b"), base.clone(), fell_back("a")]),
            [
                "Duration compares with the median over 14 days on `hotfix`.",
                "`a` and `b` compare with `main`: `hotfix` has no runs of them in 14 days."
            ]
        );
        let jobs = [fell_back("a"), fell_back("b"), fell_back("d"), base];
        assert_eq!(
            notes(&jobs)[1],
            "`a`, `b` and `d` compare with `main`: `hotfix` has no runs of them in 14 days."
        );
        let one = [
            fell_back("a"),
            on(job("c", 1, Some(0)), "hotfix", None, Some(1), None),
        ];
        assert_eq!(
            notes(&one)[1],
            "`a` compares with `main`: `hotfix` has no runs of it in 14 days."
        );
        assert_eq!(super::names(&BTreeSet::new()), (String::new(), false));
    }

    #[test]
    fn totals_span_the_newest_attempt_and_tests_group_across_jobs() {
        let jobs = [
            job("a", 2, Some(0)),
            job("b", 2, Some(30_000)),
            // An older attempt would stretch the wall time to 1h.
            job("c", 1, Some(3_540_000)),
        ];
        let view = summary_view(&jobs, Some("https://github.com/o/r/"), Columns::default());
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
    fn links_only_https_urls_into_the_repository() {
        let base = Some("https://github.com/o/r");
        let job_url = "https://github.com/o/r/actions/runs/9/job/7";
        assert!(is_repo_link(job_url, base));
        assert!(is_repo_link(job_url, None));
        for url in [
            "",
            "https://github.com/o/r",
            "https://github.com/o/r-fork/actions/runs/9/job/7",
            "https://github.com.evil/o/r/actions/runs/9/job/7",
            "https://evil.test/o/r/actions/runs/9/job/7",
            "javascript:alert(1)",
            "https://github.com/o/r/x) [fake](https://evil.test",
            "https://github.com/o/r/x y",
            "https://github.com/o/r/x>",
            "https://github.com/o/r/\u{e9}",
        ] {
            assert!(!is_repo_link(url, base), "{url}");
        }
        assert!(!is_repo_link(
            "http://github.com/o/r/x",
            Some("http://github.com/o/r")
        ));
        assert!(!is_repo_link("http://evil.test/x", None));

        let mut forged = job("a", 1, Some(1_000));
        forged.timing.as_mut().unwrap().url = Some("https://evil.test/x".to_owned());
        let view = summary_view(std::slice::from_ref(&forged), base, Columns::default());
        assert_eq!(
            view.rows[0].url.as_deref(),
            Some("https://github.com/o/r/actions/runs/9")
        );
        forged.timing.as_mut().unwrap().url = Some("http://evil.test/x".to_owned());
        let view = summary_view(&[forged], None, Columns::default());
        assert_eq!(view.rows[0].url, None);
    }

    #[test]
    fn single_job_without_timing_shows_test_time_and_no_totals() {
        let mut only = job("a", 1, None);
        only.timing = None;
        only.coverage = None;
        only.tests.as_mut().unwrap().duration_ms = 1_500;
        let view = summary_view(&[only], None, Columns::default());
        assert!(view.totals.is_none());
        assert_eq!(view.failed_jobs, 1);
        assert_eq!(view.rows[0].duration, "1.5s (tests)");
        assert_eq!(view.rows[0].coverage, "-");
        assert_eq!(view.rows[0].cache, "-");
        assert!(view.rows[0].url.is_none());
        assert!(view.failures[0].jobs.is_empty());
    }

    #[test]
    fn counts_shared_messages() {
        let mut messages = vec!["b", "a", "b", "once"];
        messages.extend(["c", "c", "d", "d", "e", "e", "f", "f"]);
        let counts: Vec<(String, u64)> = count_messages(messages)
            .into_iter()
            .map(|m| (m.message, m.count))
            .collect();
        let expected = [("b", 2), ("c", 2), ("d", 2), ("e", 2), ("f", 2)];
        assert_eq!(counts, expected.map(|(m, c)| (m.to_owned(), c)));
    }

    #[test]
    fn groups_a_message_shared_across_jobs_by_every_failure() {
        let download = "download failed";
        let shared = || {
            vec![MessageCount {
                message: download.to_owned(),
                count: 30,
            }]
        };
        let mut listed: Vec<(String, &str)> =
            (0..19).map(|i| (format!("t{i}"), download)).collect();
        listed.push(("other".to_owned(), "boom"));
        let jobs = [
            failing("linux", &listed, 31, shared()),
            failing("macos", &listed, 31, shared()),
        ];
        let view = summary_view(&jobs, None, Columns::default());
        assert_eq!(view.failure_groups.len(), 1);
        let group = &view.failure_groups[0];
        assert_eq!((group.message.as_str(), group.count), (download, 60));
        assert_eq!(group.jobs, ["linux", "macos"]);
        let names: Vec<&str> = group.tests.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["t0", "t1", "t2"]);
        assert!(group.tests.iter().all(|t| t.jobs.is_empty()));
        assert_eq!(group.more, 54);
        assert_eq!(view.failures.len(), 1);
        assert_eq!(view.failures[0].name, "other");
        assert_eq!(view.failures[0].jobs, ["linux", "macos"]);
        assert_eq!(view.omitted_failures, 0);

        let md = view.to_document("m").render();
        let bullet = "- **60 tests failed with the same message** in `linux`, `macos` - \
                      `download failed`: `[rust]` `t0`, `[rust]` `t1`, `[rust]` `t2` and 54 more\n\
                      - `[rust]` `other` in `linux`, `macos` - `boom`\n\n";
        assert!(md.contains(bullet), "{md}");
    }

    #[test]
    fn groups_only_when_one_job_has_enough_failures() {
        // One test failing in six jobs keeps its bullet naming them.
        let one = [("breaks".to_owned(), "boom")];
        let jobs: Vec<JobResult> = (0..6)
            .map(|i| failing(&format!("j{i}"), &one, 1, Vec::new()))
            .collect();
        let view = summary_view(&jobs, None, Columns::default());
        assert!(view.failure_groups.is_empty());
        assert_eq!(view.failures[0].jobs.len(), 6);

        let four: Vec<(String, &str)> = (0..4).map(|i| (format!("t{i}"), "boom")).collect();
        let view = summary_view(
            &[failing("a", &four, 4, Vec::new())],
            None,
            Columns::default(),
        );
        assert!(view.failure_groups.is_empty());
        assert_eq!(view.failures.len(), 4);
    }

    #[test]
    fn groups_listed_failures_without_reported_counts() {
        // An older writer reports no counts; the listed failures still group
        // and the rest stay omitted.
        let five: Vec<(String, &str)> = (0..5).map(|i| (format!("t{i}"), "boom")).collect();
        let view = summary_view(
            &[failing("a", &five, 9, Vec::new())],
            None,
            Columns::default(),
        );
        assert_eq!(view.failure_groups.len(), 1);
        let group = &view.failure_groups[0];
        assert_eq!((group.count, group.more), (5, 2));
        assert!(group.jobs.is_empty());
        assert!(view.failures.is_empty());
        assert_eq!(view.omitted_failures, 4);

        // A group with none of its tests listed displays only the count.
        let shared = vec![MessageCount {
            message: "late".to_owned(),
            count: 6,
        }];
        let view = summary_view(&[failing("a", &five, 20, shared)], None, Columns::default());
        let shown: Vec<usize> = view.failure_groups.iter().map(|g| g.tests.len()).collect();
        assert_eq!(shown, [0, 3]);
        let md = view.to_document("m").render();
        assert!(
            md.contains("- **6 tests failed with the same message** - `late`\n"),
            "{md}"
        );
        assert_eq!(view.omitted_failures, 9);
    }

    #[test]
    fn names_a_job_once_for_all_its_flags() {
        let five: Vec<(String, &str)> = (0..5).map(|i| (format!("t{i}"), "boom")).collect();
        let mut ui = failing("a", &five, 5, Vec::new());
        ui.flag = "ui".to_owned();
        let view = summary_view(
            &[failing("a", &five, 5, Vec::new()), ui],
            None,
            Columns::default(),
        );
        assert_eq!(view.failure_groups.len(), 1);
        let group = &view.failure_groups[0];
        assert_eq!((group.count, group.more), (10, 7));
        assert_eq!(group.jobs, ["a"]);
    }

    fn failing(
        name: &str,
        listed: &[(String, &str)],
        failed: u64,
        failure_messages: Vec<MessageCount>,
    ) -> JobResult {
        let mut job = job(name, 1, Some(0));
        let tests = job.tests.as_mut().unwrap();
        tests.failed = failed;
        tests.failures = listed
            .iter()
            .map(|(test, message)| TestEntry {
                message: Some((*message).to_owned()),
                ..entry(test, 0)
            })
            .collect();
        tests.failure_messages = failure_messages;
        job
    }
}
