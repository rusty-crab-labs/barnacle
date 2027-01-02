//! Which rules of `.github/barnacle.yml` fire for a push's jobs. The
//! comment's `when` and the pull request check compare the same way.

use std::time::Duration;

use barnacle_core::config::{Check, Trigger};

use crate::summary::{JobResult, LineCoverage, TestEntry};

/// A rule that fired for one job and flag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub rule: Trigger,
    pub job_name: String,
    pub flag: String,
}

/// The rules that fire for `jobs`, the newest result of each job and flag of
/// one push, whatever each rule's mode: the caller decides which count.
///
/// - Known flaky tests fire no rule: they fail on the base too.
/// - A value without a baseline to compare with fires nothing, except a
///   coverage `target`, which needs none. Leaving out the duration baseline
///   of a job that failed keeps its duration from being compared.
pub fn findings(check: &Check, jobs: &[JobResult]) -> Vec<Finding> {
    let mut found = Vec::new();
    for job in jobs {
        let covers = |rule: &barnacle_core::config::Rule| rule.covers(&job.job_name, &job.flag);
        let mut fired = Vec::new();
        if let Some(tests) = &job.tests {
            if covers(&check.tests) && tests.failed > known_flaky(&tests.failures) {
                fired.push(Trigger::Tests);
            }
            if covers(&check.flaky) && tests.flaky > known_flaky(&tests.flaky_tests) {
                fired.push(Trigger::Flaky);
            }
        }
        let baseline = job.baseline.as_ref();
        if let Some(timing) = job.timing.as_ref().filter(|t| t.duration_ms > 0)
            && let Some(p50) = baseline.and_then(|b| b.duration_ms)
            && covers(&check.duration.rule)
            && check.duration.fires(
                Duration::from_millis(timing.duration_ms),
                Duration::from_millis(p50),
            )
        {
            fired.push(Trigger::Duration);
        }
        if let Some(percent) = job.coverage.and_then(percent)
            && covers(&check.coverage.rule)
            && check.coverage.fires(
                percent,
                baseline.and_then(|b| b.coverage).and_then(self::percent),
            )
        {
            fired.push(Trigger::Coverage);
        }
        found.extend(fired.into_iter().map(|rule| Finding {
            rule,
            job_name: job.job_name.clone(),
            flag: job.flag.clone(),
        }));
    }
    found
}

/// The listed tests that are known flaky. A failure the list leaves out
/// counts as not known flaky, since nothing says it is.
fn known_flaky(tests: &[TestEntry]) -> u64 {
    tests.iter().filter(|t| t.known_flaky.is_some()).count() as u64
}

fn percent(coverage: LineCoverage) -> Option<f64> {
    (coverage.total > 0).then_some(coverage.covered as f64 * 100.0 / coverage.total as f64)
}

#[cfg(test)]
mod tests {
    use barnacle_core::config::{self, Config};

    use super::*;
    use crate::summary::{Baseline, TestResults, Timing};

    #[test]
    fn fires_for_failed_and_new_flaky_tests() {
        let rules = Config::default().rules();
        let tests = |failed, failures, flaky, flaky_tests| TestResults {
            failed,
            failures,
            flaky,
            flaky_tests,
            ..TestResults::default()
        };
        let passing = job("a", |j| j.tests = Some(tests(0, vec![], 0, vec![])));
        assert_eq!(fired(&rules, &passing), []);

        let failed = job("a", |j| {
            j.tests = Some(tests(1, vec![entry("t", false)], 0, vec![]));
        });
        assert_eq!(fired(&rules, &failed), [Trigger::Tests]);

        // Known flaky, whether it failed or passed on retry.
        let known = job("a", |j| {
            j.tests = Some(tests(1, vec![entry("t", true)], 1, vec![entry("u", true)]));
        });
        assert_eq!(fired(&rules, &known), []);

        // Two failed, one listed: the other is not known flaky.
        let omitted = job("a", |j| {
            j.tests = Some(tests(2, vec![entry("t", true)], 1, vec![entry("u", false)]));
        });
        assert_eq!(fired(&rules, &omitted), [Trigger::Tests, Trigger::Flaky]);
    }

