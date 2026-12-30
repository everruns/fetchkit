//! CSS selectors that keep or drop parts of a page before conversion
//! (`include_selectors` / `exclude_selectors`, Firecrawl's `includeTags` / `excludeTags`).
//!
//! DECISION: a small selector subset matched in one streaming pass over the HTML, so no
//! DOM dependency and no page or selector can make it slow. Supported: type (`div`, `*`),
//! `#id`, `.class`, `[attr]`, `[attr=v]`, `[attr~=v]`, `[attr^=v]`, `[attr$=v]`,
//! `[attr*=v]`, descendant (` `) and child (`>`) combinators, and `,` lists. Anything else
//! (pseudo-classes, sibling combinators) is rejected with an error naming the selector.
//! Matching looks at the nearest 256 (`MAX_ANCESTORS`) ancestors only, which keeps the pass
//! linear on hostile nesting.

use std::fmt;

/// Selectors in one list, and the longest one.
const MAX_SELECTORS: usize = 32;
const MAX_SELECTOR_LEN: usize = 256;
const MAX_COMPOUNDS: usize = 8;
/// Ancestors that combinators look at.
const MAX_ANCESTORS: usize = 256;

/// Elements that never have content or an end tag.
const VOID: [&str; 14] = [
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
    "track", "wbr",
];
/// Elements whose content is text up to their own end tag.
const RAW_TEXT: [&str; 6] = ["script", "style", "textarea", "title", "xmp", "noscript"];

/// A selector that can't be used, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectorError {
    /// The selector as given.
    pub selector: String,
    /// What is wrong with it.
    pub reason: &'static str,
}

impl fmt::Display for SelectorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "unsupported selector `{}`: {}",
            self.selector, self.reason
        )
    }
}

impl std::error::Error for SelectorError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Combinator {
    Descendant,
    Child,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AttrOp {
    Exists,
    Equals,
    Word,
    Prefix,
    Suffix,
    Contains,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AttrTest {
    name: String,
    op: AttrOp,
    value: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Compound {
    tag: Option<String>,
    id: Option<String>,
    classes: Vec<String>,
    attrs: Vec<AttrTest>,
}

/// One complex selector: compounds left to right, with the combinator before each but the first.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Complex {
    parts: Vec<(Combinator, Compound)>,
}

/// A parsed selector list.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SelectorList {
    selectors: Vec<Complex>,
}

impl SelectorList {
    /// Parse selectors; each entry may itself be a `,` list.
    pub fn parse<S: AsRef<str>>(entries: &[S]) -> Result<Self, SelectorError> {
        let mut selectors = Vec::new();
        for entry in entries {
            for raw in entry.as_ref().split(',') {
                let raw = raw.trim();
                if raw.is_empty() {
                    continue;
                }
                let err = |reason| SelectorError {
                    selector: raw.chars().take(MAX_SELECTOR_LEN).collect(),
                    reason,
                };
                if raw.len() > MAX_SELECTOR_LEN {
                    return Err(err("longer than 256 characters"));
                }
                if selectors.len() == MAX_SELECTORS {
                    return Err(err("more than 32 selectors"));
                }
                selectors.push(parse_complex(raw).map_err(err)?);
            }
        }
        Ok(Self { selectors })
    }

    /// Whether the list holds no selector.
    pub fn is_empty(&self) -> bool {
        self.selectors.is_empty()
    }
}

fn parse_complex(raw: &str) -> Result<Complex, &'static str> {
    let mut parts = Vec::new();
    let mut combinator = Combinator::Descendant;
    let mut rest = raw;
    loop {
        rest = rest.trim_start();
        if rest.is_empty() {
            break;
        }
        if let Some(after) = rest.strip_prefix('>') {
            if parts.is_empty() {
                return Err("starts with a combinator");
            }
            combinator = Combinator::Child;
            rest = after;
            continue;
        }
        let (compound, after) = parse_compound(rest)?;
        parts.push((combinator, compound));
        if parts.len() > MAX_COMPOUNDS {
            return Err("more than 8 compound selectors");
        }
        combinator = Combinator::Descendant;
        rest = after;
    }
    if parts.is_empty() {
        return Err("empty");
    }
    if combinator == Combinator::Child && raw.trim_end().ends_with('>') {
        return Err("ends with a combinator");
    }
    Ok(Complex { parts })
}

fn is_ident(c: char) -> bool {
    c.is_alphanumeric() || c == '-' || c == '_'
}

