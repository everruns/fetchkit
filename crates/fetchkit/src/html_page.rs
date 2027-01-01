//! Content focus on markkit's parsed page (`html-markkit` feature).
//!
//! Decisions (2026-12-31, design agreed with markkit, see
//! knowledge/foundations/fetchers.md):
//! - markkit parses the page once (`Markkit::parse_html_page`); fetchkit walks the
//!   finished tree's events, picks a node, and asks markkit to render it. fetchkit
//!   no longer tokenizes, strips or re-serializes HTML on this path.
//! - The readable and main rules are the scanner path's (`convert.rs`), restated on
//!   elements: same candidates, score formula, thresholds (20 words, score 100,
//!   25% of the page's non-boilerplate words) and fallback order. Word counts are
//!   markkit's `text_len` (rendered text only), so a hidden or script subtree never
//!   counts, as before.
//! - The scored-bytes budget (8x the page) uses the walked text and tag bytes, an
//!   estimate of the source span the scanner path measured.
//! - `HtmlPage` is not `Send`: parse, pick and render stay in one sync call.
//! - Any markkit error returns `None`; the caller falls back to the scanner path.

use crate::content::ContentFocus;
use crate::convert::{HeadingCollector, MetadataCollector, RenderedPage};
use markkit::html::{Action, ElementView, Event, HtmlPage, NodeKey, RenderOptions};

/// Readable candidate names, in scoring order (earlier names win the budget first).
const CANDIDATES: [&str; 4] = ["article", "main", "section", "div"];
const BOILERPLATE_TAGS: [&str; 4] = ["nav", "footer", "aside", "header"];
const BOILERPLATE_ROLES: [&str; 4] = ["navigation", "banner", "contentinfo", "complementary"];
const MAX_READABLE_CANDIDATES: usize = 64;
const MAX_SCORED_BYTES_FACTOR: usize = 8;
const MIN_FOCUS_TEXT_SHARE: f64 = 0.25;

/// Running counts at a point of the walk.
#[derive(Clone, Copy, Default)]
struct Counts {
    link_words: usize,
    paragraphs: usize,
    headings: usize,
    /// Words inside outermost boilerplate elements.
    boiler_words: usize,
    /// Text and tag bytes walked (scored-bytes budget).
    bytes: usize,
}

struct Open {
    key: NodeKey,
    rank: usize,
    order: usize,
    tag: String,
    words: usize,
    at: Counts,
}

struct Candidate {
    key: NodeKey,
    rank: usize,
    order: usize,
    tag: String,
    words: usize,
    kept_words: usize,
    stats: Counts,
}

/// What the walk found.
struct Walk {
    candidates: Vec<Candidate>,
    page_words: usize,
    boiler_words: usize,
    bytes: usize,
    first_main: Option<NodeKey>,
    first_article: Option<NodeKey>,
    first_role_main: Option<NodeKey>,
}

fn is_boilerplate(el: &ElementView<'_>) -> bool {
    BOILERPLATE_TAGS.contains(&el.name())
        || el.attr("role").is_some_and(|r| {
            BOILERPLATE_ROLES
                .iter()
                .any(|b| r.trim().eq_ignore_ascii_case(b))
        })
}

/// The start tag as the scanner path saw it (`name attr="v" ...`), lowercased,
/// written into `s`.
fn tag_text(el: &ElementView<'_>, s: &mut String) {
    s.clear();
    s.push_str(el.name());
    for (k, v) in el.attrs() {
        s.push(' ');
        s.push_str(k);
        s.push_str("=\"");
        s.push_str(v);
        s.push('"');
    }
    if s.is_ascii() {
        s.make_ascii_lowercase();
    } else {
        *s = s.to_lowercase();
    }
}

