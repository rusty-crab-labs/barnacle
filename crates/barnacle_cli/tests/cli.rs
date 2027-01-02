use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::thread;

use barnacle_cli::run_from_args;
use barnacle_core::model::{JobSummary, KnownFlaky};
use barnacle_proto::ingest::v1::{
    CommentWriter, DurationBaseline, FlakyTest, IngestRequest, IngestResponse, TestStatus,
};
use flate2::read::GzDecoder;
use prost::Message;

fn barnacle_bin() -> &'static str {
    env!("CARGO_BIN_EXE_barnacle")
}

/// Spawn the binary with the Actions environment scrubbed, so test children
/// never emit ::warning:: annotations into the host run or append to its
/// step summary.
fn barnacle_cmd() -> Command {
    let mut cmd = Command::new(barnacle_bin());
    cmd.env_remove("GITHUB_ACTIONS")
        .env_remove("GITHUB_STEP_SUMMARY");
    cmd
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "barnacle-test-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn help_and_version_print_to_stdout_and_exit_0() {
    for args in [
        &["--help"][..],
        &["-h"],
        &["--version"],
        &["-V"],
        &["help"],
        &["help", "ingest"],
        &["ingest", "--help"],
    ] {
        let output = barnacle_cmd().args(args).output().unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert_eq!(output.status.code(), Some(0), "{args:?}");
        assert!(!stdout.is_empty(), "{args:?}");
        assert!(!stdout.contains("Error"), "{args:?}: {stdout}");
        assert!(output.stderr.is_empty(), "{args:?}");
    }
    let version = barnacle_cmd().arg("--version").output().unwrap();
    assert_eq!(
        String::from_utf8_lossy(&version.stdout).trim(),
        format!("barnacle {}", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn a_usage_error_prints_to_stderr_and_exits_2() {
    for args in [&["--nope"][..], &[], &["render"]] {
        let output = barnacle_cmd().args(args).output().unwrap();
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(output.stdout.is_empty(), "{args:?}");
        assert!(!output.stderr.is_empty(), "{args:?}");
    }
}

#[test]
fn analyze_and_render_multi_job_rollup_without_state_blob() {
    let dir = temp_dir("rollup");
    let rust_json = dir.join("rust.json");
    let ui_json = dir.join("ui.json");
    let md_out = dir.join("comment.md");

    run_from_args([
        "barnacle",
        "analyze",
        "--flag",
        "rust",
        "--job-name",
        "Verify Rust",
        "--head-sha",
        "abc1234def5678",
        "--job-timing",
        "false",
        "--junit",
        fixture("nextest-junit.xml").to_str().unwrap(),
        "--coverage",
        fixture("lcov.info").to_str().unwrap(),
        "--coverage",
        fixture("llvm-cov.json").to_str().unwrap(),
        "--out",
        rust_json.to_str().unwrap(),
    ])
    .unwrap();

    run_from_args([
        "barnacle",
        "analyze",
        "--flag",
        "ui",
        "--job-name",
        "Verify UI",
        "--head-sha",
        "abc1234def5678",
        "--job-timing",
        "false",
        "--tests",
        fixture("cargo-test.txt").to_str().unwrap(),
        "--coverage",
        fixture("cobertura.xml").to_str().unwrap(),
        "--out",
        ui_json.to_str().unwrap(),
    ])
    .unwrap();

    // Pre-existing sticky comment file to test `--existing` state merge in `render`.
    let existing_sticky = dir.join("existing.md");
    let py_job = JobSummary {
        head_sha: Some("abc1234def5678".to_owned()),
        ..JobSummary::new("Verify Python", "python")
    };
    fs::write(
        &existing_sticky,
        barnacle_cli::report::render_sticky_comment(
            &[py_job],
            None,
            &barnacle_cli::report::Layout::default(),
        ),
    )
    .unwrap();

    let glob_arg = format!("{}/*.json", dir.display());
    run_from_args([
        "barnacle",
        "render",
        "--summary",
        &glob_arg,
        "--existing",
        existing_sticky.to_str().unwrap(),
        "--repo-url",
        "https://github.com/rusty-crab-labs/barnacle",
        "--out",
        md_out.to_str().unwrap(),
    ])
    .unwrap();

    let markdown = fs::read_to_string(&md_out).unwrap();
    assert!(markdown.starts_with("<!-- barnacle:summary -->"));
    assert!(!markdown.contains("barnacle:state:"));
    assert!(markdown.contains("`Verify Rust`"));
    assert!(markdown.contains("`Verify UI`"));
    assert!(markdown.contains("`Verify Python`"));
    assert!(markdown.contains("**Total (3 jobs)**"));
    assert!(markdown.contains("81/95"));
    assert!(markdown.contains("### Failed tests (2)"));
    assert!(markdown.contains("### Flaky tests (1 passed on retry)"));
    assert!(markdown.is_ascii());

    let _ = fs::remove_dir_all(dir);
}

#[test]
fn missing_patterns_and_fail_on_test_failure_flags() {
    let dir = temp_dir("errors");
    let out_json = dir.join("out.json");
    let missing = dir.join("missing-*.xml");

    // Without --allow-missing, an unmatched glob fails.
    let err = run_from_args([
        "barnacle",
        "analyze",
        "--job-timing",
        "false",
        "--junit",
        missing.to_str().unwrap(),
        "--out",
        out_json.to_str().unwrap(),
    ])
    .unwrap_err();
    assert!(err.to_string().contains("matched no files"));

    // With --allow-missing, it warns and writes a valid summary.
    run_from_args([
        "barnacle",
        "analyze",
        "--allow-missing",
        "--job-timing",
        "false",
        "--junit",
        missing.to_str().unwrap(),
        "--out",
        out_json.to_str().unwrap(),
    ])
    .unwrap();
    assert!(out_json.is_file());

    // `--fail-on-test-failure` fails when parsed report contains a failed test.
    let fail_err = run_from_args([
        "barnacle",
        "run",
        "--comment",
        "false",
        "--step-summary",
        "false",
        "--job-timing",
        "false",
        "--fail-on-test-failure",
        "--junit",
        fixture("nextest-junit.xml").to_str().unwrap(),
        "--out",
        out_json.to_str().unwrap(),
    ])
    .unwrap_err();
    assert!(fail_err.to_string().contains("failed test(s) reported"));

    let _ = fs::remove_dir_all(dir);
}

#[test]
fn run_warns_but_succeeds_when_the_jobs_api_denies_access() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let (method, path, _) = read_http_request(&mut stream);
        assert_eq!(method, "GET");
        assert!(path.contains("/actions/runs/1/jobs"), "{path}");
        let body = r#"{"message":"Resource not accessible by integration"}"#;
        let resp = format!(
            "HTTP/1.1 403 Forbidden\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        stream.write_all(resp.as_bytes()).unwrap();
    });

    let dir = temp_dir("jobs403");
    let out_json = dir.join("out.json");
    let api_url = format!("http://{addr}");
    // Job timing is best-effort: a 403 from the jobs API warns but the run
    // still succeeds and writes a summary with no job block.
    run_from_args([
        "barnacle",
        "run",
        "--comment",
        "false",
        "--step-summary",
        "false",
        "--job-timing",
        "true",
        "--flag",
        "rust",
        "--junit",
        fixture("nextest-junit.xml").to_str().unwrap(),
        "--repo",
        "o/r",
        "--run-id",
        "1",
        "--api-url",
        &api_url,
        "--github-token",
        "test-token",
        "--out",
        out_json.to_str().unwrap(),
    ])
    .unwrap();

    server.join().unwrap();
    let summary: JobSummary =
        serde_json::from_str(&fs::read_to_string(&out_json).unwrap()).unwrap();
    assert!(
        summary.job.is_none(),
        "a 403 jobs lookup leaves timing unset"
    );
    let _ = fs::remove_dir_all(dir);
}

/// The user ID of `github-actions[bot]`, which writes with `GITHUB_TOKEN`.
const ACTIONS_BOT_ID: u64 = 41_898_282;
const VIEWER_REPLY: &str = r#"{"data":{"viewer":{"databaseId":41898282}}}"#;

#[derive(Default)]
struct MockState {
    /// ID, body and author ID of each comment.
    comments: Vec<(u64, String, u64)>,
    next_id: u64,
    patches: usize,
    posts: usize,
    deletes: usize,
}

#[test]
fn refresh_subcommand_fails_on_unmatched_globs() {
    let result = run_from_args([
        "barnacle",
        "refresh",
        "--summary",
        "/nonexistent/barnacle-*.json",
        "--repo",
        "o/r",
        "--run-id",
        "1",
        "--github-token",
        "t",
    ]);
    assert!(result.is_err());
}

#[test]
fn refresh_subcommand_rewrites_summaries_over_http() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let (method, path, _) = read_http_request(&mut stream);
        assert_eq!(method, "GET");
        assert!(path.contains("/actions/runs/555/jobs"), "path: {path}");
        let body = r#"{"jobs":[{
            "name": "Rust tests",
            "status": "completed",
            "started_at": "2026-12-15T00:00:02Z",
            "completed_at": "2026-12-15T00:00:52Z",
            "steps": [{
                "name": "Post Restore cache",
                "conclusion": "success",
                "started_at": "2026-12-15T00:00:48Z",
                "completed_at": "2026-12-15T00:00:52Z"
            }]
        }]}"#;
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        stream.write_all(resp.as_bytes()).unwrap();
    });

    let dir = temp_dir("refresh");
    let mut summary = JobSummary::new("Rust tests", "rust");
    summary.job = Some(barnacle_core::model::JobTiming {
        name: "Rust tests".to_owned(),
        complete: false,
        duration_ms: 10_000,
        cache_status: barnacle_core::model::CacheStatus::Miss,
        ..Default::default()
    });
    let path = dir.join("rust-summary.json");
    fs::write(&path, serde_json::to_string_pretty(&summary).unwrap()).unwrap();

    run_from_args([
        "barnacle",
        "refresh",
        "--summary",
        path.to_str().unwrap(),
        "--repo",
        "o/r",
        "--run-id",
        "555",
        "--github-token",
        "t",
        "--api-url",
        &format!("http://{addr}"),
    ])
    .unwrap();
    server.join().unwrap();

    let updated: JobSummary = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    let timing = updated.job.unwrap();
    assert!(timing.complete, "refreshed timing is exact");
    assert_eq!(timing.duration_ms, 50_000);
    assert_eq!(timing.cache_save_ms, 4_000, "post step time now counted");
    assert_eq!(
        timing.cache_status,
        barnacle_core::model::CacheStatus::Miss,
        "wired status survives"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn sticky_comment_creates_merges_and_cleans_duplicates_over_http() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();

    // Seed with 0 comments initially; Job 1 POSTs, then we inject a raced
    // duplicate comment before Job 2 runs `barnacle comment` so duplicate
    // cleanup (`DELETE`) is also verified.
    // Another user's marker comment, listed first: never merged, edited or
    // deleted.
    let forged = barnacle_cli::report::render_sticky_comment(
        &[JobSummary::new("Forged", "forged")],
        None,
        &barnacle_cli::report::Layout::default(),
    );
    let state = Arc::new(Mutex::new(MockState {
        comments: vec![(1, forged.clone(), 7)],
        next_id: 100,
        patches: 0,
        posts: 0,
        deletes: 0,
    }));

    let server_state = Arc::clone(&state);
    let server = thread::spawn(move || {
        // Job 1 (`run`): GET jobs, POST viewer, GET comments, POST comment.
        // Job 2 (`run`): GET jobs (unmatched job warning), POST viewer, GET
        //                comments (2 own markers), PATCH primary, DELETE
        //                duplicate. Outside GitHub Actions it skips the check
        //                after writing, which waits 3 s; the unit tests of
        //                `GitHubClient` cover that check.
        for _ in 0..9 {
            let (mut stream, _) = listener.accept().unwrap();
            let (method, path, body) = read_http_request(&mut stream);
            let mut st = server_state.lock().unwrap();

            let response_body = if method == "GET" && path.contains("/actions/runs/") {
                r#"{
                  "total_count": 1,
                  "jobs": [
                    {
                      "name": "Rust tests",
                      "status": "in_progress",
                      "runner_name": "runner-rust",
                      "created_at": "2026-12-15T00:00:00Z",
                      "started_at": "2026-12-15T00:00:02Z",
                      "completed_at": "2026-12-15T00:00:42Z",
                      "steps": [
                        {
                          "name": "Run nextest",
                          "conclusion": "success",
                          "started_at": "2026-12-15T00:00:10Z",
                          "completed_at": "2026-12-15T00:00:40Z"
                        }
                      ]
                    }
                  ]
                }"#
                .to_owned()
            } else if method == "POST" && path == "/graphql" {
                VIEWER_REPLY.to_owned()
            } else if method == "GET" && path.contains("/issues/7/comments") {
                let items: Vec<serde_json::Value> = st
                    .comments
                    .iter()
                    .map(|(id, text, user)| {
                        serde_json::json!({
                            "id": id,
                            "body": text,
                            "html_url": format!("https://github.com/o/r/pull/7#issuecomment-{id}"),
                            "user": { "id": user }
                        })
                    })
                    .collect();
                serde_json::to_string(&items).unwrap()
            } else if method == "POST" && path == "/repos/o/r/issues/7/comments" {
                st.posts += 1;
                let id = st.next_id;
                st.next_id += 1;
                let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
                let comment_body = parsed["body"].as_str().unwrap().to_owned();
                st.comments.push((id, comment_body.clone(), ACTIONS_BOT_ID));

                // Simulate a parallel job that raced and created a second marker comment.
                let raced_job = JobSummary {
                    head_sha: Some("deadbeef1234".to_owned()),
                    ..JobSummary::new("Go tests", "go")
                };
                let dup_body = barnacle_cli::report::render_sticky_comment(
                    &[raced_job],
                    None,
                    &barnacle_cli::report::Layout::default(),
                );
                let dup_id = st.next_id;
                st.next_id += 1;
                st.comments.push((dup_id, dup_body, ACTIONS_BOT_ID));

                serde_json::json!({
                    "id": id,
                    "body": comment_body,
                    "html_url": format!("https://github.com/o/r/pull/7#issuecomment-{id}")
                })
                .to_string()
            } else if method == "PATCH" && path.starts_with("/repos/o/r/issues/comments/") {
                st.patches += 1;
                let id: u64 = path.rsplit('/').next().unwrap().parse().unwrap();
                let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
                let comment_body = parsed["body"].as_str().unwrap().to_owned();
                for (cid, existing, _) in &mut st.comments {
                    if *cid == id {
                        *existing = comment_body.clone();
                    }
                }
                serde_json::json!({
                    "id": id,
                    "body": comment_body,
                    "html_url": format!("https://github.com/o/r/pull/7#issuecomment-{id}")
                })
                .to_string()
            } else if method == "DELETE" && path.starts_with("/repos/o/r/issues/comments/") {
                st.deletes += 1;
                let id: u64 = path.rsplit('/').next().unwrap().parse().unwrap();
                st.comments.retain(|(cid, _, _)| *cid != id);
                String::new()
            } else {
                panic!("unexpected HTTP request: {method} {path}");
            };

            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                response_body.len(),
                response_body
            );
            stream.write_all(reply.as_bytes()).unwrap();
        }
    });

    let dir = temp_dir("sticky");
    let step_summary = dir.join("step_summary.md");
    let event_file = dir.join("event.json");
    fs::write(
        &event_file,
        r#"{"pull_request":{"number":7,"head":{"sha":"deadbeef1234"}}}"#,
    )
    .unwrap();
    let api_url = format!("http://{addr}");

    let status1 = barnacle_cmd()
        .args([
            "run",
            "--flag",
            "rust",
            "--junit",
            fixture("nextest-junit.xml").to_str().unwrap(),
            "--coverage",
            fixture("lcov.info").to_str().unwrap(),
            "--cache-hit",
            "true",
            "--repo",
            "o/r",
            "--run-id",
            "555",
            "--api-url",
            &api_url,
            "--github-token",
            "test-token",
            "--out",
            dir.join("rust.json").to_str().unwrap(),
        ])
        .env("RUNNER_NAME", "runner-rust")
        .env("GITHUB_EVENT_PATH", &event_file)
        .env("GITHUB_STEP_SUMMARY", &step_summary)
        .status()
        .unwrap();
    assert!(status1.success());

    let status2 = barnacle_cmd()
        .args([
            "run",
            "--flag",
            "ui",
            "--coverage",
            fixture("cobertura.xml").to_str().unwrap(),
            "--repo",
            "o/r",
            "--run-id",
            "555",
            "--api-url",
            &api_url,
            "--github-token",
            "test-token",
            "--out",
            dir.join("ui.json").to_str().unwrap(),
        ])
        .env("RUNNER_NAME", "runner-unmatched")
        .env("GITHUB_EVENT_PATH", &event_file)
        .env("GITHUB_STEP_SUMMARY", &step_summary)
        .status()
        .unwrap();
    assert!(status2.success());

    server.join().unwrap();

    // Step summary has no embedded state blob.
    let step_md = fs::read_to_string(&step_summary).unwrap();
    assert!(!step_md.contains("barnacle:state:"));

    let st = state.lock().unwrap();
    assert_eq!(st.posts, 1);
    assert_eq!(st.patches, 1);
    assert_eq!(st.deletes, 1);
    assert_eq!(st.comments.len(), 2);
    assert_eq!(st.comments[0], (1, forged, 7));
    let final_comment = &st.comments[1].1;
    assert!(!final_comment.contains("`Forged`"));
    assert!(final_comment.contains("`Rust tests`"));
    assert!(final_comment.contains("`Go tests`"));
    assert!(final_comment.contains("`ui`"));
    assert!(final_comment.contains("**Total (3 jobs)**"));
    assert!(final_comment.contains("barnacle:state:z1:"));

    let _ = fs::remove_dir_all(dir);
}

