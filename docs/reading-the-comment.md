# Reading the PR comment

What each column of the comment counts.

## Coverage

Barnacle counts the unique `DA` line records in an LCOV file, which is how
the LCOV format defines line coverage and how codecov reads the same file.
`cargo llvm-cov report` prints higher totals for the same code: its summaries
(and the `LF`/`LH` totals it exports) also count each generic and macro
instantiation of a line, beyond the `DA` records it writes. A difference of a
percent or two between the PR comment and the llvm-cov summary comes from
that counting difference, not from a parsing bug.

## Duration

A job's duration runs from its start until barnacle looked. A job that
analyzes itself has not finished yet: its duration is the time until the
barnacle step, without the rest of that step and the post-job steps, so it is
a lower bound until `refresh` rewrites it.

When the Barnacle App writes the comment and the org has granted it Actions
read, each job's duration is GitHub's once the job completes, and the wall
time runs from when the first job was queued to when the last one completed.
The run's page on GitHub also counts the few seconds before the first job is
queued, so its total can be slightly longer. Until a job completes, it keeps
the time it measured. A job without `actions: read` uploads no duration of its
own, so it shows the total time of its tests, marked `(tests)`, until GitHub's
duration replaces it, a few minutes after the job completes.

The Total row shows two numbers. **wall** is the elapsed time from the
earliest job start to the latest job end, so parallel jobs count once and a
job re-run later stretches it. **compute** is the sum of every job's duration:
the machine time the pull request used, which is larger than the wall time
whenever jobs run in parallel. Summaries written before barnacle recorded job
start times have no wall time, and the row then shows only compute.

## Cache

The numbers are trustworthy when their semantics are known:

- `hit` means an **exact primary-key match** as reported by the `cache-hit`
  input. With only that boolean (`Swatinem/rust-cache` exposes nothing richer),
  a fallback-key restore (stale but mostly warm) reports as `miss`, so a miss
  streak after a lockfile or toolchain bump is expected, not broken caching.
- Plain `actions/cache` can do better: pass its `cache-primary-key` and
  `cache-matched-key` outputs and the column becomes three-state - `hit`
  (exact), `partial` (fallback-key restore), `miss` (nothing restored).
- `restore` is the cache restore step's duration. `save` is the save/post
  step's duration - visible only for jobs that had completed when barnacle
  looked. The job barnacle runs inside cannot observe its own save (it happens
  after every analysis step), so its `save` is absent there; running `refresh`
  in a downstream job fills it in.
- Branch scoping: pull request branches read the base branch's caches but
  write their own, so the first run after a merge rebuilds the base-scope
  cache.