fn take_ident(s: &str) -> (&str, &str) {
    let end = s.find(|c: char| !is_ident(c)).unwrap_or(s.len());
    s.split_at(end)
}

fn parse_compound(s: &str) -> Result<(Compound, &str), &'static str> {
    let mut compound = Compound::default();
    let mut rest = s;
    if let Some(after) = rest.strip_prefix('*') {
        rest = after;
    } else {
        let (tag, after) = take_ident(rest);
        if !tag.is_empty() {
            compound.tag = Some(tag.to_ascii_lowercase());
            rest = after;
        }
    }
    loop {
        match rest.chars().next() {
            Some('#') => {
                let (id, after) = take_ident(&rest[1..]);
                if id.is_empty() {
                    return Err("empty #id");
                }
                compound.id = Some(id.to_string());
                rest = after;
            }
            Some('.') => {
                let (class, after) = take_ident(&rest[1..]);
                if class.is_empty() {
                    return Err("empty .class");
                }
                compound.classes.push(class.to_string());
                rest = after;
            }
            Some('[') => {
                let close = rest.find(']').ok_or("unclosed [attribute]")?;
                compound.attrs.push(parse_attr(&rest[1..close])?);
                rest = &rest[close + 1..];
            }
            Some(':') => return Err("pseudo-classes are not supported"),
            Some('+' | '~') => return Err("sibling combinators are not supported"),
            Some(c) if c.is_whitespace() || c == '>' => break,
            None => break,
            Some(_) => return Err("unexpected character"),
        }
    }
    if compound == Compound::default() && !s.starts_with('*') {
        return Err("empty");
    }
    Ok((compound, rest))
}

fn parse_attr(inner: &str) -> Result<AttrTest, &'static str> {
    let inner = inner.trim();
    let (name, rest) = take_ident(inner);
    if name.is_empty() {
        return Err("empty [attribute] name");
    }
    let rest = rest.trim_start();
    let (op, value) = if rest.is_empty() {
        (AttrOp::Exists, "")
    } else {
        let (op, value) = [
            ("~=", AttrOp::Word),
            ("^=", AttrOp::Prefix),
            ("$=", AttrOp::Suffix),
            ("*=", AttrOp::Contains),
            ("=", AttrOp::Equals),
        ]
        .into_iter()
        .find_map(|(token, op)| rest.strip_prefix(token).map(|v| (op, v)))
        .ok_or("unsupported [attribute] operator")?;
        let value = value.trim();
        let value = value
            .strip_prefix('"')
            .and_then(|v| v.strip_suffix('"'))
            .or_else(|| value.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')))
            .unwrap_or(value);
        (op, value)
    };
    Ok(AttrTest {
        name: name.to_ascii_lowercase(),
        op,
        value: value.to_string(),
    })
}

/// An open element: its name and the attributes selectors look at.
#[derive(Debug, Default)]
struct Element {
    name: String,
    attrs: Vec<(String, String)>,
}

impl Element {
    fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }
}

fn compound_matches(compound: &Compound, element: &Element) -> bool {
    if compound
        .tag
        .as_deref()
        .is_some_and(|tag| tag != element.name)
    {
        return false;
    }
    if let Some(id) = &compound.id {
        if element.attr("id") != Some(id.as_str()) {
            return false;
        }
    }
    if !compound.classes.is_empty() {
        let classes = element.attr("class").unwrap_or("");
        if !compound
            .classes
            .iter()
            .all(|c| classes.split_ascii_whitespace().any(|have| have == c))
        {
            return false;
        }
    }
    compound.attrs.iter().all(|test| {
        let Some(value) = element.attr(&test.name) else {
            return false;
        };
        match test.op {
            AttrOp::Exists => true,
            AttrOp::Equals => value == test.value,
            AttrOp::Word => value.split_ascii_whitespace().any(|w| w == test.value),
            AttrOp::Prefix => !test.value.is_empty() && value.starts_with(&test.value),
            AttrOp::Suffix => !test.value.is_empty() && value.ends_with(&test.value),
            AttrOp::Contains => !test.value.is_empty() && value.contains(&test.value),
        }
    })
}

