mod detect;
pub mod github;
pub mod ingest;
pub mod report;
mod retry;

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use barnacle_core::config::{self, Config, Problem, When};
use barnacle_core::coverage;
use barnacle_core::detect::{parse_coverage, parse_tests};
use barnacle_core::github_jobs::{JobLookup, analyze_jobs_json, cache_status_from_inputs};
use barnacle_core::junit;
use barnacle_core::model::CacheStatus;
use barnacle_core::model::{JobSummary, TestCase, TestSummary};
use barnacle_proto::ingest::v1::CommentWriter;
use barnacle_report::{JobResult, rules};
use clap::{Args, Parser, Subcommand};

use crate::github::{GitHubClient, UpsertOutcome, detect_pr_number};
use crate::report::{
    Layout, config_note, extract_summaries, job_result, merge_summaries, render_config_problems,
    render_markdown,
};

/// Longer than a concurrent job's read-then-write of the comment (about a
/// second), so an overwrite has happened by the time this job checks.
const COMMENT_VERIFY_DELAY: Duration = Duration::from_secs(3);

#[derive(Debug, Parser)]
#[command(
    name = "barnacle",
    version,
    about = "CI test, coverage, and workflow timing auditor for GitHub Actions"
)]
pub struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Parse test reports, coverage files, and job timings into a JSON summary.
    Analyze(AnalyzeArgs),
    /// Render one or more JSON job summaries as Markdown.
    Render(RenderArgs),
    /// Post or update the sticky PR summary comment from JSON job summaries.
    Comment(CommentArgs),
    /// Replace lower-bound job timings in summary files with exact ones, for
    /// every job that has completed. Run in a downstream job, after `analyze`
    /// and before `render`/`comment`.
    Refresh(RefreshArgs),
    /// Analyze the current job, write step summary, and update the PR comment.
    Run(RunArgs),
    /// Analyze the current job and upload the results to the Barnacle API.
    Ingest(IngestCommandArgs),
}

#[derive(Debug, Clone, Args)]
struct AnalyzeArgs {
    /// Logical component tag (e.g. `rust`, `ui`, `python`). Defaults to `$GITHUB_JOB`.
    #[arg(long)]
    flag: Option<String>,

    /// Display name for this job. Defaults to the GitHub API job name or
    /// `$GITHUB_JOB`, followed by the `--matrix` values.
    #[arg(long)]
    job_name: Option<String>,

    /// The job's matrix values as JSON (`toJSON(matrix)`); names matrix legs
    /// apart when the API name is unavailable.
    #[arg(long)]
    matrix: Option<String>,

    /// Test output paths or globs (JUnit XML, Jest JSON, or `cargo test` text/JSON).
    #[arg(long)]
    tests: Vec<String>,

    /// JUnit XML paths or globs.
    #[arg(long)]
    junit: Vec<String>,

    /// Coverage report paths or globs (LCOV, `cargo llvm-cov --json`, Cobertura XML).
    #[arg(long)]
    coverage: Vec<String>,

    /// Explicit cache hit outcome (`true` or `false`), e.g. from `actions/cache`.
    #[arg(long)]
    cache_hit: Option<bool>,

    /// The cache step's primary key (`steps.<id>.outputs.cache-primary-key`
    /// from `actions/cache`); with --cache-matched-key it distinguishes
    /// partial restores from exact hits.
    #[arg(long)]
    cache_primary_key: Option<String>,

    /// The key the cache was actually restored from
    /// (`steps.<id>.outputs.cache-matched-key`).
    #[arg(long)]
    cache_matched_key: Option<String>,

    /// Query the GitHub Actions API for job duration, step timings, and cache steps.
    #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
    job_timing: bool,

    /// Warn instead of failing when a file glob matches zero files, or when
    /// detection finds no report.
    #[arg(long, default_value_t = false)]
    allow_missing: bool,

    /// Look for reports at common paths when --junit, --tests and --coverage
    /// are all omitted.
    #[arg(long, default_value_t = false, action = clap::ArgAction::Set)]
    detect: bool,

    /// Override the commit SHA recorded in the summary.
    #[arg(long)]
    head_sha: Option<String>,

    /// Repository in `owner/repo` form.
    #[arg(long, env = "GITHUB_REPOSITORY")]
    repo: Option<String>,

    /// GitHub Actions workflow run ID.
    #[arg(long, env = "GITHUB_RUN_ID")]
    run_id: Option<u64>,

    /// GitHub Actions workflow run attempt.
    #[arg(long, env = "GITHUB_RUN_ATTEMPT")]
    run_attempt: Option<u32>,

    /// GitHub token used for reading job timings.
    #[arg(long, env = "GITHUB_TOKEN", hide_env_values = true)]
    github_token: Option<String>,

    /// GitHub REST API base URL.
    #[arg(long, env = "GITHUB_API_URL", default_value = "https://api.github.com")]
    api_url: String,

    /// Write JSON output to this path (prints to stdout when omitted).
    #[arg(long)]
    out: Option<PathBuf>,
}

#[derive(Debug, Args)]
struct RenderArgs {
    /// One or more `JobSummary` JSON paths or globs.
    #[arg(long, required = true)]
    summary: Vec<String>,

    /// Existing sticky comment Markdown file whose embedded state should be merged.
    #[arg(long)]
    existing: Option<PathBuf>,

    /// Public repository URL (e.g. `https://github.com/owner/repo`) for commit/run links.
    #[arg(long)]
    repo_url: Option<String>,

    /// Also append rendered Markdown to `$GITHUB_STEP_SUMMARY` when set.
    #[arg(long, default_value_t = false)]
    step_summary: bool,

    /// Write rendered Markdown to this path (prints to stdout when omitted).
    #[arg(long)]
    out: Option<PathBuf>,
}

