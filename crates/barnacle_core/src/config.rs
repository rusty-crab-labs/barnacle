//! The repository's `.github/barnacle.yml`: rules for the pull request
//! check, and when the pull request comment is written and what its job
//! table shows. The CLI validates the file in its checkout; the ingest
//! service reads it from the pull request's base branch.
//!
//! A top-level section this release does not know is ignored, so a file
//! written for a newer release still validates. Within a known section an
//! unknown key is an error, since it is most likely a typo.

use std::fmt;
use std::time::Duration;

use jiff::SignedDuration;
use yaml_rust2::{Yaml, YamlLoader};

/// Where the file lives, from the repository root.
pub const PATH: &str = ".github/barnacle.yml";

/// `duration`'s limits when the file does not set them.
pub const DEFAULT_INCREASE_PERCENT: f64 = 20.0;
pub const DEFAULT_MIN_INCREASE: Duration = Duration::from_secs(30);
/// `coverage`'s `drop`, in points, when the file does not set it.
pub const DEFAULT_COVERAGE_DROP: f64 = 0.5;

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Config {
    /// `None` without a `check` section: the repository has no check.
    pub check: Option<Check>,
    pub comment: Comment,
    /// Top-level sections this release does not know, in file order.
    pub ignored: Vec<String>,
}

impl Config {
    /// The rules the comment's triggers compare with: the `check` section's,
    /// or the default limits without one, so the comment and the check agree
    /// on what a regression is.
    pub fn rules(&self) -> Check {
        self.check.clone().unwrap_or_default()
    }
}

/// The `comment` section.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Comment {
    pub when: When,
    pub columns: Columns,
}

/// When the pull request comment is created. Once it exists, every upload
/// updates it, so it never shows a failure a later push fixed.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum When {
    #[default]
    Always,
    Off,
    /// Once one of these fires for the latest push.
    Fires(Vec<Trigger>),
}

/// A rule whose firing creates the comment, compared as the check compares
/// it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    Tests,
    Flaky,
    Duration,
    Coverage,
}

/// The job table's columns besides Job and Flag, which always show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Columns {
    pub tests: bool,
    pub coverage: bool,
    /// The time the job waited for a runner.
    pub queue: bool,
    pub duration: bool,
    pub cache: bool,
}

impl Default for Columns {
    fn default() -> Self {
        Self {
            tests: true,
            coverage: true,
            queue: true,
            duration: true,
            cache: true,
        }
    }
}

/// The `check` section. A rule the file leaves out is [`Mode::Off`].
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Check {
    pub tests: Rule,
    pub flaky: Rule,
    pub duration: DurationRule,
    pub test_duration: Rule,
    pub coverage: CoverageRule,
    pub patch_coverage: PatchCoverageRule,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    #[default]
    Off,
    /// Shown in the check without failing it.
    Warn,
    Fail,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Rule {
    pub mode: Mode,
    pub jobs: Globs,
    pub flags: Globs,
}

impl Rule {
    /// Whether the rule applies to the job and flag.
    pub fn covers(&self, job: &str, flag: &str) -> bool {
        self.jobs.matches(job) && self.flags.matches(flag)
    }
}

/// Fires when a job's duration is above its p50 by both limits.
#[derive(Debug, Clone, PartialEq)]
pub struct DurationRule {
    pub rule: Rule,
    /// Percent above the p50.
    pub increase: f64,
    pub min: Duration,
}

impl DurationRule {
    /// Whether `duration` is above `p50` by more than both limits.
    pub fn fires(&self, duration: Duration, p50: Duration) -> bool {
        duration.checked_sub(p50).is_some_and(|over| {
            over > self.min && over.as_secs_f64() * 100.0 > p50.as_secs_f64() * self.increase
        })
    }
}

impl Default for DurationRule {
    fn default() -> Self {
        Self {
            rule: Rule::default(),
            increase: DEFAULT_INCREASE_PERCENT,
            min: DEFAULT_MIN_INCREASE,
        }
    }
}

/// Fires when a flag's coverage drops more than `drop` points below the
/// base, or falls below `target` percent.
#[derive(Debug, Clone, PartialEq)]
pub struct CoverageRule {
    pub rule: Rule,
    pub drop: f64,
    pub target: Option<f64>,
}

impl CoverageRule {
    /// Whether coverage at `percent` dropped more than `drop` points below
    /// `base`, or is below `target`.
    pub fn fires(&self, percent: f64, base: Option<f64>) -> bool {
        base.is_some_and(|base| base - percent > self.drop)
            || self.target.is_some_and(|target| percent < target)
    }
}

impl Default for CoverageRule {
    fn default() -> Self {
        Self {
            rule: Rule::default(),
            drop: DEFAULT_COVERAGE_DROP,
            target: None,
        }
    }
}

/// Fires when a flag's coverage of the changed lines is below `target`
/// percent.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PatchCoverageRule {
    pub rule: Rule,
    /// Set whenever the mode is not [`Mode::Off`]: the file gives it, or
    /// it is the `coverage` rule's `target`, so changed lines are held to
    /// the same floor as the whole flag.
    pub target: Option<f64>,
}