#[test]
fn comment_subcommand_handles_non_pr_and_403_fork_permissions() {
    let dir = temp_dir("fork");
    let summary_json = dir.join("job.json");
    let step_summary = dir.join("step.md");

    run_from_args([
        "barnacle",
        "analyze",
        "--flag",
        "rust",
        "--job-timing",
        "false",
        "--coverage",
        fixture("lcov.info").to_str().unwrap(),
        "--out",
        summary_json.to_str().unwrap(),
    ])
    .unwrap();

    // 1. Non-PR push (`refs/heads/main`): writes step summary and exits 0 with zero HTTP calls.
    let status = barnacle_cmd()
        .args([
            "comment",
            "--summary",
            summary_json.to_str().unwrap(),
            "--repo",
            "o/r",
            "--github-token",
            "t",
            "--api-url",
            "http://127.0.0.1:1",
        ])
        .env_remove("GITHUB_EVENT_PATH")
        .env("GITHUB_REF", "refs/heads/main")
        .env("GITHUB_STEP_SUMMARY", &step_summary)
        .status()
        .unwrap();
    assert!(status.success());
    assert!(step_summary.is_file());

    // 2. Fork PR where POST returns 403: succeeds with warning by default, fails with --strict-permissions.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        // Two runs: (POST viewer, GET comments -> 200 [], POST -> 403) x 2.
        for _ in 0..2 {
            let (mut s0, _) = listener.accept().unwrap();
            let _ = read_http_request(&mut s0);
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{VIEWER_REPLY}",
                VIEWER_REPLY.len()
            );
            s0.write_all(reply.as_bytes()).unwrap();

            let (mut s1, _) = listener.accept().unwrap();
            let _ = read_http_request(&mut s1);
            s1.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n[]",
            )
            .unwrap();

            let (mut s2, _) = listener.accept().unwrap();
            let _ = read_http_request(&mut s2);
            let err_body = r#"{"message":"Resource not accessible by integration"}"#;
            let reply = format!(
                "HTTP/1.1 403 Forbidden\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                err_body.len(),
                err_body
            );
            s2.write_all(reply.as_bytes()).unwrap();
        }
    });

    let api_url = format!("http://{addr}");
    run_from_args([
        "barnacle",
        "comment",
        "--summary",
        summary_json.to_str().unwrap(),
        "--repo",
        "o/r",
        "--pr",
        "12",
        "--github-token",
        "fork-token",
        "--api-url",
        &api_url,
        "--step-summary",
        "false",
    ])
    .unwrap();

    let strict_err = run_from_args([
        "barnacle",
        "comment",
        "--summary",
        summary_json.to_str().unwrap(),
        "--repo",
        "o/r",
        "--pr",
        "12",
        "--github-token",
        "fork-token",
        "--api-url",
        &api_url,
        "--step-summary",
        "false",
        "--strict-permissions",
    ])
    .unwrap_err();
    assert!(strict_err.to_string().contains("lacks permission"));

    server.join().unwrap();
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn comment_subcommand_skips_a_pr_with_too_many_comments_to_scan() {
    let dir = temp_dir("too-many-comments");
    let summary_json = dir.join("job.json");
    run_from_args([
        "barnacle",
        "analyze",
        "--flag",
        "rust",
        "--job-timing",
        "false",
        "--coverage",
        fixture("lcov.info").to_str().unwrap(),
        "--out",
        summary_json.to_str().unwrap(),
    ])
    .unwrap();

    // Every page is full and none holds the marker, so the scan stops at its
    // page limit; any POST would create a possible duplicate.
    let page = format!("[{}]", vec![r#"{"id":2,"body":"other"}"#; 100].join(","));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let methods = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&methods);
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let (method, path, _) = read_http_request(&mut stream);
            let body = if path == "/graphql" {
                VIEWER_REPLY
            } else {
                seen.lock().unwrap().push(method);
                page.as_str()
            };
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(reply.as_bytes()).unwrap();
        }
    });

    run_from_args([
        "barnacle",
        "comment",
        "--summary",
        summary_json.to_str().unwrap(),
        "--repo",
        "o/r",
        "--pr",
        "12",
        "--github-token",
        "t",
        "--api-url",
        &format!("http://{addr}"),
        "--step-summary",
        "false",
    ])
    .unwrap();

    let methods = methods.lock().unwrap();
    assert_eq!(methods.len(), 100);
    assert!(methods.iter().all(|m| m == "GET"));
    let _ = fs::remove_dir_all(dir);
}

