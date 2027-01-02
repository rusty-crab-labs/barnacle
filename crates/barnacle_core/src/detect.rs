//! Format auto-detection for test and coverage inputs so callers can pass
//! `--tests` and `--coverage` globs without specifying a format flag.

use crate::Result;
use crate::model::{CoverageReport, TestCase};
use crate::{cargo_test, coverage, jest_json, junit};

/// Test file paths in a Jest JSON report become relative to `root`, the
/// working directory.
pub fn parse_tests(input: &str, root: &str) -> Result<Vec<TestCase>> {
    let trimmed = strip_bom(input).trim_start();
    if trimmed.starts_with('<') {
        return junit::parse(trimmed);
    }
    // The libtest JSON stream is objects too, one per line.
    if trimmed.starts_with('{') {
        match jest_json::parse(trimmed, root) {
            Ok(cases) => return Ok(cases),
            Err(err) if trimmed.contains("\"testResults\"") => return Err(err),
            Err(_) => {}
        }
    }
    cargo_test::parse(input)
}

pub fn parse_coverage(input: &str) -> Result<CoverageReport> {
    let trimmed = strip_bom(input).trim_start();
    if trimmed.starts_with('{') {
        coverage::parse_llvm_cov_json(trimmed)
    } else if trimmed.starts_with('<') {
        coverage::parse_cobertura(trimmed)
    } else {
        coverage::parse_lcov(trimmed)
    }
}

fn strip_bom(input: &str) -> &str {
    input.strip_prefix('\u{feff}').unwrap_or(input)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::CoverageFormat;

    #[test]
    fn detects_test_formats() {
        let junit_cases = parse_tests(
            "\u{feff}<?xml version=\"1.0\"?><testsuite><testcase name=\"a\"/></testsuite>",
            "",
        )
        .unwrap();
        assert_eq!(junit_cases.len(), 1);

        let cargo_cases = parse_tests("running 1 test\ntest foo ... ok\n", "").unwrap();
        assert_eq!(cargo_cases.len(), 1);

        let libtest = r#"{ "type": "test", "event": "ok", "name": "foo" }"#;
        assert_eq!(parse_tests(libtest, "").unwrap().len(), 1);

        let jest = r#"{"testResults":[{"name":"/w/a.test.js","assertionResults":[{"title":"a","status":"passed"}]}]}"#;
        let jest_cases = parse_tests(jest, "/w").unwrap();
        assert_eq!(jest_cases[0].suite, "a.test.js");

        assert!(parse_tests(r#"{"testResults":null}"#, "").is_err());
    }

    #[test]
    fn detects_coverage_formats() {
        let lcov = parse_coverage("SF:src/lib.rs\nDA:1,1\nend_of_record\n").unwrap();
        assert_eq!(lcov.format, CoverageFormat::Lcov);

        let json = parse_coverage(
            r#"{"type":"llvm.coverage.json.export","data":[{"totals":{"lines":{"count":2,"covered":1}}}]}"#,
        )
        .unwrap();
        assert_eq!(json.format, CoverageFormat::LlvmCovJson);

        let cob = parse_coverage("<coverage lines-valid=\"4\" lines-covered=\"3\"/>").unwrap();
        assert_eq!(cob.format, CoverageFormat::Cobertura);
    }
}
