//! Bounded retry with backoff for the CLI's HTTP clients.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// What a failed request is worth retrying for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Failure {
    /// The wait the server named, if any.
    RateLimited(Option<Duration>),
    Transient,
    Permanent,
}

/// How a client retries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Policy {
    pub max_retries: u32,
    /// The first backoff after a transient failure.
    pub backoff: Duration,
    /// The longest single wait, and the wait for a rate limit that names
    /// none. A rate limit that names a longer one fails instead.
    pub max_wait: Duration,
}

impl Policy {
    /// The wait before retry `attempt` (0 for the first retry) after
    /// `failure`, or `None` to fail now.
    pub fn retry_wait(&self, failure: Failure, attempt: u32) -> Option<Duration> {
        let wait = match failure {
            Failure::RateLimited(named) => named.unwrap_or(self.max_wait),
            Failure::Transient => backoff(self.backoff, attempt, jitter()),
            Failure::Permanent => return None,
        };
        (attempt < self.max_retries && wait <= self.max_wait).then_some(wait)
    }
}

/// 500, 502, 503, and 504: the server may answer the same request later.
pub(crate) fn is_server_error(status: u16) -> bool {
    matches!(status, 500 | 502 | 503 | 504)
}

/// Transient for a connection that failed or broke, which a later attempt
/// may not hit.
pub(crate) fn transport_failure(err: &ureq::Error) -> Failure {
    match err {
        ureq::Error::Io(_)
        | ureq::Error::Timeout(_)
        | ureq::Error::ConnectionFailed
        | ureq::Error::HostNotFound => Failure::Transient,
        _ => Failure::Permanent,
    }
}

/// `Retry-After` in seconds. The HTTP date form is not used by the APIs the
/// CLI calls.
pub(crate) fn retry_after(headers: &ureq::http::HeaderMap) -> Option<u64> {
    headers
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse().ok())
}

pub(crate) fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Exponential backoff with up to 50% jitter, so parallel jobs that failed
/// together do not retry together.
fn backoff(first: Duration, attempt: u32, jitter: f64) -> Duration {
    let base = first.saturating_mul(1 << attempt.min(16));
    base + base.mul_f64(jitter) / 2
}

/// A fraction in [0, 1) that differs between processes and calls.
fn jitter() -> f64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    f64::from((nanos ^ std::process::id()) % 1000) / 1000.0
}

#[cfg(test)]
mod tests {
    use super::*;

    const POLICY: Policy = Policy {
        max_retries: 2,
        backoff: Duration::from_secs(1),
        max_wait: Duration::from_secs(10),
    };

    #[test]
    fn backoff_doubles_with_jitter() {
        for attempt in 0..3 {
            let base = Duration::from_secs(1 << attempt);
            assert_eq!(backoff(Duration::from_secs(1), attempt, 0.0), base);
            assert_eq!(
                backoff(Duration::from_secs(1), attempt, 0.5),
                base + base / 4
            );
        }
        assert_eq!(backoff(Duration::ZERO, 2, 0.9), Duration::ZERO);
        assert!(jitter() < 1.0);
    }

    #[test]
    fn retries_transient_failures_and_named_waits_up_to_the_limits() {
        let wait = POLICY.retry_wait(Failure::Transient, 1).unwrap();
        assert!(wait >= Duration::from_secs(2) && wait < Duration::from_secs(3));
        assert_eq!(POLICY.retry_wait(Failure::Transient, 2), None);
        assert_eq!(POLICY.retry_wait(Failure::Permanent, 0), None);
        let named = |s| Failure::RateLimited(Some(Duration::from_secs(s)));
        assert_eq!(
            POLICY.retry_wait(named(10), 0),
            Some(Duration::from_secs(10))
        );
        assert_eq!(POLICY.retry_wait(named(11), 0), None);
        assert_eq!(
            POLICY.retry_wait(Failure::RateLimited(None), 0),
            Some(POLICY.max_wait)
        );
    }

    #[test]
    fn sorts_statuses_transport_errors_and_retry_after() {
        assert!(is_server_error(503));
        assert!(!is_server_error(501) && !is_server_error(429));
        assert_eq!(
            transport_failure(&ureq::Error::ConnectionFailed),
            Failure::Transient
        );
        assert_eq!(
            transport_failure(&ureq::Error::TooManyRedirects),
            Failure::Permanent
        );
        let mut headers = ureq::http::HeaderMap::new();
        assert_eq!(retry_after(&headers), None);
        headers.insert("retry-after", " 30 ".parse().unwrap());
        assert_eq!(retry_after(&headers), Some(30));
        headers.insert(
            "retry-after",
            "Wed, 21 Oct 2026 07:28:00 GMT".parse().unwrap(),
        );
        assert_eq!(retry_after(&headers), None);
        assert!(unix_now() > 0);
    }
}
