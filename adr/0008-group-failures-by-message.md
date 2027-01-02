# 0008. Group failures by message

- Status: Proposed
- Date: 2027-01-02

## Context

When many tests fail for one reason, the report lists each failure
separately. A user had 70 of 70 tests fail because one download was broken;
one line saying that 70 tests failed with the same message would have displayed
the cause at once (#85).

Each job lists at most `MAX_LISTED_TESTS` (20) failures with their first
message line; the rest only add to the failed count. Grouping the listed
failures alone would count 20 of the 70. The CLI has every test case when it
builds a job's summary, and the hosted service has every failed test it
received.

For `cargo test` the message ends with the panic location, so a panic in a
shared helper gives every test the same line, while assertions in different
tests differ by location. JUnit messages are what the framework writes.

## Decision

We will count failure messages before the list is cut. `TestSummary` and
`TestResults` get `failure_messages`: per job, each exact message shared by at
least two failed tests and its count, most common first, at most five. The
field is optional when read, so sticky comment state written by older
versions still loads. The hosted service fills it from the results it received.

A message that at least five failed tests of one job share becomes one bullet
ahead of the others. Its count adds up the run's jobs, as the failed total
does, and it displays the jobs, the message, and the first three listed tests
with it:

```markdown
- **70 tests failed with the same message** in `linux`, `macos` -
  `download failed: 404 (tests/common.rs:12:5)`: `[unit] a`, `[unit] b`,
  `[unit] c` and 67 more
```

Listed failures with a grouped message get no bullet of their own, and the
omitted count excludes the grouped failures. A writer lists three failures
of each message that five or more of the job's failures share, the three
its group displays, and fills the rest of the 20 with other failures in order.
The PR comment and the step summary both display the groups, since both render
the same view.

The threshold applies within one job so that one test failing in five matrix
jobs keeps its bullet listing those jobs. A job's count of a message is the
larger of its reported count and its listed failures with it, so state from
older versions still groups its listed failures.

Messages are compared as exact lines. We considered and rejected replacing
numbers, IDs and paths before comparing: it would merge `expected 3, got 4`
with `expected 5, got 6`, which usually have different causes. We also
considered and rejected a list of generic messages never grouped, such as
`assertion failed`: the bullet says "the same message", which stays true for
a generic one, and it still lists the tests.

## Consequences

- A run where most tests fail for one reason displays the reason in one line.
- Failures whose messages differ only by a value, path or port are not
  grouped.
- The state holds up to five more entries per job; test names are not
  repeated in it.
- A group displays its first three test names; the rest are only counted.
- Finding a shared cause behind different messages needs analysis of the
  code, tests and logs, for example by a language model. That is a separate
  feature and would change what the service reads.
- The App's comment displays groups once the hosted service moves to the new
  `barnacle_report`.
