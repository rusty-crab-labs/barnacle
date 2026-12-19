//! Extracts job duration, queue wait, slowest steps, and cache signals from
//! GitHub Actions' `GET /repos/{owner}/{repo}/actions/runs/{run_id}/jobs`
//! payload.

use jiff::Timestamp;
use serde::Deserialize;

use crate::model::{CacheStatus, JobTiming, SLOWEST_STEPS, StepTiming};
use crate::{Error, Result};

#[derive(Debug, Default)]
pub struct JobLookup<'a> {
    /// `$RUNNER_NAME` on the current runner; disambiguates matrix jobs.
    pub runner_name: Option<&'a str>,
    /// Display name or `$GITHUB_JOB` id fallback.
    pub job_name: Option<&'a str>,
    /// Explicit cache outcome, overriding the step-name heuristics. Derive it
    /// with [`cache_status_from_inputs`].
    pub cache_override: Option<CacheStatus>,
    /// Reference timestamp used when the job is still `in_progress`.
    pub now: Option<Timestamp>,
}

#[derive(Debug, Deserialize)]
struct JobsResponse {
    jobs: Vec<ApiJob>,
}

#[derive(Debug, Deserialize)]
struct ApiJob {
    name: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    runner_name: Option<String>,
    #[serde(default)]
    html_url: Option<String>,
    #[serde(default)]
    created_at: Option<String>,
    #[serde(default)]
    started_at: Option<String>,
    #[serde(default)]
    completed_at: Option<String>,
    #[serde(default)]
    steps: Vec<ApiStep>,
}

#[derive(Debug, Deserialize)]
struct ApiStep {
    name: String,
    #[serde(default)]
    conclusion: Option<String>,
    #[serde(default)]
    started_at: Option<String>,
    #[serde(default)]
    completed_at: Option<String>,
}

pub fn analyze_jobs_json(payload: &str, lookup: &JobLookup<'_>) -> Result<Option<JobTiming>> {
    let response: JobsResponse = serde_json::from_str(payload)?;
    let Some(job) = select_job(&response.jobs, lookup) else {
        return Ok(None);
    };
    let now = lookup.now.unwrap_or_else(Timestamp::now);
    let timing = build_timing(job, lookup.cache_override, now)?;
    Ok(Some(timing))
}

fn select_job<'a>(jobs: &'a [ApiJob], lookup: &JobLookup<'_>) -> Option<&'a ApiJob> {
    if let Some(runner) = lookup.runner_name.filter(|s| !s.is_empty())
        && let Some(job) = jobs
            .iter()
            .find(|j| j.status == "in_progress" && j.runner_name.as_deref() == Some(runner))
            .or_else(|| {
                jobs.iter()
                    .find(|j| j.runner_name.as_deref() == Some(runner))
            })
    {
        return Some(job);
    }

    let hint = lookup.job_name.filter(|s| !s.is_empty())?;
    if let Some(job) = jobs
        .iter()
        .find(|j| j.status == "in_progress" && j.name == hint)
        .or_else(|| jobs.iter().find(|j| j.name == hint))
    {
        return Some(job);
    }

    let hint_lower = hint.to_ascii_lowercase();
    jobs.iter()
        .find(|j| j.status == "in_progress" && j.name.to_ascii_lowercase().contains(&hint_lower))
        .or_else(|| {
            jobs.iter()
                .find(|j| j.name.to_ascii_lowercase().contains(&hint_lower))
        })
}

/// Derive an explicit cache status from workflow inputs. The restore-key pair
/// from `actions/cache` is the richest signal (it distinguishes a fallback
/// restore from an exact hit); a bare `cache-hit` boolean is next; with
/// neither, `None` leaves the decision to the step-name heuristics.
pub fn cache_status_from_inputs(
    cache_hit: Option<bool>,
    primary_key: Option<&str>,
    matched_key: Option<&str>,
) -> Option<CacheStatus> {
    if let Some(primary) = primary_key.filter(|s| !s.is_empty()) {
        return Some(match matched_key.filter(|s| !s.is_empty()) {
            Some(matched) if matched == primary => CacheStatus::Hit,
            Some(_) => CacheStatus::Partial,
            None => CacheStatus::Miss,
        });
    }
    cache_hit.map(|hit| {
        if hit {
            CacheStatus::Hit
        } else {
            CacheStatus::Miss
        }
    })
}