/// One pass over the page's events: metadata always, candidate counts when `content`.
fn walk(page: &HtmlPage, meta: &mut MetaWalk<'_>, content: bool) -> Walk {
    let page_words = match page.element(page.body()) {
        Some(body) if content => body.text_len(),
        _ => 0,
    };
    let mut now = Counts::default();
    let (mut link_depth, mut boiler_depth, mut order) = (0usize, 0usize, 0usize);
    let mut opens: Vec<Open> = Vec::new();
    let mut tag = String::new();
    let mut out = Walk {
        candidates: Vec::new(),
        page_words,
        boiler_words: 0,
        bytes: 0,
        first_main: None,
        first_article: None,
        first_role_main: None,
    };
    for ev in page.events() {
        meta.event(&ev);
        if !content {
            continue;
        }
        match ev {
            Event::Text(t) => now.bytes += t.text().len(),
            Event::Start(el) => {
                let name = el.name();
                now.bytes += 2 + name.len();
                if name == "a" {
                    if link_depth == 0 {
                        now.link_words += el.text_len();
                    }
                    link_depth += 1;
                }
                if boiler_depth > 0 {
                    boiler_depth += 1;
                } else if is_boilerplate(&el) {
                    now.boiler_words += el.text_len();
                    boiler_depth = 1;
                }
                if matches!(name, "h1" | "h2" | "h3") {
                    now.headings += 1;
                } else if name.starts_with('p') {
                    now.paragraphs += 1;
                }
                match name {
                    "main" if out.first_main.is_none() => out.first_main = Some(el.key()),
                    "article" if out.first_article.is_none() => out.first_article = Some(el.key()),
                    _ => {}
                }
                if out.first_role_main.is_none()
                    && el
                        .attr("role")
                        .is_some_and(|r| r.eq_ignore_ascii_case("main"))
                {
                    out.first_role_main = Some(el.key());
                }
                if let Some(rank) = CANDIDATES.iter().position(|c| *c == name) {
                    tag_text(&el, &mut tag);
                    now.bytes += tag.len();
                    order += 1;
                    // A div only counts when its tag looks like content (the scanner
                    // path skipped other divs before they used any budget).
                    if rank < 3 || crate::convert::lower_tag_looks_like_content(&tag) {
                        opens.push(Open {
                            key: el.key(),
                            rank,
                            order,
                            tag: tag.clone(),
                            words: el.text_len(),
                            at: now,
                        });
                    }
                }
            }
            Event::End(el) => {
                let name = el.name();
                now.bytes += 3 + name.len();
                if name == "a" {
                    link_depth = link_depth.saturating_sub(1);
                }
                boiler_depth = boiler_depth.saturating_sub(1);
                if let Some(o) = opens.pop_if(|o| o.key == el.key()) {
                    let stats = Counts {
                        link_words: now.link_words - o.at.link_words,
                        paragraphs: now.paragraphs - o.at.paragraphs,
                        headings: now.headings - o.at.headings,
                        boiler_words: now.boiler_words - o.at.boiler_words,
                        bytes: now.bytes - o.at.bytes,
                    };
                    out.candidates.push(Candidate {
                        key: o.key,
                        rank: o.rank,
                        order: o.order,
                        tag: o.tag,
                        words: o.words,
                        kept_words: o.words.saturating_sub(stats.boiler_words),
                        stats,
                    });
                }
            }
        }
    }
    out.boiler_words = now.boiler_words;
    out.bytes = now.bytes;
    out
}

fn score(c: &Candidate) -> Option<i64> {
    if c.words == 0 {
        return None;
    }
    let tag = &c.tag;
    let semantic_bonus = if tag.starts_with("article") {
        120
    } else if tag.starts_with("main") || tag.contains("role=\"main\"") {
        90
    } else if crate::convert::lower_tag_looks_like_content(tag) {
        70
    } else {
        20
    };
    let penalty = if crate::convert::looks_like_boilerplate(tag) {
        200
    } else {
        0
    };
    Some(
        c.words as i64 * 8
            + c.stats.paragraphs as i64 * 20
            + c.stats.headings as i64 * 12
            + semantic_bonus
            - c.stats.link_words as i64 * 6
            - penalty,
    )
}