/// The `jobs` or `flags` patterns of a rule. `*` matches any run of
/// characters and `?` one character; a leading `!` excludes.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Globs {
    include: Vec<String>,
    exclude: Vec<String>,
}

impl Globs {
    /// Whether the rule covers `name`: it matches an include pattern, or
    /// there are none, and no exclude pattern.
    pub fn matches(&self, name: &str) -> bool {
        (self.include.is_empty() || self.include.iter().any(|p| glob(p, name)))
            && !self.exclude.iter().any(|p| glob(p, name))
    }
}

/// Matches on bytes, without allocating: `*` and `?` are ASCII, and `?`
/// and backtracking step one whole character, so positions in `name` stay
/// on character boundaries.
fn glob(pattern: &str, name: &str) -> bool {
    let (pattern, name) = (pattern.as_bytes(), name.as_bytes());
    let (mut p, mut n) = (0, 0);
    // The last `*` and the name position it resumes from on a mismatch.
    let mut star: Option<(usize, usize)> = None;
    while n < name.len() {
        match pattern.get(p) {
            Some(b'*') => {
                star = Some((p, n));
                p += 1;
            }
            Some(b'?') => {
                p += 1;
                n += char_width(name[n]);
            }
            Some(&b) if b == name[n] => {
                p += 1;
                n += 1;
            }
            _ => match star {
                Some((sp, sn)) => {
                    let next = sn + char_width(name[sn]);
                    p = sp + 1;
                    n = next;
                    star = Some((sp, next));
                }
                None => return false,
            },
        }
    }
    pattern[p..].iter().all(|&b| b == b'*')
}

/// The UTF-8 length of the character `lead` starts.
fn char_width(lead: u8) -> usize {
    match lead {
        0xF0.. => 4,
        0xE0.. => 3,
        0xC0.. => 2,
        _ => 1,
    }
}

/// One thing wrong with the file, at a key path such as
/// `check.duration.min`, or at a line for a syntax error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub at: String,
    pub message: String,
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.at, self.message)
    }
}

/// Parses and validates the file, reporting every problem it finds.
pub fn parse(input: &str) -> Result<Config, Vec<Problem>> {
    let docs = YamlLoader::load_from_str(input).map_err(|err| {
        vec![Problem {
            at: format!(
                "line {} column {}",
                err.marker().line(),
                err.marker().col() + 1
            ),
            message: err.info().to_owned(),
        }]
    })?;
    let mut parser = Parser::default();
    let config = match docs.as_slice() {
        [] | [Yaml::Null] => Config::default(),
        [Yaml::Hash(_)] => parser.config(&docs[0]),
        [_] => {
            parser.problem("file", "expected sections such as `check:`");
            Config::default()
        }
        _ => {
            parser.problem("file", "expected one YAML document, found several");
            Config::default()
        }
    };
    if parser.problems.is_empty() {
        Ok(config)
    } else {
        Err(parser.problems)
    }
}

#[derive(Default)]
struct Parser {
    problems: Vec<Problem>,
}

