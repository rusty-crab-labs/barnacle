//! Thin GitHub REST API client for reading workflow job timings and
//! maintaining a single sticky PR comment.

use std::time::Duration;

use anyhow::{Context, Result, bail};
use barnacle_core::github_jobs::{JobLookup, analyze_jobs_json};
use barnacle_core::model::{JobSummary, JobTiming};
use serde::Deserialize;

use crate::report::{
    COMMENT_MARKER, Layout, extract_summaries, merge_summaries, render_sticky_comment,
};
use crate::retry::{self, Failure, Policy};

const API_VERSION: &str = "2022-11-28";
const USER_AGENT: &str = concat!("barnacle/", env!("CARGO_PKG_VERSION"));
const PER_PAGE: usize = 100;
/// Upper bound on comment pages read per scan, 100 comments each. A scan that
/// stops here without finding the marker never creates a comment, since the
/// marker may sit on a later page.
const MAX_COMMENT_PAGES: usize = 100;
/// Rewrites allowed when a check finds this job's results missing.
const VERIFY_ROUNDS: usize = 3;
/// GitHub documents a wait of at least a minute after a secondary rate
/// limit that names no wait. A longer named wait fails the request instead,
/// so one call adds at most a few minutes to the job.
/// The user ID of `github-actions[bot]`, the author of comments written with
/// `GITHUB_TOKEN`. Assumed when the token's own user cannot be read.
const ACTIONS_BOT_ID: u64 = 41_898_282;
const VIEWER_QUERY: &str = "query { viewer { databaseId } }";
const RETRY: Policy = Policy {
    max_retries: 3,
    backoff: Duration::from_secs(1),
    max_wait: Duration::from_secs(60),
};

pub struct GitHubClient {
    agent: ureq::Agent,
    api_url: String,
    token: String,
    verify_delay: Option<Duration>,
    retry: Policy,
    layout: Layout,
    /// Whether a PR without the comment gets one; an existing one is
    /// always updated, so it never shows results a later push fixed.
    create: bool,
}

/// A GitHub API request that failed and is not retried further.
#[derive(Debug)]
pub(crate) enum RequestError {
    Status(u16),
    RateLimited { status: u16, wait: Duration },
    Transport(ureq::Error),
}

impl std::fmt::Display for RequestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Status(status) => write!(f, "HTTP {status}"),
            Self::RateLimited { status, wait } => write!(
                f,
                "HTTP {status}: GitHub API rate limit, retry in {}s",
                wait.as_secs()
            ),
            Self::Transport(err) => err.fmt(f),
        }
    }
}

impl std::error::Error for RequestError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Transport(err) => Some(err),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Method {
    Get,
    Post,
    /// A POST that changes nothing, such as a GraphQL query, so it is
    /// retried like a GET.
    Query,
    Patch,
    Delete,
}

impl Method {
    fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post | Self::Query => "POST",
            Self::Patch => "PATCH",
            Self::Delete => "DELETE",
        }
    }
}

#[derive(Debug, Deserialize)]
struct IssueComment {
    id: u64,
    #[serde(default)]
    body: String,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    user: Option<CommentUser>,
}

impl IssueComment {
    fn by(&self, author: u64) -> bool {
        self.user.as_ref().is_some_and(|u| u.id == author)
    }
}

#[derive(Debug, Deserialize)]
struct CommentUser {
    id: u64,
}

#[derive(Deserialize)]
struct ViewerResponse {
    data: Option<ViewerData>,
}

#[derive(Deserialize)]
struct ViewerData {
    viewer: Option<Viewer>,
}

#[derive(Deserialize)]
struct Viewer {
    #[serde(rename = "databaseId")]
    database_id: Option<u64>,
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
    /// The PR has no comment, and the config's `when` does not create one.
    NotCreated,
}

impl UpsertOutcome {
    fn wrote(&self) -> bool {
        matches!(self, Self::Updated { .. } | Self::Created { .. })
    }
}

/// Marker comments of a PR by the token's user, and whether every comment
/// page was read.
struct MarkerScan {
    comments: Vec<IssueComment>,
    complete: bool,
}

impl GitHubClient {
    pub fn new(api_url: impl Into<String>, token: impl Into<String>) -> Self {
        // Read error responses: their headers say how long to wait.
        let agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .build()
            .into();
        Self {
            agent,
            api_url: api_url.into().trim_end_matches('/').to_owned(),
            token: token.into(),
            verify_delay: None,
            retry: RETRY,
            layout: Layout::default(),
            create: true,
        }
    }

