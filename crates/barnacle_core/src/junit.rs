//! JUnit XML parser covering the common dialects: cargo-nextest, pytest,
//! vitest, jest-junit, gotestsum, and Maven Surefire / Gradle.

use roxmltree::{Document, Node, ParsingOptions};

use crate::model::{TestCase, TestStatus, panic_message, seconds_to_ms, short_message};
use crate::{Error, Result};

pub fn parse(input: &str) -> Result<Vec<TestCase>> {
    let options = ParsingOptions {
        allow_dtd: true,
        ..ParsingOptions::default()
    };
    let doc = Document::parse_with_options(input, options)?;
    let root = doc.root_element();
    let suite = match root.tag_name().name() {
        "testsuite" => root.attribute("name").unwrap_or_default(),
        "testsuites" => "",
        other => {
            return Err(Error::format(format!(
                "expected <testsuites> or <testsuite> root element, found <{other}>"
            )));
        }
    };
    let mut cases = Vec::new();
    collect(root, suite, &mut cases);
    Ok(cases)
}

fn collect(node: Node, suite: &str, out: &mut Vec<TestCase>) {
    for child in node.children().filter(Node::is_element) {
        match child.tag_name().name() {
            "testsuite" => collect(child, child.attribute("name").unwrap_or(suite), out),
            "testcase" => out.push(parse_case(child, suite)),
            _ => {}
        }
    }
}

fn parse_case(node: Node, suite: &str) -> TestCase {
    let name = node.attribute("name").unwrap_or("<unnamed>");
    // pytest and Surefire put the module or class in `classname`, which is
    // more specific than the enclosing suite name.
    let suite = node
        .attribute("classname")
        .filter(|s| !s.is_empty())
        .unwrap_or(suite);
    let mut case = TestCase::new(suite, name, TestStatus::Passed);
    case.duration_ms = node.attribute("time").map(parse_seconds).unwrap_or(0);

    for child in node.children().filter(Node::is_element) {
        match child.tag_name().name() {
            "failure" | "error" => {
                case.status = TestStatus::Failed;
                case.message = case.message.or_else(|| failure_message(child));
            }
            "skipped" if case.status != TestStatus::Failed => case.status = TestStatus::Skipped,
            // Surefire and nextest record each earlier failed attempt: as
            // flaky* when the test eventually passed, rerun* when it did not.
            "flakyFailure" | "flakyError" | "rerunFailure" | "rerunError" => case.retries += 1,
            _ => {}
        }
    }
    case
}

fn failure_message(node: Node) -> Option<String> {
    // nextest puts only a panic's first line in `message`, with the test's
    // thread name and ID, and the whole report in the text.
    let panic = [node.text(), node.attribute("message")]
        .into_iter()
        .flatten()
        .find(|report| report.contains("panicked at "));
    if let Some(report) = panic {
        let lines: Vec<String> = report.lines().map(str::to_owned).collect();
        return panic_message(&lines);
    }
    node.attribute("message")
        .and_then(short_message)
        .or_else(|| node.text().and_then(short_message))
        .or_else(|| node.attribute("type").and_then(short_message))
}

