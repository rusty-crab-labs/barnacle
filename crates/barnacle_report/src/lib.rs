//! Markdown layout of Barnacle CI summaries. Callers build a [`SummaryView`]
//! from their own results; this crate formats values and renders the view.

pub mod format;
pub mod markdown;
mod view;

pub use view::{CommitMeta, JobRow, JobSteps, ListedTest, SummaryView, TotalsRow};
