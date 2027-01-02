# Changelog

All notable changes to Barnacle are documented in this file.
## 0.11.0 (2027-01-02)

### Breaking Changes

- read Jest JSON

### Fixes

- count repeated reruns

## 0.10.0 (2027-01-02)

### Breaking Changes

- add the queue column
- show queue time

### Features

- show queue time

## 0.9.0 (2027-01-02)

### Breaking Changes

- note shown values

## 0.8.1 (2027-01-02)

### Fixes

- read panic messages from nextest JUnit

## 0.8.0 (2027-01-02)

### Breaking Changes

- add comment settings
- pick table columns
- apply comment settings

### Features

- evaluate check rules

## 0.7.0 (2027-01-02)

### Breaking Changes

- group failures by message

## 0.6.0 (2027-01-02)

### Breaking Changes

- explain baselines

## 0.5.4 (2027-01-02)

### Features

- parse barnacle.yml
- check barnacle.yml

## 0.5.3 (2026-12-31)

### Features

- detect report paths when none are given

## 0.5.2 (2026-12-28)

### Fixes

- keep matrix legs apart without the API

## 0.5.1 (2026-12-28)

### Fixes

- exit 0 for help/version

## 0.5.0 (2026-12-28)

### Breaking Changes

- add runner_name to IngestRequest

### Features

- send the runner name

## 0.4.2 (2026-12-28)

### Features

- send failed job status

## 0.4.1 (2026-12-27)

### Fixes

- drop foreign job URLs
- skip foreign PR comments

## 0.4.0 (2026-12-27)

### Breaking Changes

- add the runner environment

## 0.3.2 (2026-12-26)

### Features

- add table notes

## 0.3.1 (2026-12-25)

### Fixes

- send the job ID always

## 0.3.0 (2026-12-25)

### Breaking Changes

- show baselines

## 0.2.5 (2026-12-25)

### Features

- add result alerts

## 0.2.4 (2026-12-25)

### Features

- retry ingest API errors

## 0.2.3 (2026-12-25)

### Features

- retry GitHub API errors

## 0.2.2 (2026-12-25)

### Fixes

- read every comment page

## 0.2.1 (2026-12-25)

### Features

- defer the PR comment

## 0.2.0 (2026-12-24)

### Breaking Changes

- add the head commit to ingest

## 0.1.20 (2026-12-24)

### Features

- add the view builder

## 0.1.19 (2026-12-24)

### Features

- add PR comment handoff fields

## 0.1.18 (2026-12-21)

### Features

- mark flaky retries

## 0.1.17 (2026-12-21)

### Features

- mark known flaky tests

## 0.1.16 (2026-12-21)

### Features

- add the last flaky time

## 0.1.15 (2026-12-20)

### Fixes

- group tests across jobs

## 0.1.14 (2026-12-20)

### Fixes

- span the newest attempt
- verify the PR comment
- use the Barnacle CI name

## 0.1.13 (2026-12-20)

### Features

- add the ingest input

## 0.1.12 (2026-12-20)

### Features

- add the ingest command

## 0.1.11 (2026-12-20)

### Features

- count test retries

## 0.1.10 (2026-12-19)

### Features

- add the ingest v1 contract

## 0.1.9 (2026-12-19)

### Features

- show wall-clock and compute totals

## 0.1.8 (2026-12-19)

### Fixes

- show GoogleTest names once

## 0.1.7 (2026-12-19)

### Fixes

- merge same-file coverage by line union

## 0.1.6 (2026-12-19)

### Fixes

- truncate the short SHA on a char boundary

## 0.1.5 (2026-12-18)

### Features

- resolve floating major refs

## 0.1.4 (2026-12-18)

### Features

- hint at the missing scope on a jobs 403
- link each job row to its run or job

## 0.1.3 (2026-12-16)

### Features

- report partial cache restores

## 0.1.2 (2026-12-16)

### Features

- report cache restore and save separately
- add a refresh stage for exact job timings

## 0.1.1 (2026-12-16)

### Features

- scaffold barnacle core, cli, and action
