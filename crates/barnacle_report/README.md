# barnacle_report

Markdown layout of [barnacle](https://github.com/rusty-crab-labs/barnacle)
CI summaries: a view model of formatted rows and lists (`SummaryView`), the
value formatting, and a small GitHub Flavored Markdown block AST that renders
the view.

The crate has no I/O and no dependency on the parsers, so any source of CI
results can build a `SummaryView` and render the same layout as the
`barnacle` CLI.
