//! Cell and note text shared by every summary layout.

/// Cache outcome of a job, as shown in the Cache column.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cache {
    Hit,
    /// Restored from a fallback key: stale but warm.
    Partial,
    Miss,
    Unknown,
}

/// Test counts, led by the emoji shortcode of the worst outcome. Shortcodes
/// keep the Markdown ASCII; GitHub renders them as color glyphs.
pub fn tests_summary(passed: u64, failed: u64, skipped: u64, flaky: u64) -> String {
    let mut parts = Vec::new();
    if failed > 0 {
        parts.push(format!(":x: {failed} failed"));
        parts.push(format!("{passed} passed"));
    } else if flaky > 0 {
        parts.push(format!(":warning: {passed} passed"));
    } else {
        parts.push(format!(":white_check_mark: {passed} passed"));
    }
    if skipped > 0 {
        parts.push(format!("{skipped} skipped"));
    }
    if flaky > 0 {
        parts.push(format!("{flaky} flaky"));
    }
    parts.join(", ")
}

pub fn coverage(covered: u64, total: u64) -> String {
    if total == 0 {
        return "-".to_owned();
    }
    let pct = covered as f64 * 100.0 / total as f64;
    format!("{pct:.1}% ({covered}/{total})")
}

pub fn cache(status: Cache, restore_ms: u64, save_ms: u64) -> String {
    let label = match status {
        Cache::Hit => "hit",
        Cache::Partial => "partial",
        Cache::Miss => "miss",
        Cache::Unknown if restore_ms + save_ms > 0 => "ran",
        Cache::Unknown => return "-".to_owned(),
    };
    let mut parts = Vec::new();
    if restore_ms > 0 {
        parts.push(format!("restore {}", duration(restore_ms)));
    }
    if save_ms > 0 {
        parts.push(format!("save {}", duration(save_ms)));
    }
    if parts.is_empty() {
        label.to_owned()
    } else {
        format!("{label} ({})", parts.join(", "))
    }
}

pub fn duration(ms: u64) -> String {
    if ms < 1_000 {
        format!("{ms}ms")
    } else if ms < 60_000 {
        format!("{:.1}s", ms as f64 / 1_000.0)
    } else {
        let total_secs = ms / 1_000;
        let mins = total_secs / 60;
        let secs = total_secs % 60;
        format!("{mins}m {secs:02}s")
    }
}

/// The flaky verdict beside a test. A test known only from flaky memory has
/// no runs in the window, so it shows when it was last flaky instead.
pub fn known_flaky(flaky_failures: u32, runs: u32, last_flaky_on: Option<&str>) -> Option<String> {
    if runs > 0 {
        let plural = if flaky_failures == 1 { "" } else { "s" };
        return Some(format!(
            "known flaky: {flaky_failures} flaky failure{plural} in {runs} runs"
        ));
    }
    last_flaky_on.map(|date| format!("known flaky: last flaky on {date}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_cell_labels_restore_and_save() {
        assert_eq!(cache(Cache::Hit, 3_100, 0), "hit (restore 3.1s)");
        assert_eq!(
            cache(Cache::Miss, 4_000, 4_200),
            "miss (restore 4.0s, save 4.2s)"
        );
        assert_eq!(cache(Cache::Unknown, 0, 2_000), "ran (save 2.0s)");
        assert_eq!(cache(Cache::Partial, 3_000, 0), "partial (restore 3.0s)");
        assert_eq!(cache(Cache::Hit, 0, 0), "hit");
        assert_eq!(cache(Cache::Unknown, 0, 0), "-");
    }

    #[test]
    fn known_flaky_notes() {
        assert_eq!(
            known_flaky(1, 5, None).as_deref(),
            Some("known flaky: 1 flaky failure in 5 runs")
        );
        assert_eq!(
            known_flaky(3, 12, Some("2026-12-21")).as_deref(),
            Some("known flaky: 3 flaky failures in 12 runs")
        );
        assert_eq!(
            known_flaky(0, 0, Some("2026-11-30")).as_deref(),
            Some("known flaky: last flaky on 2026-11-30")
        );
        assert_eq!(known_flaky(0, 0, None), None);
    }

    #[test]
    fn values_format_for_cells() {
        assert_eq!(duration(999), "999ms");
        assert_eq!(duration(1_500), "1.5s");
        assert_eq!(duration(65_000), "1m 05s");
        assert_eq!(coverage(90, 100), "90.0% (90/100)");
        assert_eq!(coverage(0, 0), "-");
        assert_eq!(tests_summary(3, 0, 0, 0), ":white_check_mark: 3 passed");
        assert_eq!(
            tests_summary(3, 0, 1, 1),
            ":warning: 3 passed, 1 skipped, 1 flaky"
        );
        assert_eq!(
            tests_summary(3, 1, 2, 1),
            ":x: 1 failed, 3 passed, 2 skipped, 1 flaky"
        );
    }
}