    /// Sets the first backoff after a transient failure and the longest
    /// wait before a retry.
    #[cfg(test)]
    fn with_retry(mut self, backoff: Duration, max_wait: Duration) -> Self {
        self.retry.backoff = backoff;
        self.retry.max_wait = max_wait;
        self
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

    pub fn with_comment_layout(mut self, layout: Layout, create: bool) -> Self {
        self.layout = layout;
        self.create = create;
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
        self.request(Method::Get, &url, None)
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
        // Anyone can post the marker, so only comments by the token's user
        // are read, edited or deleted.
        let author = self.token_user_id();
        let existing = self.list_marker_comments(repo, pr_number, author)?;
        let mut prior_jobs = Vec::new();
        for comment in &existing.comments {
            prior_jobs.extend(extract_summaries(&comment.body));
        }

        let merged = merge_summaries(prior_jobs, incoming.clone());
        let body = render_sticky_comment(&merged, repo_url, &self.layout);
        let outcome = self.write_comment(repo, pr_number, author, &existing, &body)?;
        if outcome.wrote()
            && let Some(delay) = self.verify_delay
        {
            self.verify_comment(repo, pr_number, author, &incoming, repo_url, delay)?;
        }
        Ok(outcome)
    }

    fn write_comment(
        &self,
        repo: &str,
        pr_number: u64,
        author: u64,
        existing: &MarkerScan,
        body: &str,
    ) -> Result<UpsertOutcome> {
        let post_url = format!("{}/repos/{repo}/issues/{pr_number}/comments", self.api_url);
        let mut relisted;
        let mut scan = existing;
        let mut attempt = 0;
        loop {
            if let Some((primary, duplicates)) = scan.comments.split_first() {
                return self.update_comment(repo, primary, duplicates, body);
            }
            if !scan.complete {
                return Ok(UpsertOutcome::TooManyComments);
            }
            if !self.create {
                return Ok(UpsertOutcome::NotCreated);
            }
            match self.send_comment_body(Method::Post, &post_url, body) {
                Ok(created) => {
                    return Ok(UpsertOutcome::Created {
                        url: created.html_url,
                    });
                }
                Err(err) if is_forbidden(&err) => return Ok(UpsertOutcome::Forbidden),
                // GitHub may have created the comment before the failure, so
                // list the comments again instead of posting blindly.
                Err(err) if is_transient(&err) => {
                    let Some(wait) = self.retry.retry_wait(Failure::Transient, attempt) else {
                        return Err(err);
                    };
                    std::thread::sleep(wait);
                    attempt += 1;
                    relisted = self.list_marker_comments(repo, pr_number, author)?;
                    scan = &relisted;
                }
                Err(err) => return Err(err),
            }
        }
    }

    /// Writes `body` to `primary` and deletes the duplicates.
    fn update_comment(
        &self,
        repo: &str,
        primary: &IssueComment,
        duplicates: &[IssueComment],
        body: &str,
    ) -> Result<UpsertOutcome> {
        let patch_url = format!(
            "{}/repos/{repo}/issues/comments/{}",
            self.api_url, primary.id
        );
        let updated = match self.send_comment_body(Method::Patch, &patch_url, body) {
            Ok(comment) => comment,
            Err(err) if is_forbidden(&err) => return Ok(UpsertOutcome::Forbidden),
            Err(err) => return Err(err),
        };
        for dup in duplicates {
            let del_url = format!("{}/repos/{repo}/issues/comments/{}", self.api_url, dup.id);
            let _ = self.request(Method::Delete, &del_url, None);
        }
        Ok(UpsertOutcome::Updated {
            url: updated.html_url,
        })
    }

    /// Re-adds any of `ours` that a concurrent write dropped. Stops when a
    /// job from another commit appears: a newer push owns the comment.
    fn verify_comment(
        &self,
        repo: &str,
        pr_number: u64,
        author: u64,
        ours: &[JobSummary],
        repo_url: Option<&str>,
        delay: Duration,
    ) -> Result<()> {
        let head_sha = ours.iter().find_map(|j| j.head_sha.as_deref());
        for _ in 0..VERIFY_ROUNDS {
            std::thread::sleep(delay);
            let comments = self.list_marker_comments(repo, pr_number, author)?;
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
            let body = render_sticky_comment(&merged, repo_url, &self.layout);
            if !self
                .write_comment(repo, pr_number, author, &comments, &body)?
                .wrote()
            {
                return Ok(());
            }
        }
        Ok(())
    }

    /// The user ID the token writes comments as. REST `GET /user` rejects
    /// App installation tokens such as `GITHUB_TOKEN`; GraphQL `viewer` does
    /// not. The ID is compared because a login can be renamed.
    fn token_user_id(&self) -> u64 {
        let payload = serde_json::json!({ "query": VIEWER_QUERY });
        let id = self
            .request(Method::Query, &graphql_url(&self.api_url), Some(&payload))
            .and_then(|text| {
                let parsed: ViewerResponse =
                    serde_json::from_str(&text).context("invalid GitHub GraphQL response")?;
                parsed
                    .data
                    .and_then(|d| d.viewer)
                    .and_then(|v| v.database_id)
                    .context("GitHub GraphQL response has no viewer ID")
            });
        id.unwrap_or_else(|err| {
            eprintln!(
                "barnacle: cannot read the token's user ({err:#}); \
                 assuming github-actions[bot]"
            );
            ACTIONS_BOT_ID
        })
    }

    fn list_marker_comments(&self, repo: &str, pr_number: u64, author: u64) -> Result<MarkerScan> {
        let mut matches = Vec::new();
        for page in 1..=MAX_COMMENT_PAGES {
            let url = format!(
                "{}/repos/{repo}/issues/{pr_number}/comments?per_page={PER_PAGE}&page={page}",
                self.api_url
            );
            let text = self.request(Method::Get, &url, None)?;
            let page_items: Vec<IssueComment> =
                serde_json::from_str(&text).context("invalid GitHub comments response")?;
            let count = page_items.len();
            for item in page_items {
                if item.by(author) && item.body.contains(COMMENT_MARKER) {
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

    fn send_comment_body(&self, method: Method, url: &str, body: &str) -> Result<IssueComment> {
        let payload = serde_json::json!({ "body": body });
        let text = self.request(method, url, Some(&payload))?;
        let parsed: IssueComment =
            serde_json::from_str(&text).context("invalid GitHub comment response")?;
        if parsed.id == 0 {
            bail!("GitHub comment response missing id");
        }
        Ok(parsed)
    }

    /// Sends the request and returns the response body, retrying rate limits
    /// and, except for POST, transient failures. A POST is not idempotent:
    /// its caller decides whether a retry is safe.
    fn request(
        &self,
        method: Method,
        url: &str,
        json: Option<&serde_json::Value>,
    ) -> Result<String> {
        let mut attempt = 0;
        loop {
            let (err, failure) = match self.send(method, url, json) {
                Ok(mut resp) => {
                    let status = resp.status().as_u16();
                    if resp.status().is_success() {
                        return resp
                            .body_mut()
                            .read_to_string()
                            .with_context(|| format!("failed reading response body from {url}"));
                    }
                    let text = resp.body_mut().read_to_string().unwrap_or_default();
                    match classify(status, resp.headers(), &text, retry::unix_now()) {
                        Failure::RateLimited(named) => {
                            let wait = named.unwrap_or(self.retry.max_wait);
                            let err = RequestError::RateLimited { status, wait };
                            (err, Failure::RateLimited(Some(wait)))
                        }
                        failure => (RequestError::Status(status), failure),
                    }
                }
                Err(err) => {
                    let failure = retry::transport_failure(&err);
                    (RequestError::Transport(err), failure)
                }
            };
            let retried = match failure {
                Failure::Transient if method == Method::Post => None,
                failure => self.retry.retry_wait(failure, attempt),
            };
            let Some(wait) = retried else {
                return Err(anyhow::Error::new(err))
                    .with_context(|| format!("{} {url} failed", method.as_str()));
            };
            std::thread::sleep(wait);
            attempt += 1;
        }
    }

    fn send(
        &self,
        method: Method,
        url: &str,
        json: Option<&serde_json::Value>,
    ) -> Result<ureq::http::Response<ureq::Body>, ureq::Error> {
        let json = json.unwrap_or(&serde_json::Value::Null);
        match method {
            Method::Get => self.headers(self.agent.get(url)).call(),
            Method::Delete => self.headers(self.agent.delete(url)).call(),
            Method::Post | Method::Query => self.headers(self.agent.post(url)).send_json(json),
            Method::Patch => self.headers(self.agent.patch(url)).send_json(json),
        }
    }

    fn headers<B>(&self, req: ureq::RequestBuilder<B>) -> ureq::RequestBuilder<B> {
        req.header("Accept", "application/vnd.github+json")
            .header("Authorization", &format!("Bearer {}", self.token))
            .header("User-Agent", USER_AGENT)
            .header("X-GitHub-Api-Version", API_VERSION)
    }
}

/// The GraphQL endpoint next to the REST API at `api_url`: GitHub Enterprise
/// Server serves REST under `/api/v3` and GraphQL at `/api/graphql`.
fn graphql_url(api_url: &str) -> String {
    match api_url.strip_suffix("/api/v3") {
        Some(host) => format!("{host}/api/graphql"),
        None => format!("{api_url}/graphql"),
    }
}

/// Sorts a failed response by GitHub's documented rate limit headers: a
/// rate limit is a 429, or a 403 that carries them or says so in its body.
fn classify(status: u16, headers: &ureq::http::HeaderMap, body: &str, now: u64) -> Failure {
    let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    let retry_after = retry::retry_after(headers);
    let exhausted = header("x-ratelimit-remaining") == Some("0");
    let says_rate_limit = body.to_ascii_lowercase().contains("rate limit");
    let rate_limited =
        status == 429 || (status == 403 && (retry_after.is_some() || exhausted || says_rate_limit));
    if rate_limited {
        let reset = header("x-ratelimit-reset")
            .and_then(|v| v.trim().parse::<u64>().ok())
            .filter(|_| exhausted)
            .map(|reset| reset.saturating_sub(now).max(1));
        return Failure::RateLimited(retry_after.or(reset).map(Duration::from_secs));
    }
    if retry::is_server_error(status) {
        Failure::Transient
    } else {
        Failure::Permanent
    }
}

/// True when the error chain holds a 5xx or a transport failure worth
/// retrying.
fn is_transient(err: &anyhow::Error) -> bool {
    err.chain()
        .any(|cause| match cause.downcast_ref::<RequestError>() {
            Some(RequestError::Status(status)) => retry::is_server_error(*status),
            Some(RequestError::Transport(err)) => {
                retry::transport_failure(err) == Failure::Transient
            }
            _ => false,
        })
}

/// True when `stored` holds `ours`, or a later run or attempt of the same job.
fn supersedes(stored: &JobSummary, ours: &JobSummary) -> bool {
    stored.key == ours.key && (stored.run_id, stored.run_attempt) >= (ours.run_id, ours.run_attempt)
}

/// True when the error chain contains a 403/404 from the GitHub API that is
/// not a rate limit. For a
/// comment write that means a missing `pull-requests: write`; for the jobs API
/// it means a missing `actions: read`.
pub(crate) fn is_forbidden(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        matches!(
            cause.downcast_ref::<RequestError>(),
            Some(RequestError::Status(403 | 404))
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
    use std::collections::VecDeque;

    use barnacle_core::config::Columns;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    #[test]
    fn retries_a_server_error() {
        let mock = MockComments::start(&[]);
        mock.script(Scripted::reply(502, &[]));
        mock.client().fetch_jobs_payload("o/r", 1).unwrap();
        assert_eq!(mock.requests().len(), 2);
    }

    #[test]
    fn gives_up_after_its_retries() {
        let mock = MockComments::start(&[]);
        for _ in 0..=RETRY.max_retries {
            mock.script(Scripted::reply(503, &[]));
        }
        let err = mock.client().fetch_jobs_payload("o/r", 1).unwrap_err();
        assert_eq!(mock.requests().len(), 1 + RETRY.max_retries as usize);
        assert!(format!("{err:#}").contains("HTTP 503"), "{err:#}");
        assert!(!is_forbidden(&err));
    }

    #[test]
    fn does_not_retry_a_client_error() {
        let mock = MockComments::start(&[]);
        mock.script(Scripted::reply(422, &[]));
        mock.client().fetch_jobs_payload("o/r", 1).unwrap_err();
        assert_eq!(mock.requests().len(), 1);
    }

    #[test]
    fn retries_a_connection_failure() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        let err = GitHubClient::new(&url, "token")
            .with_retry(Duration::ZERO, Duration::ZERO)
            .request(Method::Delete, &url, None)
            .unwrap_err();
        assert!(is_transient(&err), "{err:#}");
        let msg = format!("{err:#}");
        assert!(msg.starts_with(&format!("DELETE {url} failed: ")), "{msg}");
    }

    #[test]
    fn a_truncated_body_fails() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            while reader.read_line(&mut line).unwrap() > 2 {
                line.clear();
            }
            let mut stream = reader.into_inner();
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\n{{}}").unwrap();
        });
        let err = GitHubClient::new(&url, "token")
            .fetch_jobs_payload("o/r", 1)
            .unwrap_err();
        assert!(
            format!("{err:#}").contains("failed reading response body"),
            "{err:#}"
        );
    }

    #[test]
    fn create_gives_up_after_its_retries() {
        let mock = MockComments::start_empty();
        mock.script_after(1);
        for _ in 0..=RETRY.max_retries {
            // The POST fails, then the next GET lists no comment.
            mock.script(Scripted::reply(502, &[]));
            mock.script(Scripted::reply(200, &[]).with_body("[]"));
        }
        let err = mock
            .client()
            .upsert_sticky_comment("o/r", 1, vec![job("coverage", 1)], None)
            .unwrap_err();
        assert!(format!("{err:#}").contains("HTTP 502"), "{err:#}");
        assert_eq!(mock.posts(), 0);
    }

    #[test]
    fn a_rejected_write_fails() {
        let mock = MockComments::start_empty();
        mock.script_after(1);
        mock.script(Scripted::reply(422, &[]));
        let upsert = |mock: &MockComments| {
            mock.client()
                .upsert_sticky_comment("o/r", 1, vec![job("coverage", 1)], None)
                .unwrap_err()
        };
        assert!(format!("{:#}", upsert(&mock)).contains("POST"));

        let mock = MockComments::start(&[]);
        mock.script_after(1);
        mock.script(Scripted::reply(422, &[]));
        assert!(format!("{:#}", upsert(&mock)).contains("PATCH"));

        let mock = MockComments::start(&[]);
        mock.script_after(1);
        mock.script(Scripted::reply(200, &[]).with_body(r#"{"id":0}"#));
        assert!(format!("{:#}", upsert(&mock)).contains("missing id"));
    }

    #[test]
    fn a_rate_limited_write_is_retried_not_forbidden() {
        let mock = MockComments::start(&[]);
        mock.script(Scripted::reply(403, &[("retry-after", "0")]));
        mock.script(
            Scripted::reply(403, &[]).with_body("You have exceeded a secondary rate limit"),
        );
        // The GET that lists comments comes first.
        mock.script_after(1);
        let outcome = mock
            .client()
            .upsert_sticky_comment("o/r", 1, vec![job("coverage", 1)], None)
            .unwrap();
        assert!(matches!(outcome, UpsertOutcome::Updated { .. }));
        assert_eq!(mock.patches(), 1);
        assert_eq!(
            mock.requests()[..4],
            ["GET", "PATCH", "PATCH", "PATCH"].map(String::from)
        );
    }

    #[test]
    fn a_long_rate_limit_fails_without_waiting() {
        let mock = MockComments::start(&[]);
        mock.script(Scripted::reply(429, &[("retry-after", "120")]));
        let err = GitHubClient::new(&mock.url, "token")
            .fetch_jobs_payload("o/r", 1)
            .unwrap_err();
        assert_eq!(mock.requests().len(), 1);
        assert!(format!("{err:#}").contains("retry in 120s"), "{err:#}");
        assert!(!is_forbidden(&err));
    }

    #[test]
    fn create_updates_the_comment_a_failed_post_created() {
        let mock = MockComments::start_empty();
        mock.script_after(1);
        mock.script(Scripted::reply(502, &[]).applied());
        let outcome = mock
            .client()
            .upsert_sticky_comment("o/r", 1, vec![job("coverage", 1)], None)
            .unwrap();
        assert!(matches!(outcome, UpsertOutcome::Updated { .. }));
        assert_eq!((mock.posts(), mock.patches()), (1, 1));
        assert_eq!(mock.keys(), ["coverage"]);
    }

    #[test]
    fn create_posts_again_when_a_failed_post_created_nothing() {
        let mock = MockComments::start_empty();
        mock.script_after(1);
        mock.script(Scripted::reply(502, &[]));
        let outcome = mock
            .client()
            .upsert_sticky_comment("o/r", 1, vec![job("coverage", 1)], None)
            .unwrap();
        assert!(matches!(outcome, UpsertOutcome::Created { .. }));
        assert_eq!((mock.posts(), mock.patches()), (1, 0));
        assert_eq!(
            mock.requests()[..4],
            ["GET", "POST", "GET", "POST"].map(String::from)
        );
    }

    #[test]
    fn classifies_failed_responses() {
        let headers = |pairs: &[(&'static str, &str)]| {
            let mut map = ureq::http::HeaderMap::new();
            for (name, value) in pairs {
                map.insert(*name, value.parse().unwrap());
            }
            map
        };
        let none = headers(&[]);
        let secs = |s| Failure::RateLimited(Some(Duration::from_secs(s)));
        assert_eq!(classify(429, &none, "", 0), Failure::RateLimited(None));
        assert_eq!(
            classify(403, &headers(&[("retry-after", "30")]), "", 0),
            secs(30)
        );
        let exhausted = headers(&[
            ("x-ratelimit-remaining", "0"),
            ("x-ratelimit-reset", "1090"),
        ]);
        assert_eq!(classify(403, &exhausted, "", 1000), secs(90));
        assert_eq!(classify(403, &exhausted, "", 2000), secs(1));
        let remaining = headers(&[
            ("x-ratelimit-remaining", "5"),
            ("x-ratelimit-reset", "1090"),
        ]);
        assert_eq!(
            classify(429, &remaining, "", 1000),
            Failure::RateLimited(None)
        );
        assert_eq!(
            classify(403, &none, "secondary Rate Limit", 0),
            Failure::RateLimited(None)
        );
        assert_eq!(classify(403, &remaining, "", 0), Failure::Permanent);
        assert_eq!(classify(404, &none, "", 0), Failure::Permanent);
        assert_eq!(classify(502, &none, "", 0), Failure::Transient);
        assert_eq!(classify(501, &none, "", 0), Failure::Permanent);
    }

    #[test]
    fn transient_errors_are_server_and_connection_failures() {
        let wrap = |err| anyhow::Error::new(err).context("POST x failed");
        assert!(is_transient(&wrap(RequestError::Status(503))));
        assert!(is_transient(&wrap(RequestError::Transport(
            ureq::Error::ConnectionFailed
        ))));
        assert!(!is_transient(&wrap(RequestError::Status(403))));
        assert!(!is_transient(&wrap(RequestError::Transport(
            ureq::Error::TooManyRedirects
        ))));
        assert!(!is_transient(&wrap(RequestError::RateLimited {
            status: 429,
            wait: RETRY.max_wait,
        })));
    }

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
    fn updates_but_does_not_create_a_comment_it_is_not_to_create() {
        let layout = Layout {
            columns: Columns {
                tests: true,
                coverage: false,
                queue: false,
                duration: false,
                cache: false,
            },
            notes: Vec::new(),
        };
        let mock = MockComments::start_empty();
        let outcome = mock
            .client()
            .with_comment_layout(layout.clone(), false)
            .upsert_sticky_comment("o/r", 1, vec![job("coverage", 1)], None)
            .unwrap();
        assert_eq!(outcome, UpsertOutcome::NotCreated);
        assert_eq!(mock.posts(), 0);

        let mock = MockComments::start(&[job("ubuntu", 1)]);
        let outcome = mock
            .client()
            .with_comment_layout(layout, false)
            .upsert_sticky_comment("o/r", 1, vec![job("coverage", 1)], None)
            .unwrap();
        assert!(matches!(outcome, UpsertOutcome::Updated { .. }));
        assert_eq!(mock.keys(), ["coverage", "ubuntu"]);
        let body = mock.body();
        assert!(body.contains("| Job | Flag | Tests |\n"), "{body}");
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
    fn ignores_marker_comments_by_other_users() {
        let mock = MockComments::start(&[job("ubuntu", 1)]);
        let mut forged = job("forged", 1);
        forged.head_sha = None;
        mock.prepend_foreign(render_sticky_comment(&[forged], None, &Layout::default()));
        let outcome = mock
            .client()
            .upsert_sticky_comment("o/r", 1, vec![job("coverage", 1)], None)
            .unwrap();
        assert!(matches!(outcome, UpsertOutcome::Updated { .. }));
        assert_eq!(mock.keys(), ["coverage", "ubuntu"]);
        assert_eq!(mock.deletes(), 0);
    }

    #[test]
    fn creates_its_own_comment_beside_a_forged_one() {
        let mock = MockComments::start_empty();
        mock.prepend_foreign(render_sticky_comment(
            &[job("forged", 1)],
            None,
            &Layout::default(),
        ));
        let outcome = mock
            .client()
            .upsert_sticky_comment("o/r", 1, vec![job("coverage", 1)], None)
            .unwrap();
        assert!(matches!(outcome, UpsertOutcome::Created { .. }));
        assert_eq!((mock.posts(), mock.patches()), (1, 0));
        assert_eq!(mock.keys(), ["coverage"]);
        assert_eq!(mock.deletes(), 0);
    }

    #[test]
    fn finds_the_comment_of_a_personal_token() {
        let mock = MockComments::serve(MockState {
            body: Some(render_sticky_comment(
                &[job("ubuntu", 1)],
                None,
                &Layout::default(),
            )),
            author: 99,
            ..MockState::default()
        });
        let outcome = mock
            .client()
            .upsert_sticky_comment("o/r", 1, vec![job("coverage", 1)], None)
            .unwrap();
        assert!(matches!(outcome, UpsertOutcome::Updated { .. }));
        assert_eq!(mock.keys(), ["coverage", "ubuntu"]);
    }

    #[test]
    fn assumes_the_actions_bot_when_the_token_user_is_unknown() {
        for (status, body) in [
            (200, r#"{"errors":[{"message":"no"}]}"#),
            (200, "not json"),
            (401, ""),
        ] {
            let mock = MockComments::start(&[job("ubuntu", 1)]);
            mock.reply_to_viewer(status, body);
            let outcome = mock
                .client()
                .upsert_sticky_comment("o/r", 1, vec![job("coverage", 1)], None)
                .unwrap();
            assert!(matches!(outcome, UpsertOutcome::Updated { .. }), "{body}");
            assert_eq!(mock.keys(), ["coverage", "ubuntu"]);
        }
    }

    #[test]
    fn retries_the_token_user_query_once_per_upsert() {
        let mock = MockComments::start(&[]);
        mock.reply_to_viewer(502, "");
        mock.clobber_after_every_patch(&[job("ubuntu", 1)]);
        mock.client()
            .upsert_sticky_comment("o/r", 1, vec![job("coverage", 1)], None)
            .unwrap();
        assert_eq!(mock.patches(), 1 + VERIFY_ROUNDS);
        assert_eq!(mock.viewer_queries(), 2);
    }

    #[test]
    fn graphql_url_follows_the_rest_api() {
        assert_eq!(
            graphql_url("https://api.github.com"),
            "https://api.github.com/graphql"
        );
        assert_eq!(
            graphql_url("https://ghe.example/api/v3"),
            "https://ghe.example/api/graphql"
        );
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
        script: VecDeque<Scripted>,
        skip: usize,
        requests: Vec<String>,
        /// The user ID of the sticky comment's author; the Actions bot when 0.
        author: u64,
        /// Replies to GraphQL `viewer` queries, in order, then one with
        /// `author`. GraphQL requests stay out of `requests` and `script`.
        viewer: VecDeque<(u16, &'static str)>,
        viewer_queries: usize,
        /// Marker comments by other users, listed before the sticky comment.
        foreign: Vec<String>,
    }

    /// A reply that replaces the mock's own.
    struct Scripted {
        status: u16,
        headers: Vec<(&'static str, &'static str)>,
        body: &'static str,
        /// Handle the request before replying, as a server that fails after
        /// its write.
        applied: bool,
    }

    impl Scripted {
        fn reply(status: u16, headers: &[(&'static str, &'static str)]) -> Self {
            Self {
                status,
                headers: headers.to_vec(),
                body: "",
                applied: false,
            }
        }

        fn with_body(mut self, body: &'static str) -> Self {
            self.body = body;
            self
        }

        fn applied(mut self) -> Self {
            self.applied = true;
            self
        }
    }

    impl MockComments {
        fn start(jobs: &[JobSummary]) -> Self {
            Self::serve(MockState {
                body: Some(render_sticky_comment(jobs, None, &Layout::default())),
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
            GitHubClient::new(&self.url, "token")
                .with_comment_verify(Duration::ZERO)
                .with_retry(Duration::ZERO, Duration::ZERO)
        }

        /// Queues a reply for the next unscripted request.
        fn script(&self, reply: Scripted) {
            self.state.lock().unwrap().script.push_back(reply);
        }

        /// Lets the next `count` requests through before the script starts.
        fn script_after(&self, count: usize) {
            self.state.lock().unwrap().skip = count;
        }

        /// The method of each request, in order.
        fn requests(&self) -> Vec<String> {
            self.state.lock().unwrap().requests.clone()
        }

        /// The next comment read after this job's write returns `jobs`.
        fn clobber_after_patch(&self, jobs: &[JobSummary]) {
            self.state.lock().unwrap().clobber =
                Some(render_sticky_comment(jobs, None, &Layout::default()));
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

        /// Lists a marker comment with `body` by another user before the
        /// sticky comment.
        fn prepend_foreign(&self, body: String) {
            self.state.lock().unwrap().foreign.push(body);
        }

        fn reply_to_viewer(&self, status: u16, body: &'static str) {
            self.state.lock().unwrap().viewer.push_back((status, body));
        }

        fn viewer_queries(&self) -> usize {
            self.state.lock().unwrap().viewer_queries
        }

        fn deletes(&self) -> usize {
            self.requests().iter().filter(|m| *m == "DELETE").count()
        }

        fn prepend_comments(&self, count: usize) {
            self.state.lock().unwrap().others = count;
        }

        fn patches(&self) -> usize {
            self.state.lock().unwrap().patches
        }

        fn body(&self) -> String {
            self.state.lock().unwrap().body.clone().unwrap_or_default()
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

        let method = request_line
            .split(' ')
            .next()
            .unwrap_or_default()
            .to_owned();
        let mut stream = reader.into_inner();
        let mut st = state.lock().unwrap();
        let author = match st.author {
            0 => ACTIONS_BOT_ID,
            id => id,
        };
        let path = request_line
            .split(' ')
            .nth(1)
            .unwrap_or_default()
            .to_owned();
        if path.ends_with("/graphql") {
            st.viewer_queries += 1;
            let reply = st.viewer.pop_front();
            drop(st);
            let own = serde_json::json!({ "data": { "viewer": { "databaseId": author } } });
            match reply {
                Some((status, body)) => respond(&mut stream, status, &[], body),
                None => respond(&mut stream, 200, &[], &own.to_string()),
            }
            return;
        }
        st.requests.push(method.clone());
        let scripted = if st.skip > 0 {
            st.skip -= 1;
            None
        } else {
            st.script.pop_front()
        };
        if let Some(reply) = scripted.as_ref().filter(|r| !r.applied) {
            drop(st);
            respond(&mut stream, reply.status, &reply.headers, reply.body);
            return;
        }
        let forbidden =
            method == "PATCH" && st.forbid_after.is_some_and(|limit| st.patches >= limit);
        if forbidden {
            drop(st);
            respond(&mut stream, 403, &[], "");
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
        let comment = |id: usize, body: &str, user: u64| serde_json::json!({ "id": id, "body": body, "html_url": "https://x", "user": { "id": user } });
        let reply = if write {
            comment(1, st.body.as_deref().unwrap(), author).to_string()
        } else {
            let page: usize = request_line
                .split_once("&page=")
                .and_then(|(_, rest)| rest.split(' ').next()?.parse().ok())
                .unwrap_or(1);
            let foreign = st.foreign.len();
            let total = foreign + st.others + usize::from(st.body.is_some());
            let items: Vec<serde_json::Value> = ((page - 1) * PER_PAGE..total.min(page * PER_PAGE))
                .map(|i| match st.body.as_deref() {
                    _ if i < foreign => comment(1000 + i, &st.foreign[i], 7),
                    Some(body) if i == foreign + st.others => comment(1, body, author),
                    _ => comment(i + 2, "other", author),
                })
                .collect();
            serde_json::Value::from(items).to_string()
        };
        drop(st);
        match scripted {
            Some(failure) => respond(&mut stream, failure.status, &failure.headers, failure.body),
            None => respond(&mut stream, 200, &[], &reply),
        }
    }

    fn respond(
        stream: &mut std::net::TcpStream,
        status: u16,
        headers: &[(&str, &str)],
        body: &str,
    ) {
        let mut head = format!("HTTP/1.1 {status} Mock\r\n");
        for (name, value) in headers {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        write!(
            stream,
            "{head}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
    }
}