impl Parser {
    fn problem(&mut self, at: &str, message: impl Into<String>) {
        self.problems.push(Problem {
            at: at.to_owned(),
            message: message.into(),
        });
    }

    /// The mapping's entries with string keys; other keys are problems.
    fn entries<'a>(&mut self, value: &'a Yaml, at: &str) -> Vec<(&'a str, &'a Yaml)> {
        let Yaml::Hash(hash) = value else {
            return Vec::new();
        };
        hash.iter()
            .filter_map(|(key, value)| match key.as_str() {
                Some(key) => Some((key, value)),
                None => {
                    self.problem(at, "expected text keys");
                    None
                }
            })
            .collect()
    }

    fn config(&mut self, doc: &Yaml) -> Config {
        let mut config = Config::default();
        for (key, value) in self.entries(doc, "file") {
            match key {
                "check" => config.check = Some(self.check(value)),
                "comment" => config.comment = self.comment(value),
                other => config.ignored.push(other.to_owned()),
            }
        }
        config
    }

    fn comment(&mut self, value: &Yaml) -> Comment {
        let mut comment = Comment::default();
        if !matches!(value, Yaml::Hash(_) | Yaml::Null) {
            self.problem("comment", "expected settings such as `when: always`");
            return comment;
        }
        for (key, value) in self.entries(value, "comment") {
            let at = format!("comment.{key}");
            match key {
                "when" => comment.when = self.when(value, &at),
                "columns" => comment.columns = self.columns(value, &at),
                _ => self.problem(&at, "unknown key; expected when or columns"),
            }
        }
        comment
    }

    fn when(&mut self, value: &Yaml, at: &str) -> When {
        const EXPECTED: &str = "expected always, off, or a list of tests, flaky, duration and \
                                coverage";
        let items = match value {
            Yaml::String(s) if s == "always" => return When::Always,
            Yaml::String(s) if s == "off" => return When::Off,
            Yaml::Array(items) if !items.is_empty() => items,
            _ => {
                self.problem(at, EXPECTED);
                return When::Always;
            }
        };
        let mut triggers = Vec::new();
        for (i, item) in items.iter().enumerate() {
            let item_at = format!("{at}[{i}]");
            match item.as_str() {
                Some("tests") => triggers.push(Trigger::Tests),
                Some("flaky") => triggers.push(Trigger::Flaky),
                Some("duration") => triggers.push(Trigger::Duration),
                Some("coverage") => triggers.push(Trigger::Coverage),
                Some(rule @ ("test-duration" | "patch-coverage")) => self.problem(
                    &item_at,
                    format!("`{rule}` cannot create the comment yet; expected tests, flaky, duration or coverage"),
                ),
                _ => self.problem(&item_at, "expected tests, flaky, duration or coverage"),
            }
        }
        When::Fires(triggers)
    }

    fn columns(&mut self, value: &Yaml, at: &str) -> Columns {
        let Yaml::Array(items) = value else {
            self.problem(at, "expected a list, such as [tests, duration]");
            return Columns::default();
        };
        let mut columns = Columns {
            tests: false,
            coverage: false,
            queue: false,
            duration: false,
            cache: false,
        };
        for (i, item) in items.iter().enumerate() {
            match item.as_str() {
                Some("tests") => columns.tests = true,
                Some("coverage") => columns.coverage = true,
                Some("queue") => columns.queue = true,
                Some("duration") => columns.duration = true,
                Some("cache") => columns.cache = true,
                _ => self.problem(
                    &format!("{at}[{i}]"),
                    "expected tests, coverage, queue, duration or cache",
                ),
            }
        }
        columns
    }

    fn check(&mut self, value: &Yaml) -> Check {
        let mut check = Check::default();
        if !matches!(value, Yaml::Hash(_) | Yaml::Null) {
            self.problem("check", "expected rules such as `tests: fail`");
            return check;
        }
        let mut patch_target_given = true;
        for (key, value) in self.entries(value, "check") {
            let at = format!("check.{key}");
            match key {
                "tests" => check.tests = self.rule(value, &at, &[]).0,
                "flaky" => check.flaky = self.rule(value, &at, &[]).0,
                "test-duration" => check.test_duration = self.rule(value, &at, &[]).0,
                "duration" => check.duration = self.duration(value, &at),
                "coverage" => check.coverage = self.coverage(value, &at),
                "patch-coverage" => {
                    (check.patch_coverage, patch_target_given) = self.patch_coverage(value, &at);
                }
                _ => self.problem(
                    &at,
                    "unknown rule; expected tests, flaky, duration, test-duration, coverage \
                     or patch-coverage",
                ),
            }
        }
        if !patch_target_given {
            check.patch_coverage.target = check.coverage.target;
        }
        if check.patch_coverage.target.is_none()
            && !patch_target_given
            && check.patch_coverage.rule.mode != Mode::Off
        {
            self.problem(
                "check.patch-coverage.target",
                "missing; set it or `coverage.target` to a percent, such as 90",
            );
        }
        check
    }

    /// A rule written as its mode, `tests: fail`, or as a mapping with a
    /// `mode`, `jobs`, `flags` and the `limits` the rule takes, which it
    /// returns for the caller to read. A mapping without `mode` fails the
    /// check: setting limits or patterns means the rule is to be enforced.
    fn rule<'a>(
        &mut self,
        value: &'a Yaml,
        at: &str,
        limits: &[&str],
    ) -> (Rule, Vec<(&'a str, &'a Yaml)>) {
        let mut rule = Rule::default();
        let mut found = Vec::new();
        if let Yaml::String(mode) = value {
            rule.mode = self.mode(mode, at);
            return (rule, found);
        }
        if !matches!(value, Yaml::Hash(_)) {
            self.problem(at, "expected off, warn, fail or a mapping");
            return (rule, found);
        }
        rule.mode = Mode::Fail;
        for (key, value) in self.entries(value, at) {
            let key_at = format!("{at}.{key}");
            match key {
                "mode" => match value.as_str() {
                    Some(mode) => rule.mode = self.mode(mode, &key_at),
                    None => self.problem(&key_at, "expected off, warn or fail"),
                },
                "jobs" => rule.jobs = self.globs(value, &key_at),
                "flags" => rule.flags = self.globs(value, &key_at),
                _ if limits.contains(&key) => found.push((key, value)),
                _ => {
                    let mut known = vec!["mode", "jobs", "flags"];
                    known.extend(limits);
                    self.problem(
                        &key_at,
                        format!("unknown key; expected {}", known.join(", ")),
                    );
                }
            }
        }
        (rule, found)
    }

    fn mode(&mut self, mode: &str, at: &str) -> Mode {
        match mode {
            "off" => Mode::Off,
            "warn" => Mode::Warn,
            "fail" => Mode::Fail,
            _ => {
                self.problem(at, format!("`{mode}` is not off, warn or fail"));
                Mode::Off
            }
        }
    }

    fn globs(&mut self, value: &Yaml, at: &str) -> Globs {
        let mut globs = Globs::default();
        let Yaml::Array(items) = value else {
            self.problem(at, "expected a list, such as [\"test*\"]");
            return globs;
        };
        for (i, item) in items.iter().enumerate() {
            let item_at = format!("{at}[{i}]");
            match item.as_str() {
                Some(pattern) => match pattern.strip_prefix('!') {
                    Some("") => self.problem(&item_at, "expected a pattern after `!`"),
                    Some(excluded) => globs.exclude.push(excluded.to_owned()),
                    None if pattern.is_empty() => self.problem(&item_at, "expected a pattern"),
                    None => globs.include.push(pattern.to_owned()),
                },
                None => self.problem(&item_at, "expected a pattern; quote it"),
            }
        }
        globs
    }

    fn duration(&mut self, value: &Yaml, at: &str) -> DurationRule {
        let (rule, limits) = self.rule(value, at, &["increase", "min"]);
        let mut duration = DurationRule {
            rule,
            ..DurationRule::default()
        };
        for (key, value) in limits {
            let at = format!("{at}.{key}");
            match key {
                "increase" => {
                    if let Some(percent) = self.percent(value, &at) {
                        duration.increase = percent;
                    }
                }
                _ => {
                    if let Some(min) = self.time(value, &at) {
                        duration.min = min;
                    }
                }
            }
        }
        duration
    }

    fn coverage(&mut self, value: &Yaml, at: &str) -> CoverageRule {
        let (rule, limits) = self.rule(value, at, &["drop", "target"]);
        let mut coverage = CoverageRule {
            rule,
            ..CoverageRule::default()
        };
        for (key, value) in limits {
            let at = format!("{at}.{key}");
            match key {
                "drop" => {
                    if let Some(points) = self.points(value, &at) {
                        coverage.drop = points;
                    }
                }
                _ => coverage.target = self.target(value, &at),
            }
        }
        coverage
    }

    /// The rule, and whether the file gives its `target`.
    fn patch_coverage(&mut self, value: &Yaml, at: &str) -> (PatchCoverageRule, bool) {
        let (rule, limits) = self.rule(value, at, &["target"]);
        let mut patch = PatchCoverageRule { rule, target: None };
        let given = !limits.is_empty();
        for (_, value) in limits {
            patch.target = self.target(value, &format!("{at}.target"));
        }
        (patch, given)
    }

    /// `20%`: the sign is required, so the number cannot be read as points.
    fn percent(&mut self, value: &Yaml, at: &str) -> Option<f64> {
        let parsed = value
            .as_str()
            .and_then(|s| s.strip_suffix('%'))
            .and_then(|n| n.trim().parse::<f64>().ok())
            .filter(|n| n.is_finite() && *n >= 0.0);
        if parsed.is_none() {
            self.problem(at, "expected a percent with its sign, such as 20%");
        }
        parsed
    }

    /// `30s`, `2m` or `1m30s`: a bare number has no unit to go by.
    fn time(&mut self, value: &Yaml, at: &str) -> Option<Duration> {
        let parsed = value
            .as_str()
            .and_then(|s| s.parse::<SignedDuration>().ok())
            .and_then(|d| Duration::try_from(d).ok());
        if parsed.is_none() {
            self.problem(at, "expected a duration with its unit, such as 30s or 2m");
        }
        parsed
    }

    /// Coverage points, such as `0.5`: a percent sign would suggest a
    /// relative change.
    fn points(&mut self, value: &Yaml, at: &str) -> Option<f64> {
        let parsed = number(value).filter(|n| (0.0..=100.0).contains(n));
        if parsed.is_none() {
            self.problem(at, "expected coverage points from 0 to 100, such as 0.5");
        }
        parsed
    }

    /// A coverage percent, `80` or `80%`.
    fn target(&mut self, value: &Yaml, at: &str) -> Option<f64> {
        let parsed = number(value)
            .or_else(|| {
                value
                    .as_str()
                    .and_then(|s| s.strip_suffix('%'))
                    .and_then(|n| n.trim().parse().ok())
            })
            .filter(|n| (0.0..=100.0).contains(n));
        if parsed.is_none() {
            self.problem(at, "expected a percent from 0 to 100, such as 80");
        }
        parsed
    }
}

