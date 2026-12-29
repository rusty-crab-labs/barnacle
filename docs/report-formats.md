# Report formats

What Barnacle reads from each report format, so you can check a tool's output
against it. Anything not listed is ignored.

## JUnit XML

| Element or attribute                                               | Used as                                                                        |
| ------------------------------------------------------------------ | ------------------------------------------------------------------------------ |
| Root `<testsuites>` or `<testsuite>`                               | Required; any other root element is an error                                   |
| `<testsuite name>`                                                 | Suite, for test cases inside it; suites can nest                               |
| `<testcase name>`                                                  | Test name                                                                      |
| `<testcase classname>`                                             | Suite, when set; overrides the enclosing `<testsuite name>`                    |
| `<testcase time>`                                                  | Duration in seconds (`1.5`, `1,234.5`); missing or invalid counts as 0         |
| `<failure>` or `<error>`                                           | Failed; the message is its `message` attribute, else its text, else its `type` |
| `<skipped>`                                                        | Skipped, unless the test also failed                                           |
| `<flakyFailure>`, `<flakyError>`, `<rerunFailure>`, `<rerunError>` | A retry; a test that passed after a retry is flaky                             |

A test case without any of these child elements passed. Elements such as
`<system-out>` and `<properties>` are ignored.

## `cargo test` output

Pass the combined stdout and stderr (`cargo test 2>&1 | tee test-output.txt`)
to `tests`: cargo prints the lines that name each test binary on stderr.

| Line                                                          | Used as                                                                  |
| ------------------------------------------------------------- | ------------------------------------------------------------------------ |
| `Running unittests src/lib.rs (target/debug/deps/foo-1a2b3c)` | Suite `foo` (the binary name without its hash) for the tests that follow |
| `Doc-tests foo`                                               | Suite `foo (doc)` for the tests that follow                              |
| `test <name> ... ok`, `FAILED`, `ignored`                     | Test name and status: passed, failed, skipped                            |
| `ok <0.123s>`                                                 | Duration, printed with `-Z unstable-options --report-time`; otherwise 0  |
| `---- <name> stdout ----` block                               | Failure message: the panic message and location, else its first line     |

The libtest JSON stream (`-- -Z unstable-options --format json`) works too,
mixed with the text lines above or alone. Barnacle reads events with
`"type": "test"`: `name`, `event` (`ok`, `failed`, `ignored`), `exec_time` in
seconds, and for a failed test the panic in `stdout` (else its first line), else
`message`.

A file with no test lines and no cargo lines is an error.

## LCOV

| Record                                 | Used as                                                    |
| -------------------------------------- | ---------------------------------------------------------- |
| `SF:<path>`                            | Starts a file; a report without any `SF` is an error       |
| `DA:<line>,<hits>`                     | Line hits                                                  |
| `BRDA:<line>,<block>,<branch>,<taken>` | One branch; `-` counts as not taken                        |
| `LF`, `LH`                             | Line totals, used only for a file without `DA` records     |
| `BRF`, `BRH`                           | Branch totals, used only for a file without `BRDA` records |
| `end_of_record`                        | Ends the file                                              |

Function records (`FN`, `FNDA`, `FNF`, `FNH`) are ignored.

## `cargo llvm-cov` JSON

| Field                                              | Used as                                                             |
| -------------------------------------------------- | ------------------------------------------------------------------- |
| `type`                                             | When set, must be `llvm.coverage.json.export`                       |
| `data`                                             | Required and not empty                                              |
| `data[].files[].filename`                          | File path                                                           |
| `data[].files[].summary.lines.count`, `covered`    | Line totals for the file                                            |
| `data[].files[].summary.branches.count`, `covered` | Branch totals for the file                                          |
| `data[].totals`                                    | Totals for the report, used only without `files` (`--summary-only`) |

The JSON export has counts but no line numbers, so a file that is also in
another report keeps the larger count instead of a union of lines.

## Cobertura XML

| Element or attribute                                                      | Used as                                            |
| ------------------------------------------------------------------------- | -------------------------------------------------- |
| Root `<coverage>`                                                         | Required; any other root element is an error       |
| `<class filename>`                                                        | File path; `name` when `filename` is missing       |
| `<class><lines><line number hits>`                                        | Line hits; classes in the same file add up         |
| `<line branch="true" condition-coverage="50% (1/2)">`                     | Branches covered and total on that line            |
| Root `lines-valid`, `lines-covered`, `branches-valid`, `branches-covered` | Totals, used only when the report has no `<class>` |

Rates such as `line-rate`, and `<line>` elements under `<methods>`, are
ignored.

## Paths and merging

Coverage paths use `/` and lose a leading `./`, so the same file from two
reports or two records counts once: line hits add up when both sides have line
numbers. Failure messages keep their first non-blank line, cut to 300
characters.
