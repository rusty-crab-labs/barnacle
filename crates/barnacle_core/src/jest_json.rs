//! Parser for the JSON report of `jest --json`, which Vitest's `json`
//! reporter also writes. Unlike jest-junit and Vitest's JUnit reporter, it
//! records a test that failed and then passed on a retry.

use serde::Deserialize;

use crate::Result;
use crate::model::{TestCase, TestStatus, seconds_to_ms, short_message};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Report {
    test_results: Vec<FileResult>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FileResult {
    #[serde(default)]
    name: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    message: String,
    #[serde(default)]
    assertion_results: Vec<AssertionResult>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AssertionResult {
    #[serde(default)]
    ancestor_titles: Vec<String>,
    #[serde(default)]
    title: String,
    #[serde(default)]
    status: String,
    duration: Option<f64>,
    #[serde(default)]
    failure_messages: Vec<String>,
    /// Jest only: every attempt, the retries included.
    invocations: Option<u32>,
}

/// Parses a report; test file paths under `root` become relative to it, as
/// in the JUnit reports of Vitest and jest-junit.
pub fn parse(input: &str, root: &str) -> Result<Vec<TestCase>> {
    let report: Report = serde_json::from_str(input)?;
    let mut cases = Vec::new();
    for file in report.test_results {
        let suite = relative(&file.name, root);
        let before = cases.len();
        cases.extend(
            file.assertion_results
                .into_iter()
                .map(|a| test_case(a, suite)),
        );
        let test_failed = cases[before..]
            .iter()
            .any(|case| case.status == TestStatus::Failed);
        // A file that fails to load, or whose hooks fail, has no failed
        // test; Vitest's JUnit reporter writes it as a test named after the
        // file, so a failed file is not read as green.
        if file.status == "failed"
            && !test_failed
            && let Some(message) = file_message(&file.message)
        {
            let mut case = TestCase::new(suite, suite, TestStatus::Failed);
            case.message = Some(message);
            cases.push(case);
        }
    }
    Ok(cases)
}

fn test_case(result: AssertionResult, suite: &str) -> TestCase {
    let mut path = result.ancestor_titles;
    path.push(result.title);
    let name = path.join(" > ");
    let status = match result.status.as_str() {
        "passed" => TestStatus::Passed,
        "failed" => TestStatus::Failed,
        _ => TestStatus::Skipped,
    };
    let mut case = TestCase::new(suite, name, status);
    case.duration_ms = result
        .duration
        .map(|ms| seconds_to_ms(ms / 1000.0))
        .unwrap_or(0);
    case.retries = match result.invocations {
        Some(invocations) => invocations.saturating_sub(1),
        // Vitest keeps the errors of failed attempts on a test that passed
        // later. It does not record how many attempts failed, and one attempt
        // can fail more than once (`expect.soft`), so it counts as one retry.
        None => u32::from(status == TestStatus::Passed && !result.failure_messages.is_empty()),
    };
    if status == TestStatus::Failed {
        case.message = result
            .failure_messages
            .first()
            .and_then(|message| short_message(&strip_ansi(message)));
    }
    case
}

fn relative<'a>(path: &'a str, root: &str) -> &'a str {
    let root = root.trim_end_matches(['/', '\\']);
    if root.is_empty() {
        return path;
    }
    path.strip_prefix(root)
        .and_then(|rest| rest.strip_prefix(['/', '\\']))
        .filter(|rest| !rest.is_empty())
        .unwrap_or(path)
}

/// Jest opens the message with a `● Test suite failed to run` heading.
fn file_message(message: &str) -> Option<String> {
    let text = strip_ansi(message);
    let body: Vec<&str> = text
        .lines()
        .filter(|line| !line.trim_start().starts_with('\u{25cf}'))
        .collect();
    short_message(&body.join("\n"))
}

