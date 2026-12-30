//! Text decoding for fetched bodies.
//!
//! DECISION: follow the WHATWG encoding sniffing order browsers use: byte order mark,
//! then the `charset` of the Content-Type header, then a `<meta>` / `<?xml?>` declaration
//! near the start of the body, then UTF-8 when the bytes are valid UTF-8, and finally
//! windows-1252 (the web's legacy default). Decoding never fails: invalid sequences
//! become U+FFFD. `encoding_rs` already ships with reqwest, so this adds no dependency.

use encoding_rs::{Encoding, UTF_8, WINDOWS_1252};

/// How far into the body a `<meta charset>` or `<?xml encoding?>` declaration is looked for.
/// Browsers prescan 1024 bytes; pages with long comments or inline styles before the
/// declaration are common enough that a larger window pays off.
const PRESCAN_BYTES: usize = 4096;

/// Decode a response body to text, using the encoding the response declares.
///
/// ```
/// let bytes = b"<meta charset=\"windows-1251\"><p>\xcf\xf0\xe8\xe2\xe5\xf2</p>";
/// assert!(fetchkit::charset::decode(bytes, Some("text/html")).contains("Привет"));
/// ```
pub fn decode(body: &[u8], content_type: Option<&str>) -> String {
    let encoding = detect(body, content_type);
    // `decode` honours a BOM over `encoding`, and strips it.
    let (text, _, _) = encoding.decode(body);
    text.into_owned()
}

/// The encoding a body is in, by the WHATWG sniffing order.
pub fn detect(body: &[u8], content_type: Option<&str>) -> &'static Encoding {
    if let Some((encoding, _)) = Encoding::for_bom(body) {
        return encoding;
    }
    if let Some(encoding) = content_type
        .and_then(charset_parameter)
        .and_then(|label| Encoding::for_label(label.as_bytes()))
    {
        return encoding;
    }
    if let Some(encoding) = prescan(&body[..body.len().min(PRESCAN_BYTES)]) {
        return encoding;
    }
    if is_utf8_prefix(body) {
        UTF_8
    } else {
        WINDOWS_1252
    }
}

/// Whether `body` is UTF-8, allowing a code point cut off at the end (a truncated body).
fn is_utf8_prefix(body: &[u8]) -> bool {
    match std::str::from_utf8(body) {
        Ok(_) => true,
        Err(err) => err.error_len().is_none(),
    }
}

/// The `charset` parameter of a Content-Type value.
fn charset_parameter(content_type: &str) -> Option<String> {
    content_type.split(';').skip(1).find_map(|param| {
        let (name, value) = param.split_once('=')?;
        if !name.trim().eq_ignore_ascii_case("charset") {
            return None;
        }
        let value = value.trim().trim_matches(|c| c == '"' || c == '\'').trim();
        (!value.is_empty()).then(|| value.to_string())
    })
}

/// A declaration in the start of the body: `<meta charset>`, `<meta http-equiv
/// content="...; charset=...">` or `<?xml ... encoding="..."?>`.
fn prescan(head: &[u8]) -> Option<&'static Encoding> {
    // Every encoding a declaration can name is ASCII-compatible in this range, so a
    // lossy view is enough to find it.
    let text = String::from_utf8_lossy(head);
    let lower = text.to_ascii_lowercase();

    if lower.trim_start().starts_with("<?xml") {
        if let Some(end) = lower.find("?>") {
            if let Some(label) = attribute(&lower[..end], "encoding") {
                if let Some(encoding) = Encoding::for_label(label.as_bytes()) {
                    return Some(meta_encoding(encoding));
                }
            }
        }
    }

    let mut from = 0;
    while let Some(start) = lower[from..].find("<meta") {
        let start = from + start;
        let end = lower[start..]
            .find('>')
            .map_or(lower.len(), |end| start + end);
        let tag = &lower[start..end];
        let label = attribute(tag, "charset").or_else(|| {
            let equiv = attribute(tag, "http-equiv")?;
            if equiv.trim() != "content-type" {
                return None;
            }
            charset_parameter(&format!("x;{}", attribute(tag, "content")?))
        });
        if let Some(encoding) = label.and_then(|label| Encoding::for_label(label.as_bytes())) {
            return Some(meta_encoding(encoding));
        }
        from = end;
    }
    None
}