/// Serve one `200 OK` JSON response on a loopback port; returns the base URL.
fn serve_json_once(body: &'static str) -> (String, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let _ = read_http_request(&mut stream);
        let reply = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        stream.write_all(reply.as_bytes()).unwrap();
    });
    (format!("http://{addr}"), server)
}

/// Spawned rather than in-process: the defaults come from Actions env vars,
/// which are set on CI runners and must be controlled per run.
fn analyze_cmd(out: &Path) -> Command {
    let mut cmd = barnacle_cmd();
    cmd.args(["analyze", "--out", out.to_str().unwrap()])
        .env_remove("GITHUB_JOB")
        .env_remove("GITHUB_WORKFLOW")
        .env_remove("GITHUB_EVENT_PATH")
        .env_remove("GITHUB_SHA")
        .env_remove("RUNNER_NAME");
    cmd
}

fn read_summary(path: &Path) -> JobSummary {
    serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
}

#[test]
fn analyze_adopts_the_api_job_name_and_actions_env() {
    let (api_url, server) = serve_json_once(
        r#"{"jobs":[{"name":"Run build tests","status":"in_progress","started_at":"2026-12-15T00:00:02Z","steps":[]}]}"#,
    );
    let dir = temp_dir("api-job-name");
    let out = dir.join("out.json");
    let event = dir.join("event.json");
    fs::write(&event, r#"{"pull_request":{"head":{"sha":"feedface"}}}"#).unwrap();

    let status = analyze_cmd(&out)
        .args(["--repo", "o/r", "--run-id", "9", "--github-token", "t"])
        .args(["--api-url", &api_url])
        .env("GITHUB_JOB", "build")
        .env("GITHUB_WORKFLOW", "CI")
        .env("GITHUB_EVENT_PATH", &event)
        .env("GITHUB_SHA", "not-the-pr-head")
        .status()
        .unwrap();
    assert!(status.success());
    server.join().unwrap();

    let summary = read_summary(&out);
    assert_eq!(summary.flag, "build", "flag defaults to $GITHUB_JOB");
    assert_eq!(summary.job_name, "Run build tests", "API display name wins");
    assert_eq!(
        summary.key, "Run build tests [build]",
        "key follows the name"
    );
    assert_eq!(summary.workflow.as_deref(), Some("CI"));
    assert_eq!(
        summary.head_sha.as_deref(),
        Some("feedface"),
        "PR head beats $GITHUB_SHA"
    );
    assert!(summary.job.is_some());
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn analyze_names_a_matrix_leg_from_its_values_without_the_api() {
    let dir = temp_dir("matrix-job-name");
    let out = dir.join("out.json");
    let matrix = "{\n  \"os\": \"ubuntu-latest\",\n  \"rust\": \"stable\"\n}";

    let status = analyze_cmd(&out)
        .args(["--matrix", matrix])
        .env("GITHUB_JOB", "test")
        .status()
        .unwrap();
    assert!(status.success());

    let summary = read_summary(&out);
    assert_eq!(summary.job_name, "test (ubuntu-latest, stable)");
    assert_eq!(summary.key, "test (ubuntu-latest, stable) [test]");

    let status = analyze_cmd(&out)
        .args(["--matrix", "{", "--job-name", "explicit"])
        .env("GITHUB_JOB", "test")
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(read_summary(&out).job_name, "explicit", "job-name wins");

    let output = analyze_cmd(&out)
        .args(["--matrix", "{"])
        .env("GITHUB_JOB", "test")
        .output()
        .unwrap();
    assert!(output.status.success(), "invalid matrix only warns");
    assert!(String::from_utf8_lossy(&output.stderr).contains("ignoring --matrix"));
    assert_eq!(read_summary(&out).job_name, "test");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn analyze_keeps_an_explicit_job_name_over_the_api_name() {
    let (api_url, server) = serve_json_once(
        r#"{"jobs":[{"name":"Run build tests","status":"in_progress","started_at":"2026-12-15T00:00:02Z","steps":[]}]}"#,
    );
    let dir = temp_dir("explicit-job-name");
    let out = dir.join("out.json");

    let status = analyze_cmd(&out)
        .args(["--repo", "o/r", "--run-id", "9", "--github-token", "t"])
        .args([
            "--api-url",
            &api_url,
            "--flag",
            "rust",
            "--job-name",
            "build",
        ])
        .status()
        .unwrap();
    assert!(status.success());
    server.join().unwrap();

    let summary = read_summary(&out);
    assert_eq!(summary.job_name, "build");
    assert_eq!(summary.key, "build [rust]");
    assert_eq!(summary.job.unwrap().name, "Run build tests");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn analyze_falls_back_to_default_flag_and_github_sha() {
    let dir = temp_dir("env-fallbacks");
    let out = dir.join("out.json");

    let status = analyze_cmd(&out)
        .args(["--job-timing", "false", "--head-sha", "  "])
        .env("GITHUB_SHA", "cafe")
        .status()
        .unwrap();
    assert!(status.success());

    let summary = read_summary(&out);
    assert_eq!(summary.flag, "default");
    assert_eq!(summary.job_name, "default");
    assert_eq!(summary.key, "default");
    assert_eq!(summary.workflow, None);
    assert_eq!(
        summary.head_sha.as_deref(),
        Some("cafe"),
        "blank --head-sha is ignored"
    );
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn analyze_reads_retries_from_a_vitest_json_report() {
    let dir = fs::canonicalize(temp_dir("vitest-json")).unwrap();
    let out = dir.join("out.json");
    let report = dir.join("vitest.json");
    let file = dir.join("src/retry.test.js");
    fs::write(
        &report,
        format!(
            r#"{{"testResults":[{{"name":{file:?},"status":"passed","message":"","assertionResults":[
  {{"ancestorTitles":[],"title":"fails once, then passes","status":"passed","duration":2.5,"failureMessages":["AssertionError: expected 1 to be 2"]}}
]}}]}}"#
        ),
    )
    .unwrap();

    let status = analyze_cmd(&out)
        .current_dir(&dir)
        .args(["--job-timing", "false", "--tests", "vitest.json"])
        .status()
        .unwrap();
    assert!(status.success());

    let tests = read_summary(&out).tests.unwrap();
    assert_eq!((tests.total, tests.passed, tests.flaky), (1, 1, 1));
    assert_eq!(tests.flaky_tests[0].suite, "src/retry.test.js");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn analyze_names_the_file_that_failed_to_read_or_parse() {
    let dir = temp_dir("bad-inputs");
    let garbage = dir.join("garbage.txt");
    let not_utf8 = dir.join("not-utf8.bin");
    fs::write(&garbage, "not a report").unwrap();
    fs::write(&not_utf8, [0xff, 0xfe, 0x00]).unwrap();

    for (arg, path, expected) in [
        ("--junit", &garbage, "failed to parse JUnit XML"),
        ("--junit", &not_utf8, "failed to read JUnit file"),
        ("--tests", &garbage, "failed to parse test report"),
        ("--tests", &not_utf8, "failed to read test report"),
        ("--coverage", &garbage, "failed to parse coverage file"),
        ("--coverage", &not_utf8, "failed to read coverage file"),
    ] {
        let err = run_from_args([
            "barnacle",
            "analyze",
            "--job-timing",
            "false",
            arg,
            path.to_str().unwrap(),
        ])
        .unwrap_err();
        assert!(err.to_string().contains(expected), "{arg}: {err:#}");
    }
    let _ = fs::remove_dir_all(dir);
}

