//! Reports from the test runner projects in `tests/runners`, each with a
//! test that passes, one that fails once and then passes on a retry, and
//! one that fails every attempt. The counts match the Retries table of the
//! docs' Report formats page. The Check test runner reports workflow writes
//! the reports again with each tool's latest release and points
//! `RUNNER_REPORTS` at them.

use std::path::PathBuf;

use barnacle_core::detect::parse_tests;
use barnacle_core::model::TestSummary;

/// Total, passed (flaky included), failed and flaky.
type Counts = (u64, u64, u64, u64);

const RECORDS_RETRIES: Counts = (3, 2, 1, 1);

const REPORTS: [(&str, Counts); 11] = [
    ("nextest.xml", RECORDS_RETRIES),
    ("surefire.xml", RECORDS_RETRIES),
    ("failsafe.xml", RECORDS_RETRIES),
    ("gradle-merge-reruns.xml", RECORDS_RETRIES),
    // Each attempt is a test case, with nothing that tells it is Gradle's.
    ("gradle.xml", (5, 2, 3, 0)),
    ("gotestsum.xml", RECORDS_RETRIES),
    ("pytest-rerunfailures.xml", RECORDS_RETRIES),
    // vitest-dev/vitest#12477.
    ("vitest-junit.xml", (3, 2, 1, 0)),
    ("vitest.json", RECORDS_RETRIES),
    ("jest-junit.xml", (3, 2, 1, 0)),
    ("jest.json", RECORDS_RETRIES),
];

#[test]
fn reads_the_retries_of_each_test_runner() {
    let dir = std::env::var_os("RUNNER_REPORTS").map_or_else(
        || PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/runners"),
        PathBuf::from,
    );
    println!("reading the reports in {}", dir.display());
    let mut wrong = Vec::new();
    for (file, expected) in REPORTS {
        let path = dir.join(file);
        let counts = std::fs::read_to_string(&path)
            .map_err(|err| err.to_string())
            .and_then(|input| parse_tests(&input, "").map_err(|err| err.to_string()))
            .map(|cases| {
                let s = TestSummary::from_cases(&cases);
                (s.total, s.passed, s.failed, s.flaky)
            });
        if counts.as_ref() != Ok(&expected) {
            wrong.push(format!("{file}: expected {expected:?}, read {counts:?}"));
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}