/// Whether `element`, with `ancestors` (outermost first), matches `selector`. Right to left,
/// keeping for each ancestor whether the selector's tail can end there: linear in depth.
fn complex_matches(selector: &Complex, element: &Element, ancestors: &[Element]) -> bool {
    let (last_combinator, last) = selector.parts.last().expect("non-empty");
    if !compound_matches(last, element) {
        return false;
    }
    let ancestors = &ancestors[ancestors.len().saturating_sub(MAX_ANCESTORS)..];
    // reachable[i]: the part to the right is matched with ancestors[i] as its element.
    // Index `ancestors.len()` stands for `element` itself.
    let mut reachable = vec![false; ancestors.len() + 1];
    reachable[ancestors.len()] = true;
    let mut combinator = *last_combinator;
    for (before, compound) in selector.parts.iter().rev().skip(1) {
        let mut next = vec![false; ancestors.len() + 1];
        // any_right[i]: some j > i is reachable.
        let mut any_right = false;
        for i in (0..ancestors.len()).rev() {
            any_right |= reachable[i + 1];
            let linked = match combinator {
                Combinator::Child => reachable[i + 1],
                Combinator::Descendant => any_right,
            };
            next[i] = linked && compound_matches(compound, &ancestors[i]);
        }
        reachable = next;
        combinator = *before;
    }
    reachable[..ancestors.len()].iter().any(|r| *r) || selector.parts.len() == 1
}

fn any_matches(list: &SelectorList, element: &Element, ancestors: &[Element]) -> bool {
    list.selectors
        .iter()
        .any(|s| complex_matches(s, element, ancestors))
}

/// Parse the attributes of a start tag's inside (after the name).
fn parse_tag_attrs(inside: &str) -> Vec<(String, String)> {
    let mut attrs = Vec::new();
    let mut rest = inside;
    while attrs.len() < 64 {
        rest = rest.trim_start_matches(|c: char| c.is_ascii_whitespace() || c == '/');
        if rest.is_empty() {
            break;
        }
        let name_end = rest
            .find(|c: char| c.is_ascii_whitespace() || c == '=' || c == '/')
            .unwrap_or(rest.len());
        let name = rest[..name_end].to_ascii_lowercase();
        rest = rest[name_end..].trim_start();
        let mut value = String::new();
        if let Some(after) = rest.strip_prefix('=') {
            let after = after.trim_start();
            let (v, remaining) = match after.chars().next() {
                Some(q @ ('"' | '\'')) => {
                    let body = &after[1..];
                    let end = body.find(q).unwrap_or(body.len());
                    (&body[..end], body.get(end + 1..).unwrap_or(""))
                }
                _ => {
                    let end = after
                        .find(|c: char| c.is_ascii_whitespace())
                        .unwrap_or(after.len());
                    after.split_at(end)
                }
            };
            value = crate::convert::decode_attribute_entities(v);
            rest = remaining;
        }
        if !name.is_empty() && !attrs.iter().any(|(n, _)| *n == name) {
            attrs.push((name, value));
        }
    }
    attrs
}

