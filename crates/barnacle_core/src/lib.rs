//! Pure parsers and data models for CI test reports, code coverage,
//! workflow job timings, and the repository's `.github/barnacle.yml`.
//! Nothing in this crate performs network I/O, filesystem I/O, or Markdown
//! rendering.

pub mod cargo_test;
pub mod config;
pub mod coverage;
pub mod detect;
mod error;
pub mod github_jobs;
pub mod jest_json;
pub mod junit;
pub mod model;

pub use error::{Error, Result};