#[derive(Debug, Args)]
struct RefreshArgs {
    /// One or more `JobSummary` JSON paths or globs; files are rewritten in
    /// place.
    #[arg(long, required = true)]
    summary: Vec<String>,

    /// Repository in `owner/repo` form.
    #[arg(long, env = "GITHUB_REPOSITORY")]
    repo: String,

    /// Workflow run to read job timings from.
    #[arg(long, env = "GITHUB_RUN_ID")]
    run_id: u64,

    /// GitHub token with permission to read the run's jobs.
    #[arg(long, env = "GITHUB_TOKEN", hide_env_values = true)]
    github_token: String,

    /// GitHub REST API base URL.
    #[arg(long, env = "GITHUB_API_URL", default_value = "https://api.github.com")]
    api_url: String,
}

#[derive(Debug, Args)]
struct CommentArgs {
    /// One or more `JobSummary` JSON paths or globs.
    #[arg(long, required = true)]
    summary: Vec<String>,

    /// Repository in `owner/repo` form.
    #[arg(long, env = "GITHUB_REPOSITORY")]
    repo: String,

    /// Pull request number (auto-detected from `$GITHUB_EVENT_PATH` or `$GITHUB_REF` when omitted).
    #[arg(long)]
    pr: Option<u64>,

    /// GitHub token with `pull-requests: write` permission.
    #[arg(long, env = "GITHUB_TOKEN", hide_env_values = true)]
    github_token: String,

    /// GitHub REST API base URL.
    #[arg(long, env = "GITHUB_API_URL", default_value = "https://api.github.com")]
    api_url: String,

    /// GitHub web server base URL.
    #[arg(long, env = "GITHUB_SERVER_URL", default_value = "https://github.com")]
    server_url: String,

    /// Append rendered Markdown to `$GITHUB_STEP_SUMMARY` when present.
    #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
    step_summary: bool,

    /// Fail instead of warning when `GITHUB_TOKEN` lacks `pull-requests: write` (e.g. fork PRs).
    #[arg(long, default_value_t = false)]
    strict_permissions: bool,

    /// The repository's Barnacle config, whose `comment` section sets when
    /// the comment is created and its columns.
    #[arg(long, default_value = config::PATH)]
    config: PathBuf,
}

#[derive(Debug, Args)]
struct IngestArgs {
    /// Barnacle API base URL. Also the audience of the OIDC token.
    #[arg(long, env = "BARNACLE_API_URL", default_value = ingest::DEFAULT_API_URL)]
    barnacle_api_url: String,

    /// `${{ job.status }}` when barnacle runs; `failure` or `cancelled` is
    /// sent as the job's conclusion.
    #[arg(long)]
    job_status: Option<String>,
}

#[derive(Debug, Args)]
struct IngestCommandArgs {
    #[command(flatten)]
    analyze: AnalyzeArgs,

    #[command(flatten)]
    ingest: IngestArgs,

    /// Pull request number override.
    #[arg(long)]
    pr: Option<u64>,
}

#[derive(Debug, Args)]
struct RunArgs {
    #[command(flatten)]
    analyze: AnalyzeArgs,

    /// Upload the results to the Barnacle API (needs `id-token: write`).
    #[arg(long, default_value_t = false)]
    ingest: bool,

    #[command(flatten)]
    ingest_args: IngestArgs,

    /// Pull request number override.
    #[arg(long)]
    pr: Option<u64>,

    /// Post or update the sticky PR comment when running on a pull request.
    #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
    comment: bool,

    /// Append rendered Markdown to `$GITHUB_STEP_SUMMARY` when present.
    #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
    step_summary: bool,

    /// GitHub web server base URL.
    #[arg(long, env = "GITHUB_SERVER_URL", default_value = "https://github.com")]
    server_url: String,

    /// Fail when any test in the parsed reports failed.
    #[arg(long, default_value_t = false)]
    fail_on_test_failure: bool,

    /// Fail instead of warning when `GITHUB_TOKEN` lacks `pull-requests: write`.
    #[arg(long, default_value_t = false)]
    strict_permissions: bool,

    /// The repository's Barnacle config, checked on every run so a broken
    /// file shows in the pull request that changes it.
    #[arg(long, default_value = config::PATH)]
    config: PathBuf,
}

/// Parses `args` like the binary, but returns a usage error, `--help` or
/// `--version` as `Err` instead of exiting, so tests can call it.
pub fn run_from_args<I, T>(args: I) -> Result<()>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    run(Cli::try_parse_from(args)?)
}

pub fn run(cli: Cli) -> Result<()> {
    match cli.command {
        Command::Analyze(args) => cmd_analyze(&args).map(|_| ()),
        Command::Render(args) => cmd_render(&args),
        Command::Comment(args) => cmd_comment(&args),
        Command::Refresh(args) => cmd_refresh(&args),
        Command::Run(args) => cmd_run(&args),
        Command::Ingest(args) => {
            cmd_ingest(&args);
            Ok(())
        }
    }
}

/// A job's parsed results: the summary, plus every test case for ingest.
struct Analysis {
    summary: JobSummary,
    cases: Vec<TestCase>,
}

fn cmd_analyze(args: &AnalyzeArgs) -> Result<Analysis> {
    let analysis = analyze(args)?;
    let json = serde_json::to_string_pretty(&analysis.summary)?;
    write_output(args.out.as_deref(), &format!("{json}\n"))?;
    Ok(analysis)
}

