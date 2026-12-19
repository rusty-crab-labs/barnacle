//! Thin GitHub REST API client for reading workflow job timings and
//! maintaining a single sticky PR comment.

use anyhow::{Context, Result, bail};
use barnacle_core::github_jobs::{JobLookup, analyze_jobs_json};
use barnacle_core::model::{JobSummary, JobTiming};
use serde::Deserialize;

use crate::report::{COMMENT_MARKER, extract_summaries, merge_summaries, render_sticky_comment};

const API_VERSION: &str = "2022-11-28";
const USER_AGENT: &str = concat!("barnacle/", env!("CARGO_PKG_VERSION"));
const MAX_COMMENT_PAGES: usize = 5;

pub struct GitHubClient {
    agent: ureq::Agent,
    api_url: String,
    token: String,
}

#[derive(Debug, Deserialize)]
struct IssueComment {
    id: u64,
    #[serde(default)]
    body: String,
    #[serde(default)]
    html_url: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum UpsertOutcome {
    Updated { url: String },
    Created { url: String },
    Forbidden,
}

impl GitHubClient {
    pub fn new(api_url: impl Into<String>, token: impl Into<String>) -> Self {
        Self {
            agent: ureq::Agent::new_with_defaults(),
            api_url: api_url.into().trim_end_matches('/').to_owned(),
            token: token.into(),
        }
    }

    pub fn fetch_job_timing(
        &self,
        repo: &str,
        run_id: u64,
        lookup: &JobLookup<'_>,
    ) -> Result<Option<JobTiming>> {
        let payload = self.fetch_jobs_payload(repo, run_id)?;
        analyze_jobs_json(&payload, lookup).context("failed to parse GitHub jobs payload")
    }

    /// Raw jobs payload for a workflow run, so callers can resolve several
    /// jobs from one request.
    pub fn fetch_jobs_payload(&self, repo: &str, run_id: u64) -> Result<String> {
        let url = format!(
            "{}/repos/{repo}/actions/runs/{run_id}/jobs?per_page=100",
            self.api_url
        );
        self.get_text(&url)
    }

    /// Upserts the sticky PR comment, merging any job summaries already stored
    /// in existing marker comments (and cleaning up duplicates if two parallel
    /// jobs raced on initial creation).
    pub fn upsert_sticky_comment(
        &self,
        repo: &str,
        pr_number: u64,
        incoming: Vec<JobSummary>,
        repo_url: Option<&str>,
    ) -> Result<UpsertOutcome> {
        let existing_comments = self.list_marker_comments(repo, pr_number)?;
        let mut prior_jobs = Vec::new();
        for comment in &existing_comments {
            prior_jobs.extend(extract_summaries(&comment.body));
        }

        let merged = merge_summaries(prior_jobs, incoming);
        let body = render_sticky_comment(&merged, repo_url);

        match existing_comments.split_first() {
            Some((primary, duplicates)) => {
                let patch_url = format!(
                    "{}/repos/{repo}/issues/comments/{}",
                    self.api_url, primary.id
                );
                let updated = match self.send_comment_body(CommentMethod::Patch, &patch_url, &body)
                {
                    Ok(comment) => comment,
                    Err(err) if is_forbidden(&err) => return Ok(UpsertOutcome::Forbidden),
                    Err(err) => return Err(err),
                };
                for dup in duplicates {
                    let del_url =
                        format!("{}/repos/{repo}/issues/comments/{}", self.api_url, dup.id);
                    let _ = self.delete(&del_url);
                }
                Ok(UpsertOutcome::Updated {
                    url: updated.html_url,
                })
            }
            None => {
                let post_url = format!("{}/repos/{repo}/issues/{pr_number}/comments", self.api_url);
                let created = match self.send_comment_body(CommentMethod::Post, &post_url, &body) {
                    Ok(comment) => comment,
                    Err(err) if is_forbidden(&err) => return Ok(UpsertOutcome::Forbidden),
                    Err(err) => return Err(err),
                };
                Ok(UpsertOutcome::Created {
                    url: created.html_url,
                })
            }
        }
    }

    fn list_marker_comments(&self, repo: &str, pr_number: u64) -> Result<Vec<IssueComment>> {
        let mut matches = Vec::new();
        for page in 1..=MAX_COMMENT_PAGES {
            let url = format!(
                "{}/repos/{repo}/issues/{pr_number}/comments?per_page=100&page={page}",
                self.api_url
            );
            let text = self.get_text(&url)?;
            let page_items: Vec<IssueComment> =
                serde_json::from_str(&text).context("invalid GitHub comments response")?;
            let count = page_items.len();
            for item in page_items {
                if item.body.contains(COMMENT_MARKER) {
                    matches.push(item);
                }
            }
            if count < 100 {
                break;
            }
        }
        Ok(matches)
    }