/// Keep the elements `include` matches (all of the page when it is empty), without the
/// elements `exclude` matches. Text outside any element is kept only when `include` is empty.
pub fn select_html(html: &str, include: &SelectorList, exclude: &SelectorList) -> String {
    if include.is_empty() && exclude.is_empty() {
        return html.to_string();
    }
    let bytes = html.as_bytes();
    let mut out = String::with_capacity(html.len().min(1 << 20));
    let mut stack: Vec<Element> = Vec::new();
    // Stack depth at which an excluded element / the included element was opened.
    let mut dropping: Option<usize> = None;
    let mut including: Option<usize> = None;
    let emitting = |dropping: Option<usize>, including: Option<usize>| {
        dropping.is_none() && (include.is_empty() || including.is_some())
    };
    let mut pos = 0;
    while pos < bytes.len() {
        let Some(lt) = html[pos..].find('<').map(|i| pos + i) else {
            if emitting(dropping, including) {
                out.push_str(&html[pos..]);
            }
            break;
        };
        if lt > pos && emitting(dropping, including) {
            out.push_str(&html[pos..lt]);
        }
        let next = bytes.get(lt + 1).copied().unwrap_or(0);
        // Comments, doctypes and processing instructions.
        if next == b'!' || next == b'?' {
            let end = if html[lt..].starts_with("<!--") {
                html[lt + 4..]
                    .find("-->")
                    .map_or(bytes.len(), |i| lt + 4 + i + 3)
            } else {
                html[lt..].find('>').map_or(bytes.len(), |i| lt + i + 1)
            };
            if emitting(dropping, including) {
                out.push_str(&html[lt..end]);
            }
            pos = end;
            continue;
        }
        let closing = next == b'/';
        let name_start = lt + 1 + usize::from(closing);
        if !bytes.get(name_start).is_some_and(u8::is_ascii_alphabetic) {
            if emitting(dropping, including) {
                out.push('<');
            }
            pos = lt + 1;
            continue;
        }
        let tag_end = find_tag_end(bytes, name_start);
        let inside = &html[name_start..tag_end.min(bytes.len())];
        let name_len = inside
            .find(|c: char| c.is_ascii_whitespace() || c == '/' || c == '>')
            .unwrap_or(inside.len());
        let name = inside[..name_len].to_ascii_lowercase();
        let after_tag = (tag_end + 1).min(bytes.len());
        let tag_text = &html[lt..after_tag];

        if closing {
            if let Some(open_at) = stack.iter().rposition(|e| e.name == name) {
                // The end tag belongs to the element at depth open_at + 1: write it when
                // that element was written.
                let closed_depth = open_at + 1;
                let element_dropped = dropping.is_some_and(|d| d <= closed_depth);
                let element_included =
                    include.is_empty() || including.is_some_and(|i| i <= closed_depth);
                if !element_dropped && element_included {
                    out.push_str(tag_text);
                }
                stack.truncate(open_at);
                if dropping.is_some_and(|d| stack.len() < d) {
                    dropping = None;
                }
                if including.is_some_and(|d| stack.len() < d) {
                    including = None;
                    out.push('\n');
                }
            }
            pos = after_tag;
            continue;
        }

        let element = Element {
            name,
            attrs: parse_tag_attrs(&inside[name_len..]),
        };
        let self_closing = VOID.contains(&element.name.as_str()) || inside.ends_with('/');
        let depth = stack.len() + 1;
        if dropping.is_none() && any_matches(exclude, &element, &stack) {
            dropping = Some(depth);
        }
        let mut opened_include = false;
        if dropping.is_none() && including.is_none() && any_matches(include, &element, &stack) {
            including = Some(depth);
            opened_include = true;
        }
        if emitting(dropping, including) {
            out.push_str(tag_text);
        }
        pos = after_tag;

        // Raw text runs to its own end tag; it holds no elements.
        let closes_now = self_closing;
        if !self_closing && RAW_TEXT.contains(&element.name.as_str()) {
            let close = format!("</{}", element.name);
            let end = find_ascii_ci(&html[pos..], &close).map_or(bytes.len(), |i| pos + i);
            if emitting(dropping, including) {
                out.push_str(&html[pos..end]);
            }
            pos = end;
        }
        if closes_now {
            if dropping == Some(depth) {
                dropping = None;
            }
            if opened_include {
                including = None;
                out.push('\n');
            }
        } else {
            stack.push(element);
        }
    }
    out
}

/// The include/exclude selectors of one request.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ContentSelection {
    /// Elements to keep; empty keeps the whole page.
    pub include: SelectorList,
    /// Elements to drop.
    pub exclude: SelectorList,
}

impl ContentSelection {
    /// Parse a request's `include_selectors` and `exclude_selectors`.
    pub fn from_request(request: &crate::FetchRequest) -> Result<Self, SelectorError> {
        let parse =
            |list: &Option<Vec<String>>| SelectorList::parse(list.as_deref().unwrap_or_default());
        Ok(Self {
            include: parse(&request.include_selectors)?,
            exclude: parse(&request.exclude_selectors)?,
        })
    }

    /// Whether no selector is set.
    pub fn is_empty(&self) -> bool {
        self.include.is_empty() && self.exclude.is_empty()
    }

    /// The HTML with the selection applied.
    pub fn apply(&self, html: &str) -> String {
        select_html(
            &crate::html_syntax::canonicalize(html),
            &self.include,
            &self.exclude,
        )
    }
}

/// The `>` that ends a tag whose name starts at `from`, outside quoted attribute values.
fn find_tag_end(bytes: &[u8], from: usize) -> usize {
    let mut quote = None;
    let mut i = from;
    while i < bytes.len() {
        let b = bytes[i];
        match quote {
            Some(q) if b == q => quote = None,
            Some(_) => {}
            None if b == b'"' || b == b'\'' => quote = Some(b),
            None if b == b'>' => return i,
            None => {}
        }
        i += 1;
    }
    bytes.len()
}