fn analyze(args: &AnalyzeArgs) -> Result<Analysis> {
    let env_job = non_empty_env("GITHUB_JOB");
    let flag = args
        .flag
        .clone()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| env_job.clone())
        .unwrap_or_else(|| "default".to_owned());
    let initial_job_name = args
        .job_name
        .clone()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            env_job.map(|job| match args.matrix.as_deref() {
                Some(matrix) => matrix_job_name(&job, matrix).unwrap_or_else(|err| {
                    warn(&format!("ignoring --matrix: {err}"));
                    job
                }),
                None => job,
            })
        })
        .unwrap_or_else(|| flag.clone());

    let mut summary = JobSummary::new(initial_job_name, flag);
    summary.workflow = non_empty_env("GITHUB_WORKFLOW");
    summary.run_id = args.run_id;
    summary.run_attempt = args.run_attempt;
    summary.head_sha = resolve_head_sha(args.head_sha.as_deref());

    let paths = report_paths(args)?;
    let junit_cases = paths.junit.iter().map(|path| {
        read_report(
            path,
            paths.detected,
            "JUnit file",
            "JUnit XML",
            junit::parse,
        )
    });
    let root = std::env::current_dir()
        .map(|dir| dir.to_string_lossy().into_owned())
        .unwrap_or_default();
    let test_cases = paths.tests.iter().map(|path| {
        read_report(
            path,
            paths.detected,
            "test report",
            "test report",
            |input| parse_tests(input, &root),
        )
    });
    let mut all_cases = Vec::new();
    let mut saw_test_input = false;
    for cases in junit_cases.chain(test_cases) {
        if let Some(cases) = cases? {
            saw_test_input = true;
            all_cases.extend(cases);
        }
    }
    if saw_test_input {
        summary.tests = Some(TestSummary::from_cases(&all_cases));
    }

    let mut reports = Vec::with_capacity(paths.coverage.len());
    for path in &paths.coverage {
        if let Some(report) = read_report(
            path,
            paths.detected,
            "coverage file",
            "coverage file",
            parse_coverage,
        )? {
            reports.push(report);
        }
    }
    if !reports.is_empty() {
        summary.coverage = Some(coverage::summarize(&reports));
    }

    if args.job_timing
        && let (Some(repo), Some(run_id), Some(token)) = (
            args.repo.as_deref().filter(|s| !s.is_empty()),
            args.run_id,
            args.github_token.as_deref().filter(|s| !s.is_empty()),
        )
    {
        let runner_name = non_empty_env("RUNNER_NAME");
        let client = GitHubClient::new(&args.api_url, token);
        let lookup = JobLookup {
            runner_name: runner_name.as_deref(),
            job_name: Some(&summary.job_name),
            cache_override: cache_status_from_inputs(
                args.cache_hit,
                args.cache_primary_key.as_deref(),
                args.cache_matched_key.as_deref(),
            ),
            now: None,
        };
        match client.fetch_job_timing(repo, run_id, &lookup) {
            Ok(Some(timing)) => {
                if args.job_name.as_deref().is_none_or(|s| s.trim().is_empty()) {
                    summary.job_name = timing.name.clone();
                    summary.key = JobSummary::key_for(&summary.job_name, &summary.flag);
                }
                summary.job = Some(timing);
            }
            Ok(None) => warn(&format!(
                "no matching job found in run {run_id} for {:?}",
                summary.job_name
            )),
            Err(err) => warn(&job_timing_warning(&err)),
        }
    }

    Ok(Analysis {
        summary,
        cases: all_cases,
    })
}

struct ReportPaths {
    junit: Vec<PathBuf>,
    tests: Vec<PathBuf>,
    coverage: Vec<PathBuf>,
    detected: bool,
}

fn report_paths(args: &AnalyzeArgs) -> Result<ReportPaths> {
    let named = [&args.junit, &args.tests, &args.coverage]
        .into_iter()
        .any(|raw| raw.iter().any(|r| pattern_lines(r).next().is_some()));
    if named || !args.detect {
        return Ok(ReportPaths {
            junit: expand_patterns(&args.junit, args.allow_missing)?,
            tests: expand_patterns(&args.tests, args.allow_missing)?,
            coverage: expand_patterns(&args.coverage, args.allow_missing)?,
            detected: false,
        });
    }
    let found = detect::detect(Path::new("."));
    if let Some(err) = &found.git_error {
        warn(&format!(
            "could not check which found reports git tracks, so committed test \
             fixtures may be read as reports ({err})"
        ));
    }
    if found.is_empty() {
        let msg = format!(
            "no report paths given and none found; searched {}",
            detect::SEARCHED
        );
        if !args.allow_missing {
            bail!(msg);
        }
        warn(&msg);
    } else {
        let list: Vec<_> = found
            .tests
            .iter()
            .chain(&found.coverage)
            .map(|p| p.display().to_string())
            .collect();
        eprintln!("barnacle: found reports: {}", list.join(", "));
    }
    Ok(ReportPaths {
        junit: Vec::new(),
        tests: found.tests,
        coverage: found.coverage,
        detected: true,
    })
}

/// Reads and parses one report. A detected report that fails is skipped with
/// a warning instead: the job did not name it, so it may not be a report.
fn read_report<T>(
    path: &Path,
    detected: bool,
    file: &str,
    format: &str,
    parse: impl FnOnce(&str) -> barnacle_core::Result<T>,
) -> Result<Option<T>> {
    let parsed = fs::read_to_string(path)
        .with_context(|| format!("failed to read {file} {}", path.display()))
        .and_then(|raw| {
            parse(&raw).with_context(|| format!("failed to parse {format} {}", path.display()))
        });
    match parsed {
        Ok(report) => Ok(Some(report)),
        Err(err) if detected => {
            warn(&format!("skipping a found report: {err:#}"));
            Ok(None)
        }
        Err(err) => Err(err),
    }
}

fn cmd_ingest(args: &IngestCommandArgs) {
    // Ingest never fails the job (ADR-0004), not even on unreadable reports.
    match analyze(&args.analyze) {
        Ok(analysis) => {
            upload(&analysis, args.pr, &args.ingest, false);
        }
        Err(err) => warn(&format!("skipping ingest: {err:#}")),
    }
}