/// Some Surefire versions write locale-formatted times like `1,234.5`.
fn parse_seconds(value: &str) -> u64 {
    value
        .replace(',', "")
        .trim()
        .parse::<f64>()
        .map(seconds_to_ms)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NEXTEST: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<testsuites name="nextest-run" tests="4" failures="1" errors="0" uuid="x" timestamp="2026-12-01T00:00:00Z" time="1.5">
    <testsuite name="barnacle_core" tests="4" disabled="1" errors="0" failures="1">
        <testcase name="junit::tests::parses" classname="barnacle_core" timestamp="2026-12-01T00:00:00Z" time="0.012">
        </testcase>
        <testcase name="junit::tests::breaks" classname="barnacle_core" time="0.250">
            <failure message="thread &apos;junit::tests::breaks&apos; (27097765) panicked at src/junit.rs:1:1" type="test failure with exit code 101">thread &apos;junit::tests::breaks&apos; (27097765) panicked at src/junit.rs:1:1:
assertion `left == right` failed
  left: 1
 right: 2
note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace</failure>
        </testcase>
        <testcase name="net::retry" classname="barnacle_core" time="1.000">
            <flakyFailure message="timed out" type="test failure"/>
        </testcase>
        <testcase name="slow::ignored" classname="barnacle_core" time="0">
            <skipped/>
        </testcase>
    </testsuite>
</testsuites>"#;

    #[test]
    fn parses_nextest_with_flaky_retries() {
        let cases = parse(NEXTEST).unwrap();
        assert_eq!(cases.len(), 4);
        assert_eq!(cases[0].suite, "barnacle_core");
        assert_eq!(cases[0].duration_ms, 12);
        assert_eq!(cases[1].status, TestStatus::Failed);
        assert_eq!(
            cases[1].message.as_deref(),
            Some("assertion `left == right` failed (src/junit.rs:1:1)")
        );
        assert_eq!(cases[2].retries, 1);
        assert!(cases[2].is_flaky());
        assert_eq!(cases[2].status, TestStatus::Passed);
        assert_eq!(cases[3].status, TestStatus::Skipped);
    }

    #[test]
    fn reads_panics_without_the_thread_of_the_test() {
        let xml = r#"<testsuite name="qa">
  <testcase classname="qa" name="tests::loads_users">
    <failure message="thread &apos;tests::loads_users&apos; (11) panicked at tests/common.rs:12:5">thread &apos;tests::loads_users&apos; (11) panicked at tests/common.rs:12:5:
download failed: 404</failure>
  </testcase>
  <testcase classname="qa" name="tests::loads_orders">
    <failure message="thread &apos;tests::loads_orders&apos; (12) panicked at tests/common.rs:12:5">thread &apos;tests::loads_orders&apos; (12) panicked at tests/common.rs:12:5:
download failed: 404</failure>
  </testcase>
  <testcase classname="qa" name="tests::header_only">
    <failure message="thread &apos;tests::header_only&apos; (13) panicked at src/lib.rs:4:9">long output</failure>
  </testcase>
</testsuite>"#;
        let messages: Vec<Option<String>> =
            parse(xml).unwrap().into_iter().map(|c| c.message).collect();
        let shared = Some("download failed: 404 (tests/common.rs:12:5)".to_owned());
        assert_eq!(
            messages,
            [shared.clone(), shared, Some("src/lib.rs:4:9".to_owned())]
        );
    }

    #[test]
    fn counts_retries_of_failed_tests() {
        let xml = r#"<testsuite name="surefire">
  <testcase classname="api.ClientTest" name="times_out" time="3">
    <failure message="timed out"/>
    <rerunFailure message="timed out"/>
    <rerunError message="connection reset"/>
  </testcase>
  <testcase classname="api.ClientTest" name="passes_third_time" time="1">
    <flakyError message="connection reset"/>
    <flakyFailure message="timed out"/>
  </testcase>
</testsuite>"#;
        let cases = parse(xml).unwrap();
        assert_eq!(cases[0].retries, 2);
        assert!(!cases[0].is_flaky());
        assert_eq!(cases[1].retries, 2);
        assert!(cases[1].is_flaky());
    }

    #[test]
    fn parses_single_testsuite_root_and_error_text() {
        let xml = r#"<testsuite name="pytest" tests="2">
  <testcase classname="tests.test_api" name="test_ok" time="1,234.5"/>
  <testcase classname="" name="test_err" time="0.1"><error>
  ValueError: bad
  traceback</error></testcase>
</testsuite>"#;
        let cases = parse(xml).unwrap();
        assert_eq!(cases[0].suite, "tests.test_api");
        assert_eq!(cases[0].duration_ms, 1_234_500);
        assert_eq!(cases[1].suite, "pytest");
        assert_eq!(cases[1].message.as_deref(), Some("ValueError: bad"));
    }

    #[test]
    fn nested_suites_inherit_names() {
        let xml = r#"<testsuites><testsuite name="outer"><testsuite name="inner">
  <testcase name="t"/></testsuite><testcase name="u"/></testsuite></testsuites>"#;
        let cases = parse(xml).unwrap();
        assert_eq!(cases[0].suite, "inner");
        assert_eq!(cases[1].suite, "outer");
    }

    #[test]
    fn rejects_other_xml() {
        assert!(parse("<coverage/>").is_err());
        assert!(parse("not xml").is_err());
    }
}