fn write_summary_file(dir: &Path) -> PathBuf {
    let path = dir.join("summary.json");
    let job = JobSummary {
        head_sha: Some("abc1234def".to_owned()),
        ..JobSummary::new("Rust tests", "rust")
    };
    fs::write(&path, serde_json::to_string(&job).unwrap()).unwrap();
    path
}

#[test]
fn render_and_refresh_reject_unusable_summary_inputs() {
    let dir = temp_dir("render-errors");
    let summary = write_summary_file(&dir);
    let not_utf8 = dir.join("not-utf8.json");
    let invalid = dir.join("invalid.json");
    fs::write(&not_utf8, [0xff, 0xfe]).unwrap();
    fs::write(&invalid, "{}").unwrap();
    let summary = summary.to_str().unwrap();
    let missing = dir.join("missing.md");

    let cases: [(&[&str], &str); 6] = [
        (&["render", "--summary", ""], "no summary files matched"),
        // A pattern matching only a directory counts as matching nothing.
        (
            &["render", "--summary", dir.to_str().unwrap()],
            "matched no files",
        ),
        (
            &["render", "--summary", not_utf8.to_str().unwrap()],
            "failed to read summary",
        ),
        (
            &["render", "--summary", invalid.to_str().unwrap()],
            "invalid JobSummary JSON",
        ),
        (
            &[
                "render",
                "--summary",
                summary,
                "--existing",
                missing.to_str().unwrap(),
            ],
            "failed to read",
        ),
        (
            &[
                "refresh",
                "--summary",
                "# only a comment",
                "--repo",
                "o/r",
                "--run-id",
                "1",
                "--github-token",
                "t",
            ],
            "no summary files matched",
        ),
    ];
    for (args, expected) in cases {
        let argv = std::iter::once("barnacle").chain(args.iter().copied());
        let err = run_from_args(argv).unwrap_err();
        assert!(err.to_string().contains(expected), "{args:?}: {err:#}");
    }
    let _ = fs::remove_dir_all(dir);
}