/// Uploads the results and returns the API's response; every failure is a
/// warning.
fn upload(
    analysis: &Analysis,
    pr: Option<u64>,
    args: &IngestArgs,
    defer_comment: bool,
) -> Option<barnacle_proto::ingest::v1::IngestResponse> {
    let Some(source) = ingest::TokenSource::new(
        non_empty_env("ACTIONS_ID_TOKEN_REQUEST_URL"),
        non_empty_env("ACTIONS_ID_TOKEN_REQUEST_TOKEN"),
    ) else {
        eprintln!(
            "barnacle: no OIDC token available (needs `id-token: write`; not issued to fork \
             pull requests); skipping ingest"
        );
        return None;
    };
    let event_path = non_empty_env("GITHUB_EVENT_PATH");
    let github_ref = non_empty_env("GITHUB_REF");
    let pr_number = detect_pr_number(pr, event_path.as_deref(), github_ref.as_deref());
    let request = ingest::request(
        &analysis.summary,
        &analysis.cases,
        pr_number,
        ingest::JobContext {
            os: non_empty_env("RUNNER_OS").as_deref(),
            runner_name: non_empty_env("RUNNER_NAME").as_deref(),
            environment: non_empty_env("RUNNER_ENVIRONMENT").as_deref(),
            status: args.job_status.as_deref(),
        },
        defer_comment,
    );
    let client = ingest::Client::new(&args.barnacle_api_url);
    match client
        .id_token(&source)
        .and_then(|token| client.upload(&token, &request))
    {
        Ok(response) => {
            eprintln!("barnacle: uploaded results to {}", args.barnacle_api_url);
            for line in ingest::describe(&response) {
                eprintln!("barnacle: {line}");
            }
            Some(response)
        }
        Err(err) => {
            warn(&format!("ingest failed: {err:#}"));
            None
        }
    }
}

fn cmd_refresh(args: &RefreshArgs) -> Result<()> {
    let paths = expand_patterns(&args.summary, false)?;
    if paths.is_empty() {
        bail!("no summary files matched");
    }
    let client = GitHubClient::new(&args.api_url, &args.github_token);
    let payload = client.fetch_jobs_payload(&args.repo, args.run_id)?;
    let refreshed = refresh_files(&paths, &payload)?;
    eprintln!(
        "barnacle: refreshed {refreshed} of {} summary file(s)",
        paths.len()
    );
    Ok(())
}

/// Rewrite each summary file whose job timing the payload can improve.
/// Returns how many files changed.
fn refresh_files(paths: &[PathBuf], payload: &str) -> Result<usize> {
    let mut refreshed = 0;
    for path in paths {
        let raw = fs::read_to_string(path)
            .with_context(|| format!("failed to read summary {}", path.display()))?;
        let mut summaries = [serde_json::from_str::<JobSummary>(&raw)
            .with_context(|| format!("invalid JobSummary JSON in {}", path.display()))?];
        refresh_timings(payload, &mut summaries);
        let [summary] = summaries;
        let json = serde_json::to_string_pretty(&summary)?;
        if json.trim_end() != raw.trim_end() {
            fs::write(path, format!("{json}\n"))
                .with_context(|| format!("failed to write summary {}", path.display()))?;
            refreshed += 1;
        }
    }
    Ok(refreshed)
}

/// Replace analyze-time job timings with ones computed from a fresh jobs
/// payload, for every summary whose captured timing was incomplete. Only a
/// completed job's timing is taken: it is exact where the in-job snapshot was
/// a lower bound, and it includes post-step (cache save) time.
fn refresh_timings(payload: &str, summaries: &mut [JobSummary]) {
    for summary in summaries {
        if summary.job.as_ref().is_some_and(|t| t.complete) {
            continue;
        }
        // Preserve the captured cache status; re-inference from step names
        // would downgrade an explicitly wired hit, miss, or partial.
        let cache_override = summary
            .job
            .as_ref()
            .map(|t| t.cache_status)
            .filter(|s| *s != CacheStatus::Unknown);
        let lookup = JobLookup {
            runner_name: None,
            job_name: Some(&summary.job_name),
            cache_override,
            now: None,
        };
        match analyze_jobs_json(payload, &lookup) {
            Ok(Some(timing)) if timing.complete => summary.job = Some(timing),
            Ok(_) => {}
            Err(err) => warn(&format!(
                "skipping timing refresh for {:?}: {err:#}",
                summary.job_name
            )),
        }
    }
}

fn cmd_render(args: &RenderArgs) -> Result<()> {
    let incoming = read_summaries(&args.summary)?;
    let existing = match &args.existing {
        Some(path) => {
            let text = fs::read_to_string(path)
                .with_context(|| format!("failed to read {}", path.display()))?;
            extract_summaries(&text)
        }
        None => Vec::new(),
    };
    let merged = merge_summaries(existing, incoming);
    let repo_url = args.repo_url.clone().or_else(env_repo_url);
    let markdown = render_markdown(&merged, repo_url.as_deref());

    if args.step_summary {
        write_step_summary(&markdown)?;
    }
    write_output(args.out.as_deref(), &markdown)
}

fn cmd_comment(args: &CommentArgs) -> Result<()> {
    let incoming = read_summaries(&args.summary)?;
    let repo_url = Some(format!(
        "{}/{}",
        args.server_url.trim_end_matches('/'),
        args.repo
    ));

    if args.step_summary {
        let local_md = render_markdown(&incoming, repo_url.as_deref());
        write_step_summary(&local_md)?;
    }

    let event_path = non_empty_env("GITHUB_EVENT_PATH");
    let github_ref = non_empty_env("GITHUB_REF");
    let Some(pr_number) = detect_pr_number(args.pr, event_path.as_deref(), github_ref.as_deref())
    else {
        eprintln!("barnacle: not running on a pull request; skipping PR comment");
        return Ok(());
    };

    // The summaries carry no baselines, so only `tests` and `flaky` can
    // create the comment here.
    let (config, problems) = read_config(&args.config);
    let latest: Vec<_> = incoming.iter().map(job_result).collect();
    let (layout, create) = comment_layout(&config, &problems, &args.config, &latest);
    post_sticky(
        GitHubClient::new(&args.api_url, &args.github_token).with_comment_layout(layout, create),
        &args.repo,
        pr_number,
        incoming,
        repo_url.as_deref(),
        args.strict_permissions,
    )
}

