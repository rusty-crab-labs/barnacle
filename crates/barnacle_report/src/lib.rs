//! Layout of Barnacle CI summaries. Callers convert their results to
//! [`JobResult`] values; this crate builds the [`SummaryView`], formats values,
//! and renders the view.

pub mod format;
pub mod markdown;
mod summary;
mod view;

pub use summary::{
    Baseline, JobResult, LineCoverage, SLOWEST_TESTS, TestEntry, TestResults, Timing, summary_view,
};
pub use view::{CommitMeta, JobRow, JobSteps, ListedTest, SummaryView, TotalsRow};