/// A declaration inside the body can't name UTF-16: the body was read as ASCII to find it.
fn meta_encoding(encoding: &'static Encoding) -> &'static Encoding {
    if encoding == encoding_rs::X_USER_DEFINED {
        WINDOWS_1252
    } else {
        encoding.output_encoding()
    }
}

/// The value of attribute `name` in a lowercased tag, quoted or not.
fn attribute(tag: &str, name: &str) -> Option<String> {
    let bytes = tag.as_bytes();
    let mut search = 0;
    while let Some(found) = tag[search..].find(name) {
        let at = search + found;
        search = at + name.len();
        // Must be a whole attribute name, not the tail of another (`data-charset`).
        if at > 0
            && !matches!(
                bytes[at - 1],
                b' ' | b'\t' | b'\n' | b'\r' | b'/' | b'"' | b'\''
            )
        {
            continue;
        }
        let rest = tag[search..].trim_start();
        let Some(rest) = rest.strip_prefix('=') else {
            continue;
        };
        let rest = rest.trim_start();
        let value = match rest.chars().next() {
            Some(quote @ ('"' | '\'')) => rest[1..].split(quote).next().unwrap_or(""),
            _ => rest
                .split(|c: char| {
                    c.is_ascii_whitespace() || matches!(c, '>' | '/' | '"' | '\'' | ';')
                })
                .next()
                .unwrap_or(""),
        };
        return Some(value.trim().to_string());
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf8_without_declaration() {
        assert_eq!(decode("héllo".as_bytes(), None), "héllo");
    }

    #[test]
    fn header_charset_wins_over_meta() {
        let body = b"<meta charset=utf-8><p>caf\xe9</p>";
        let text = decode(body, Some("text/html; charset=ISO-8859-1"));
        assert!(text.contains("café"));
    }

    #[test]
    fn quoted_header_charset() {
        assert_eq!(
            detect(b"", Some("text/html; Charset=\"Shift_JIS\"")),
            encoding_rs::SHIFT_JIS
        );
    }

    #[test]
    fn unknown_header_label_falls_through_to_meta() {
        let body = b"<meta charset=windows-1251>\xcf\xf0\xe8\xe2\xe5\xf2";
        assert!(decode(body, Some("text/html; charset=bogus")).contains("Привет"));
    }

    #[test]
    fn meta_charset() {
        // "日本語" in Shift_JIS
        let body =
            b"<html><head><meta charset=\"Shift_JIS\"></head><body>\x93\xfa\x96\x7b\x8c\xea</body>";
        assert!(decode(body, Some("text/html")).contains("日本語"));
    }

    #[test]
    fn meta_http_equiv() {
        // "中文" in GBK
        let body = b"<META HTTP-EQUIV=\"Content-Type\" CONTENT=\"text/html; charset=gbk\">\xd6\xd0\xce\xc4";
        assert!(decode(body, Some("text/html")).contains("中文"));
    }

    #[test]
    fn xml_declaration() {
        let body =
            b"<?xml version=\"1.0\" encoding=\"ISO-8859-1\"?><rss><title>caf\xe9</title></rss>";
        assert!(decode(body, Some("application/rss+xml")).contains("café"));
    }

    #[test]
    fn bom_wins_over_header() {
        let mut body = vec![0xFF, 0xFE];
        for unit in "hi".encode_utf16() {
            body.extend_from_slice(&unit.to_le_bytes());
        }
        assert_eq!(decode(&body, Some("text/html; charset=windows-1252")), "hi");
    }

    #[test]
    fn meta_utf16_label_means_utf8() {
        assert_eq!(detect(b"<meta charset=utf-16>", None), UTF_8);
    }

    #[test]
    fn invalid_utf8_without_declaration_is_windows_1252() {
        assert_eq!(decode(b"caf\xe9 \x93quoted\x94", None), "café “quoted”");
    }

    #[test]
    fn truncated_utf8_stays_utf8() {
        let mut body = "日本".as_bytes().to_vec();
        body.pop();
        assert_eq!(detect(&body, None), UTF_8);
    }

    #[test]
    fn attribute_name_must_be_whole() {
        assert_eq!(
            attribute("<meta data-charset=x charset=koi8-r", "charset").as_deref(),
            Some("koi8-r")
        );
    }

    #[test]
    fn declaration_past_prescan_window_is_ignored() {
        let mut body = vec![b' '; PRESCAN_BYTES];
        body.extend_from_slice(b"<meta charset=koi8-r>");
        assert_eq!(detect(&body, None), UTF_8);
    }

    #[test]
    fn hostile_meta_does_not_panic() {
        for body in [
            &b"<meta"[..],
            b"<meta charset=",
            b"<meta charset='",
            b"<meta http-equiv=content-type content=",
            b"<?xml encoding=",
            b"<meta charset=\xff\xfe>",
            b"<meta charset=\xc3\xa9>",
        ] {
            let _ = decode(body, None);
        }
    }
}