fn cmd_run(args: &RunArgs) -> Result<()> {
    let mut analysis = analyze(&args.analyze)?;
    let event_path = non_empty_env("GITHUB_EVENT_PATH");
    let github_ref = non_empty_env("GITHUB_REF");
    // Only a job that would write the comment leaves it to the App, so a
    // fan-in `barnacle comment` job stays the only writer (ADR-0005).
    let comment_pr = detect_pr_number(args.pr, event_path.as_deref(), github_ref.as_deref())
        .filter(|_| args.comment);
    let mut writer = CommentWriter::Unspecified;
    let mut baseline = None;
    if args.ingest
        && let Some(response) = upload(&analysis, args.pr, &args.ingest_args, comment_pr.is_some())
    {
        ingest::mark_known_flaky(&mut analysis.summary, &response);
        writer = response.comment_writer();
        baseline = Some(ingest::baseline(
            args.ingest_args.job_status.as_deref(),
            &response,
        ));
    }
    let summary = analysis.summary;
    // Written after ingest, so the downstream comment job keeps the marks.
    let json = serde_json::to_string_pretty(&summary)?;
    write_output(args.analyze.out.as_deref(), &format!("{json}\n"))?;
    let repo_url = args
        .analyze
        .repo
        .as_deref()
        .map(|repo| format!("{}/{repo}", args.server_url.trim_end_matches('/')));

    let (config, problems) = read_config(&args.config);
    if args.step_summary {
        let mut md = render_markdown(std::slice::from_ref(&summary), repo_url.as_deref());
        if !problems.is_empty() {
            md.push('\n');
            md.push_str(&render_config_problems(
                &args.config.display().to_string(),
                &problems,
            ));
        }
        write_step_summary(&md)?;
    }

    if let Some(pr_number) = comment_pr {
        if writer == CommentWriter::App {
            eprintln!("barnacle: the Barnacle App writes the PR #{pr_number} comment");
        } else {
            if writer == CommentWriter::CliPermissionMissing {
                notice(
                    "approve the Barnacle App's Pull requests write permission to let the App \
                     write the PR comment, so parallel jobs no longer race to update it",
                );
            }
            match (
                args.analyze.repo.as_deref().filter(|s| !s.is_empty()),
                args.analyze
                    .github_token
                    .as_deref()
                    .filter(|s| !s.is_empty()),
            ) {
                (Some(repo), Some(token)) => {
                    let latest = JobResult {
                        baseline,
                        ..job_result(&summary)
                    };
                    let (layout, create) =
                        comment_layout(&config, &problems, &args.config, &[latest]);
                    post_sticky(
                        GitHubClient::new(&args.analyze.api_url, token)
                            .with_comment_layout(layout, create),
                        repo,
                        pr_number,
                        vec![summary.clone()],
                        repo_url.as_deref(),
                        args.strict_permissions,
                    )?;
                }
                _ => warn("PR detected, but GITHUB_REPOSITORY or GITHUB_TOKEN is unset"),
            }
        }
    }

    if args.fail_on_test_failure
        && let Some(tests) = &summary.tests
        && tests.failed > 0
    {
        bail!("{} failed test(s) reported", tests.failed);
    }
    Ok(())
}

/// Concurrent comment writes only happen between jobs of a workflow, so
/// only a run inside GitHub Actions checks the comment after writing it.
fn comment_verify_delay(github_actions: Option<&str>) -> Option<Duration> {
    (github_actions == Some("true")).then_some(COMMENT_VERIFY_DELAY)
}

/// The comment's layout, and whether the push creates the comment: with a
/// list of triggers, once one fires for `latest`, the push's jobs.
fn comment_layout(
    config: &Config,
    problems: &[Problem],
    path: &Path,
    latest: &[JobResult],
) -> (Layout, bool) {
    let create = match &config.comment.when {
        When::Always => true,
        When::Off => false,
        When::Fires(triggers) => rules::findings(&config.rules(), latest)
            .iter()
            .any(|f| triggers.contains(&f.rule)),
    };
    let notes = if problems.is_empty() {
        Vec::new()
    } else {
        vec![config_note(&path.display().to_string(), problems)]
    };
    let layout = Layout {
        columns: config.comment.columns,
        notes,
    };
    (layout, create)
}

fn post_sticky(
    mut client: GitHubClient,
    repo: &str,
    pr_number: u64,
    incoming: Vec<JobSummary>,
    repo_url: Option<&str>,
    strict_permissions: bool,
) -> Result<()> {
    if let Some(delay) = comment_verify_delay(std::env::var("GITHUB_ACTIONS").ok().as_deref()) {
        client = client.with_comment_verify(delay);
    }
    match client.upsert_sticky_comment(repo, pr_number, incoming, repo_url)? {
        UpsertOutcome::Created { url } => eprintln!("barnacle: created PR comment {url}"),
        UpsertOutcome::Updated { url } => eprintln!("barnacle: updated PR comment {url}"),
        UpsertOutcome::Forbidden if strict_permissions => {
            bail!(
                "GitHub token lacks permission to comment on PR #{pr_number} (grant `pull-requests: write`)"
            );
        }
        UpsertOutcome::Forbidden => {
            warn(&format!(
                "skipping PR #{pr_number} comment (token lacks `pull-requests: write`, common on fork PRs)"
            ));
        }
        UpsertOutcome::TooManyComments => {
            warn(&format!(
                "skipping PR #{pr_number} comment (too many comments to find an existing barnacle comment)"
            ));
        }
        UpsertOutcome::NotCreated => eprintln!(
            "barnacle: no PR #{pr_number} comment created: the config's `comment.when` does not \
             create one for this push"
        ),
    }
    Ok(())
}

