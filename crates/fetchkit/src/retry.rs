//! When a fetch is worth asking again.
//!
//! DECISION: at most two extra requests per fetch, each for a reason the server gave:
//! - A 4xx to `Accept: text/markdown` is asked again for HTML. Some sites and CDNs answer
//!   404/406/403 to an Accept they don't expect (react.dev did, per firecrawl-blood 0.3.1).
//! - A 429/503 with `Retry-After` within [`DEFAULT_MAX_RETRY_WAIT`] (configurable) is waited
//!   out once. Without `Retry-After` nothing is retried: a guess would hammer the site.
//!   A longer wait is not slept; the response carries `retry_after_seconds` so the
//!   caller (often an agent) can schedule it.

use std::time::{Duration, SystemTime};

/// Longest `Retry-After` honoured by default.
pub const DEFAULT_MAX_RETRY_WAIT: Duration = Duration::from_secs(10);

/// Statuses that mean "slow down" and may carry `Retry-After`.
pub(crate) fn is_throttled(status: u16) -> bool {
    status == 429 || status == 503
}

/// 4xx answers to a Markdown Accept that are worth one HTML retry. Auth and throttling are
/// not about the Accept header.
pub(crate) fn is_markdown_refusal(status: u16) -> bool {
    (400..500).contains(&status) && !matches!(status, 401 | 407 | 429)
}

/// The wait a `Retry-After` value asks for. An HTTP-date counts from the response's own
/// `Date` when present, so skew between the clocks doesn't matter.
pub(crate) fn retry_after(value: &str, date: Option<&str>, now: SystemTime) -> Option<Duration> {
    let value = value.trim();
    if !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()) {
        // Absurd values saturate instead of failing.
        return Some(Duration::from_secs(value.parse().unwrap_or(u64::MAX)));
    }
    let at = httpdate::parse_http_date(value).ok()?;
    let base = date
        .and_then(|d| httpdate::parse_http_date(d.trim()).ok())
        .unwrap_or(now);
    Some(at.duration_since(base).unwrap_or(Duration::ZERO))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delay_seconds() {
        let now = SystemTime::now();
        assert_eq!(retry_after("5", None, now), Some(Duration::from_secs(5)));
        assert_eq!(retry_after(" 0 ", None, now), Some(Duration::ZERO));
        assert_eq!(
            retry_after("99999999999999999999999", None, now),
            Some(Duration::from_secs(u64::MAX))
        );
    }

    #[test]
    fn http_date_counts_from_response_date() {
        let now = SystemTime::UNIX_EPOCH; // far from both dates
        assert_eq!(
            retry_after(
                "Wed, 21 Oct 2026 07:28:30 GMT",
                Some("Wed, 21 Oct 2026 07:28:00 GMT"),
                now
            ),
            Some(Duration::from_secs(30))
        );
    }

    #[test]
    fn http_date_in_the_past_is_zero() {
        assert_eq!(
            retry_after("Wed, 21 Oct 2015 07:28:00 GMT", None, SystemTime::now()),
            Some(Duration::ZERO)
        );
    }

    #[test]
    fn garbage_is_none() {
        let now = SystemTime::now();
        for v in ["", "soon", "-5", "1.5", "5s"] {
            assert_eq!(retry_after(v, None, now), None, "{v}");
        }
    }

    #[test]
    fn markdown_refusal_statuses() {
        assert!(is_markdown_refusal(404));
        assert!(is_markdown_refusal(406));
        assert!(is_markdown_refusal(403));
        assert!(!is_markdown_refusal(401));
        assert!(!is_markdown_refusal(429));
        assert!(!is_markdown_refusal(500));
        assert!(!is_markdown_refusal(200));
    }
}
