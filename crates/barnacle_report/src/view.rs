//! The summary view model and its Markdown layout.

use barnacle_core::config::Columns;

use crate::markdown::{AlertKind, Block, Document, bold, code, italic, link};

/// Formatted rows and lists of one summary, before any Markdown.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SummaryView {
    pub commit: Option<CommitMeta>,
    pub rows: Vec<JobRow>,
    pub totals: Option<TotalsRow>,
    /// `None` when no job reported tests.
    pub total_passed: Option<u64>,
    /// What the cells compare with, one paragraph per branch; set when any
    /// cell shows a change or a duration lacks the runs for one.
    pub baseline_notes: Vec<String>,
    /// Blocks a caller adds under the table, such as an alert about some of
    /// its rows; none by default.
    pub notes: Vec<Block>,
    pub total_failed: u64,
    /// Jobs with at least one failed test.
    pub failed_jobs: usize,
    /// Failures that share a message, listed before `failures`, which holds
    /// the rest.
    pub failure_groups: Vec<FailureGroup>,
    pub failures: Vec<ListedTest>,
    pub omitted_failures: u64,
    pub total_flaky: u64,
    pub flaky: Vec<ListedTest>,
    pub slowest_tests: Vec<ListedTest>,
    pub slowest_steps: Vec<JobSteps>,
    /// The job table's columns; all by default.
    pub columns: Columns,
}