#[cfg(unix)]
#[test]
fn expand_patterns_reports_unreadable_directories() {
    use std::os::unix::fs::PermissionsExt;

    let dir = temp_dir("glob-unreadable");
    let locked = dir.join("locked");
    fs::create_dir_all(&locked).unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    // Root ignores directory permissions; only assert where they apply.
    if fs::read_dir(&locked).is_err() {
        let pattern = format!("{}/*.json", locked.display());
        let err = run_from_args(["barnacle", "render", "--summary", &pattern]).unwrap_err();
        assert!(err.to_string().contains("attempting to read"), "{err:#}");
    }
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn render_links_the_env_repo_and_writes_the_step_summary() {
    let dir = temp_dir("render-env");
    let summary = write_summary_file(&dir);
    let step = dir.join("step.md");

    let output = barnacle_cmd()
        .args([
            "render",
            "--step-summary",
            "--summary",
            summary.to_str().unwrap(),
        ])
        .env("GITHUB_SERVER_URL", "https://ghe.example/")
        .env("GITHUB_REPOSITORY", "o/r")
        .env("GITHUB_STEP_SUMMARY", &step)
        .output()
        .unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(
        stdout.contains("(https://ghe.example/o/r/commit/abc1234def)"),
        "{stdout}"
    );
    assert!(
        fs::read_to_string(&step)
            .unwrap()
            .contains("## Barnacle CI\n")
    );

    // No repo in the env: no commit link, and no step summary to append to.
    let output = barnacle_cmd()
        .args([
            "render",
            "--step-summary",
            "--summary",
            summary.to_str().unwrap(),
        ])
        .env_remove("GITHUB_REPOSITORY")
        .output()
        .unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(
        stdout.contains("Commit: `abc1234`") && !stdout.contains("/commit/"),
        "{stdout}"
    );

    // A step summary path that cannot be opened for append is an error.
    let output = barnacle_cmd()
        .args([
            "render",
            "--step-summary",
            "--summary",
            summary.to_str().unwrap(),
        ])
        .env("GITHUB_STEP_SUMMARY", &dir)
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("failed to open GITHUB_STEP_SUMMARY"),
        "{stderr}"
    );
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn run_warns_when_a_pr_lacks_repo_or_token_and_skips_without_a_pr() {
    let dir = temp_dir("run-no-token");
    let run = |extra: &[&str]| {
        barnacle_cmd()
            .current_dir(&dir)
            .args(["run", "--job-timing", "false", "--step-summary", "false"])
            .args(["--out", "summary.json"])
            .args(extra)
            .env_remove("GITHUB_REPOSITORY")
            .env_remove("GITHUB_TOKEN")
            .env_remove("GITHUB_EVENT_PATH")
            .env_remove("GITHUB_REF")
            .output()
            .unwrap()
    };

    let with_pr = run(&["--pr", "5"]);
    assert!(with_pr.status.success());
    let stderr = String::from_utf8(with_pr.stderr).unwrap();
    assert!(stderr.contains("PR detected, but"), "{stderr}");

    let without_pr = run(&[]);
    assert!(without_pr.status.success());
    assert!(String::from_utf8(without_pr.stderr).unwrap().is_empty());
    // `--out` with a bare file name resolves against the working directory.
    assert!(dir.join("summary.json").is_file());
    let _ = fs::remove_dir_all(dir);
}

fn read_http_request(stream: &mut std::net::TcpStream) -> (String, String, String) {
    let request = read_raw_request(stream);
    let body = String::from_utf8(request.body).unwrap();
    (request.method, request.path, body)
}

struct RawRequest {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl RawRequest {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

fn read_raw_request(stream: &mut std::net::TcpStream) -> RawRequest {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end;
    loop {
        let n = stream.read(&mut chunk).unwrap();
        assert!(n > 0, "unexpected EOF reading HTTP headers");
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            header_end = pos + 4;
            break;
        }
    }
    let header_str = std::str::from_utf8(&buf[..header_end]).unwrap();
    let mut lines = header_str.lines();
    let request_line = lines.next().unwrap();
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap().to_owned();
    let path = parts.next().unwrap().to_owned();

    let headers: Vec<(String, String)> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
        .collect();
    let content_length = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
        .map_or(0, |(_, v)| v.parse().unwrap());
    while buf.len() < header_end + content_length {
        let n = stream.read(&mut chunk).unwrap();
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    RawRequest {
        method,
        path,
        headers,
        body: buf[header_end..header_end + content_length].to_vec(),
    }
}

fn reply(stream: &mut std::net::TcpStream, status: &str, content_type: &str, body: &[u8]) {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).unwrap();
    stream.write_all(body).unwrap();
}

/// Serves the OIDC token endpoint and then `POST /v1/ingest`, answering the
/// upload with `status`; returns the base URL and the upload as received.
fn serve_ingest(
    status: &'static str,
    body: Vec<u8>,
) -> (String, thread::JoinHandle<(RawRequest, RawRequest)>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let token = read_raw_request(&mut stream);
        reply(
            &mut stream,
            "200 OK",
            "application/json",
            br#"{"value":"oidc-jwt"}"#,
        );
        drop(stream);
        let (mut stream, _) = listener.accept().unwrap();
        let upload = read_raw_request(&mut stream);
        let content_type = if status.starts_with("200") {
            "application/x-protobuf"
        } else {
            "text/plain"
        };
        reply(&mut stream, status, content_type, &body);
        (token, upload)
    });
    (base, server)
}

