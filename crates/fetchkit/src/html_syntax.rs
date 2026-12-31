// Decisions:
// - One tokenizer front pass (`canonicalize`) follows the WHATWG tokenizer states that
//   matter for text extraction, so the hand-written scanners in convert.rs / select.rs
//   only ever see a simple subset: every `<` opens a real tag, the first `>` closes it,
//   tag names end at whitespace, no comments, no raw text. Each scanner used to
//   re-implement tag splitting and each got a different edge wrong (`i<st.length` in
//   scripts, `>` inside quoted attributes, `a < b` in text, `<br/>`, `--!>`).
// - Rewrites are local and minimal: a tag is copied verbatim unless its naive reading
//   would differ from the spec reading. Already-canonical input is borrowed, so running
//   the pass at every public entry point is one linear scan.
// - Not a tree builder: implied end tags, adoption agency and foreign content are out of
//   scope. A full parser (html5ever) is the alternative; see knowledge/security/threat-model.md.
//! Spec-shaped HTML tokenization helpers shared by the converters.

use std::borrow::Cow;

/// Raw-text elements whose content is dropped: no tags inside, ends only at the matching
/// close tag. `noscript` is handled apart: fetchkit runs no scripts, so like a browser
/// with scripting off its content is markup. A substantial body (Discourse serves whole
/// threads inside it) is unwrapped; a short notice or tracking pixel goes whole.
const DROPPED_RAW_TEXT: [&str; 5] = ["script", "style", "iframe", "noembed", "noframes"];

/// Elements whose content is literal text (RCDATA, and legacy `xmp`), kept with `<`/`>` escaped.
const LITERAL_TEXT: [&str; 3] = ["title", "textarea", "xmp"];

/// A tag's scanned shape.
struct TagScan {
    /// Index of the closing `>`.
    gt: usize,
    self_closing: bool,
}

/// Scan attributes from `from` (just after the tag name) to the tag's `>`, honouring quoted
/// values. Calls `attr` with each attribute's name and raw (entity-encoded) value.
/// Returns `None` when input ends inside the tag (the spec then drops the tag).
fn scan_attributes<'a>(
    s: &'a str,
    from: usize,
    mut attr: impl FnMut(&'a str, Option<&'a str>),
) -> Option<TagScan> {
    let b = s.as_bytes();
    let mut i = from;
    loop {
        // Before attribute name: whitespace and stray `/` are skipped.
        while i < b.len() && (b[i].is_ascii_whitespace() || b[i] == b'/') {
            if b[i] == b'/' && b.get(i + 1) == Some(&b'>') {
                return Some(TagScan {
                    gt: i + 1,
                    self_closing: true,
                });
            }
            i += 1;
        }
        match b.get(i) {
            None => return None,
            Some(b'>') => {
                return Some(TagScan {
                    gt: i,
                    self_closing: false,
                })
            }
            Some(_) => {}
        }
        // Attribute name; a leading `=` is part of the name.
        let name_start = i;
        i += 1;
        while i < b.len()
            && !matches!(
                b[i],
                b'\t' | b'\n' | b'\x0c' | b'\r' | b' ' | b'/' | b'>' | b'='
            )
        {
            i += 1;
        }
        let name = &s[name_start..i];
        let mut j = i;
        while j < b.len() && b[j].is_ascii_whitespace() {
            j += 1;
        }
        if b.get(j) != Some(&b'=') {
            attr(name, None);
            i = j;
            continue;
        }
        j += 1;
        while j < b.len() && b[j].is_ascii_whitespace() {
            j += 1;
        }
        match b.get(j) {
            None => return None,
            Some(&q @ (b'"' | b'\'')) => {
                let end = memchr::memchr(q, &b[j + 1..])? + j + 1;
                attr(name, Some(&s[j + 1..end]));
                i = end + 1;
            }
            Some(b'>') => {
                attr(name, Some(""));
                i = j;
            }
            Some(_) => {
                let end = b[j..]
                    .iter()
                    .position(|&c| c.is_ascii_whitespace() || c == b'>')
                    .map_or(b.len(), |p| j + p);
                attr(name, Some(&s[j..end]));
                i = end;
            }
        }
    }
}

/// End of a tag name starting at `from`.
fn tag_name_end(b: &[u8], from: usize) -> usize {
    b[from..]
        .iter()
        .position(|&c| c.is_ascii_whitespace() || c == b'/' || c == b'>')
        .map_or(b.len(), |p| from + p)
}

