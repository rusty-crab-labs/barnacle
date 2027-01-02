//! Parser for `cargo test` output: the stable human-readable format and the
//! libtest JSON event stream (`-- -Z unstable-options --format json`). Both
//! may be mixed with cargo's own stderr lines, which provide suite names.

use serde::Deserialize;

use crate::model::{TestCase, TestStatus, panic_message, seconds_to_ms, short_message};
use crate::{Error, Result};

pub fn parse(input: &str) -> Result<Vec<TestCase>> {
    let mut parser = Parser::default();
    for line in input.lines() {
        parser.line(line.trim_end_matches('\r'));
    }
    parser.flush_capture();
    if parser.cases.is_empty() && !parser.saw_marker {
        return Err(Error::format("no cargo test results found"));
    }
    Ok(parser.cases)
}

#[derive(Default)]
struct Parser {
    suite: String,
    cases: Vec<TestCase>,
    capture: Option<Capture>,
    saw_marker: bool,
}

/// Output block printed under `failures:` for one failed test.
struct Capture {
    name: String,
    lines: Vec<String>,
}

#[derive(Deserialize)]
struct Event {
    #[serde(rename = "type")]
    kind: String,
    event: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    exec_time: Option<f64>,
    #[serde(default)]
    stdout: Option<String>,
    #[serde(default)]
    message: Option<String>,
}

impl Parser {
    fn line(&mut self, line: &str) {
        let trimmed = line.trim_start();
        if let Some(capture) = self.capture.as_mut() {
            let ends = trimmed.starts_with("---- ")
                || trimmed == "failures:"
                || trimmed == "successes:"
                || trimmed.starts_with("test result:");
            if !ends {
                capture.lines.push(line.to_owned());
                return;
            }
            self.flush_capture();
        }

        if let Some(name) = trimmed
            .strip_prefix("---- ")
            .and_then(|rest| rest.strip_suffix(" stdout ----"))
        {
            self.capture = Some(Capture {
                name: name.to_owned(),
                lines: Vec::new(),
            });
        } else if line.starts_with(' ')
            && let Some(rest) = trimmed.strip_prefix("Running ")
        {
            // cargo right-aligns its status words, so a leading space tells
            // these apart from test output that happens to say "Running".
            self.suite = suite_from_running(rest);
            self.saw_marker = true;
        } else if let Some(rest) = trimmed.strip_prefix("Doc-tests ") {
            self.suite = format!("{} (doc)", rest.trim());
            self.saw_marker = true;
        } else if trimmed.starts_with('{') {
            if let Ok(event) = serde_json::from_str::<Event>(trimmed) {
                self.saw_marker = true;
                self.json_event(event);
            }
        } else if trimmed.starts_with("test result:")
            || (trimmed.starts_with("running ")
                && (trimmed.ends_with(" tests") || trimmed.ends_with(" test")))
        {
            self.saw_marker = true;
        } else if let Some(rest) = line.strip_prefix("test ")
            && let Some((name, outcome)) = rest.rsplit_once(" ... ")
        {
            self.text_result(name, outcome.trim());
        }
    }

    fn text_result(&mut self, name: &str, outcome: &str) {
        let status = if outcome.starts_with("ok") {
            TestStatus::Passed
        } else if outcome.starts_with("FAILED") {
            TestStatus::Failed
        } else if outcome.starts_with("ignored") {
            TestStatus::Skipped
        } else {
            // `bench:` lines and anything else we do not understand.
            return;
        };
        let mut case = TestCase::new(self.suite.clone(), name, status);
        case.duration_ms = report_time(outcome);
        self.cases.push(case);
    }

    fn json_event(&mut self, event: Event) {
        if event.kind != "test" {
            return;
        }
        let Some(name) = event.name else { return };
        let status = match event.event.as_str() {
            "ok" => TestStatus::Passed,
            "failed" => TestStatus::Failed,
            "ignored" => TestStatus::Skipped,
            _ => return,
        };
        let mut case = TestCase::new(self.suite.clone(), name, status);
        case.duration_ms = event.exec_time.map(seconds_to_ms).unwrap_or(0);
        if status == TestStatus::Failed {
            let stdout: Vec<String> = event
                .stdout
                .as_deref()
                .unwrap_or_default()
                .lines()
                .map(str::to_owned)
                .collect();
            case.message =
                panic_message(&stdout).or_else(|| event.message.as_deref().and_then(short_message));
        }
        self.cases.push(case);
    }

    fn flush_capture(&mut self) {
        let Some(capture) = self.capture.take() else {
            return;
        };
        let Some(message) = panic_message(&capture.lines) else {
            return;
        };
        if let Some(case) = self.cases.iter_mut().rev().find(|c| {
            c.name == capture.name && c.status == TestStatus::Failed && c.message.is_none()
        }) {
            case.message = Some(message);
        }
    }
}

