//! Finds test and coverage reports at the paths common tools write them to,
//! for jobs that name no report paths.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// What [`detect`] looks for, for the message when it finds nothing.
pub(crate) const SEARCHED: &str = "tests: **/junit.xml, \
     **/target/surefire-reports/TEST-*.xml, **/target/failsafe-reports/TEST-*.xml, \
     **/build/test-results/*/TEST-*.xml; coverage: **/lcov.info, **/coverage.xml, \
     **/cobertura.xml, **/cobertura-coverage.xml (skipping hidden directories, \
     node_modules, vendor, venv and files tracked by git)";

const COVERAGE_NAMES: [&str; 4] = [
    "lcov.info",
    "coverage.xml",
    "cobertura.xml",
    "cobertura-coverage.xml",
];

/// Directories Maven and Gradle write one `TEST-<class>.xml` per test class to.
const TEST_CLASS_DIRS: [&str; 3] = ["surefire-reports", "failsafe-reports", "test-results"];

/// Directories that hold dependencies or tool state, never this job's reports.
const SKIPPED_DIRS: [&str; 4] = ["node_modules", "vendor", "venv", "__pycache__"];

/// Report paths, relative to the searched root.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Detected {
    pub(crate) tests: Vec<PathBuf>,
    pub(crate) coverage: Vec<PathBuf>,
    /// Why git could not tell which found files it tracks, if it could not.
    pub(crate) git_error: Option<String>,
}

impl Detected {
    pub(crate) fn is_empty(&self) -> bool {
        self.tests.is_empty() && self.coverage.is_empty()
    }
}

/// Walks `root` for reports. Files tracked by git are left out: reports are
/// build outputs, so a tracked `lcov.info` is a test fixture.
pub(crate) fn detect(root: &Path) -> Detected {
    let mut found = walk(root);
    if !found.is_empty() {
        match tracked_files(root, found.tests.iter().chain(&found.coverage)) {
            Ok(tracked) => {
                for paths in [&mut found.tests, &mut found.coverage] {
                    paths.retain(|p| !tracked.contains(p));
                }
            }
            Err(err) => found.git_error = Some(err),
        }
    }
    found.tests.sort();
    found.coverage.sort();
    found
}

/// Walks with a stack of directories to read rather than by recursion, so a
/// deep tree cannot overflow the call stack.
fn walk(root: &Path) -> Detected {
    let mut found = Detected::default();
    let mut dirs = vec![PathBuf::new()];
    while let Some(rel) = dirs.pop() {
        let Ok(entries) = fs::read_dir(root.join(&rel)) else {
            continue;
        };
        let entries = entries
            .flatten()
            .filter_map(|e| Some((e.file_type().ok()?, e.file_name().into_string().ok()?)));
        for (file_type, name) in entries {
            if file_type.is_dir() {
                if enter(&rel, &name) {
                    dirs.push(rel.join(name));
                }
            } else if file_type.is_file() {
                if is_test_report(&rel, &name) {
                    found.tests.push(rel.join(name));
                } else if COVERAGE_NAMES.contains(&name.as_str()) {
                    found.coverage.push(rel.join(name));
                }
            }
        }
    }
    found
}

/// Whether to walk into directory `name` inside `parent`. Build output
/// directories hold many files, so only the report folders in them are read.
fn enter(parent: &Path, name: &str) -> bool {
    match parent.file_name().and_then(|n| n.to_str()) {
        Some("target") => {
            return ["nextest", "surefire-reports", "failsafe-reports"].contains(&name);
        }
        Some("build") => return name == "test-results",
        _ => {}
    }
    !name.starts_with('.') && !SKIPPED_DIRS.contains(&name)
}

fn is_test_report(dir: &Path, name: &str) -> bool {
    if name == "junit.xml" {
        return true;
    }
    name.starts_with("TEST-")
        && name.ends_with(".xml")
        && dir.components().any(|c| {
            c.as_os_str()
                .to_str()
                .is_some_and(|c| TEST_CLASS_DIRS.contains(&c))
        })
}