/// Attributes of a tag's text without its angle brackets (`a href="x" class=y`, also with
/// a leading `<` or `/`), in source order. First occurrence of a name wins, as in the spec.
pub(crate) fn tag_attributes(tag: &str) -> Vec<(&str, Option<&str>)> {
    let start = tag
        .bytes()
        .position(|c| c != b'<' && c != b'/')
        .unwrap_or(tag.len());
    let name_end = tag_name_end(tag.as_bytes(), start);
    let mut attrs: Vec<(&str, Option<&str>)> = Vec::new();
    // A tag text here has no `>`; scanning ends at end of input.
    let _ = scan_attributes(tag, name_end, |name, value| {
        if attrs.len() < 256 && !attrs.iter().any(|(n, _)| n.eq_ignore_ascii_case(name)) {
            attrs.push((name, value));
        }
    });
    attrs
}

/// Raw (entity-encoded) value of attribute `name` in a tag's text, matched by whole name.
pub(crate) fn tag_attribute<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    tag_attributes(tag)
        .into_iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(name))
        .and_then(|(_, v)| v)
}

/// `rest` starts with `name` (ASCII case-insensitive) followed by a tag-name terminator.
fn starts_with_tag_name(rest: &[u8], name: &str) -> bool {
    rest.len() >= name.len()
        && rest[..name.len()].eq_ignore_ascii_case(name.as_bytes())
        && rest
            .get(name.len())
            .is_none_or(|&b| b == b'>' || b == b'/' || b.is_ascii_whitespace())
}

/// Start of the `</name` close tag at or after `from`, if any.
fn close_tag_start(b: &[u8], from: usize, name: &str) -> Option<usize> {
    let mut i = from;
    while let Some(p) = find_ascii(b, i, b"</") {
        if starts_with_tag_name(&b[p + 2..], name) {
            return Some(p);
        }
        i = p + 2;
    }
    None
}

/// End (exclusive) of the close tag that starts at `p` (`</name ...>`), or end of input.
fn close_tag_end(s: &str, p: usize) -> usize {
    let name_end = tag_name_end(s.as_bytes(), p + 2);
    scan_attributes(s, name_end, |_, _| {}).map_or(s.len(), |t| t.gt + 1)
}

fn find_ascii(bytes: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    bytes
        .get(from..)?
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|p| from + p)
}

/// End (exclusive) of a comment whose `<!--` starts at `lt`: past `-->` or `--!>`, or end
/// of input. `<!-->` and `<!--->` are empty comments.
fn comment_end(b: &[u8], lt: usize) -> usize {
    let body = lt + 4;
    if b[body..].starts_with(b">") {
        return body + 1;
    }
    if b[body..].starts_with(b"->") {
        return body + 2;
    }
    let mut i = body;
    while let Some(p) = find_ascii(b, i, b"--") {
        let mut k = p + 2;
        if b.get(k) == Some(&b'!') {
            k += 1;
        }
        if b.get(k) == Some(&b'>') {
            return k + 1;
        }
        i = p + 1;
    }
    b.len()
}

fn push_escaped_text(out: &mut String, text: &str) {
    for c in text.chars() {
        match c {
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(c),
        }
    }
}

fn push_escaped_attr(out: &mut String, value: &str) {
    for c in value.chars() {
        match c {
            '"' => out.push_str("&quot;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(c),
        }
    }
}

/// Lazily built output: borrows the input until the first rewrite.
struct Rewriter<'a> {
    src: &'a str,
    out: Option<String>,
    copied: usize,
    /// Next `</noscript` close at or after the last search, cached so many unclosed
    /// opens stay linear (`None` = not searched, `Some(None)` = none left).
    noscript_close: Option<Option<usize>>,
    /// End of an unwrapped `<noscript>` body: opens nested in it are dropped as bare
    /// tags, so each body is judged once.
    kept_until: usize,
}

impl<'a> Rewriter<'a> {
    /// Replace `src[start..end]` with whatever `write` appends.
    fn replace(&mut self, start: usize, end: usize, write: impl FnOnce(&mut String)) {
        let src = self.src;
        let out = self
            .out
            .get_or_insert_with(|| String::with_capacity(src.len()));
        out.push_str(&src[self.copied..start]);
        write(out);
        self.copied = end;
    }

