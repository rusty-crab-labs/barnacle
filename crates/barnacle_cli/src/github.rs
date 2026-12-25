//! Thin GitHub REST API client for reading workflow job timings and
//! maintaining a single sticky PR comment.

use std::time::Duration;

use anyhow::{Context, Result, bail};
use barnacle_core::github_jobs::{JobLookup, analyze_jobs_json};
use barnacle_core::model::{JobSummary, JobTiming};
use serde::Deserialize;

use crate::report::{COMMENT_MARKER, extract_summaries, merge_summaries, render_sticky_comment};

const API_VERSION: &str = "2022-11-28";
const USER_AGENT: &str = concat!("barnacle/", env!("CARGO_PKG_VERSION"));
const PER_PAGE: usize = 100;
/// Upper bound on comment pages read per scan, 100 comments each. A scan that
/// stops here without finding the marker never creates a comment, since the
/// marker may sit on a later page.
const MAX_COMMENT_PAGES: usize = 100;
/// Rewrites allowed when a check finds this job's results missing.
const VERIFY_ROUNDS: usize = 3;

pub struct GitHubClient {
    agent: ureq::Agent,
    api_url: String,
    token: String,
    verify_delay: Option<Duration>,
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
    Updated {
        url: String,
    },
    Created {
        url: String,
    },
    Forbidden,
    /// The PR has more comments than one scan reads and none of them holds
    /// the marker.
    TooManyComments,
}

impl UpsertOutcome {
    fn wrote(&self) -> bool {
        matches!(self, Self::Updated { .. } | Self::Created { .. })
    }
}

/// Marker comments of a PR, and whether every comment page was read.
struct MarkerScan {
    comments: Vec<IssueComment>,
    complete: bool,
}

impl GitHubClient {
    pub fn new(api_url: impl Into<String>, token: impl Into<String>) -> Self {
        Self {
            agent: ureq::Agent::new_with_defaults(),
            api_url: api_url.into().trim_end_matches('/').to_owned(),
            token: token.into(),
            verify_delay: None,
        }
    }

    /// After writing the sticky comment, wait `delay`, read it back, and
    /// write again if a concurrent job's write dropped these results.
    /// GitHub rejects conditional comment updates, so a job cannot detect
    /// the overwrite while it writes; it can only check afterwards.
    #[must_use]
    pub fn with_comment_verify(mut self, delay: Duration) -> Self {
        self.verify_delay = Some(delay);
        self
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
        let existing = self.list_marker_comments(repo, pr_number)?;
        let mut prior_jobs = Vec::new();
        for comment in &existing.comments {
            prior_jobs.extend(extract_summaries(&comment.body));
        }

        let merged = merge_summaries(prior_jobs, incoming.clone());
        let body = render_sticky_comment(&merged, repo_url);
        let outcome = self.write_comment(repo, pr_number, &existing, &body)?;
        if outcome.wrote()
            && let Some(delay) = self.verify_delay
        {
            self.verify_comment(repo, pr_number, &incoming, repo_url, delay)?;
        }
        Ok(outcome)
    }