/// The subset of `paths` that git tracks, or why git could not list them.
fn tracked_files<'a>(
    root: &Path,
    paths: impl Iterator<Item = &'a PathBuf>,
) -> Result<HashSet<PathBuf>, String> {
    let out = Command::new("git")
        .args(["ls-files", "-z", "--"])
        .args(paths)
        .current_dir(root)
        .output()
        .map_err(|err| format!("git: {err}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(stderr.lines().next().unwrap_or_default().trim().to_owned());
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .split('\0')
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_reports_where_common_tools_write_them() {
        let root = TempDir::new("tools");
        let reports = [
            "target/nextest/ci/junit.xml",
            "target/surefire-reports/TEST-com.example.AppTest.xml",
            "app/target/failsafe-reports/TEST-com.example.AppIT.xml",
            "lib/build/test-results/test/TEST-com.example.LibTest.xml",
            "ui/junit.xml",
            "lcov.info",
            "ui/coverage/lcov.info",
            "coverage.xml",
            "go/cobertura.xml",
            "web/coverage/cobertura-coverage.xml",
        ];
        for path in reports {
            root.write(path);
        }

        let found = detect(root.path());

        assert_eq!(
            found.tests,
            paths(&[
                "app/target/failsafe-reports/TEST-com.example.AppIT.xml",
                "lib/build/test-results/test/TEST-com.example.LibTest.xml",
                "target/nextest/ci/junit.xml",
                "target/surefire-reports/TEST-com.example.AppTest.xml",
                "ui/junit.xml",
            ])
        );
        assert_eq!(
            found.coverage,
            paths(&[
                "coverage.xml",
                "go/cobertura.xml",
                "lcov.info",
                "ui/coverage/lcov.info",
                "web/coverage/cobertura-coverage.xml",
            ])
        );
    }

    #[test]
    fn skips_dependencies_tool_state_and_other_build_output() {
        let root = TempDir::new("skipped");
        for path in [
            "node_modules/pkg/coverage/lcov.info",
            "ui/node_modules/pkg/junit.xml",
            "vendor/mod/coverage.xml",
            "venv/lib/junit.xml",
            "__pycache__/junit.xml",
            ".venv/lib/coverage.xml",
            ".git/junit.xml",
            "target/debug/junit.xml",
            "target/llvm-cov-target/lcov.info",
            "build/reports/lcov.info",
            "reports/TEST-NotInATestClassDir.xml",
            "src/junit.xml.bak",
        ] {
            root.write(path);
        }

        assert!(detect(root.path()).is_empty());
    }

    #[test]
    fn leaves_out_files_tracked_by_git() {
        let root = TempDir::new("git");
        root.write("tests/fixtures/lcov.info");
        root.write("tests/fixtures/junit.xml");
        root.write("lcov.info");
        let git = |args: &[&str]| {
            let status = Command::new("git")
                .args(args)
                .current_dir(root.path())
                .output()
                .unwrap()
                .status;
            assert!(status.success(), "git {args:?}");
        };
        git(&["init", "-q"]);
        git(&["add", "tests/fixtures"]);

        let found = detect(root.path());

        assert!(found.tests.is_empty());
        assert_eq!(found.coverage, paths(&["lcov.info"]));
        assert_eq!(found.git_error, None);
    }

    #[test]
    fn finds_nothing_in_a_missing_directory() {
        let root = TempDir::new("missing");
        assert_eq!(detect(&root.path().join("absent")), Detected::default());
    }

    #[test]
    fn keeps_the_found_files_and_says_why_when_git_cannot_list_them() {
        let root = TempDir::new("no-git");
        root.write("lcov.info");

        let found = detect(root.path());

        assert_eq!(found.coverage, paths(&["lcov.info"]));
        assert!(found.git_error.is_some_and(|err| !err.is_empty()));
    }

    #[cfg(unix)]
    #[test]
    fn skips_symlinks_and_unreadable_directories() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let root = TempDir::new("links");
        root.write("real/lcov.info");
        symlink(root.path().join("real"), root.path().join("link")).unwrap();
        symlink(
            root.path().join("real/lcov.info"),
            root.path().join("junit.xml"),
        )
        .unwrap();
        let locked = root.path().join("locked");
        fs::create_dir(&locked).unwrap();
        fs::write(locked.join("lcov.info"), "").unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();

        let found = detect(root.path());
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();

        assert_eq!(found.tests, Vec::<PathBuf>::new());
        assert_eq!(found.coverage, paths(&["real/lcov.info"]));
    }

    fn paths(rel: &[&str]) -> Vec<PathBuf> {
        rel.iter().map(PathBuf::from).collect()
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "barnacle-detect-{label}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }

        fn write(&self, rel: &str) {
            let path = self.0.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "").unwrap();
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}