    fn finish(self) -> Cow<'a, str> {
        match self.out {
            Some(mut out) => {
                out.push_str(&self.src[self.copied.min(self.src.len())..]);
                Cow::Owned(out)
            }
            None => Cow::Borrowed(self.src),
        }
    }
}

/// Rewrite HTML into the subset the hand-written scanners read correctly:
///
/// - comments, bogus comments (`<!...>`, `<?...>`, `</ ...>`), doctypes: removed
/// - script/style/iframe/noembed/noframes/noscript with their raw text: removed
/// - title/textarea/xmp text and stray `<` in text (`a < b`, `x<3`): `<`/`>` escaped
/// - tags whose quoted attribute values hold `<`/`>`, or `<br/>`-style self-closing
///   slashes: re-serialized with escaped, double-quoted values and `<br />`
/// - a tag cut off by end of input: removed
///
/// Idempotent. Linear time. Returns the input borrowed when nothing changes.
// THREAT[TM-CONV-001]: every converter entry point runs this first, so script bodies,
// comments and attribute values can never open or close elements in later passes.
pub(crate) fn canonicalize(html: &str) -> Cow<'_, str> {
    let b = html.as_bytes();
    let mut w = Rewriter {
        src: html,
        out: None,
        copied: 0,
        noscript_close: None,
        kept_until: 0,
    };
    let mut i = 0;
    while let Some(off) = b.get(i..).and_then(|rest| memchr::memchr(b'<', rest)) {
        let lt = i + off;
        let next = b.get(lt + 1).copied();
        i = match next {
            Some(b'!') if b[lt..].starts_with(b"<!--") => {
                let end = comment_end(b, lt);
                w.replace(lt, end, |_| {});
                end
            }
            Some(b'!' | b'?') => {
                let end = find_ascii(b, lt + 2, b">").map_or(b.len(), |p| p + 1);
                w.replace(lt, end, |_| {});
                end
            }
            Some(b'/') => match b.get(lt + 2).copied() {
                Some(c) if c.is_ascii_alphabetic() => end_tag(html, lt, &mut w),
                Some(b'>') => {
                    w.replace(lt, lt + 3, |_| {});
                    lt + 3
                }
                // `</` at end of input is text.
                None => {
                    w.replace(lt, lt + 2, |out| out.push_str("&lt;/"));
                    lt + 2
                }
                Some(_) => {
                    let end = find_ascii(b, lt + 2, b">").map_or(b.len(), |p| p + 1);
                    w.replace(lt, end, |_| {});
                    end
                }
            },
            Some(c) if c.is_ascii_alphabetic() => start_tag(html, lt, &mut w),
            _ => {
                w.replace(lt, lt + 1, |out| out.push_str("&lt;"));
                lt + 1
            }
        };
    }
    w.finish()
}