fn find_ascii_ci(hay: &str, needle: &str) -> Option<usize> {
    let needle = needle.as_bytes();
    hay.as_bytes()
        .windows(needle.len())
        .position(|w| w.eq_ignore_ascii_case(needle))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sel(list: &[&str]) -> SelectorList {
        SelectorList::parse(list).unwrap()
    }

    fn keep(html: &str, include: &[&str], exclude: &[&str]) -> String {
        select_html(html, &sel(include), &sel(exclude))
    }

    #[test]
    fn exclude_by_tag_class_id_attr() {
        let html = r#"<div><nav>menu</nav><p class="ad big">ad</p><p id="x">x</p><p data-k="v">k</p><p>keep</p></div>"#;
        let out = keep(html, &[], &["nav", ".ad", "#x", "[data-k=v]"]);
        assert_eq!(out, "<div><p>keep</p></div>");
    }

    #[test]
    fn include_keeps_only_matches() {
        let html = "<header>h</header><article><h1>T</h1><p>body</p></article><footer>f</footer>";
        assert_eq!(
            keep(html, &["article"], &[]),
            "<article><h1>T</h1><p>body</p></article>\n"
        );
    }

    #[test]
    fn include_and_exclude_together() {
        let html = r#"<main><p>a</p><div class="share">s</div><p>b</p></main><aside>x</aside>"#;
        assert_eq!(
            keep(html, &["main"], &[".share"]),
            "<main><p>a</p><p>b</p></main>\n"
        );
    }

    #[test]
    fn descendant_and_child_combinators() {
        let html = "<div class=a><section><p>deep</p></section><p>child</p></div><p>out</p>";
        assert_eq!(keep(html, &[".a > p"], &[]), "<p>child</p>\n");
        assert_eq!(keep(html, &[".a p"], &[]), "<p>deep</p>\n<p>child</p>\n");
        assert_eq!(keep(html, &["div section > p"], &[]), "<p>deep</p>\n");
    }

    #[test]
    fn attribute_operators() {
        let html = r#"<a href="https://x.com/a.pdf">1</a><a href="/b.html">2</a><a rel="nofollow noopener">3</a>"#;
        assert_eq!(
            keep(html, &["a[href$=\".pdf\"]"], &[]),
            "<a href=\"https://x.com/a.pdf\">1</a>\n"
        );
        assert_eq!(
            keep(html, &["a[href^=/]"], &[]),
            "<a href=\"/b.html\">2</a>\n"
        );
        assert_eq!(
            keep(html, &["[rel~=noopener]"], &[]),
            "<a rel=\"nofollow noopener\">3</a>\n"
        );
        assert_eq!(
            keep(html, &["[href*=x.com]"], &[]),
            "<a href=\"https://x.com/a.pdf\">1</a>\n"
        );
    }

    #[test]
    fn comma_lists_and_entries() {
        let html = "<h1>a</h1><h2>b</h2><h3>c</h3>";
        assert_eq!(keep(html, &["h1, h3"], &[]), "<h1>a</h1>\n<h3>c</h3>\n");
    }

    #[test]
    fn void_and_raw_text_elements() {
        let html =
            "<div class=k><img src=a.png><script>if (a<b) {'</div>'}</script>t</div><p>o</p>";
        assert_eq!(
            keep(html, &[".k"], &["script"]),
            "<div class=k><img src=a.png>t</div>\n"
        );
    }

    #[test]
    fn unclosed_elements_end_with_their_parent() {
        let html = "<ul><li class=x>one<li>two</ul><p>after</p>";
        assert_eq!(keep(html, &[], &[".x"]), "<ul></ul><p>after</p>");
    }

    #[test]
    fn unsupported_selectors_are_errors() {
        for bad in [
            "a:hover", "a + b", "a ~ b", "> a", "a >", "[", "#", ".", "a!b",
        ] {
            assert!(SelectorList::parse(&[bad]).is_err(), "{bad}");
        }
        assert!(SelectorList::parse(&["x".repeat(300)]).is_err());
        let many: Vec<String> = (0..40).map(|i| format!("h{i}")).collect();
        assert!(SelectorList::parse(&many).is_err());
    }

    #[test]
    fn hostile_nesting_stays_linear() {
        let html = "<div>".repeat(50_000) + "x" + &"</div>".repeat(50_000);
        let start = std::time::Instant::now();
        let out = keep(
            &html,
            &["div div div div div div div p"],
            &["section > div > div"],
        );
        assert!(start.elapsed() < std::time::Duration::from_secs(5));
        assert!(out.is_empty());
    }

    #[test]
    fn malformed_markup_does_not_panic() {
        for html in [
            "<",
            "<div",
            "<div class=\"",
            "</",
            "<!--",
            "<a href='x>y",
            "<é>",
            "a<b>c",
        ] {
            let _ = keep(html, &["div"], &["a"]);
        }
    }
}