/// The cells of Job, Flag, Tests, Coverage, Queue, Duration and Cache that
/// `columns` displays. Queue displays only when a row has a queue time.
fn keep<T>(columns: Columns, queue: bool, cells: [T; 7]) -> Vec<T> {
    let shown = [
        true,
        true,
        columns.tests,
        columns.coverage,
        columns.queue && queue,
        columns.duration,
        columns.cache,
    ];
    cells
        .into_iter()
        .zip(shown)
        .filter_map(|(cell, shown)| shown.then_some(cell))
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitMeta {
    pub short_sha: String,
    pub url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobRow {
    pub job_name: String,
    pub flag: String,
    pub tests: String,
    pub coverage: String,
    /// `None` without a queue time.
    pub queue: Option<String>,
    pub duration: String,
    pub cache: String,
    /// Link target for the job name: the exact job page when known, else the
    /// run page, else `None` (no repo URL available).
    pub url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TotalsRow {
    pub job_count: usize,
    pub tests: Option<String>,
    pub coverage: Option<String>,
    /// Sum of job durations: machine time, not elapsed time.
    pub compute: Option<String>,
    /// Earliest job start to latest job end. Absent when any timed job has
    /// no recorded start (older summaries).
    pub wall: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedTest {
    pub flag: String,
    pub name: String,
    /// Jobs that reported the test, in summary order; empty when the summary
    /// has a single job, where naming it adds nothing.
    pub jobs: Vec<String>,
    pub duration: Option<String>,
    pub message: Option<String>,
    /// The API's flaky verdict, such as `known flaky: 4 flaky failures in
    /// 20 runs`.
    pub known_flaky: Option<String>,
}

/// Failed tests that share a message (ADR-0008).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailureGroup {
    pub message: String,
    /// Failures with the message, added up over jobs.
    pub count: u64,
    /// Jobs with the message; empty when the summary has a single job.
    pub jobs: Vec<String>,
    /// The first tests with the message.
    pub tests: Vec<ListedTest>,
    /// Failures with the message beyond those of `tests`.
    pub more: u64,
}

impl FailureGroup {
    fn render_bullet(&self) -> String {
        let mut line = bold(&format!(
            "{} tests failed with the same message",
            self.count
        ));
        if !self.jobs.is_empty() {
            let names: Vec<String> = self.jobs.iter().map(|j| code(j)).collect();
            line = format!("{line} in {}", names.join(", "));
        }
        line = format!("{line} - {}", code(&self.message));
        if !self.tests.is_empty() {
            let labels: Vec<String> = self.tests.iter().map(ListedTest::label).collect();
            line = format!("{line}: {}", labels.join(", "));
            if self.more > 0 {
                line = format!("{line} and {} more", self.more);
            }
        }
        line
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobSteps {
    pub job_name: String,
    pub steps: Vec<(String, String)>,
}

impl SummaryView {
    /// Lays out the view under `marker`, the HTML comment that identifies the
    /// summary. Callers append their own trailing blocks, such as state.
    pub fn to_document(&self, marker: &str) -> Document {
        let mut doc = Document::new();
        doc.push(Block::HtmlComment(marker.to_owned()));
        doc.push(Block::Heading {
            level: 2,
            text: "Barnacle CI".to_owned(),
        });

        if let Some(meta) = self.meta_paragraph() {
            doc.push(Block::Paragraph(meta));
        }

        if self.rows.is_empty() {
            doc.push(Block::Paragraph(italic("No job summaries recorded.")));
            return doc;
        }

        if let Some(result) = self.result() {
            doc.push(result);
        }

        let queue = self.rows.iter().any(|r| r.queue.is_some());
        let mut table_rows: Vec<Vec<String>> = self
            .rows
            .iter()
            .map(|r| {
                let job_cell = match &r.url {
                    Some(url) => link(&code(&r.job_name), url),
                    None => code(&r.job_name),
                };
                keep(
                    self.columns,
                    queue,
                    [
                        job_cell,
                        code(&r.flag),
                        r.tests.clone(),
                        r.coverage.clone(),
                        r.queue.clone().unwrap_or_else(|| "-".to_owned()),
                        r.duration.clone(),
                        r.cache.clone(),
                    ],
                )
            })
            .collect();

        if let Some(totals) = &self.totals {
            table_rows.push(keep(
                self.columns,
                queue,
                [
                    bold(&format!("Total ({} jobs)", totals.job_count)),
                    "-".to_owned(),
                    totals.tests.as_deref().map_or_else(|| "-".to_owned(), bold),
                    totals
                        .coverage
                        .as_deref()
                        .map_or_else(|| "-".to_owned(), bold),
                    // The wall time already counts the first job's wait.
                    "-".to_owned(),
                    match (&totals.wall, &totals.compute) {
                        (Some(wall), Some(compute)) => {
                            format!("{} wall, {compute} compute", bold(wall))
                        }
                        (None, Some(compute)) => format!("{} compute", bold(compute)),
                        _ => "-".to_owned(),
                    },
                    "-".to_owned(),
                ],
            ));
        }

        doc.push(Block::Table {
            headers: keep(
                self.columns,
                queue,
                [
                    "Job", "Flag", "Tests", "Coverage", "Queue", "Duration", "Cache",
                ],
            ),
            rows: table_rows,
        });
        for note in &self.baseline_notes {
            doc.push(Block::Paragraph(note.clone()));
        }
        for note in &self.notes {
            doc.push(note.clone());
        }

        if self.total_failed > 0 {
            doc.push(Block::Heading {
                level: 3,
                text: format!("Failed tests ({})", self.total_failed),
            });
            let mut items: Vec<String> = self
                .failure_groups
                .iter()
                .map(FailureGroup::render_bullet)
                .chain(self.failures.iter().map(ListedTest::render_bullet))
                .collect();
            if self.omitted_failures > 0 {
                items.push(italic(&format!(
                    "({} more failed tests omitted)",
                    self.omitted_failures
                )));
            }
            doc.push(Block::BulletList(items));
        }

        if self.total_flaky > 0 {
            doc.push(Block::Heading {
                level: 3,
                text: format!("Flaky tests ({} passed on retry)", self.total_flaky),
            });
            let items = self.flaky.iter().map(ListedTest::render_bullet).collect();
            doc.push(Block::BulletList(items));
        }

        let mut details_body = Vec::new();
        if !self.slowest_tests.is_empty() {
            details_body.push(Block::Paragraph(bold("Slowest tests")));
            let items = self
                .slowest_tests
                .iter()
                .map(ListedTest::render_slowest_bullet)
                .collect();
            details_body.push(Block::BulletList(items));
        }
        if !self.slowest_steps.is_empty() {
            details_body.push(Block::Paragraph(bold("Slowest steps")));
            let items = self
                .slowest_steps
                .iter()
                .map(|js| {
                    let steps: Vec<String> = js
                        .steps
                        .iter()
                        .map(|(name, dur)| format!("{} ({dur})", code(name)))
                        .collect();
                    format!("{}: {}", code(&js.job_name), steps.join(", "))
                })
                .collect();
            details_body.push(Block::BulletList(items));
        }
        if !details_body.is_empty() {
            doc.push(Block::Details {
                summary: "Slowest tests and job steps".to_owned(),
                body: details_body,
            });
        }

        doc
    }

    /// The overall outcome above the table. Only failed and flaky runs get an
    /// alert, so a colored box always means something needs attention.
    fn result(&self) -> Option<Block> {
        let passed = self.total_passed?;
        let in_jobs = |jobs: usize| {
            if self.rows.len() > 1 {
                format!(" in {jobs} {}", plural(jobs as u64, "job"))
            } else {
                String::new()
            }
        };
        let all_passed = || match passed {
            1 => bold("1 test passed"),
            n => bold(&format!("All {n} tests passed")),
        };
        if self.total_failed > 0 {
            let failed = self.total_failed;
            Some(Block::Alert {
                kind: AlertKind::Caution,
                text: format!(
                    "{}{}",
                    bold(&format!("{failed} {} failed", plural(failed, "test"))),
                    in_jobs(self.failed_jobs)
                ),
            })
        } else if passed == 0 {
            None
        } else if self.total_flaky > 0 {
            let flaky = self.total_flaky;
            Some(Block::Alert {
                kind: AlertKind::Warning,
                text: format!(
                    "{}, {flaky} flaky {} passed on retry",
                    all_passed(),
                    plural(flaky, "test")
                ),
            })
        } else {
            Some(Block::Paragraph(format!(
                ":white_check_mark: {}{}",
                all_passed(),
                in_jobs(self.rows.len())
            )))
        }
    }

    fn meta_paragraph(&self) -> Option<String> {
        let commit = self.commit.as_ref()?;
        let short = code(&commit.short_sha);
        Some(match &commit.url {
            Some(url) => format!("Commit: {}", link(&short, url)),
            None => format!("Commit: {short}"),
        })
    }
}

fn plural(n: u64, word: &str) -> String {
    if n == 1 {
        word.to_owned()
    } else {
        format!("{word}s")
    }
}

impl ListedTest {
    fn render_bullet(&self) -> String {
        let dur = self
            .duration
            .as_deref()
            .map_or_else(String::new, |d| format!(" ({d})"));
        let mut head = format!("{}{dur}{}", self.label(), self.in_jobs());
        if let Some(note) = &self.known_flaky {
            head = format!("{head} - {note}");
        }
        match &self.message {
            Some(msg) => format!("{head} - {}", code(msg)),
            None => head,
        }
    }

    fn render_slowest_bullet(&self) -> String {
        let dur = self.duration.as_deref().unwrap_or("0ms");
        format!("{} - {dur}{}", self.label(), self.in_jobs())
    }

    fn label(&self) -> String {
        format!("{} {}", code(&format!("[{}]", self.flag)), code(&self.name))
    }

    fn in_jobs(&self) -> String {
        if self.jobs.is_empty() {
            return String::new();
        }
        let names: Vec<String> = self.jobs.iter().map(|j| code(j)).collect();
        format!(" in {}", names.join(", "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test(name: &str) -> ListedTest {
        ListedTest {
            flag: "rust".into(),
            name: name.into(),
            jobs: Vec::new(),
            duration: Some("450ms".into()),
            message: None,
            known_flaky: None,
        }
    }

    #[test]
    fn empty_view_says_so_under_the_marker() {
        let md = SummaryView::default().to_document("m").render();
        assert_eq!(
            md,
            "<!-- m -->\n## Barnacle CI\n\n_No job summaries recorded._\n"
        );
    }

    #[test]
    fn lays_out_rows_totals_and_lists() {
        let row = |name: &str| JobRow {
            job_name: name.into(),
            flag: "rust".into(),
            tests: ":white_check_mark: 1 passed".into(),
            coverage: "-".into(),
            queue: None,
            duration: "1.0s".into(),
            cache: "-".into(),
            url: None,
        };
        let view = SummaryView {
            commit: Some(CommitMeta {
                short_sha: "abc1234".into(),
                url: None,
            }),
            rows: vec![row("a"), row("b")],
            totals: Some(TotalsRow {
                job_count: 2,
                tests: None,
                coverage: None,
                compute: None,
                wall: None,
            }),
            total_passed: Some(4),
            baseline_notes: vec![
                "Duration compares with `main`.".into(),
                "`b` compares with `dev`.".into(),
            ],
            notes: vec![Block::Alert {
                kind: AlertKind::Warning,
                text: "Check `a`.".into(),
            }],
            total_failed: 3,
            failed_jobs: 2,
            failure_groups: vec![
                FailureGroup {
                    message: "download failed".into(),
                    count: 70,
                    jobs: vec!["a".into(), "b".into()],
                    tests: vec![test("x"), test("y")],
                    more: 68,
                },
                FailureGroup {
                    message: "timed out".into(),
                    count: 5,
                    jobs: Vec::new(),
                    tests: vec![test("z")],
                    more: 0,
                },
            ],
            failures: vec![ListedTest {
                jobs: vec!["a".into(), "b".into()],
                message: Some("boom".into()),
                known_flaky: Some("known flaky: last flaky on 2026-11-30".into()),
                ..test("breaks")
            }],
            omitted_failures: 2,
            total_flaky: 1,
            flaky: vec![test("retried")],
            slowest_tests: vec![ListedTest {
                duration: None,
                ..test("idle")
            }],
            slowest_steps: vec![JobSteps {
                job_name: "a".into(),
                steps: vec![("Run tests".into(), "40.0s".into())],
            }],
            columns: Columns::default(),
        };
        let md = view.to_document("m").render();
        for part in [
            "Commit: `abc1234`\n\n> [!CAUTION]\n> **3 tests failed** in 2 jobs\n\n| Job |",
            "| **Total (2 jobs)** | - | - | - | - | - |\n\nDuration compares with `main`.\n\n\
             `b` compares with `dev`.\n\n\
             > [!WARNING]\n> Check `a`.\n\n### Failed tests",
            "### Failed tests (3)\n\n- **70 tests failed with the same message** in `a`, `b` \
             - `download failed`: `[rust]` `x`, `[rust]` `y` and 68 more\n\
             - **5 tests failed with the same message** - `timed out`: `[rust]` `z`\n\
             - `[rust]` `breaks` (450ms) in `a`, `b` - known flaky: last flaky on 2026-11-30 \
             - `boom`",
            "- _(2 more failed tests omitted)_",
            "### Flaky tests (1 passed on retry)\n\n- `[rust]` `retried` (450ms)",
            "- `[rust]` `idle` - 0ms",
            "- `a`: `Run tests` (40.0s)",
        ] {
            assert!(md.contains(part), "{part}\n{md}");
        }
    }

    #[test]
    fn shows_only_the_chosen_columns() {
        let view = |columns: Columns| {
            SummaryView {
                rows: vec![JobRow {
                    job_name: "a".into(),
                    flag: "rust".into(),
                    tests: "1 passed".into(),
                    coverage: "80%".into(),
                    queue: None,
                    duration: "1.0s".into(),
                    cache: "hit".into(),
                    url: None,
                }],
                totals: Some(TotalsRow {
                    job_count: 1,
                    tests: Some("1 passed".into()),
                    coverage: Some("80%".into()),
                    compute: Some("1.0s".into()),
                    wall: None,
                }),
                baseline_notes: vec!["Duration compares with `main`.".into()],
                columns,
                ..SummaryView::default()
            }
            .to_document("m")
            .render()
        };
        let md = view(Columns {
            tests: true,
            coverage: false,
            queue: false,
            duration: true,
            cache: false,
        });
        assert!(
            md.contains(
                "| Job | Flag | Tests | Duration |\n| --- | --- | --- | --- |\n\
                 | `a` | `rust` | 1 passed | 1.0s |\n\
                 | **Total (1 jobs)** | - | **1 passed** | **1.0s** compute |"
            ),
            "{md}"
        );
        assert!(md.contains("Duration compares with `main`."), "{md}");
        let md = view(Columns {
            tests: true,
            coverage: false,
            queue: false,
            duration: false,
            cache: true,
        });
        assert!(md.contains("| Job | Flag | Tests | Cache |"), "{md}");
    }

    #[test]
    fn displays_the_queue_column_only_with_a_queue_time() {
        let row = |queue: Option<&str>| JobRow {
            job_name: "a".into(),
            flag: "rust".into(),
            tests: "1 passed".into(),
            coverage: "-".into(),
            queue: queue.map(Into::into),
            duration: "1.0s".into(),
            cache: "hit".into(),
            url: None,
        };
        let view = |rows: Vec<JobRow>, columns: Columns| {
            SummaryView {
                rows,
                totals: Some(TotalsRow {
                    job_count: 2,
                    tests: None,
                    coverage: None,
                    compute: Some("2.0s".into()),
                    wall: None,
                }),
                columns,
                ..SummaryView::default()
            }
            .to_document("m")
            .render()
        };
        let md = view(
            vec![row(Some("<sub>4.0s</sub>")), row(None)],
            Columns::default(),
        );
        assert!(
            md.contains(
                "| Job | Flag | Tests | Coverage | Queue | Duration | Cache |\n\
                 | --- | --- | --- | --- | --- | --- | --- |\n\
                 | `a` | `rust` | 1 passed | - | <sub>4.0s</sub> | 1.0s | hit |\n\
                 | `a` | `rust` | 1 passed | - | - | 1.0s | hit |\n\
                 | **Total (2 jobs)** | - | - | - | - | **2.0s** compute | - |"
            ),
            "{md}"
        );
        let md = view(vec![row(None), row(None)], Columns::default());
        assert!(
            md.contains("| Job | Flag | Tests | Coverage | Duration | Cache |"),
            "{md}"
        );
        let hidden = Columns {
            queue: false,
            ..Columns::default()
        };
        let md = view(vec![row(Some("1m 00s"))], hidden);
        assert!(
            md.contains("| Job | Flag | Tests | Coverage | Duration | Cache |"),
            "{md}"
        );
    }

    #[test]
    fn result_line_names_the_worst_outcome() {
        let row = || JobRow {
            job_name: "a".into(),
            flag: "rust".into(),
            tests: String::new(),
            coverage: "-".into(),
            queue: None,
            duration: "-".into(),
            cache: "-".into(),
            url: None,
        };
        let result = |jobs: usize, passed: Option<u64>, failed: u64, flaky: u64| {
            SummaryView {
                rows: (0..jobs).map(|_| row()).collect(),
                total_passed: passed,
                total_failed: failed,
                failed_jobs: usize::from(failed > 0),
                total_flaky: flaky,
                ..SummaryView::default()
            }
            .result()
            .map(|block| {
                let mut doc = Document::new();
                doc.push(block);
                doc.render()
            })
        };
        assert_eq!(
            result(1, Some(5), 1, 0).as_deref(),
            Some("> [!CAUTION]\n> **1 test failed**\n")
        );
        assert_eq!(
            result(1, Some(5), 0, 2).as_deref(),
            Some("> [!WARNING]\n> **All 5 tests passed**, 2 flaky tests passed on retry\n")
        );
        assert_eq!(
            result(1, Some(1), 0, 1).as_deref(),
            Some("> [!WARNING]\n> **1 test passed**, 1 flaky test passed on retry\n")
        );
        assert_eq!(
            result(3, Some(911), 0, 0).as_deref(),
            Some(":white_check_mark: **All 911 tests passed** in 3 jobs\n")
        );
        assert_eq!(
            result(1, Some(2), 0, 0).as_deref(),
            Some(":white_check_mark: **All 2 tests passed**\n")
        );
        // Every test skipped, or no job reported tests: nothing to claim.
        assert_eq!(result(2, Some(0), 0, 0), None);
        assert_eq!(result(2, None, 0, 0), None);
    }
}