    fn get_text(&self, url: &str) -> Result<String> {
        let mut resp = self
            .agent
            .get(url)
            .header("Accept", "application/vnd.github+json")
            .header("Authorization", &format!("Bearer {}", self.token))
            .header("User-Agent", USER_AGENT)
            .header("X-GitHub-Api-Version", API_VERSION)
            .call()
            .with_context(|| format!("GET {url} failed"))?;
        resp.body_mut()
            .read_to_string()
            .with_context(|| format!("failed reading response body from {url}"))
    }

    fn send_comment_body(
        &self,
        method: CommentMethod,
        url: &str,
        body: &str,
    ) -> Result<IssueComment> {
        let payload = serde_json::json!({ "body": body });
        let mut resp = match method {
            CommentMethod::Post => self
                .agent
                .post(url)
                .header("Accept", "application/vnd.github+json")
                .header("Authorization", &format!("Bearer {}", self.token))
                .header("User-Agent", USER_AGENT)
                .header("X-GitHub-Api-Version", API_VERSION)
                .send_json(&payload)?,
            CommentMethod::Patch => self
                .agent
                .patch(url)
                .header("Accept", "application/vnd.github+json")
                .header("Authorization", &format!("Bearer {}", self.token))
                .header("User-Agent", USER_AGENT)
                .header("X-GitHub-Api-Version", API_VERSION)
                .send_json(&payload)?,
        };
        let text = resp.body_mut().read_to_string()?;
        let parsed: IssueComment =
            serde_json::from_str(&text).context("invalid GitHub comment response")?;
        if parsed.id == 0 {
            bail!("GitHub comment response missing id");
        }
        Ok(parsed)
    }

    fn delete(&self, url: &str) -> Result<()> {
        let _ = self
            .agent
            .delete(url)
            .header("Accept", "application/vnd.github+json")
            .header("Authorization", &format!("Bearer {}", self.token))
            .header("User-Agent", USER_AGENT)
            .header("X-GitHub-Api-Version", API_VERSION)
            .call()?;
        Ok(())
    }
}

#[derive(Clone, Copy)]
enum CommentMethod {
    Post,
    Patch,
}

/// True when the error chain contains a 403/404 from the GitHub API. For a
/// comment write that means a missing `pull-requests: write`; for the jobs API
/// it means a missing `actions: read`.
pub(crate) fn is_forbidden(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        matches!(
            cause.downcast_ref::<ureq::Error>(),
            Some(ureq::Error::StatusCode(403 | 404))
        )
    })
}

/// Resolves the pull request number from explicit CLI input, the GitHub Actions
/// event payload (`$GITHUB_EVENT_PATH`), or `refs/pull/<n>/...` in `$GITHUB_REF`.
pub fn detect_pr_number(
    explicit: Option<u64>,
    event_path: Option<&str>,
    github_ref: Option<&str>,
) -> Option<u64> {
    if explicit.is_some() {
        return explicit;
    }
    if let Some(path) = event_path.filter(|p| !p.is_empty())
        && let Ok(contents) = std::fs::read_to_string(path)
        && let Some(pr) = pr_from_event_json(&contents)
    {
        return Some(pr);
    }
    github_ref.and_then(pr_from_ref)
}

fn pr_from_event_json(contents: &str) -> Option<u64> {
    let val: serde_json::Value = serde_json::from_str(contents).ok()?;
    val.pointer("/pull_request/number")
        .and_then(serde_json::Value::as_u64)
        .or_else(|| {
            // `issue_comment` events on a PR include `issue.pull_request` + `issue.number`.
            val.pointer("/issue/pull_request")?;
            val.pointer("/issue/number")
                .and_then(serde_json::Value::as_u64)
        })
}

fn pr_from_ref(git_ref: &str) -> Option<u64> {
    let rest = git_ref.strip_prefix("refs/pull/")?;
    let (num, _) = rest.split_once('/')?;
    num.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_pr_number_from_explicit_event_file_and_ref() {
        assert_eq!(detect_pr_number(Some(9), None, None), Some(9));

        let path =
            std::env::temp_dir().join(format!("barnacle-pr-event-{}.json", std::process::id()));
        std::fs::write(&path, r#"{"pull_request":{"number":42}}"#).unwrap();
        assert_eq!(
            detect_pr_number(None, path.to_str(), Some("refs/heads/main")),
            Some(42)
        );
        let _ = std::fs::remove_file(&path);

        assert_eq!(
            detect_pr_number(
                None,
                Some("/nonexistent/event.json"),
                Some("refs/pull/108/merge")
            ),
            Some(108)
        );
        assert_eq!(
            pr_from_event_json(r#"{"issue":{"number":17,"pull_request":{}}}"#),
            Some(17)
        );
        assert_eq!(pr_from_event_json(r#"{"issue":{"number":17}}"#), None);
        assert_eq!(detect_pr_number(None, None, Some("refs/heads/main")), None);
    }
}