fn ingest_cmd(base: &str) -> Command {
    let mut cmd = barnacle_cmd();
    cmd.args([
        "ingest",
        "--junit",
        fixture("nextest-junit.xml").to_str().unwrap(),
        "--flag",
        "rust",
        "--job-name",
        "Test",
        "--job-timing",
        "false",
        "--pr",
        "7",
        "--job-status",
        "failure",
        "--barnacle-api-url",
        base,
    ])
    .env(
        "ACTIONS_ID_TOKEN_REQUEST_URL",
        format!("{base}/token?api-version=2.0"),
    )
    .env("ACTIONS_ID_TOKEN_REQUEST_TOKEN", "runner-token")
    .env("RUNNER_OS", "Linux")
    .env("RUNNER_NAME", "GitHub Actions 7");
    cmd
}

#[test]
fn ingest_uploads_the_results_with_an_oidc_token() {
    let response = IngestResponse {
        duration: Some(DurationBaseline {
            p50_ms: 42_000,
            window_days: 14,
            samples: 6,
        }),
        ..IngestResponse::default()
    };
    let (base, server) = serve_ingest("200 OK", response.encode_to_vec());
    let output = ingest_cmd(&base).output().unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(output.status.success(), "{stderr}");
    assert!(output.stdout.is_empty());
    assert!(
        stderr.contains("duration baseline: p50 42.0s over 6 runs in 14 days"),
        "{stderr}"
    );

    let (token, upload) = server.join().unwrap();
    assert_eq!(token.method, "GET");
    let audience = format!("audience={}", base.replace(':', "%3A").replace('/', "%2F"));
    assert!(
        token.path.starts_with("/token?api-version=2.0&"),
        "{}",
        token.path
    );
    assert!(token.path.ends_with(&audience), "{}", token.path);
    assert_eq!(token.header("Authorization"), Some("Bearer runner-token"));

    assert_eq!(
        (upload.method.as_str(), upload.path.as_str()),
        ("POST", "/v1/ingest")
    );
    assert_eq!(upload.header("Authorization"), Some("Bearer oidc-jwt"));
    assert_eq!(
        upload.header("Content-Type"),
        Some("application/x-protobuf")
    );
    assert_eq!(upload.header("Content-Encoding"), Some("gzip"));
    let mut raw = Vec::new();
    GzDecoder::new(upload.body.as_slice())
        .read_to_end(&mut raw)
        .unwrap();
    let request = IngestRequest::decode(raw.as_slice()).unwrap();
    assert_eq!(request.job_name, "Test");
    assert_eq!(request.flag, "rust");
    assert_eq!(request.pr_number, Some(7));
    assert!(!request.tests.is_empty());
    assert!(request.tests.iter().any(|t| t.retries > 0));
    // Without job timing the runner name is what identifies the job.
    assert_eq!(request.job, None);
    assert_eq!(request.runner_name.as_deref(), Some("GitHub Actions 7"));
}

#[test]
fn ingest_warns_instead_of_failing_when_rejected() {
    let (base, server) = serve_ingest(
        "403 Forbidden",
        b"repository octo/repo is not enabled".to_vec(),
    );
    let output = ingest_cmd(&base).output().unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(output.status.success(), "{stderr}");
    assert!(stderr.contains("ingest failed"), "{stderr}");
    assert!(
        stderr.contains("install the Barnacle GitHub App"),
        "{stderr}"
    );
    assert!(stderr.contains("is not enabled"), "{stderr}");
    server.join().unwrap();
}

#[test]
fn ingest_skips_without_an_oidc_token() {
    let output = barnacle_cmd()
        .args(["ingest", "--job-timing", "false"])
        .env_remove("ACTIONS_ID_TOKEN_REQUEST_URL")
        .env_remove("ACTIONS_ID_TOKEN_REQUEST_TOKEN")
        .output()
        .unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(output.status.success(), "{stderr}");
    assert!(stderr.contains("skipping ingest"), "{stderr}");
}

#[test]
fn ingest_warns_when_the_reports_cannot_be_read() {
    let output = barnacle_cmd()
        .args([
            "ingest",
            "--junit",
            "does-not-exist-*.xml",
            "--job-timing",
            "false",
        ])
        .output()
        .unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(output.status.success(), "{stderr}");
    assert!(stderr.contains("skipping ingest"), "{stderr}");
}

