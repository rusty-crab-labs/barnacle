//! Layout of Barnacle CI summaries. Callers convert their results to
//! [`JobResult`] values; this crate builds the [`SummaryView`], formats values,
//! and renders the view.

pub mod format;
pub mod markdown;
pub mod rules;
mod summary;
mod view;

pub use summary::{
    Baseline, GROUPED_TESTS_LISTED, JobResult, LineCoverage, MAX_FAILURE_MESSAGES,
    MIN_GROUPED_FAILURES, MessageCount, SLOWEST_TESTS, TestEntry, TestResults, Timing,
    count_messages, summary_view,
};
pub use view::{CommitMeta, FailureGroup, JobRow, JobSteps, ListedTest, SummaryView, TotalsRow};