    #[test]
    fn compares_duration_and_coverage_with_the_baseline() {
        let rules = Config::default().rules();
        let compared = |duration_ms, covered, base: Option<(u64, u64)>| {
            job("a", move |j| {
                j.timing = Some(Timing {
                    duration_ms,
                    ..timing()
                });
                j.coverage = Some(LineCoverage {
                    covered,
                    total: 1000,
                });
                j.baseline = base.map(|(p50, covered)| Baseline {
                    duration_ms: Some(p50),
                    coverage: Some(LineCoverage {
                        covered,
                        total: 1000,
                    }),
                    ..Baseline::default()
                });
            })
        };
        // 31s and 31% over a 100s p50; a 0.6 point drop.
        assert_eq!(
            fired(&rules, &compared(131_000, 794, Some((100_000, 800)))),
            [Trigger::Duration, Trigger::Coverage]
        );
        assert_eq!(
            fired(&rules, &compared(125_000, 796, Some((100_000, 800)))),
            []
        );
        assert_eq!(fired(&rules, &compared(500_000, 100, None)), []);

        // No duration baseline, as for a job that failed.
        let failed = job("a", |j| {
            j.timing = Some(Timing {
                duration_ms: 500_000,
                ..timing()
            });
            j.baseline = Some(Baseline {
                coverage: Some(LineCoverage {
                    covered: 0,
                    total: 0,
                }),
                ..Baseline::default()
            });
        });
        assert_eq!(fired(&rules, &failed), []);

        let floor = config::parse("check:\n  coverage:\n    target: 80\n")
            .unwrap()
            .rules();
        assert_eq!(
            fired(&floor, &compared(1000, 799, None)),
            [Trigger::Coverage]
        );
    }

    #[test]
    fn narrows_each_rule_to_its_jobs_and_flags() {
        let rules =
            config::parse("check:\n  tests:\n    jobs: [\"test*\"]\n    flags: [\"!e2e\"]\n")
                .unwrap()
                .rules();
        let failing = |name: &str, flag: &str| {
            let mut job = job(name, |j| {
                j.tests = Some(TestResults {
                    failed: 1,
                    ..TestResults::default()
                });
            });
            job.flag = flag.into();
            job
        };
        let jobs = [
            failing("test (ubuntu)", "unit"),
            failing("lint", "unit"),
            failing("test (macos)", "e2e"),
        ];
        assert_eq!(
            findings(&rules, &jobs),
            [Finding {
                rule: Trigger::Tests,
                job_name: "test (ubuntu)".into(),
                flag: "unit".into(),
            }]
        );
    }

    fn fired(check: &Check, job: &JobResult) -> Vec<Trigger> {
        findings(check, std::slice::from_ref(job))
            .into_iter()
            .map(|f| f.rule)
            .collect()
    }

    fn job(name: &str, set: impl FnOnce(&mut JobResult)) -> JobResult {
        let mut job = JobResult {
            job_name: name.into(),
            flag: "default".into(),
            ..JobResult::default()
        };
        set(&mut job);
        job
    }

    fn entry(name: &str, known_flaky: bool) -> TestEntry {
        TestEntry {
            name: name.into(),
            duration_ms: 1,
            message: None,
            known_flaky: known_flaky.then(|| "known flaky".into()),
        }
    }

    fn timing() -> Timing {
        Timing {
            duration_ms: 0,
            started_at_ms: None,
            queue_ms: None,
            cache: crate::format::Cache::Hit,
            cache_restore_ms: 0,
            cache_save_ms: 0,
            slowest_steps: Vec::new(),
            url: None,
        }
    }
}