fn read_summaries(patterns: &[String]) -> Result<Vec<JobSummary>> {
    let paths = expand_patterns(patterns, false)?;
    if paths.is_empty() {
        bail!("no summary files matched");
    }
    let mut out = Vec::with_capacity(paths.len());
    for path in paths {
        let raw = fs::read_to_string(&path)
            .with_context(|| format!("failed to read summary {}", path.display()))?;
        let job: JobSummary = serde_json::from_str(&raw)
            .with_context(|| format!("invalid JobSummary JSON in {}", path.display()))?;
        out.push(job);
    }
    Ok(out)
}

fn expand_patterns(raw_patterns: &[String], allow_missing: bool) -> Result<Vec<PathBuf>> {
    let mut resolved = BTreeSet::new();
    for raw in raw_patterns {
        for pat in pattern_lines(raw) {
            let literal = PathBuf::from(pat);
            if literal.is_file() {
                resolved.insert(literal);
                continue;
            }
            let mut matched_any = false;
            for entry in glob::glob(pat).with_context(|| format!("invalid glob pattern {pat:?}"))? {
                let path = entry?;
                if path.is_file() {
                    matched_any = true;
                    resolved.insert(path);
                }
            }
            if !matched_any {
                if allow_missing {
                    warn(&format!("pattern {pat:?} matched no files"));
                } else {
                    bail!("pattern {pat:?} matched no files");
                }
            }
        }
    }
    Ok(resolved.into_iter().collect())
}

/// The patterns in one newline-separated input, without blank and `#` lines.
fn pattern_lines(raw: &str) -> impl Iterator<Item = &str> {
    raw.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
}

fn write_output(path: Option<&Path>, contents: &str) -> Result<()> {
    match path {
        Some(path) => {
            if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                fs::create_dir_all(parent)?;
            }
            fs::write(path, contents).with_context(|| format!("failed to write {}", path.display()))
        }
        None => {
            print!("{contents}");
            Ok(())
        }
    }
}

fn resolve_head_sha(explicit: Option<&str>) -> Option<String> {
    if let Some(sha) = explicit.filter(|s| !s.trim().is_empty()) {
        return Some(sha.trim().to_owned());
    }
    if let Some(event_path) = non_empty_env("GITHUB_EVENT_PATH")
        && let Ok(contents) = fs::read_to_string(event_path)
        && let Ok(val) = serde_json::from_str::<serde_json::Value>(&contents)
        && let Some(sha) = val
            .pointer("/pull_request/head/sha")
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty())
    {
        return Some(sha.to_owned());
    }
    non_empty_env("GITHUB_SHA")
}

fn env_repo_url() -> Option<String> {
    let server =
        non_empty_env("GITHUB_SERVER_URL").unwrap_or_else(|| "https://github.com".to_owned());
    let repo = non_empty_env("GITHUB_REPOSITORY")?;
    Some(format!("{}/{repo}", server.trim_end_matches('/')))
}

/// The config and its problems, warned about. Without the file, or with
/// problems, the defaults apply: the file never fails the run.
fn read_config(path: &Path) -> (Config, Vec<Problem>) {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return (Config::default(), Vec::new());
        }
        Err(err) => {
            warn(&format!("failed to read {}: {err}", path.display()));
            return (Config::default(), Vec::new());
        }
    };
    match config::parse(&text) {
        Ok(config) => {
            if !config.ignored.is_empty() {
                eprintln!(
                    "barnacle: {} sections this release does not read: {}",
                    path.display(),
                    config.ignored.join(", ")
                );
            }
            (config, Vec::new())
        }
        Err(problems) => {
            for problem in &problems {
                warn(&format!("{}: {problem}", path.display()));
            }
            (Config::default(), problems)
        }
    }
}

fn write_step_summary(markdown: &str) -> Result<()> {
    let Some(path) = non_empty_env("GITHUB_STEP_SUMMARY") else {
        return Ok(());
    };
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .with_context(|| format!("failed to open GITHUB_STEP_SUMMARY at {path}"))?;
    writeln!(file, "{markdown}")?;
    Ok(())
}

/// Appends a matrix leg's values to the job id the way GitHub's display name
/// does, `test (ubuntu-latest, stable)`, so legs keep separate keys.
fn matrix_job_name(job: &str, matrix: &str) -> Result<String, serde_json::Error> {
    let serde_json::Value::Object(values) = serde_json::from_str(matrix)? else {
        return Ok(job.to_owned());
    };
    if values.is_empty() {
        return Ok(job.to_owned());
    }
    let values: Vec<String> = values
        .into_iter()
        .map(|(_, value)| match value {
            serde_json::Value::String(s) => s,
            other => other.to_string(),
        })
        .collect();
    Ok(format!("{job} ({})", values.join(", ")))
}

fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}

fn notice(msg: &str) {
    if non_empty_env("GITHUB_ACTIONS").is_some() {
        eprintln!("::notice::barnacle: {msg}");
    } else {
        eprintln!("barnacle: {msg}");
    }
}

fn warn(msg: &str) {
    if non_empty_env("GITHUB_ACTIONS").is_some() {
        eprintln!("::warning::barnacle: {msg}");
    } else {
        eprintln!("barnacle: warning: {msg}");
    }
}