fn enough(region: usize, whole: usize) -> bool {
    whole == 0 || region as f64 >= whole as f64 * MIN_FOCUS_TEXT_SHARE
}

/// Best readable candidate, or `None` when confidence is too low.
fn readable(w: &mut Walk) -> Option<NodeKey> {
    w.candidates.sort_unstable_by_key(|c| (c.rank, c.order));
    let mut best: Option<(&Candidate, i64)> = None;
    let mut scored = 0usize;
    let mut bytes_left = w.bytes.saturating_mul(MAX_SCORED_BYTES_FACTOR);
    for c in &w.candidates {
        if scored >= MAX_READABLE_CANDIDATES || bytes_left == 0 {
            break;
        }
        bytes_left = bytes_left.saturating_sub(c.stats.bytes.max(1));
        if let Some(s) = score(c) {
            scored += 1;
            if best.is_none_or(|(_, b)| s > b) {
                best = Some((c, s));
            }
        }
    }
    let (c, s) = best?;
    if c.words < 20 || s < 100 {
        return None;
    }
    enough(c.kept_words, w.page_words - w.boiler_words).then_some(c.key)
}

/// Where the focused content is and whether boilerplate inside it is skipped.
enum Pick {
    Node(NodeKey, bool),
    Body(bool),
}

fn main_content(page: &HtmlPage, w: &Walk) -> Pick {
    let stripped = w.page_words - w.boiler_words;
    if let Some(key) = w.first_main.or(w.first_article).or(w.first_role_main) {
        let words = page.element(key).map_or(0, |e| e.text_len());
        if enough(words, stripped) {
            return Pick::Node(key, false);
        }
    }
    Pick::Body(true)
}

/// Elements whose subtree the metadata walk ignores, as the canonical walk's
/// `SkipTracker` does. A `noscript` with page content (50+ words) is read, as
/// `canonicalize` unwrapped it.
fn metadata_skips(el: &ElementView<'_>) -> bool {
    match el.name() {
        "script" | "style" | "iframe" | "svg" => true,
        "noscript" => el.text_len() < 50,
        _ => false,
    }
}

/// `name attr="value" ...` with values entity-encoded, as the canonical walk's
/// attribute readers expect.
fn tag_source(el: &ElementView<'_>) -> String {
    let mut s = String::from(el.name());
    for (k, v) in el.attrs() {
        s.push(' ');
        s.push_str(k);
        s.push_str("=\"");
        for c in v.chars() {
            match c {
                '&' => s.push_str("&amp;"),
                '"' => s.push_str("&quot;"),
                '<' => s.push_str("&lt;"),
                '>' => s.push_str("&gt;"),
                c => s.push(c),
            }
        }
        s.push('"');
    }
    s
}

/// Title, meta tags, links, agent resources and headings, fed event by event.
struct MetaWalk<'h> {
    collector: MetadataCollector<'h>,
    skip: usize,
    /// Text of the JSON-LD script being read, and the blocks read so far
    /// (from the parsed page, not a second scan of the raw HTML).
    ld_text: Option<String>,
    json_ld: Vec<serde_json::Value>,
}

impl<'h> MetaWalk<'h> {
    fn new(headings: &'h mut HeadingCollector) -> Self {
        Self {
            collector: MetadataCollector::new(Some(headings)),
            skip: 0,
            ld_text: None,
            json_ld: Vec::new(),
        }
    }