/// Handle a start tag at `lt`; returns the index to continue from.
fn start_tag(html: &str, lt: usize, w: &mut Rewriter<'_>) -> usize {
    let b = html.as_bytes();
    let name_end = tag_name_end(b, lt + 1);
    let name = &html[lt + 1..name_end];
    // Most tags are copied verbatim: attributes are collected only for a rewrite.
    let mut quoted_name = false;
    let Some(scan) = scan_attributes(html, name_end, |n, _| {
        quoted_name |= n.bytes().any(|c| c == b'"' || c == b'\'');
    }) else {
        // EOF inside a tag: the spec emits nothing.
        w.replace(lt, html.len(), |_| {});
        return html.len();
    };
    let tag_end = scan.gt + 1;
    if name.as_bytes().contains(&b'<') {
        // Junk element name (`<a<b>`): renders nothing itself, its content stays.
        w.replace(lt, tag_end, |_| {});
        return tag_end;
    }
    let inner = &b[lt + 1..scan.gt];
    let glued_slash = scan.self_closing && b.get(name_end) == Some(&b'/');
    let needs_rewrite = glued_slash || memchr::memchr2(b'<', b'>', inner).is_some() || quoted_name;

    if name.eq_ignore_ascii_case("noscript") {
        return noscript(html, lt, tag_end, w);
    }

    if let Some(raw) = DROPPED_RAW_TEXT
        .iter()
        .find(|n| name.eq_ignore_ascii_case(n))
    {
        // Browsers ignore `/>` on raw-text elements: content runs to the close tag.
        let end = close_tag_start(b, tag_end, raw).map_or(html.len(), |p| close_tag_end(html, p));
        w.replace(lt, end, |_| {});
        return end;
    }

    let collect_attrs = || {
        let mut attrs: Vec<(&str, Option<&str>)> = Vec::new();
        scan_attributes(html, name_end, |n, v| attrs.push((n, v)));
        attrs
    };
    let write_tag = |out: &mut String| {
        let attrs = collect_attrs();
        out.push('<');
        out.push_str(name);
        for (n, v) in &attrs {
            if n.contains(['"', '\'', '<', '>']) {
                continue;
            }
            out.push(' ');
            out.push_str(n);
            if let Some(v) = v {
                out.push_str("=\"");
                push_escaped_attr(out, v);
                out.push('"');
            }
        }
        if scan.self_closing {
            out.push_str(" /");
        }
        out.push('>');
    };

    if name.eq_ignore_ascii_case("plaintext") {
        let rest = &html[tag_end..];
        w.replace(lt, html.len(), |out| {
            write_tag(out);
            push_escaped_text(out, rest);
        });
        return html.len();
    }
    if let Some(literal) = LITERAL_TEXT.iter().find(|n| name.eq_ignore_ascii_case(n)) {
        let close = close_tag_start(b, tag_end, literal);
        let text = &html[tag_end..close.unwrap_or(html.len())];
        if !needs_rewrite && !text.contains(['<', '>']) {
            return tag_end;
        }
        let end = close.map_or(html.len(), |p| close_tag_end(html, p));
        w.replace(lt, end, |out| {
            write_tag(out);
            push_escaped_text(out, text);
            out.push_str("</");
            out.push_str(literal);
            out.push('>');
        });
        return end;
    }
    if needs_rewrite {
        w.replace(lt, tag_end, write_tag);
    }
    tag_end
}

/// Words of text a `<noscript>` must hold, in block markup, to count as page content.
const MIN_NOSCRIPT_CONTENT_WORDS: usize = 50;

/// `<noscript>` open tag spanning `lt..tag_end`: unwrap a substantial body, drop the rest.
fn noscript(html: &str, lt: usize, tag_end: usize, w: &mut Rewriter<'_>) -> usize {
    let b = html.as_bytes();
    if lt < w.kept_until {
        // Nested in a body already kept: drop the bare tag.
        w.replace(lt, tag_end, |_| {});
        return tag_end;
    }
    let close = match w.noscript_close {
        Some(Some(p)) if p >= tag_end => Some(p),
        Some(None) => None,
        _ => {
            let found = close_tag_start(b, tag_end, "noscript");
            w.noscript_close = Some(found);
            found
        }
    };
    let body_end = close.unwrap_or(html.len());
    if is_substantial_noscript(&html[tag_end..body_end]) {
        w.kept_until = body_end;
        w.replace(lt, tag_end, |_| {});
        return tag_end;
    }
    let end = close.map_or(html.len(), |p| close_tag_end(html, p));
    w.replace(lt, end, |_| {});
    end
}

/// Cheap, non-recursive test: block markup plus enough words outside tags.
fn is_substantial_noscript(inner: &str) -> bool {
    let b = inner.as_bytes();
    let has_blocks = ["p", "div", "article", "h1", "h2", "h3", "li", "table"]
        .iter()
        .any(|tag| {
            let mut i = 0;
            while let Some(p) = find_ascii(b, i, b"<") {
                if starts_with_tag_name(&b[p + 1..], tag) {
                    return true;
                }
                i = p + 1;
            }
            false
        });
    has_blocks && count_text_words(b, MIN_NOSCRIPT_CONTENT_WORDS) >= MIN_NOSCRIPT_CONTENT_WORDS
}

/// Whitespace-separated words outside `<...>` tags, stopping at `cap`.
pub(crate) fn count_text_words(bytes: &[u8], cap: usize) -> usize {
    let (mut words, mut in_word) = (0usize, false);
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'<' {
            // Tags hold no words.
            in_word = false;
            match memchr::memchr(b'>', &bytes[i + 1..]) {
                Some(p) => i += p + 2,
                None => break,
            }
            continue;
        }
        if b == b'>' {
            // A stray `>` neither counts nor splits a word.
        } else if b.is_ascii_whitespace() {
            in_word = false;
        } else if !in_word {
            words += 1;
            if words >= cap {
                return words;
            }
            in_word = true;
        }
        i += 1;
    }
    words
}