/// Jest colors its messages when the terminal takes color, for example with
/// `FORCE_COLOR` set.
fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            // A CSI sequence: `ESC [`, parameters, then a final letter.
            if chars.next_if_eq(&'[').is_some() {
                for c in chars.by_ref() {
                    if c.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOT: &str = "/home/runner/work/app/app";

    #[test]
    fn reads_vitest_retries_from_failure_messages() {
        let json = r#"{"numTotalTests":4,"testResults":[{"name":"/home/runner/work/app/app/src/retry.test.js","status":"failed","message":"","assertionResults":[
  {"ancestorTitles":[],"fullName":"passes","status":"passed","title":"passes","duration":0.55,"failureMessages":[]},
  {"ancestorTitles":["api","client"],"fullName":"api client fails once, then passes","status":"passed","title":"fails once, then passes","duration":2.02,"failureMessages":["AssertionError: expected 1 to be 2 // Object.is equality\n    at src/retry.test.js:4:73"]},
  {"ancestorTitles":[],"fullName":"always fails","status":"failed","title":"always fails","duration":0.37,"failureMessages":["AssertionError: expected 1 to be 2","AssertionError: expected 1 to be 2"]},
  {"ancestorTitles":[],"fullName":"todo","status":"todo","title":"todo","failureMessages":[]}
]}]}"#;
        let cases = parse(json, ROOT).unwrap();
        assert_eq!(cases.len(), 4);
        assert!(cases.iter().all(|c| c.suite == "src/retry.test.js"));
        assert_eq!(cases[0].duration_ms, 1);
        assert_eq!(cases[1].name, "api > client > fails once, then passes");
        assert!(cases[1].is_flaky());
        assert_eq!(cases[1].message, None);
        assert_eq!(cases[2].status, TestStatus::Failed);
        assert_eq!(cases[2].retries, 0);
        assert_eq!(
            cases[2].message.as_deref(),
            Some("AssertionError: expected 1 to be 2")
        );
        assert_eq!(cases[3].status, TestStatus::Skipped);
        assert_eq!(cases[3].duration_ms, 0);
    }

    #[test]
    fn reads_jest_retries_from_invocations() {
        let json = r#"{"testResults":[{"name":"/elsewhere/retry.test.js","status":"failed","message":"","assertionResults":[
  {"ancestorTitles":[],"title":"fails once, then passes","status":"passed","duration":0,"failureMessages":[],"invocations":2,"retryReasons":["Error: expect(received).toBe(expected)"]},
  {"ancestorTitles":[],"title":"always fails","status":"failed","duration":1,"failureMessages":["\u001b[1mError: expect(received).toBe(expected)\u001b[22m // Object.is equality"],"invocations":3},
  {"ancestorTitles":[],"title":"skipped","status":"pending","duration":null,"failureMessages":[],"invocations":1}
]}]}"#;
        let cases = parse(json, ROOT).unwrap();
        assert_eq!(cases[0].suite, "/elsewhere/retry.test.js");
        assert!(cases[0].is_flaky());
        assert_eq!(cases[1].retries, 2);
        assert_eq!(
            cases[1].message.as_deref(),
            Some("Error: expect(received).toBe(expected) // Object.is equality")
        );
        assert_eq!(cases[2].status, TestStatus::Skipped);
        assert_eq!(cases[2].retries, 0);
    }

    #[test]
    fn reports_a_file_that_fails_without_a_failed_test() {
        let json = r#"{"testResults":[
  {"name":"/home/runner/work/app/app/broken.test.js","status":"failed","message":"  \u001b[1m\u25cf Test suite failed to run\u001b[22m\n\n    boom at load\n","assertionResults":[]},
  {"name":"/home/runner/work/app/app/red.test.js","status":"failed","message":"also failed","assertionResults":[{"title":"fails","status":"failed","failureMessages":["Error: no"]}]},
  {"name":"/home/runner/work/app/app/green.test.js","status":"passed","message":"","assertionResults":[]}
]}"#;
        let cases = parse(json, &format!("{ROOT}/")).unwrap();
        assert_eq!(cases.len(), 2);
        assert_eq!(cases[0].suite, "broken.test.js");
        assert_eq!(cases[0].name, "broken.test.js");
        assert_eq!(cases[0].status, TestStatus::Failed);
        assert_eq!(cases[0].message.as_deref(), Some("boom at load"));
        assert_eq!(cases[1].name, "fails");
    }

    #[test]
    fn rejects_other_json() {
        assert!(parse(r#"{"testResults":[]}"#, ROOT).unwrap().is_empty());
        assert!(parse(r#"{"type":"suite","event":"started","test_count":1}"#, ROOT).is_err());
        assert!(parse(r#"{"testResults":{}}"#, ROOT).is_err());
    }

    #[test]
    fn keeps_paths_outside_the_root() {
        assert_eq!(relative("/a/b/c.js", "/a/b"), "c.js");
        assert_eq!(relative("/a/bc/c.js", "/a/b"), "/a/bc/c.js");
        assert_eq!(relative("/a/b", "/a/b"), "/a/b");
        assert_eq!(relative("c.js", ""), "c.js");
        assert_eq!(relative(r"C:\app\c.js", r"C:\app\"), "c.js");
        assert_eq!(strip_ansi("\u{1b}[31mred\u{1b}[39m \u{1b}x"), "red x");
    }
}