/// `unittests src/lib.rs (target/debug/deps/barnacle_core-1a2b3c)` -> `barnacle_core`.
fn suite_from_running(rest: &str) -> String {
    let (source, binary) = match rest.split_once(" (") {
        Some((source, binary)) => (source, Some(binary.trim_end_matches(')'))),
        None => (rest, None),
    };
    let binary_name = binary
        .and_then(|path| path.rsplit(['/', '\\']).next())
        .map(|file| file.trim_end_matches(".exe"))
        .map(|file| file.rsplit_once('-').map_or(file, |(name, _hash)| name))
        .filter(|name| !name.is_empty());
    match binary_name {
        Some(name) => name.to_owned(),
        None => source.trim_start_matches("unittests ").trim().to_owned(),
    }
}

/// Parses `ok <0.123s>` printed with `-Z unstable-options --report-time`.
fn report_time(outcome: &str) -> u64 {
    outcome
        .split_once('<')
        .and_then(|(_, rest)| rest.split_once("s>"))
        .and_then(|(secs, _)| secs.trim().parse::<f64>().ok())
        .map(seconds_to_ms)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &str = "   Compiling barnacle_core v0.1.0
    Finished `test` profile [unoptimized + debuginfo] target(s) in 1.2s
     Running unittests src/lib.rs (target/debug/deps/barnacle_core-1a2b3c4d)

running 4 tests
test model::tests::ok ... ok
test model::tests::bad ... FAILED
test model::tests::slow ... ignored, needs network
test model::tests::timed ... ok <0.250s>

failures:

---- model::tests::bad stdout ----

thread 'model::tests::bad' panicked at src/model.rs:10:5:
assertion `left == right` failed
  left: 1
 right: 2
note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace


failures:
    model::tests::bad

test result: FAILED. 2 passed; 1 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.00s

     Running tests/cli.rs (target/debug/deps/cli-9f8e7d)

running 1 test
test analyze_renders ... ok

test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s

   Doc-tests barnacle_core

running 1 test
test src/lib.rs - (line 3) ... ok
";

    #[test]
    fn parses_text_output_with_suites_and_panics() {
        let cases = parse(TEXT).unwrap();
        let names: Vec<_> = cases
            .iter()
            .map(|c| format!("{}::{}", c.suite, c.name))
            .collect();
        assert_eq!(
            names,
            [
                "barnacle_core::model::tests::ok",
                "barnacle_core::model::tests::bad",
                "barnacle_core::model::tests::slow",
                "barnacle_core::model::tests::timed",
                "cli::analyze_renders",
                "barnacle_core (doc)::src/lib.rs - (line 3)",
            ]
        );
        assert_eq!(cases[1].status, TestStatus::Failed);
        assert_eq!(
            cases[1].message.as_deref(),
            Some("assertion `left == right` failed (src/model.rs:10:5)")
        );
        assert_eq!(cases[2].status, TestStatus::Skipped);
        assert_eq!(cases[3].duration_ms, 250);
    }

    #[test]
    fn parses_libtest_json() {
        let input = r#"{ "type": "suite", "event": "started", "test_count": 3 }
{ "type": "test", "event": "started", "name": "a" }
{ "type": "test", "name": "a", "event": "ok", "exec_time": 0.004 }
{ "type": "test", "name": "b", "event": "failed", "exec_time": 0.1, "stdout": "\nthread 'b' panicked at src/lib.rs:2:3:\nboom\n" }
{ "type": "test", "name": "c", "event": "ignored" }
{ "type": "suite", "event": "failed", "passed": 1, "failed": 1, "ignored": 1 }"#;
        let cases = parse(input).unwrap();
        assert_eq!(cases.len(), 3);
        assert_eq!(cases[0].duration_ms, 4);
        assert_eq!(cases[1].message.as_deref(), Some("boom (src/lib.rs:2:3)"));
        assert_eq!(cases[2].status, TestStatus::Skipped);
    }

    #[test]
    fn empty_run_is_valid_but_garbage_is_not() {
        assert!(
            parse("running 0 tests\n\ntest result: ok. 0 passed")
                .unwrap()
                .is_empty()
        );
        assert!(parse("hello world").is_err());
    }

    #[test]
    fn suite_names_from_running_lines() {
        assert_eq!(
            suite_from_running("unittests src/main.rs (target\\debug\\deps\\barnacle-abc.exe)"),
            "barnacle"
        );
        assert_eq!(suite_from_running("unittests src/lib.rs"), "src/lib.rs");
    }
}