fn build_timing(
    job: &ApiJob,
    cache_override: Option<CacheStatus>,
    now: Timestamp,
) -> Result<JobTiming> {
    let started = job.started_at.as_deref().map(parse_ts).transpose()?;
    let created = job.created_at.as_deref().map(parse_ts).transpose()?;
    let completed = job.completed_at.as_deref().map(parse_ts).transpose()?;

    let queue_ms = match (created, started) {
        (Some(c), Some(s)) => span_ms(c, s),
        _ => 0,
    };
    let duration_ms = match started {
        Some(s) => span_ms(s, completed.unwrap_or(now)),
        None => 0,
    };

    let mut step_timings = Vec::new();
    let mut cache_restore_ms = 0u64;
    let mut cache_save_ms = 0u64;
    let mut saw_restore_success = false;
    let mut saw_save_success = false;
    let mut saw_save_skipped = false;

    for step in &job.steps {
        let step_ms = match (&step.started_at, &step.completed_at) {
            (Some(s), Some(e)) => span_ms(parse_ts(s)?, parse_ts(e)?),
            _ => 0,
        };
        let lower = step.name.to_ascii_lowercase();
        if lower.contains("cache") {
            let conclusion = step.conclusion.as_deref();
            if is_save_cache_step(&lower) {
                cache_save_ms += step_ms;
                if conclusion == Some("success") {
                    saw_save_success = true;
                } else if conclusion == Some("skipped") {
                    saw_save_skipped = true;
                }
            } else if lower.starts_with("post ") {
                // actions/cache and rust-cache save in their post step.
                cache_save_ms += step_ms;
            } else {
                cache_restore_ms += step_ms;
                if conclusion == Some("success") {
                    saw_restore_success = true;
                }
            }
        }

        if is_boilerplate_step(&step.name) || step_ms == 0 {
            continue;
        }
        if step.conclusion.as_deref() == Some("skipped") {
            continue;
        }
        step_timings.push(StepTiming {
            name: step.name.clone(),
            duration_ms: step_ms,
            conclusion: step.conclusion.clone(),
        });
    }

    step_timings.sort_by(|a, b| {
        b.duration_ms
            .cmp(&a.duration_ms)
            .then_with(|| a.name.cmp(&b.name))
    });
    step_timings.truncate(SLOWEST_STEPS);

    let cache_status = match cache_override {
        Some(status) => status,
        None if saw_save_success => CacheStatus::Miss,
        None if saw_restore_success && saw_save_skipped => CacheStatus::Hit,
        None => CacheStatus::Unknown,
    };

    Ok(JobTiming {
        name: job.name.clone(),
        complete: completed.is_some(),
        duration_ms,
        started_at_ms: started.and_then(|s| u64::try_from(s.as_millisecond()).ok()),
        queue_ms,
        slowest_steps: step_timings,
        cache_status,
        cache_restore_ms,
        cache_save_ms,
        url: job.html_url.clone(),
    })
}

fn is_boilerplate_step(name: &str) -> bool {
    matches!(name, "Set up job" | "Complete job")
}

fn is_save_cache_step(lower_name: &str) -> bool {
    lower_name.contains("save") || lower_name.contains("populate")
}

fn parse_ts(value: &str) -> Result<Timestamp> {
    value
        .parse::<Timestamp>()
        .map_err(|source| Error::Timestamp {
            value: value.to_owned(),
            source,
        })
}

