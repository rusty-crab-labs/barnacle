# barnacle_report

Layout of [barnacle](https://github.com/rusty-crab-labs/barnacle) CI
summaries: plain job results (`JobResult`), the builder that turns them into a
view model of formatted rows and lists (`summary_view`, `SummaryView`), the
value formatting, and a small GitHub Flavored Markdown block AST that renders
the view.

The crate has no I/O and no dependency on the parsers, so any source of CI
results can convert them to `JobResult` values and render the same summary as
the `barnacle` CLI.