#[test]
fn run_marks_known_flaky_failures_in_the_summary() {
    let response = IngestResponse {
        flaky_tests: vec![FlakyTest {
            suite: "barnacle_core".into(),
            name: "junit::handles_malformed_entity".into(),
            flaky_failures: 2,
            runs: 7,
            last_flaky_at: None,
        }],
        ..IngestResponse::default()
    };
    let (base, server) = serve_ingest("200 OK", response.encode_to_vec());
    let dir = temp_dir("run-known-flaky");
    let output = barnacle_cmd()
        .current_dir(&dir)
        .args([
            "run",
            "--junit",
            fixture("nextest-junit.xml").to_str().unwrap(),
            "--ingest",
            "--comment",
            "false",
            "--step-summary",
            "false",
            "--job-timing",
            "false",
            "--out",
            "summary.json",
            "--barnacle-api-url",
            &base,
        ])
        .env("ACTIONS_ID_TOKEN_REQUEST_URL", format!("{base}/token"))
        .env("ACTIONS_ID_TOKEN_REQUEST_TOKEN", "runner-token")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    server.join().unwrap();
    let summary: JobSummary =
        serde_json::from_str(&fs::read_to_string(dir.join("summary.json")).unwrap()).unwrap();
    let failures = summary.tests.unwrap().failures;
    assert_eq!(failures.len(), 1);
    assert_eq!(
        failures[0].known_flaky,
        Some(KnownFlaky {
            flaky_failures: 2,
            runs: 7,
            last_flaky_on: None,
        })
    );
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn run_reads_the_reports_it_finds_when_none_are_named() {
    let dir = temp_dir("detect");
    copy_fixture(
        "nextest-junit.xml",
        &dir.join("target/nextest/ci/junit.xml"),
    );
    copy_fixture("lcov.info", &dir.join("coverage/lcov.info"));

    let output = detect_cmd(&dir, &["--detect", "true"]).output().unwrap();

    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(output.status.success(), "{stderr}");
    let junit = Path::new("target/nextest/ci/junit.xml");
    let lcov = Path::new("coverage/lcov.info");
    let found = format!("found reports: {}, {}", junit.display(), lcov.display());
    assert!(stderr.contains(&found), "{stderr}");
    let summary = read_summary(&dir.join("summary.json"));
    assert!(summary.tests.is_some_and(|t| t.total > 0));
    assert!(summary.coverage.is_some());
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn run_without_found_reports_fails_unless_allowed_and_is_off_by_default() {
    let dir = temp_dir("detect-none");

    let failed = detect_cmd(&dir, &["--detect", "true"]).output().unwrap();
    assert!(!failed.status.success());
    let stderr = String::from_utf8(failed.stderr).unwrap();
    assert!(
        stderr.contains("none found; searched tests: **/junit.xml"),
        "{stderr}"
    );

    let allowed = detect_cmd(&dir, &["--detect", "true", "--allow-missing"])
        .output()
        .unwrap();
    assert!(allowed.status.success());
    let stderr = String::from_utf8(allowed.stderr).unwrap();
    assert!(
        stderr.contains("warning: no report paths given"),
        "{stderr}"
    );
    assert!(read_summary(&dir.join("summary.json")).tests.is_none());

    let off = detect_cmd(&dir, &[]).output().unwrap();
    assert!(off.status.success());
    assert!(String::from_utf8(off.stderr).unwrap().is_empty());
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn run_skips_a_found_report_it_cannot_parse() {
    let dir = temp_dir("detect-bad");
    fs::write(dir.join("junit.xml"), "<testsuite").unwrap();
    fs::write(dir.join("coverage.xml"), "<coverage").unwrap();
    copy_fixture("lcov.info", &dir.join("lcov.info"));

    let output = detect_cmd(&dir, &["--detect", "true"]).output().unwrap();

    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(output.status.success(), "{stderr}");
    for expected in [
        "skipping a found report: failed to parse test report junit.xml",
        "skipping a found report: failed to parse coverage file coverage.xml",
    ] {
        assert!(stderr.contains(expected), "{stderr}");
    }
    let summary = read_summary(&dir.join("summary.json"));
    assert!(summary.tests.is_none());
    assert!(summary.coverage.is_some());
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn run_warns_when_git_cannot_say_which_found_reports_it_tracks() {
    let dir = temp_dir("detect-git");
    copy_fixture("lcov.info", &dir.join("lcov.info"));

    // Not a git work tree, then no git on PATH.
    for path in [None, Some("")] {
        let mut cmd = detect_cmd(&dir, &["--detect", "true"]);
        if let Some(path) = path {
            cmd.env("PATH", path);
        }
        let output = cmd.output().unwrap();

        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(output.status.success(), "{stderr}");
        assert!(
            stderr.contains("could not check which found reports git tracks"),
            "{stderr}"
        );
        assert!(read_summary(&dir.join("summary.json")).coverage.is_some());
    }
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn run_reads_only_the_named_reports_when_one_is_named() {
    let dir = temp_dir("detect-named");
    copy_fixture("nextest-junit.xml", &dir.join("junit.xml"));
    copy_fixture("lcov.info", &dir.join("lcov.info"));

    let output = detect_cmd(&dir, &["--detect", "true", "--coverage", "lcov.info"])
        .output()
        .unwrap();

    assert!(output.status.success());
    let summary = read_summary(&dir.join("summary.json"));
    assert!(summary.tests.is_none());
    assert!(summary.coverage.is_some());
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn run_uploads_when_ingest_is_enabled() {
    let (base, server) = serve_ingest("200 OK", Vec::new());
    let dir = temp_dir("run-ingest");
    let output = barnacle_cmd()
        .current_dir(&dir)
        .args([
            "run",
            "--ingest",
            "--comment",
            "false",
            "--step-summary",
            "false",
            "--job-timing",
            "false",
            "--out",
            "summary.json",
            "--barnacle-api-url",
            &base,
        ])
        .env("ACTIONS_ID_TOKEN_REQUEST_URL", format!("{base}/token"))
        .env("ACTIONS_ID_TOKEN_REQUEST_TOKEN", "runner-token")
        .output()
        .unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(output.status.success(), "{stderr}");
    assert!(stderr.contains("not enough history yet"), "{stderr}");
    let (_, upload) = server.join().unwrap();
    assert_eq!(upload.path, "/v1/ingest");
    let _ = fs::remove_dir_all(dir);
}

/// `barnacle run` on PR #7 with ingest, where the upload returns `writer`;
/// returns stderr and the decoded upload. GitHub is unreachable, so a test
/// that expects no comment fails if the CLI tries to write one.
fn run_with_writer(writer: CommentWriter, name: &str, actions: bool) -> (String, IngestRequest) {
    let response = IngestResponse {
        comment_writer: writer.into(),
        ..IngestResponse::default()
    };
    let (base, server) = serve_ingest("200 OK", response.encode_to_vec());
    let dir = temp_dir(name);
    let mut cmd = barnacle_cmd();
    if actions {
        cmd.env("GITHUB_ACTIONS", "true");
    }
    let output = cmd
        .current_dir(&dir)
        .args([
            "run",
            "--junit",
            fixture("nextest-junit.xml").to_str().unwrap(),
            "--ingest",
            "--pr",
            "7",
            "--step-summary",
            "false",
            "--job-timing",
            "false",
            "--out",
            "summary.json",
            "--repo",
            "o/r",
            "--api-url",
            "http://127.0.0.1:1",
            "--barnacle-api-url",
            &base,
        ])
        .env_remove("GITHUB_TOKEN")
        .env("ACTIONS_ID_TOKEN_REQUEST_URL", format!("{base}/token"))
        .env("ACTIONS_ID_TOKEN_REQUEST_TOKEN", "runner-token")
        .output()
        .unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(output.status.success(), "{stderr}");
    let (_, upload) = server.join().unwrap();
    let mut raw = Vec::new();
    GzDecoder::new(upload.body.as_slice())
        .read_to_end(&mut raw)
        .unwrap();
    let _ = fs::remove_dir_all(dir);
    (stderr, IngestRequest::decode(raw.as_slice()).unwrap())
}

#[test]
fn run_leaves_the_comment_to_the_app_when_the_api_says_so() {
    let (stderr, request) = run_with_writer(CommentWriter::App, "run-app-comment", false);
    assert!(
        stderr.contains("the Barnacle App writes the PR #7 comment"),
        "{stderr}"
    );
    assert!(!stderr.contains("GITHUB_TOKEN is unset"), "{stderr}");
    assert!(request.defer_comment);
    let failed: Vec<_> = request
        .tests
        .iter()
        .filter(|t| t.status() == TestStatus::Failed)
        .collect();
    assert!(!failed.is_empty());
    assert!(failed.iter().all(|t| t.message.is_some()));
    assert!(
        request
            .tests
            .iter()
            .filter(|t| t.status() != TestStatus::Failed)
            .all(|t| t.message.is_none())
    );
}

#[test]
fn run_writes_the_comment_and_points_at_the_missing_permission() {
    for (actions, prefix) in [(true, "::notice::barnacle: "), (false, "barnacle: ")] {
        let (stderr, request) = run_with_writer(
            CommentWriter::CliPermissionMissing,
            "run-permission-missing",
            actions,
        );
        assert!(request.defer_comment);
        let notice = format!("{prefix}approve the Barnacle App's Pull requests write");
        assert!(stderr.contains(&notice), "{stderr}");
        // The CLI goes on to write the comment itself.
        assert!(stderr.contains("GITHUB_TOKEN is unset"), "{stderr}");
    }
}

/// `run` in `dir`, naming no reports unless `extra` does.
fn detect_cmd(dir: &Path, extra: &[&str]) -> Command {
    let mut cmd = barnacle_cmd();
    cmd.current_dir(dir)
        .args(["run", "--comment", "false", "--step-summary", "false"])
        .args(["--job-timing", "false", "--out", "summary.json"])
        .args(extra)
        .env_remove("GITHUB_JOB")
        .env_remove("GITHUB_EVENT_PATH");
    cmd
}

fn copy_fixture(name: &str, to: &Path) {
    fs::create_dir_all(to.parent().unwrap()).unwrap();
    fs::copy(fixture(name), to).unwrap();
}

#[test]
fn run_reports_config_problems_in_the_step_summary() {
    let dir = temp_dir("config");
    let run = |config: &Path| {
        let step = dir.join("step.md");
        let _ = fs::remove_file(&step);
        let output = barnacle_cmd()
            .args([
                "run",
                "--junit",
                fixture("nextest-junit.xml").to_str().unwrap(),
                "--comment",
                "false",
                "--config",
                config.to_str().unwrap(),
                "--out",
                dir.join("out.json").to_str().unwrap(),
            ])
            .env("GITHUB_STEP_SUMMARY", &step)
            .output()
            .unwrap();
        assert!(output.status.success());
        (
            fs::read_to_string(&step).unwrap(),
            String::from_utf8(output.stderr).unwrap(),
        )
    };

    let broken = dir.join("broken.yml");
    fs::write(&broken, "check:\n  tests: maybe\n").unwrap();
    let (step, stderr) = run(&broken);
    assert!(step.contains("## Barnacle CI\n"), "{step}");
    assert!(
        step.contains(&format!(
            "> [!WARNING]\n> `{}` has problems, so Barnacle does not apply its rules until \
             they are fixed:\n\n- `check.tests`: `maybe` is not off, warn or fail",
            broken.display()
        )),
        "{step}"
    );
    assert!(
        stderr.contains("check.tests: `maybe` is not off, warn or fail"),
        "{stderr}"
    );

    let valid = dir.join("valid.yml");
    fs::write(&valid, "check:\n  tests: fail\n").unwrap();
    let (step, stderr) = run(&valid);
    assert!(!step.contains("[!WARNING]"), "{step}");
    assert!(!stderr.contains("yml"), "{stderr}");

    let newer = dir.join("newer.yml");
    fs::write(&newer, "check:\n  tests: fail\nnotify:\n  when: off\n").unwrap();
    let (step, stderr) = run(&newer);
    assert!(!step.contains("[!WARNING]"), "{step}");
    assert!(
        stderr.contains("sections this release does not read: notify"),
        "{stderr}"
    );

    // A directory in place of the file: the run warns and carries on.
    let (step, stderr) = run(&dir);
    assert!(!step.contains("[!WARNING]"), "{step}");
    assert!(stderr.contains("failed to read"), "{stderr}");

    let (step, stderr) = run(&dir.join("missing.yml"));
    assert!(!step.contains("[!WARNING]"), "{step}");
    assert!(!stderr.contains("yml"), "{stderr}");
}

#[test]
fn comment_subcommand_creates_no_comment_when_nothing_in_when_fires() {
    let dir = temp_dir("comment-when");
    let summary_json = dir.join("job.json");
    run_from_args([
        "barnacle",
        "analyze",
        "--flag",
        "rust",
        "--job-timing",
        "false",
        "--junit",
        fixture("nextest-junit.xml").to_str().unwrap(),
        "--out",
        summary_json.to_str().unwrap(),
    ])
    .unwrap();
    let config = dir.join("barnacle.yml");
    // The summaries carry no baselines, so neither can fire here.
    fs::write(&config, "comment:\n  when: [duration, coverage]\n").unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let methods = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&methods);
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let (method, path, _) = read_http_request(&mut stream);
            let body = if path == "/graphql" {
                VIEWER_REPLY
            } else {
                seen.lock().unwrap().push(method);
                "[]"
            };
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(reply.as_bytes()).unwrap();
        }
    });

    let output = barnacle_cmd()
        .args([
            "comment",
            "--summary",
            summary_json.to_str().unwrap(),
            "--repo",
            "o/r",
            "--pr",
            "12",
            "--github-token",
            "t",
            "--api-url",
            &format!("http://{addr}"),
            "--step-summary",
            "false",
            "--config",
            config.to_str().unwrap(),
        ])
        .env_remove("GITHUB_ACTIONS")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("no PR #12 comment created: the config's `comment.when`"),
        "{stderr}"
    );
    assert_eq!(*methods.lock().unwrap(), ["GET"]);
    let _ = fs::remove_dir_all(dir);
}