    fn event(&mut self, ev: &Event<'_>) {
        match ev {
            Event::Text(t) if self.ld_text.is_some() => {
                if let Some(buf) = &mut self.ld_text {
                    buf.push_str(t.text());
                }
                return;
            }
            Event::Start(el)
                if el.name() == "script"
                    && self.json_ld.len() < crate::convert::MAX_JSON_LD_BLOCKS
                    && el.attr("type").is_some_and(crate::convert::is_json_ld_type) =>
            {
                self.ld_text = Some(String::new());
            }
            Event::End(el) if el.name() == "script" => {
                if let Some(text) = self.ld_text.take() {
                    self.json_ld.extend(crate::convert::json_ld_block(&text));
                }
            }
            _ => {}
        }
        match ev {
            Event::Text(t) if self.skip == 0 => self.collector.text(t.text(), true),
            Event::Text(_) => {}
            Event::Start(el) => {
                if self.skip > 0 || metadata_skips(el) {
                    self.skip += 1;
                    return;
                }
                let name = el.name();
                if matches!(name, "html" | "meta" | "link" | "time" | "a") {
                    self.collector.tag(&tag_source(el), name, false);
                } else {
                    self.collector.tag(name, name, false);
                }
            }
            Event::End(el) => {
                if self.skip > 0 {
                    self.skip -= 1;
                    return;
                }
                self.collector.tag(el.name(), el.name(), true);
            }
        }
    }
}