/// Warning text for a failed job-timing lookup. A 403/404 from the jobs API
/// almost always means the github-token lacks `actions: read`, so point there
/// instead of surfacing a bare HTTP status.
fn job_timing_warning(err: &anyhow::Error) -> String {
    if crate::github::is_forbidden(err) {
        format!(
            "job timing unavailable: the github-token lacks 'actions: read'; grant it to \
             fill the Duration and Cache columns ({err:#})"
        )
    } else {
        format!("skipping job timing lookup: {err:#}")
    }
}

#[cfg(test)]
mod tests {
    use barnacle_core::model::{CacheStatus, JobSummary, JobTiming};

    use std::path::Path;

    use barnacle_core::config;
    use barnacle_report::markdown::{AlertKind, Block};
    use barnacle_report::{Baseline, JobResult, TestResults};

    use crate::{
        COMMENT_VERIFY_DELAY, comment_layout, comment_verify_delay, job_timing_warning,
        matrix_job_name, refresh_files, refresh_timings,
    };

    #[test]
    fn creates_the_comment_as_its_when_says() {
        let path = Path::new(".github/barnacle.yml");
        let creates = |yaml: &str, latest: &[JobResult]| {
            let config = config::parse(yaml).unwrap();
            comment_layout(&config, &[], path, latest).1
        };
        let failed = JobResult {
            job_name: "test".into(),
            tests: Some(TestResults {
                failed: 1,
                ..TestResults::default()
            }),
            ..JobResult::default()
        };
        let slower = JobResult {
            job_name: "build".into(),
            timing: Some(barnacle_report::Timing {
                duration_ms: 200_000,
                started_at_ms: None,
                queue_ms: None,
                cache: barnacle_report::format::Cache::Hit,
                cache_restore_ms: 0,
                cache_save_ms: 0,
                slowest_steps: Vec::new(),
                url: None,
            }),
            baseline: Some(Baseline {
                duration_ms: Some(100_000),
                ..Baseline::default()
            }),
            ..JobResult::default()
        };
        assert!(creates("", &[]));
        assert!(!creates(
            "comment:\n  when: off\n",
            std::slice::from_ref(&failed)
        ));
        assert!(creates(
            "comment:\n  when: [tests]\n",
            std::slice::from_ref(&failed)
        ));
        assert!(!creates(
            "comment:\n  when: [flaky]\n",
            std::slice::from_ref(&failed)
        ));
        assert!(!creates(
            "comment:\n  when: [tests]\n",
            std::slice::from_ref(&slower)
        ));
        assert!(creates(
            "comment:\n  when: [duration]\n",
            std::slice::from_ref(&slower)
        ));
        // The check's limits apply: a 100% increase is within 150%.
        assert!(!creates(
            "check:\n  duration:\n    increase: 150%\ncomment:\n  when: [duration]\n",
            &[slower]
        ));
    }

    #[test]
    fn notes_the_config_problems_under_the_table() {
        let path = Path::new(".github/barnacle.yml");
        let problems = config::parse("comment:\n  when: sometimes\n").unwrap_err();
        let (layout, create) = comment_layout(&config::Config::default(), &problems, path, &[]);
        assert!(create);
        assert_eq!(
            layout.notes,
            [Block::Alert {
                kind: AlertKind::Warning,
                text: "`.github/barnacle.yml` has problems, so this comment uses its defaults \
                       until they are fixed: `comment.when`: expected always, off, or a list of \
                       tests, flaky, duration and coverage"
                    .into(),
            }]
        );
        assert!(
            comment_layout(&config::Config::default(), &[], path, &[])
                .0
                .notes
                .is_empty()
        );
    }

    #[test]
    fn comment_verify_runs_inside_github_actions_only() {
        assert_eq!(
            comment_verify_delay(Some("true")),
            Some(COMMENT_VERIFY_DELAY)
        );
        assert_eq!(comment_verify_delay(Some("false")), None);
        assert_eq!(comment_verify_delay(None), None);
    }

    #[test]
    fn matrix_job_name_appends_values_in_definition_order() {
        let name = |m: &str| matrix_job_name("test", m).unwrap();
        assert_eq!(
            name(r#"{"rust": "stable", "os": "ubuntu-latest"}"#),
            "test (stable, ubuntu-latest)"
        );
        assert_eq!(
            name(r#"{"n": 1, "ok": true, "cfg": {"a": [1]}}"#),
            r#"test (1, true, {"a":[1]})"#
        );
        assert_eq!(name("null"), "test", "outside a matrix");
        assert_eq!(name("{}"), "test");
        assert!(matrix_job_name("test", "{").is_err());
    }

    #[test]
    fn job_timing_warning_points_at_the_missing_permission() {
        let denied = anyhow::Error::new(crate::github::RequestError::Status(403));
        let msg = job_timing_warning(&denied);
        assert!(msg.contains("actions: read"), "{msg}");
        assert!(msg.contains("403"), "{msg}");

        let other = anyhow::anyhow!("connection reset by peer");
        let msg = job_timing_warning(&other);
        assert!(msg.contains("skipping job timing lookup"), "{msg}");
        assert!(!msg.contains("actions: read"), "{msg}");
    }

    #[test]
    fn refresh_replaces_incomplete_timings_only() {
        let payload = r#"{"jobs":[
          {
            "name": "Test and coverage",
            "status": "completed",
            "created_at": "2026-12-16T00:00:00Z",
            "started_at": "2026-12-16T00:00:02Z",
            "completed_at": "2026-12-16T00:00:52Z",
            "steps": [
              {"name": "Restore cache", "conclusion": "success",
               "started_at": "2026-12-16T00:00:02Z", "completed_at": "2026-12-16T00:00:06Z"},
              {"name": "Run tests", "conclusion": "success",
               "started_at": "2026-12-16T00:00:06Z", "completed_at": "2026-12-16T00:00:31Z"},
              {"name": "Post Restore cache", "conclusion": "success",
               "started_at": "2026-12-16T00:00:48Z", "completed_at": "2026-12-16T00:00:52Z"}
            ]
          },
          {"name": "Still running", "status": "in_progress",
           "started_at": "2026-12-16T00:00:02Z", "completed_at": null, "steps": []}
        ]}"#;

        // Captured in-job: truncated, with an explicitly wired miss.
        let mut truncated = JobSummary::new("Test and coverage", "rust");
        truncated.job = Some(JobTiming {
            name: "Test and coverage".to_owned(),
            complete: false,
            duration_ms: 42_700,
            cache_status: CacheStatus::Miss,
            cache_restore_ms: 4_000,
            ..Default::default()
        });
        let mut running = JobSummary::new("Still running", "go");
        running.job = Some(JobTiming {
            name: "Still running".to_owned(),
            complete: false,
            duration_ms: 1_000,
            ..Default::default()
        });
        let mut done = JobSummary::new("Already exact", "py");
        done.job = Some(JobTiming {
            name: "Already exact".to_owned(),
            complete: true,
            duration_ms: 9_000,
            ..Default::default()
        });

        let mut summaries = vec![truncated, running, done.clone()];
        refresh_timings(payload, &mut summaries);

        let refreshed = summaries[0].job.as_ref().unwrap();
        assert!(refreshed.complete);
        assert_eq!(
            refreshed.duration_ms, 50_000,
            "exact span, not the snapshot"
        );
        assert_eq!(refreshed.cache_restore_ms, 4_000);
        assert_eq!(refreshed.cache_save_ms, 4_000, "post step now visible");
        assert_eq!(
            refreshed.cache_status,
            CacheStatus::Miss,
            "wired hit/miss survives the refresh"
        );

        let still = summaries[1].job.as_ref().unwrap();
        assert!(!still.complete, "in-progress jobs keep the snapshot");
        assert_eq!(still.duration_ms, 1_000);

        assert_eq!(summaries[2], done, "complete timings are left alone");
    }

