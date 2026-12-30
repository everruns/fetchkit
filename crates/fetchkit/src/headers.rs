//! Caller-supplied request headers.
//!
//! DECISIONS:
//! - Any header may be set except those that frame or route the request (`Host`,
//!   `Content-Length`, hop-by-hop, proxy) and Web Bot Auth's signature headers, which
//!   fetchkit owns. A custom `User-Agent` or `Accept` replaces fetchkit's.
//! - Custom headers go to the request's own origin only: a redirect to another origin
//!   drops them (and every header but `User-Agent`/`Accept`/`Accept-Language`), the way
//!   browsers drop `Authorization`, so credentials don't follow a redirect off-site.
//! - Only the default HTTP fetcher sends them; specialized API fetchers (GitHub,
//!   Wikipedia, ...) build their own requests.

use crate::error::FetchError;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use std::collections::BTreeMap;

/// Most custom headers per request.
pub const MAX_HEADERS: usize = 32;
const MAX_NAME_LEN: usize = 128;
const MAX_VALUE_LEN: usize = 8 * 1024;

const FORBIDDEN: &[&str] = &[
    "host",
    "content-length",
    "transfer-encoding",
    "connection",
    "keep-alive",
    "upgrade",
    "te",
    "trailer",
    "expect",
    "proxy-authorization",
    "proxy-connection",
    "proxy-authenticate",
    "signature",
    "signature-input",
    "signature-agent",
];

/// Headers kept on a redirect to another origin.
pub(crate) const CROSS_ORIGIN_SAFE: &[&str] = &["user-agent", "accept", "accept-language"];

/// Check custom headers and convert them for the transport.
pub fn parse_headers(
    headers: &BTreeMap<String, String>,
) -> Result<Vec<(HeaderName, HeaderValue)>, FetchError> {
    if headers.len() > MAX_HEADERS {
        return Err(FetchError::InvalidHeader(format!(
            "at most {MAX_HEADERS} headers"
        )));
    }
    headers
        .iter()
        .map(|(name, value)| {
            let shown: String = name.chars().take(MAX_NAME_LEN).collect();
            if name.len() > MAX_NAME_LEN || value.len() > MAX_VALUE_LEN {
                return Err(FetchError::InvalidHeader(format!("`{shown}` is too long")));
            }
            // THREAT[TM-INPUT-012]: token names and visible values only, so nothing
            // (CR/LF) can split or smuggle a request.
            let parsed = HeaderName::from_bytes(name.trim().as_bytes()).map_err(|_| {
                FetchError::InvalidHeader(format!("`{shown}` is not a header name"))
            })?;
            if FORBIDDEN.contains(&parsed.as_str()) {
                return Err(FetchError::InvalidHeader(format!("`{shown}` can't be set")));
            }
            if value.chars().any(|c| c.is_control() && c != '\t') {
                return Err(FetchError::InvalidHeader(format!(
                    "`{shown}` has a control character"
                )));
            }
            let value = HeaderValue::from_str(value.trim()).map_err(|_| {
                FetchError::InvalidHeader(format!("`{shown}` has an invalid value"))
            })?;
            Ok((parsed, value))
        })
        .collect()
}

/// Parse `Name: value` (CLI `--header`).
pub fn parse_header_line(line: &str) -> Result<(String, String), FetchError> {
    let (name, value) = line
        .split_once(':')
        .ok_or_else(|| FetchError::InvalidHeader(format!("`{line}` is not `Name: value`")))?;
    Ok((name.trim().to_string(), value.trim().to_string()))
}

/// Apply checked custom headers over fetchkit's own.
pub(crate) fn apply(headers: &mut HeaderMap, custom: &Option<BTreeMap<String, String>>) {
    let Some(custom) = custom else { return };
    // Checked before any request; anything invalid here is skipped.
    if let Ok(parsed) = parse_headers(custom) {
        for (name, value) in parsed {
            headers.insert(name, value);
        }
    }
}

/// Headers for a hop on another origin than the first request.
pub(crate) fn cross_origin(headers: &HeaderMap) -> HeaderMap {
    headers
        .iter()
        .filter(|(name, _)| CROSS_ORIGIN_SAFE.contains(&name.as_str()))
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn accepts_ordinary_headers() {
        let parsed = parse_headers(&map(&[
            ("Authorization", "Bearer abc"),
            ("Accept-Language", "uk, en;q=0.8"),
            ("X-Custom", "1"),
        ]))
        .unwrap();
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0].0.as_str(), "accept-language");
    }

    #[test]
    fn rejects_framing_injection_and_oversize() {
        for (name, value) in [
            ("Host", "internal"),
            ("content-length", "0"),
            ("Transfer-Encoding", "chunked"),
            ("Proxy-Authorization", "x"),
            ("Signature", "x"),
            ("X-A", "a\r\nHost: evil"),
            ("X-A", "a\nb"),
            ("X-A", "nul\0"),
            ("Bad Name", "x"),
            ("X:Y", "x"),
            ("", "x"),
        ] {
            assert!(
                parse_headers(&map(&[(name, value)])).is_err(),
                "{name:?}: {value:?}"
            );
        }
        let long = "x".repeat(MAX_VALUE_LEN + 1);
        assert!(parse_headers(&map(&[("X-A", &long)])).is_err());
        let many: BTreeMap<String, String> = (0..=MAX_HEADERS)
            .map(|i| (format!("x-{i}"), "1".to_string()))
            .collect();
        assert!(parse_headers(&many).is_err());
    }

    #[test]
    fn header_lines() {
        assert_eq!(
            parse_header_line("Cookie: a=b; c=d").unwrap(),
            ("Cookie".to_string(), "a=b; c=d".to_string())
        );
        assert!(parse_header_line("no colon").is_err());
    }

    #[test]
    fn cross_origin_keeps_only_safe_headers() {
        let mut headers = HeaderMap::new();
        apply(
            &mut headers,
            &Some(map(&[
                ("Authorization", "secret"),
                ("Accept-Language", "uk"),
            ])),
        );
        headers.insert("user-agent", HeaderValue::from_static("fetchkit"));
        let kept = cross_origin(&headers);
        assert!(kept.get("authorization").is_none());
        assert_eq!(kept.get("accept-language").unwrap(), "uk");
        assert_eq!(kept.get("user-agent").unwrap(), "fetchkit");
    }
}