    fn write_comment(
        &self,
        repo: &str,
        pr_number: u64,
        existing: &MarkerScan,
        body: &str,
    ) -> Result<UpsertOutcome> {
        match existing.comments.split_first() {
            Some((primary, duplicates)) => {
                let patch_url = format!(
                    "{}/repos/{repo}/issues/comments/{}",
                    self.api_url, primary.id
                );
                let updated = match self.send_comment_body(CommentMethod::Patch, &patch_url, body) {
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
            None if !existing.complete => Ok(UpsertOutcome::TooManyComments),
            None => {
                let post_url = format!("{}/repos/{repo}/issues/{pr_number}/comments", self.api_url);
                let created = match self.send_comment_body(CommentMethod::Post, &post_url, body) {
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

    /// Re-adds any of `ours` that a concurrent write dropped. Stops when a
    /// job from another commit appears: a newer push owns the comment.
    fn verify_comment(
        &self,
        repo: &str,
        pr_number: u64,
        ours: &[JobSummary],
        repo_url: Option<&str>,
        delay: Duration,
    ) -> Result<()> {
        let head_sha = ours.iter().find_map(|j| j.head_sha.as_deref());
        for _ in 0..VERIFY_ROUNDS {
            std::thread::sleep(delay);
            let comments = self.list_marker_comments(repo, pr_number)?;
            let stored: Vec<JobSummary> = comments
                .comments
                .iter()
                .flat_map(|c| extract_summaries(&c.body))
                .collect();
            if stored
                .iter()
                .any(|j| j.head_sha.is_some() && j.head_sha.as_deref() != head_sha)
            {
                return Ok(());
            }
            let missing: Vec<JobSummary> = ours
                .iter()
                .filter(|job| !stored.iter().any(|s| supersedes(s, job)))
                .cloned()
                .collect();
            if missing.is_empty() {
                return Ok(());
            }
            let merged = merge_summaries(stored, missing);
            let body = render_sticky_comment(&merged, repo_url);
            if !self
                .write_comment(repo, pr_number, &comments, &body)?
                .wrote()
            {
                return Ok(());
            }
        }
        Ok(())
    }

    fn list_marker_comments(&self, repo: &str, pr_number: u64) -> Result<MarkerScan> {
        let mut matches = Vec::new();
        for page in 1..=MAX_COMMENT_PAGES {
            let url = format!(
                "{}/repos/{repo}/issues/{pr_number}/comments?per_page={PER_PAGE}&page={page}",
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
            if count < PER_PAGE {
                return Ok(MarkerScan {
                    comments: matches,
                    complete: true,
                });
            }
        }
        Ok(MarkerScan {
            comments: matches,
            complete: false,
        })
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

/// True when `stored` holds `ours`, or a later run or attempt of the same job.
fn supersedes(stored: &JobSummary, ours: &JobSummary) -> bool {
    stored.key == ours.key && (stored.run_id, stored.run_attempt) >= (ours.run_id, ours.run_attempt)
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
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    #[test]
    fn verify_restores_results_dropped_by_a_concurrent_write() {
        let mock = MockComments::start(&[job("ubuntu", 1)]);
        // Another job read the comment before this job wrote, then wrote
        // without this job's results.
        mock.clobber_after_patch(&[job("ubuntu", 1), job("macos", 1)]);

        let outcome = mock
            .client()
            .upsert_sticky_comment("o/r", 1, vec![job("coverage", 1)], None)
            .unwrap();

        assert!(matches!(outcome, UpsertOutcome::Updated { .. }));
        assert_eq!(mock.patches(), 2);
        assert_eq!(mock.keys(), ["coverage", "macos", "ubuntu"]);
    }

    #[test]
    fn verify_gives_up_after_its_rounds() {
        let mock = MockComments::start(&[]);
        mock.clobber_after_every_patch(&[job("ubuntu", 1)]);
        mock.client()
            .upsert_sticky_comment("o/r", 1, vec![job("coverage", 1)], None)
            .unwrap();
        assert_eq!(mock.patches(), 1 + VERIFY_ROUNDS);
    }

    #[test]
    fn verify_stops_when_the_rewrite_is_forbidden() {
        let mock = MockComments::start(&[]);
        mock.clobber_after_every_patch(&[job("ubuntu", 1)]);
        mock.forbid_after_patches(1);
        mock.client()
            .upsert_sticky_comment("o/r", 1, vec![job("coverage", 1)], None)
            .unwrap();
        assert_eq!(mock.patches(), 1);
    }

    #[test]
    fn verify_writes_once_when_results_are_kept() {
        let mock = MockComments::start(&[job("ubuntu", 1)]);
        mock.client()
            .upsert_sticky_comment("o/r", 1, vec![job("coverage", 1)], None)
            .unwrap();
        assert_eq!(mock.patches(), 1);
        assert_eq!(mock.keys(), ["coverage", "ubuntu"]);
    }

    #[test]
    fn verify_accepts_a_newer_attempt_of_the_same_job() {
        let mock = MockComments::start(&[]);
        mock.clobber_after_patch(&[job("coverage", 2)]);
        mock.client()
            .upsert_sticky_comment("o/r", 1, vec![job("coverage", 1)], None)
            .unwrap();
        assert_eq!(mock.patches(), 1);
    }

    #[test]
    fn verify_leaves_the_comment_to_a_newer_commit() {
        let mock = MockComments::start(&[]);
        let mut newer = job("ubuntu", 1);
        newer.head_sha = Some("newer".to_owned());
        mock.clobber_after_patch(&[newer]);
        mock.client()
            .upsert_sticky_comment("o/r", 1, vec![job("coverage", 1)], None)
            .unwrap();
        assert_eq!(mock.patches(), 1);
        assert_eq!(mock.keys(), ["ubuntu"]);
    }

    #[test]
    fn finds_the_comment_past_the_fifth_page() {
        let mock = MockComments::start(&[job("ubuntu", 1)]);
        mock.prepend_comments(550);
        let outcome = mock
            .client()
            .upsert_sticky_comment("o/r", 1, vec![job("coverage", 1)], None)
            .unwrap();
        assert!(matches!(outcome, UpsertOutcome::Updated { .. }));
        assert_eq!(mock.posts(), 0);
        assert_eq!(mock.keys(), ["coverage", "ubuntu"]);
    }

    #[test]
    fn creates_the_comment_after_reading_every_page() {
        let mock = MockComments::start_empty();
        mock.prepend_comments(250);
        let outcome = mock
            .client()
            .upsert_sticky_comment("o/r", 1, vec![job("coverage", 1)], None)
            .unwrap();
        assert!(matches!(outcome, UpsertOutcome::Created { .. }));
        assert_eq!(mock.posts(), 1);
        assert_eq!(mock.keys(), ["coverage"]);
    }

    #[test]
    fn does_not_create_a_comment_when_pages_remain_unread() {
        let mock = MockComments::start(&[job("ubuntu", 1)]);
        mock.prepend_comments(MAX_COMMENT_PAGES * PER_PAGE);
        let outcome = mock
            .client()
            .upsert_sticky_comment("o/r", 1, vec![job("coverage", 1)], None)
            .unwrap();
        assert_eq!(outcome, UpsertOutcome::TooManyComments);
        assert_eq!(mock.posts(), 0);
        assert_eq!(mock.patches(), 0);
    }

    #[test]
    fn supersedes_compares_run_then_attempt() {
        let ours = job("rust", 2);
        assert!(supersedes(&job("rust", 2), &ours));
        assert!(supersedes(&job("rust", 3), &ours));
        assert!(!supersedes(&job("rust", 1), &ours));
        assert!(!supersedes(&job("go", 2), &ours));
        let mut later_run = job("rust", 1);
        later_run.run_id = Some(2);
        assert!(supersedes(&later_run, &ours));
    }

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

    fn job(flag: &str, attempt: u32) -> JobSummary {
        let mut job = JobSummary::new(flag, flag);
        job.head_sha = Some("abc".to_owned());
        job.run_id = Some(1);
        job.run_attempt = Some(attempt);
        job
    }

    /// One sticky comment (id 1) behind a minimal GitHub comments API.
    struct MockComments {
        url: String,
        state: Arc<Mutex<MockState>>,
    }

    #[derive(Default)]
    struct MockState {
        /// `None` until the sticky comment exists.
        body: Option<String>,
        /// Comments without the marker, listed before the sticky comment.
        others: usize,
        patches: usize,
        posts: usize,
        clobber: Option<String>,
        clobber_always: bool,
        forbid_after: Option<usize>,
    }

    impl MockComments {
        fn start(jobs: &[JobSummary]) -> Self {
            Self::serve(MockState {
                body: Some(render_sticky_comment(jobs, None)),
                ..MockState::default()
            })
        }

        fn start_empty() -> Self {
            Self::serve(MockState::default())
        }

        fn serve(state: MockState) -> Self {
            let state = Arc::new(Mutex::new(state));
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let shared = Arc::clone(&state);
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    handle(stream.unwrap(), &shared);
                }
            });
            Self { url, state }
        }

        fn client(&self) -> GitHubClient {
            GitHubClient::new(&self.url, "token").with_comment_verify(Duration::ZERO)
        }

        /// The next comment read after this job's write returns `jobs`.
        fn clobber_after_patch(&self, jobs: &[JobSummary]) {
            self.state.lock().unwrap().clobber = Some(render_sticky_comment(jobs, None));
        }

        /// Every comment read after a write returns `jobs`.
        fn clobber_after_every_patch(&self, jobs: &[JobSummary]) {
            self.clobber_after_patch(jobs);
            self.state.lock().unwrap().clobber_always = true;
        }

        /// Writes after the first `count` get HTTP 403.
        fn forbid_after_patches(&self, count: usize) {
            self.state.lock().unwrap().forbid_after = Some(count);
        }

        fn prepend_comments(&self, count: usize) {
            self.state.lock().unwrap().others = count;
        }

        fn patches(&self) -> usize {
            self.state.lock().unwrap().patches
        }

        fn posts(&self) -> usize {
            self.state.lock().unwrap().posts
        }

        fn keys(&self) -> Vec<String> {
            let body = self.state.lock().unwrap().body.clone().unwrap_or_default();
            extract_summaries(&body)
                .into_iter()
                .map(|j| j.flag)
                .collect()
        }
    }

    fn handle(stream: std::net::TcpStream, state: &Mutex<MockState>) {
        let mut reader = BufReader::new(stream);
        let mut request_line = String::new();
        reader.read_line(&mut request_line).unwrap();
        let mut length = 0;
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            if line == "\r\n" {
                break;
            }
            if let Some((name, value)) = line.split_once(':')
                && name.eq_ignore_ascii_case("content-length")
            {
                length = value.trim().parse().unwrap();
            }
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body).unwrap();

        let mut st = state.lock().unwrap();
        let forbidden = request_line.starts_with("PATCH")
            && st.forbid_after.is_some_and(|limit| st.patches >= limit);
        if forbidden {
            drop(st);
            let mut stream = reader.into_inner();
            write!(
                stream,
                "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )
            .unwrap();
            return;
        }
        let write = request_line.starts_with("PATCH") || request_line.starts_with("POST");
        if write {
            let sent: serde_json::Value = serde_json::from_slice(&body).unwrap();
            st.body = Some(sent["body"].as_str().unwrap().to_owned());
            if request_line.starts_with("PATCH") {
                st.patches += 1;
            } else {
                st.posts += 1;
            }
        } else if st.patches > 0
            && let Some(clobbered) = st.clobber.clone()
        {
            st.body = Some(clobbered);
            if !st.clobber_always {
                st.clobber = None;
            }
        }
        let comment = |id: usize, body: &str| serde_json::json!({ "id": id, "body": body, "html_url": "https://x" });
        let reply = if write {
            comment(1, st.body.as_deref().unwrap()).to_string()
        } else {
            let page: usize = request_line
                .split_once("&page=")
                .and_then(|(_, rest)| rest.split(' ').next()?.parse().ok())
                .unwrap();
            let total = st.others + usize::from(st.body.is_some());
            let items: Vec<serde_json::Value> = ((page - 1) * PER_PAGE..total.min(page * PER_PAGE))
                .map(|i| match st.body.as_deref() {
                    Some(body) if i == st.others => comment(1, body),
                    _ => comment(i + 2, "other"),
                })
                .collect();
            serde_json::Value::from(items).to_string()
        };
        drop(st);
        let mut stream = reader.into_inner();
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
            reply.len()
        )
        .unwrap();
    }
}