/// Metadata and Markdown of `html` for `focus`, or `None` on a markkit error.
/// Full focus renders the whole page.
pub(crate) fn render_markdown(
    mk: &markkit::Markkit,
    html: &str,
    base_url: &str,
    focus: ContentFocus,
) -> Option<RenderedPage> {
    let page = mk.parse_html_page(html, Some(base_url)).ok()?;
    let mut headings = HeadingCollector::default();
    let mut meta = MetaWalk::new(&mut headings);
    let mut w = walk(&page, &mut meta, focus != ContentFocus::Full);
    let json_ld = std::mem::take(&mut meta.json_ld);
    let mut metadata = meta.collector.finish(json_ld);
    metadata.headings = headings.headings;
    let (pick, method) = match focus {
        ContentFocus::Full => (Pick::Body(false), "full"),
        ContentFocus::Main => (main_content(&page, &w), "main"),
        ContentFocus::Readable | ContentFocus::Agent => {
            let agent = focus == ContentFocus::Agent;
            match readable(&mut w) {
                Some(key) => (
                    Pick::Node(key, true),
                    if agent { "agent_readable" } else { "readable" },
                ),
                None => (
                    main_content(&page, &w),
                    if agent {
                        "agent_main"
                    } else {
                        "readable_fallback_main"
                    },
                ),
            }
        }
    };
    let opts = RenderOptions::new().exclude_selectors(["script", "style"]);
    let (node, skip_boilerplate) = match pick {
        Pick::Node(key, skip) => (Some(key), skip),
        Pick::Body(skip) => (None, skip),
    };
    let md = if skip_boilerplate {
        let mut filter = |el: &ElementView<'_>| {
            if is_boilerplate(el) {
                Action::Skip
            } else {
                Action::Keep
            }
        };
        page.markdown(node, &opts, &mut filter)
    } else {
        page.markdown(node, &opts, &mut ())
    };
    Some(RenderedPage {
        metadata,
        markdown: md.ok()?,
        method,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render(html: &str, focus: ContentFocus) -> RenderedPage {
        let mut b = markkit::Markkit::builder().html_renderer(markkit::HtmlRenderer::Auto);
        b.exclude_selectors = vec!["script".into(), "style".into()];
        render_markdown(&b.build(), html, "https://example.com/a/", focus).expect("renders")
    }

    fn article_page() -> String {
        let words = "word ".repeat(80);
        format!(
            r#"<html lang="en"><head><title>T &amp; U</title>
            <meta name="description" content="Desc">
            <link rel="canonical" href="https://example.com/c"></head><body>
            <nav><a href="/home">Home</a></nav>
            <article><h1>Head</h1><p>{words}</p><aside>Side note</aside>
            <p><a href="/more">More</a></p></article>
            <script>var x = "<p>not text</p>";</script>
            <footer>Footer text</footer></body></html>"#
        )
    }

    #[test]
    fn agent_picks_article_and_drops_boilerplate_inside() {
        let page = render(&article_page(), ContentFocus::Agent);
        assert_eq!(page.method, "agent_readable");
        assert!(page.markdown.contains("# Head"), "{}", page.markdown);
        assert!(page.markdown.contains("](https://example.com/more)"));
        for gone in ["Home", "Side note", "Footer text", "not text"] {
            assert!(!page.markdown.contains(gone), "{gone}: {}", page.markdown);
        }
    }

    #[test]
    fn full_keeps_boilerplate() {
        let page = render(&article_page(), ContentFocus::Full);
        assert_eq!(page.method, "full");
        assert!(page.markdown.contains("Home") && page.markdown.contains("Footer text"));
        assert!(!page.markdown.contains("not text"));
    }

    #[test]
    fn json_ld_from_events() {
        let html = r#"<html><head><title>T</title>
<script type="application/ld+json">{"@type":"Article","headline":"H &amp; I"}</script>
<script type=" Application/LD+JSON "><!-- [1, 2] --></script>
<script type="application/ld+json">not json</script>
<script type="text/javascript">{"@type":"Nope"}</script>
<!-- <script type="application/ld+json">{"@type":"Commented"}</script> -->
<template><script type="application/ld+json">{"@type":"Template"}</script></template>
</head><body><p>Body text here.</p></body></html>"#;
        let meta = render(html, ContentFocus::Full).metadata;
        assert_eq!(
            meta.json_ld,
            vec![
                serde_json::json!({"@type":"Article","headline":"H &amp; I"}),
                serde_json::json!([1, 2]),
            ]
        );
    }

    #[test]
    fn metadata_from_events() {
        let meta = render(&article_page(), ContentFocus::Agent).metadata;
        assert_eq!(meta.title.as_deref(), Some("T & U"));
        assert_eq!(meta.description.as_deref(), Some("Desc"));
        assert_eq!(meta.language.as_deref(), Some("en"));
        assert_eq!(meta.canonical_url.as_deref(), Some("https://example.com/c"));
        assert_eq!(meta.headings, vec!["# Head"]);
        let hrefs: Vec<_> = meta.links.iter().map(|l| l.href.as_str()).collect();
        assert_eq!(hrefs, vec!["/home", "/more"]);
    }

    #[test]
    fn script_and_template_links_are_not_links() {
        let html = r#"<body><template><a href="/t">t</a></template>
            <script>document.write('<a href="/s">s</a>')</script><a href="/x">x</a></body>"#;
        let meta = render(html, ContentFocus::Full).metadata;
        let hrefs: Vec<_> = meta.links.iter().map(|l| l.href.as_str()).collect();
        assert_eq!(hrefs, vec!["/x"]);
    }

    #[test]
    fn thin_page_falls_back_to_main() {
        let html = "<body><nav>Menu</nav><main><p>Short text here.</p></main></body>";
        let page = render(html, ContentFocus::Agent);
        assert_eq!(page.method, "agent_main");
        assert!(page.markdown.contains("Short text here."));
        assert!(!page.markdown.contains("Menu"));
    }

    #[test]
    fn no_main_strips_boilerplate_from_body() {
        let html = "<body><header>Top</header><div><p>Body text only.</p></div>\
                    <div role=\"contentinfo\">Legal</div></body>";
        let page = render(html, ContentFocus::Main);
        assert_eq!(page.method, "main");
        assert!(page.markdown.contains("Body text only."));
        assert!(!page.markdown.contains("Top") && !page.markdown.contains("Legal"));
    }

    #[test]
    fn hostile_input_stays_bounded() {
        // Deep nesting and unclosed tags parse under markkit's limits.
        let html = format!("{}<p>end", "<div class=content>".repeat(5000));
        let page = render(&html, ContentFocus::Agent);
        assert!(page.markdown.len() < 10_000);
    }
}