    #[test]
    fn refresh_warns_and_keeps_summaries_on_a_bad_payload() {
        let mut summary = JobSummary::new("Test and coverage", "rust");
        summary.job = Some(JobTiming {
            name: "Test and coverage".to_owned(),
            complete: false,
            duration_ms: 42_700,
            ..Default::default()
        });
        let before = summary.clone();
        let mut summaries = [summary];
        refresh_timings("not json", &mut summaries);
        assert_eq!(summaries[0], before, "a bad payload changes nothing");
    }

    #[test]
    fn refresh_files_rewrites_only_improved_summaries() {
        let dir = std::env::temp_dir().join(format!(
            "barnacle-refresh-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        let payload = r#"{"jobs":[{
            "name": "Test and coverage", "status": "completed",
            "started_at": "2026-12-16T00:00:02Z",
            "completed_at": "2026-12-16T00:00:52Z", "steps": []
        }]}"#;

        let mut truncated = JobSummary::new("Test and coverage", "rust");
        truncated.job = Some(JobTiming {
            name: "Test and coverage".to_owned(),
            complete: false,
            duration_ms: 42_700,
            ..Default::default()
        });
        let mut exact = JobSummary::new("Already exact", "py");
        exact.job = Some(JobTiming {
            name: "Already exact".to_owned(),
            complete: true,
            duration_ms: 9_000,
            ..Default::default()
        });

        let a = dir.join("a-summary.json");
        let b = dir.join("b-summary.json");
        std::fs::write(&a, serde_json::to_string_pretty(&truncated).unwrap()).unwrap();
        std::fs::write(&b, serde_json::to_string_pretty(&exact).unwrap()).unwrap();

        let refreshed = refresh_files(&[a.clone(), b.clone()], payload).unwrap();
        assert_eq!(refreshed, 1, "only the truncated file is rewritten");

        let updated: JobSummary =
            serde_json::from_str(&std::fs::read_to_string(&a).unwrap()).unwrap();
        let timing = updated.job.unwrap();
        assert!(timing.complete);
        assert_eq!(timing.duration_ms, 50_000);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn refresh_files_names_unreadable_invalid_and_unwritable_summaries() {
        let dir = std::env::temp_dir().join(format!(
            "barnacle-refresh-errors-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let payload = r#"{"jobs":[{
            "name": "Test and coverage", "status": "completed",
            "started_at": "2026-12-16T00:00:02Z",
            "completed_at": "2026-12-16T00:00:52Z", "steps": []
        }]}"#;

        let not_utf8 = dir.join("not-utf8.json");
        std::fs::write(&not_utf8, [0xff, 0xfe]).unwrap();
        let err = refresh_files(&[not_utf8], payload).unwrap_err();
        assert!(
            err.to_string().contains("failed to read summary"),
            "{err:#}"
        );

        let invalid = dir.join("invalid.json");
        std::fs::write(&invalid, "{}").unwrap();
        let err = refresh_files(&[invalid], payload).unwrap_err();
        assert!(
            err.to_string().contains("invalid JobSummary JSON"),
            "{err:#}"
        );

        let read_only = dir.join("read-only.json");
        let mut truncated = JobSummary::new("Test and coverage", "rust");
        truncated.job = Some(JobTiming {
            name: "Test and coverage".to_owned(),
            ..Default::default()
        });
        std::fs::write(&read_only, serde_json::to_string(&truncated).unwrap()).unwrap();
        let mut perms = std::fs::metadata(&read_only).unwrap().permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(&read_only, perms).unwrap();
        // Root ignores the read-only bit, so the write succeeds there.
        let writable = std::fs::OpenOptions::new()
            .write(true)
            .open(&read_only)
            .is_ok();
        let result = refresh_files(&[read_only], payload);
        assert!(
            writable || result.is_err_and(|e| e.to_string().contains("failed to write summary")),
            "write to a read-only summary must fail"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