fn span_ms(start: Timestamp, end: Timestamp) -> u64 {
    let millis = end.duration_since(start).as_millis();
    if millis > 0 {
        u64::try_from(millis).unwrap_or(u64::MAX)
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_JOBS: &str = r#"{
      "total_count": 2,
      "jobs": [
        {
          "name": "Quality checks",
          "status": "completed",
          "runner_name": "GitHub Actions 2",
          "created_at": "2026-12-15T00:00:00Z",
          "started_at": "2026-12-15T00:00:05Z",
          "completed_at": "2026-12-15T00:00:25Z",
          "steps": []
        },
        {
          "name": "Run clippy and tests (ubuntu-latest)",
          "status": "in_progress",
          "runner_name": "GitHub Actions 7",
          "html_url": "https://github.com/o/r/actions/runs/42/job/7",
          "created_at": "2026-12-15T00:00:00Z",
          "started_at": "2026-12-15T00:00:04Z",
          "completed_at": null,
          "steps": [
            {
              "name": "Set up job",
              "conclusion": "success",
              "started_at": "2026-12-15T00:00:04Z",
              "completed_at": "2026-12-15T00:00:06Z"
            },
            {
              "name": "Restore Rust cache",
              "conclusion": "success",
              "started_at": "2026-12-15T00:00:06Z",
              "completed_at": "2026-12-15T00:00:09Z"
            },
            {
              "name": "Run clippy",
              "conclusion": "success",
              "started_at": "2026-12-15T00:00:09Z",
              "completed_at": "2026-12-15T00:00:39Z"
            },
            {
              "name": "Run unit tests",
              "conclusion": "success",
              "started_at": "2026-12-15T00:00:39Z",
              "completed_at": "2026-12-15T00:01:04Z"
            },
            {
              "name": "Save Rust cache",
              "conclusion": "skipped",
              "started_at": "2026-12-15T00:01:04Z",
              "completed_at": "2026-12-15T00:01:04Z"
            }
          ]
        }
      ]
    }"#;

    #[test]
    fn matches_by_runner_name_and_computes_timings() {
        let now: Timestamp = "2026-12-15T00:01:14Z".parse().unwrap();
        let timing = analyze_jobs_json(
            SAMPLE_JOBS,
            &JobLookup {
                runner_name: Some("GitHub Actions 7"),
                job_name: Some("test-rust"),
                cache_override: None,
                now: Some(now),
            },
        )
        .unwrap()
        .unwrap();

        assert_eq!(timing.name, "Run clippy and tests (ubuntu-latest)");
        assert_eq!(
            timing.url.as_deref(),
            Some("https://github.com/o/r/actions/runs/42/job/7")
        );
        assert_eq!(timing.queue_ms, 4_000);
        assert_eq!(timing.duration_ms, 70_000);
        assert_eq!(timing.started_at_ms, Some(1_797_292_804_000));
        assert!(!timing.complete, "in-progress job timing is a lower bound");
        assert_eq!(timing.cache_restore_ms, 3_000);
        assert_eq!(timing.cache_save_ms, 0);
        assert_eq!(timing.cache_status, CacheStatus::Hit);
        assert_eq!(timing.slowest_steps.len(), 3);
        assert_eq!(timing.slowest_steps[0].name, "Run clippy");
        assert_eq!(timing.slowest_steps[0].duration_ms, 30_000);
    }

    #[test]
    fn cache_status_derivation_prefers_keys_over_the_boolean() {
        use crate::github_jobs::cache_status_from_inputs as derive;

        // Key pair from actions/cache: richest signal.
        assert_eq!(
            derive(None, Some("k-abc"), Some("k-abc")),
            Some(CacheStatus::Hit)
        );
        assert_eq!(
            derive(None, Some("k-abc"), Some("k-")),
            Some(CacheStatus::Partial)
        );
        assert_eq!(derive(None, Some("k-abc"), None), Some(CacheStatus::Miss));
        assert_eq!(
            derive(None, Some("k-abc"), Some("")),
            Some(CacheStatus::Miss)
        );
        // Keys win even when the boolean disagrees (actions/cache sets
        // cache-hit=false on fallback restores).
        assert_eq!(
            derive(Some(false), Some("k-abc"), Some("k-")),
            Some(CacheStatus::Partial)
        );

        // Boolean only: Swatinem/rust-cache.
        assert_eq!(derive(Some(true), None, None), Some(CacheStatus::Hit));
        assert_eq!(derive(Some(false), Some(""), None), Some(CacheStatus::Miss));

        // Nothing wired: leave it to the heuristics.
        assert_eq!(derive(None, None, None), None);
    }

    #[test]
    fn explicit_cache_override_wins() {
        let now: Timestamp = "2026-12-15T00:01:14Z".parse().unwrap();
        let timing = analyze_jobs_json(
            SAMPLE_JOBS,
            &JobLookup {
                runner_name: None,
                job_name: Some("clippy"),
                cache_override: Some(CacheStatus::Partial),
                now: Some(now),
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(timing.cache_status, CacheStatus::Partial);
    }

    #[test]
    fn detects_save_cache_miss_exact_name_and_missing_jobs() {
        let payload = r#"{
          "jobs": [{
            "name": "Quality checks",
            "status": "completed",
            "created_at": "2026-12-15T00:00:10Z",
            "started_at": "2026-12-15T00:00:05Z",
            "completed_at": "2026-12-15T00:00:25Z",
            "steps": [
              {
                "name": "Restore cache",
                "conclusion": "success",
                "started_at": "2026-12-15T00:00:05Z",
                "completed_at": "2026-12-15T00:00:06Z"
              },
              {
                "name": "Save cache",
                "conclusion": "success",
                "started_at": "2026-12-15T00:00:20Z",
                "completed_at": "2026-12-15T00:00:25Z"
              }
            ]
          }]
        }"#;
        let timing = analyze_jobs_json(
            payload,
            &JobLookup {
                runner_name: Some("nonexistent-runner"),
                job_name: Some("Quality checks"),
                cache_override: None,
                now: None,
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(timing.queue_ms, 0);
        assert_eq!(timing.duration_ms, 20_000);
        assert!(timing.complete);
        assert_eq!(timing.cache_status, CacheStatus::Miss);
        assert_eq!(timing.cache_restore_ms, 1_000);
        assert_eq!(timing.cache_save_ms, 5_000);

        let none = analyze_jobs_json(
            payload,
            &JobLookup {
                runner_name: None,
                job_name: Some("does-not-exist"),
                cache_override: None,
                now: None,
            },
        )
        .unwrap();
        assert!(none.is_none());

        let bad_ts =
            r#"{"jobs":[{"name":"j","status":"in_progress","started_at":"not-a-ts","steps":[]}]}"#;
        assert!(
            analyze_jobs_json(
                bad_ts,
                &JobLookup {
                    job_name: Some("j"),
                    ..JobLookup::default()
                }
            )
            .is_err()
        );
    }
}