fn number(value: &Yaml) -> Option<f64> {
    match value {
        #[expect(clippy::cast_precision_loss, reason = "limits are small numbers")]
        Yaml::Integer(n) => Some(*n as f64),
        Yaml::Real(_) => value.as_f64(),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FULL: &str = r#"
check:
  tests: fail # off | warn | fail
  flaky: warn
  duration:
    mode: fail
    increase: 20%
    min: 1m30s
    jobs: ["test*", "!test-nightly"]
  test-duration: warn
  coverage:
    mode: fail
    drop: 0.5
    target: 80
  patch-coverage:
    mode: fail
    target: 90%
    flags: [unit]
comment:
  when: [tests, coverage]
  columns: [tests, duration]
notify:
  when: always
"#;

    #[test]
    fn parses_every_rule() {
        let config = parse(FULL).unwrap();
        let check = config.check.unwrap();
        assert_eq!(check.tests.mode, Mode::Fail);
        assert_eq!(check.flaky.mode, Mode::Warn);
        assert_eq!(check.test_duration.mode, Mode::Warn);
        assert_eq!(check.duration.rule.mode, Mode::Fail);
        assert!((check.duration.increase - 20.0).abs() < f64::EPSILON);
        assert_eq!(check.duration.min, Duration::from_secs(90));
        assert!(check.duration.rule.jobs.matches("test (ubuntu, stable)"));
        assert!(!check.duration.rule.jobs.matches("test-nightly"));
        assert!(!check.duration.rule.jobs.matches("lint"));
        assert!((check.coverage.drop - 0.5).abs() < f64::EPSILON);
        assert_eq!(check.coverage.target, Some(80.0));
        assert_eq!(check.patch_coverage.target, Some(90.0));
        assert!(check.patch_coverage.rule.flags.matches("unit"));
        assert!(!check.patch_coverage.rule.flags.matches("e2e"));
        assert_eq!(
            config.comment,
            Comment {
                when: When::Fires(vec![Trigger::Tests, Trigger::Coverage]),
                columns: Columns {
                    tests: true,
                    coverage: false,
                    queue: false,
                    duration: true,
                    cache: false,
                },
            }
        );
        assert_eq!(config.ignored, ["notify"]);
    }

    #[test]
    fn defaults_what_the_file_leaves_out() {
        let check = parse("check:\n  duration: warn\n  coverage: fail\n")
            .unwrap()
            .check
            .unwrap();
        assert_eq!(check.tests, Rule::default());
        assert_eq!(check.duration.rule.mode, Mode::Warn);
        assert_eq!(check.duration.min, DEFAULT_MIN_INCREASE);
        assert!((check.duration.increase - DEFAULT_INCREASE_PERCENT).abs() < f64::EPSILON);
        assert!((check.coverage.drop - DEFAULT_COVERAGE_DROP).abs() < f64::EPSILON);
        assert_eq!(check.coverage.target, None);
        assert!(check.coverage.rule.jobs.matches("anything"));
    }

    #[test]
    fn holds_patch_coverage_to_the_coverage_target() {
        let check = |input: &str| parse(input).unwrap().check.unwrap().patch_coverage;
        assert_eq!(
            check("check:\n  patch-coverage: fail\n  coverage:\n    mode: warn\n    target: 75\n")
                .target,
            Some(75.0)
        );
        assert_eq!(
            check(
                "check:\n  coverage:\n    mode: off\n    target: 75\n  patch-coverage:\n    \
                   mode: fail\n    target: 90\n"
            )
            .target,
            Some(90.0)
        );
        assert_eq!(check("check:\n  patch-coverage: off\n").target, None);
    }

    #[test]
    fn fails_a_mapping_without_a_mode() {
        let check = parse("check:\n  duration:\n    min: 1m\n  tests:\n    jobs: [test]\n")
            .unwrap()
            .check
            .unwrap();
        assert_eq!(check.duration.rule.mode, Mode::Fail);
        assert_eq!(check.duration.min, Duration::from_secs(60));
        assert_eq!(check.tests.mode, Mode::Fail);
        assert_eq!(check.flaky.mode, Mode::Off);
    }

    #[test]
    fn reads_when_to_comment_and_its_columns() {
        let comment = |input: &str| parse(input).unwrap().comment;
        assert_eq!(comment(""), Comment::default());
        assert_eq!(comment("comment:\n"), Comment::default());
        assert_eq!(comment("comment:\n  when: off\n").when, When::Off);
        assert_eq!(comment("comment:\n  when: always\n").when, When::Always);
        assert_eq!(
            comment("comment:\n  when: [flaky, duration]\n").when,
            When::Fires(vec![Trigger::Flaky, Trigger::Duration])
        );
        assert_eq!(
            comment("comment:\n  columns: []\n").columns,
            Columns {
                tests: false,
                coverage: false,
                queue: false,
                duration: false,
                cache: false,
            }
        );
        assert_eq!(
            comment("comment:\n  columns: [cache, queue, coverage]\n").columns,
            Columns {
                tests: false,
                coverage: true,
                queue: true,
                duration: false,
                cache: true,
            }
        );
    }

    #[test]
    fn reports_comment_problems() {
        let input = "comment:\n  when: [tests, test-duration, lint]\n  columns: [queue, lint]\n  \
                     mode: quiet\n";
        let problems: Vec<String> = parse(input)
            .unwrap_err()
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(
            problems,
            [
                "comment.when[1]: `test-duration` cannot create the comment yet; expected tests, \
                 flaky, duration or coverage",
                "comment.when[2]: expected tests, flaky, duration or coverage",
                "comment.columns[1]: expected tests, coverage, queue, duration or cache",
                "comment.mode: unknown key; expected when or columns",
            ]
        );
        let problem = |input: &str| parse(input).unwrap_err()[0].to_string();
        assert_eq!(
            problem("comment: quiet\n"),
            "comment: expected settings such as `when: always`"
        );
        assert_eq!(
            problem("comment:\n  when: []\n"),
            "comment.when: expected always, off, or a list of tests, flaky, duration and coverage"
        );
        assert_eq!(
            problem("comment:\n  when: sometimes\n"),
            "comment.when: expected always, off, or a list of tests, flaky, duration and coverage"
        );
        assert_eq!(
            problem("comment:\n  columns: tests\n"),
            "comment.columns: expected a list, such as [tests, duration]"
        );
    }

    #[test]
    fn compares_as_the_check_does() {
        let secs = Duration::from_secs;
        let rules = parse("check:\n  duration:\n    increase: 50%\n    min: 10s\n")
            .unwrap()
            .rules();
        // 30s over a 60s p50: past the 10s, not past 50%.
        assert!(!rules.duration.fires(secs(90), secs(60)));
        assert!(rules.duration.fires(secs(100), secs(60)));
        // 50% over a 10s p50, but only 5s.
        assert!(!rules.duration.fires(secs(16), secs(10)));
        assert!(!rules.duration.fires(secs(50), secs(60)));
        // No check section: the default limits, 20% and 30s.
        let defaults = Config::default().rules();
        assert!(!defaults.duration.fires(secs(125), secs(100)));
        assert!(defaults.duration.fires(secs(131), secs(100)));

        assert!(!defaults.coverage.fires(79.6, Some(80.0)));
        assert!(defaults.coverage.fires(79.4, Some(80.0)));
        assert!(!defaults.coverage.fires(10.0, None));
        let floor = parse("check:\n  coverage:\n    target: 80\n")
            .unwrap()
            .rules();
        assert!(floor.coverage.fires(79.9, None));
        assert!(!floor.coverage.fires(80.0, Some(80.0)));

        let jobs = parse("check:\n  tests:\n    jobs: [\"test*\"]\n    flags: [\"!e2e\"]\n")
            .unwrap()
            .rules()
            .tests;
        assert!(jobs.covers("test (ubuntu)", "unit"));
        assert!(!jobs.covers("lint", "unit"));
        assert!(!jobs.covers("test", "e2e"));
    }

    #[test]
    fn reads_off_as_a_mode() {
        let check = parse("check:\n  tests: off\n  flaky:\n    mode: off\n")
            .unwrap()
            .check
            .unwrap();
        assert_eq!(check.tests.mode, Mode::Off);
        assert_eq!(check.flaky.mode, Mode::Off);
    }

    #[test]
    fn has_no_check_without_the_section() {
        for input in ["", "# nothing yet\n", "notify:\n  when: off\n"] {
            assert_eq!(parse(input).unwrap().check, None, "{input:?}");
        }
        assert_eq!(parse("check:\n").unwrap().check, Some(Check::default()));
    }

    #[test]
    fn reports_every_problem_by_path() {
        let input = r#"
check:
  flakey: warn
  tests: maybe
  flaky: [warn]
  test-duration:
    jobs: test
  duration:
    mode: fail
    increase: 20
    min: 30
    jobz: []
  coverage:
    mode: fail
    drop: 0.5%
    target: 120
  patch-coverage: fail
"#;
        let problems: Vec<String> = parse(input)
            .unwrap_err()
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(
            problems,
            [
                "check.flakey: unknown rule; expected tests, flaky, duration, test-duration, \
                 coverage or patch-coverage",
                "check.tests: `maybe` is not off, warn or fail",
                "check.flaky: expected off, warn, fail or a mapping",
                "check.test-duration.jobs: expected a list, such as [\"test*\"]",
                "check.duration.jobz: unknown key; expected mode, jobs, flags, increase, min",
                "check.duration.increase: expected a percent with its sign, such as 20%",
                "check.duration.min: expected a duration with its unit, such as 30s or 2m",
                "check.coverage.drop: expected coverage points from 0 to 100, such as 0.5",
                "check.coverage.target: expected a percent from 0 to 100, such as 80",
                "check.patch-coverage.target: missing; set it or `coverage.target` to a percent, \
                 such as 90",
            ]
        );
        let problems =
            parse("check:\n  patch-coverage:\n    mode: warn\n    target: all\n").unwrap_err();
        assert_eq!(problems.len(), 1);
        assert_eq!(problems[0].at, "check.patch-coverage.target");
    }

    #[test]
    fn rejects_bad_patterns_and_values() {
        let input = "check:\n  tests:\n    mode: 1\n    jobs: [\"!\", \"\", 3]\n  duration:\n    \
                     mode: warn\n    min: -5s\n    increase: x%\n";
        let problems: Vec<String> = parse(input)
            .unwrap_err()
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(
            problems,
            [
                "check.tests.mode: expected off, warn or fail",
                "check.tests.jobs[0]: expected a pattern after `!`",
                "check.tests.jobs[1]: expected a pattern",
                "check.tests.jobs[2]: expected a pattern; quote it",
                "check.duration.min: expected a duration with its unit, such as 30s or 2m",
                "check.duration.increase: expected a percent with its sign, such as 20%",
            ]
        );
    }

    #[test]
    fn rejects_files_that_are_not_sections() {
        let problem = |input: &str| parse(input).unwrap_err()[0].to_string();
        assert_eq!(
            problem("check: fail\n"),
            "check: expected rules such as `tests: fail`"
        );
        assert_eq!(
            problem("- check\n"),
            "file: expected sections such as `check:`"
        );
        assert_eq!(
            problem("check:\n---\ncheck:\n"),
            "file: expected one YAML document, found several"
        );
        assert_eq!(problem("1: fail\n"), "file: expected text keys");
        assert_eq!(problem("check:\n  1: fail\n"), "check: expected text keys");
    }

    #[test]
    fn reports_syntax_errors_by_line() {
        assert_eq!(
            parse("check:\n  tests: [\n").unwrap_err()[0].to_string(),
            "line 3 column 1: while parsing a node, did not find expected node content"
        );
        assert!(
            parse("check:\n  tests: fail\n  tests: warn\n").unwrap_err()[0]
                .message
                .contains("duplicated key")
        );
    }

    #[test]
    fn matches_globs() {
        assert!(glob("test*", "test"));
        assert!(glob("*-e2e", "api-e2e"));
        assert!(glob("t?st", "test"));
        assert!(glob("a*b*c", "aXbYbZc"));
        assert!(glob("**", ""));
        assert!(!glob("test", "tests"));
        assert!(!glob("a*b", "aXc"));
        assert!(!glob("?", ""));
        assert!(glob("t?st", "t\u{e9}st"));
        assert!(glob("?", "\u{65e5}"));
        assert!(glob("a?b", "a\u{1f600}b"));
        assert!(glob("*\u{e9}", "\u{1f600}\u{65e5}\u{e9}"));
        assert!(!glob("??", "\u{e9}"));
        assert!(!glob("*x", "\u{65e5}\u{e9}"));
        let globs = parse("check:\n  tests:\n    mode: fail\n    jobs: [\"!lint\"]\n")
            .unwrap()
            .check
            .unwrap()
            .tests
            .jobs;
        assert!(globs.matches("test"));
        assert!(!globs.matches("lint"));
    }
}