/// Handle an end tag at `lt` (`</` + letter); returns the index to continue from.
fn end_tag(html: &str, lt: usize, w: &mut Rewriter<'_>) -> usize {
    let b = html.as_bytes();
    let name_end = tag_name_end(b, lt + 2);
    let name = &html[lt + 2..name_end];
    let Some(scan) = scan_attributes(html, name_end, |_, _| {}) else {
        w.replace(lt, html.len(), |_| {});
        return html.len();
    };
    let tag_end = scan.gt + 1;
    if name.contains('<') || name.eq_ignore_ascii_case("noscript") {
        // `</noscript>` closes an unwrapped body or nothing: either way it renders nothing.
        w.replace(lt, tag_end, |_| {});
    } else if name_end != scan.gt {
        // End tags carry no attributes; drop whatever follows the name.
        w.replace(lt, tag_end, |out| {
            out.push_str("</");
            out.push_str(name);
            out.push('>');
        });
    }
    tag_end
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn count_text_words_skips_tags_and_stray_gt() {
        assert_eq!(
            count_text_words(b"<p class=\"a b c\">one two</p> three", usize::MAX),
            3
        );
        assert_eq!(count_text_words(b"a > b a>b", usize::MAX), 3);
        assert_eq!(count_text_words(b"x<y z", usize::MAX), 1);
        assert_eq!(count_text_words(b"a<b>c", usize::MAX), 2);
        assert_eq!(count_text_words(b"a b c d", 2), 2);
    }

    fn canon(s: &str) -> String {
        canonicalize(s).into_owned()
    }

    #[test]
    fn borrows_canonical_input() {
        for s in [
            "<p class=\"a\">plain</p>",
            "<a href='x' title=y>t</a>",
            "<br /> <img src=\"x\" />",
            "<title>T</title>",
        ] {
            assert!(matches!(canonicalize(s), Cow::Borrowed(_)), "{s}");
        }
    }

    #[test]
    fn script_with_less_than_is_dropped_to_its_close_tag() {
        assert_eq!(
            canon("<p>a</p><script>for(i=0;i<st.length;i++){}</script><p>b</p>"),
            "<p>a</p><p>b</p>"
        );
        assert_eq!(canon("a<SCRIPT>x</SCRIPT >b"), "ab");
        assert_eq!(canon("a<script>\"</scr\"+\"ipt>\"</script>b"), "ab");
        assert_eq!(canon("a<script/>b</script>c"), "ac");
        assert_eq!(canon("a<scripts>b</scripts>"), "a<scripts>b</scripts>");
    }

    #[test]
    fn unclosed_raw_text_runs_to_end() {
        assert_eq!(canon("a<script>if(a<b)"), "a");
        assert_eq!(canon("a<style>p>b{}"), "a");
    }

    #[test]
    fn comments_end_like_browsers() {
        assert_eq!(canon("a<!-- x > y -->b"), "ab");
        assert_eq!(canon("a<!-- x --!>b"), "ab");
        assert_eq!(canon("a<!-->b<!--->c"), "abc");
        assert_eq!(canon("a<!-- x -- y -->b"), "ab");
        assert_eq!(canon("a<!-- open"), "a");
        assert_eq!(canon("a<!doctype html>b<?xml v?>c<! bogus >d"), "abcd");
        assert_eq!(canon("a</ p>b</>c"), "abc");
    }

    #[test]
    fn stray_less_than_in_text_is_escaped() {
        assert_eq!(canon("x<3 and a < b"), "x&lt;3 and a &lt; b");
        assert_eq!(canon("a <= b"), "a &lt;= b");
        assert_eq!(canon("end</"), "end&lt;/");
        assert_eq!(canon("<"), "&lt;");
    }

    #[test]
    fn quoted_attribute_angle_brackets_are_escaped() {
        assert_eq!(
            canon(r#"<a title="a>b" href="/x">l</a>"#),
            r#"<a title="a&gt;b" href="/x">l</a>"#
        );
        assert_eq!(
            canon(r#"<a title='">'>q</a>"#),
            r#"<a title="&quot;&gt;">q</a>"#
        );
        assert_eq!(
            canon(r#"<input value="</p><p>x">"#),
            r#"<input value="&lt;/p&gt;&lt;p&gt;x">"#
        );
        assert_eq!(
            canon(r#"<div x-show = "n > 0" hidden>t</div>"#),
            r#"<div x-show="n &gt; 0" hidden>t</div>"#
        );
    }

    #[test]
    fn glued_self_closing_slash_is_separated() {
        assert_eq!(canon("a<br/>b"), "a<br />b");
        assert_eq!(canon("<img src=x/>"), "<img src=x/>");
        assert_eq!(canon("<hr/>"), "<hr />");
    }

    #[test]
    fn literal_text_elements_escape_markup() {
        assert_eq!(canon("<title>a < b</title>"), "<title>a &lt; b</title>");
        assert_eq!(
            canon("<textarea><div>x</textarea>y"),
            "<textarea>&lt;div&gt;x</textarea>y"
        );
        assert_eq!(
            canon("<xmp><b>x</b></xmp>"),
            "<xmp>&lt;b&gt;x&lt;/b&gt;</xmp>"
        );
        assert_eq!(canon("<plaintext><p>x"), "<plaintext>&lt;p&gt;x");
    }

    #[test]
    fn substantial_noscript_is_unwrapped_short_one_dropped() {
        // Scripting is off in fetchkit: Discourse serves whole threads inside noscript.
        let words = "word ".repeat(60);
        let s = format!("a<noscript>Enable JS</noscript><noscript><p>{words}x < y</p></noscript>b");
        assert_eq!(canon(&s), format!("a<p>{words}x &lt; y</p>b"));
        assert_eq!(canon("a<noscript><img src=x>"), "a");
    }

    #[test]
    fn truncated_tags_are_dropped() {
        assert_eq!(canon("a<div class=\"x"), "a");
        assert_eq!(canon("a<p"), "a");
        assert_eq!(canon("a</p"), "a");
    }

    #[test]
    fn end_tag_attributes_are_dropped() {
        assert_eq!(canon("<p>a</p class=\"x>y\">b"), "<p>a</p>b");
    }

    #[test]
    fn is_idempotent_on_hostile_input() {
        for s in [
            "<p>x<3</p><a title='>'>a</a><script>i<n</script><!-- -- --!><br/>",
            "<title><title></title><textarea></textarea>",
            "<<<>>><a<b>c</a<b>",
            "<a<title>x",
        ] {
            let once = canon(s);
            assert_eq!(canon(&once), once, "{s}");
        }
    }

    #[test]
    fn keeps_utf8_boundaries() {
        assert_eq!(canon("é<script>ü</script>ß<ü"), "éß&lt;ü");
        assert_eq!(canon("<a title=\"ü>\">é</a>"), "<a title=\"ü&gt;\">é</a>");
    }

    #[test]
    fn attribute_lookup_matches_whole_names() {
        let tag = r#"div data-class="wrong" title="class=also" class="right""#;
        assert_eq!(tag_attribute(tag, "class"), Some("right"));
        assert_eq!(tag_attribute("<a HREF=/x>", "href"), Some("/x"));
        assert_eq!(tag_attribute("input disabled", "disabled"), None);
        assert_eq!(tag_attribute("a href=\"1\" href=\"2\"", "href"), Some("1"));
    }

    proptest::proptest! {
        /// Canonical output is a fixed point, and every `<` left in it opens a tag
        /// whose first `>` is its real end, so naive scanners read it as browsers do.
        #[test]
        fn canonical_output_is_stable_and_naively_scannable(
            s in "(\\PC|[<>/!?\"'= -]|<script>|</script>|<!--|-->|<title>|<br/>){0,200}"
        ) {
            let once = canon(&s);
            proptest::prop_assert_eq!(canon(&once), once.clone());
            let b = once.as_bytes();
            for (i, _) in once.match_indices('<') {
                let next = b.get(i + 1).copied().unwrap_or(0);
                let after = if next == b'/' { b.get(i + 2).copied().unwrap_or(0) } else { next };
                proptest::prop_assert!(after.is_ascii_alphabetic(), "{:?} in {:?}", &once[i..], once);
                let gt = once[i..].find('>').map(|p| i + p);
                proptest::prop_assert!(gt.is_some(), "unclosed tag in {:?}", once);
                let inner = &once[i + 1..gt.unwrap()];
                proptest::prop_assert!(!inner.contains('<'), "{:?}", inner);
            }
        }
    }
}
