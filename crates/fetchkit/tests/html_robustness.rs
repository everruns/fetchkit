//! HTML robustness: metamorphic and differential property tests for the converters.
//!
//! Every generated page carries unique `wNNN` words as its visible text. Properties:
//! - Noise browsers never render (scripts with `<` and `</p>` in strings, styles, every
//!   comment form, doctypes, processing instructions, noscript, hostile attribute values,
//!   `<br/>`) changes no visible word in any entry point (metamorphic).
//! - The visible words and their order match html5ever, the browser-grade parser
//!   (differential). This is the check that would have caught `i<st.length` in a script
//!   blanking whole pages, and `x-show="n > 0"` leaking attribute text.
//! - No noise text (`NOISE`) ever reaches output.

use fetchkit::{
    extract_headings, extract_metadata, html_to_markdown, html_to_text, strip_boilerplate,
};
use proptest::prelude::*;
use scraper::{Html, Node};

/// Unique visible words, in output order.
fn words(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let boundary = i == 0 || !b[i - 1].is_ascii_alphanumeric();
        if boundary && b[i] == b'w' && b.get(i + 1).is_some_and(u8::is_ascii_digit) {
            let end = b[i + 1..]
                .iter()
                .position(|c| !c.is_ascii_digit())
                .map_or(b.len(), |p| i + 1 + p);
            if b.get(end).is_none_or(|c| !c.is_ascii_alphanumeric()) {
                out.push(s[i..end].to_string());
            }
            i = end;
        } else {
            i += 1;
        }
    }
    out
}

/// Visible body text words according to html5ever.
fn reference_words(html: &str) -> Vec<String> {
    const HIDDEN: [&str; 7] = [
        "script", "style", "noscript", "template", "head", "title", "textarea",
    ];
    let doc = Html::parse_document(html);
    let mut text = String::new();
    for node in doc.tree.root().descendants() {
        if let Node::Text(t) = node.value() {
            let hidden = node.ancestors().any(|a| {
                a.value()
                    .as_element()
                    .is_some_and(|e| HIDDEN.contains(&e.name()))
            });
            if !hidden {
                text.push(' ');
                text.push_str(t);
            }
        }
    }
    words(&text)
}

/// Strings that break naive scanners. `Q` is replaced by the surrounding quote char's
/// opposite so the value stays inside its quotes, as on real pages.
const HOSTILE: [&str; 10] = [
    "a>b",
    "</p><p>NOISE",
    "if(a<b&&c>d)NOISE()",
    "<script>NOISE</script>",
    "n > 0",
    "-->NOISE",
    "Q>NOISE",
    "<!--",
    "x=>x<y",
    "",
];

const SCRIPT_BODIES: [&str; 8] = [
    "for(var i=0;i<st.length;i++){NOISE()}",
    "document.write('<p>NOISE</p>')",
    "var s=\"</scr\"+\"ipt><p>NOISE</p>\"",
    "if(a<b){x='</div>'}NOISE",
    "<!-- NOISE",
    "a</scriptx>NOISE",
    "/*<![CDATA[*/NOISE/*]]>*/",
    "x = y <b> NOISE",
];

#[derive(Debug, Clone)]
enum Noise {
    Script(usize, bool),
    Style,
    Comment(usize),
    Doctype,
    Pi,
    NoScript,
    Template,
    Img(usize, bool),
    Br,
    Input(usize),
}

impl Noise {
    fn render(&self) -> String {
        let hostile = |i: usize, dq: bool| {
            let q = if dq { '\'' } else { '"' };
            HOSTILE[i % HOSTILE.len()].replace('Q', &q.to_string())
        };
        match self {
            Noise::Script(i, upper) => {
                let tag = if *upper { "SCRIPT" } else { "script" };
                format!(
                    "<{tag} type=\"text/javascript\">{}</{tag} >",
                    SCRIPT_BODIES[i % SCRIPT_BODIES.len()]
                )
            }
            Noise::Style => "<style>a>b{content:'<p>NOISE</p>'} p<q{}</style>".into(),
            Noise::Comment(i) => [
                "<!-- a > <p>NOISE</p> -->",
                "<!-- NOISE --!>",
                "<!---->",
                "<!--[if lt IE 9]><p>NOISE</p><![endif]-->",
                "<!-- -- NOISE -- -->",
                "<!-->",
            ][i % 6]
                .into(),
            Noise::Doctype => "<!DOCTYPE html>".into(),
            Noise::Pi => "<?xml version=\"1.0\" encoding=\"utf-8\"?>".into(),
            Noise::NoScript => "<noscript><p>NOISE</p></noscript>".into(),
            Noise::Template => "<template><p>NOISE</p></template>".into(),
            Noise::Img(i, dq) => {
                let v = hostile(*i, *dq);
                if *dq {
                    format!("<img data-src=\"{v}\" src=\"/i.png\">")
                } else {
                    format!("<img data-src='{v}' src='/i.png'/>")
                }
            }
            Noise::Br => "<br/>".into(),
            Noise::Input(i) => format!("<input value=\"{}\">", hostile(*i, true)),
        }
    }
}

fn noise() -> impl Strategy<Value = Noise> {
    prop_oneof![
        (0..16usize, any::<bool>()).prop_map(|(i, u)| Noise::Script(i, u)),
        Just(Noise::Style),
        (0..6usize).prop_map(Noise::Comment),
        Just(Noise::Doctype),
        Just(Noise::Pi),
        Just(Noise::NoScript),
        Just(Noise::Template),
        (0..16usize, any::<bool>()).prop_map(|(i, d)| Noise::Img(i, d)),
        Just(Noise::Br),
        (0..16usize).prop_map(Noise::Input),
    ]
}

/// One block with visible words; `attr` is a hostile attribute value or none.
#[derive(Debug, Clone)]
struct Block {
    tag: &'static str,
    words: Vec<u16>,
    attr: Option<(usize, bool)>,
    link: bool,
    stray_lt: bool,
}

fn block() -> impl Strategy<Value = Block> {
    (
        prop::sample::select(vec!["p", "h2", "div", "blockquote", "li", "section"]),
        prop::collection::vec(0u16..1000, 1..5),
        prop::option::of((0..16usize, any::<bool>())),
        any::<bool>(),
        any::<bool>(),
    )
        .prop_map(|(tag, words, attr, link, stray_lt)| Block {
            tag,
            words,
            attr,
            link,
            stray_lt,
        })
}

/// Render blocks; `hostile` adds the attribute values, `noise` goes between blocks.
fn page(blocks: &[Block], noise: &[(usize, Noise)], hostile: bool) -> String {
    let mut body = String::new();
    for (n, b) in blocks.iter().enumerate() {
        for (_, item) in noise.iter().filter(|(at, _)| at % (blocks.len() + 1) == n) {
            body.push_str(&item.render());
        }
        let mut attrs = String::from(" class=\"c\"");
        if let (true, Some((i, dq))) = (hostile, b.attr) {
            let q = if dq { '\'' } else { '"' };
            let v = HOSTILE[i % HOSTILE.len()].replace('Q', &q.to_string());
            if dq {
                attrs.push_str(&format!(" data-x=\"{v}\" data-y=\"{v}\""));
            } else {
                attrs.push_str(&format!(" x-show='{v}'"));
            }
        }
        let mut text: Vec<String> = b.words.iter().map(|w| format!("w{w}")).collect();
        if b.stray_lt {
            // `<` not followed by a letter is text in HTML.
            text.insert(1, "&lt;3 a < 2 <= 5".into());
        }
        let mut inner = text.join(" ");
        if b.link {
            inner = format!("<a href=\"/l\"{attrs}>{inner}</a>");
        }
        let (open, close) = if b.tag == "li" {
            ("<ul><li", "</li></ul>")
        } else {
            ("", "")
        };
        if open.is_empty() {
            body.push_str(&format!("<{0}{attrs}>{inner}</{0}>", b.tag));
        } else {
            body.push_str(&format!("{open}{attrs}>{inner}{close}"));
        }
    }
    for (_, item) in noise
        .iter()
        .filter(|(at, _)| at % (blocks.len() + 1) == blocks.len())
    {
        body.push_str(&item.render());
    }
    format!("<html><head><title>w9999</title></head><body>{body}</body></html>")
}

/// The default Markdown renderer (markkit with `html-markkit`), as `HtmlProcessor` uses it.
#[cfg(feature = "html-markkit")]
fn markkit_markdown(html: &str) -> String {
    use fetchkit::HtmlToMarkdownConverter;
    fetchkit::MarkkitHtmlToMarkdownConverter::new()
        .convert(html, &"https://example.com/".parse().unwrap())
}

fn outputs(html: &str) -> Vec<(&'static str, String)> {
    vec![
        ("markdown", html_to_markdown(html)),
        ("text", html_to_text(html)),
        ("main", html_to_markdown(&strip_boilerplate(html))),
        #[cfg(feature = "html-markkit")]
        ("markkit", markkit_markdown(html)),
        #[cfg(feature = "html-markkit")]
        ("markkit_main", markkit_markdown(&strip_boilerplate(html))),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// Unrendered noise and hostile attribute values never change the visible words.
    #[test]
    fn noise_never_changes_visible_words(
        blocks in prop::collection::vec(block(), 1..8),
        noise in prop::collection::vec((0usize..16, noise()), 1..8),
    ) {
        let clean = page(&blocks, &[], false);
        let noisy = page(&blocks, &noise, true);
        for ((name, want), (_, got)) in outputs(&clean).into_iter().zip(outputs(&noisy)) {
            prop_assert_eq!(words(&got), words(&want), "{} of {}", name, noisy);
            prop_assert!(!got.contains("NOISE"), "{} leaked noise: {:?}\n{}", name, got, noisy);
        }
        let meta = extract_metadata(&noisy);
        prop_assert_eq!(meta.title.as_deref(), Some("w9999"));
        prop_assert_eq!(extract_headings(&noisy), extract_headings(&clean));
    }

    /// Visible words and their order match html5ever.
    #[test]
    fn visible_words_match_html5ever(
        blocks in prop::collection::vec(block(), 1..8),
        noise in prop::collection::vec((0usize..16, noise()), 0..8),
    ) {
        let html = page(&blocks, &noise, true);
        let want = reference_words(&html);
        prop_assert_eq!(words(&html_to_text(&html)), want.clone(), "text of {}", html);
        prop_assert_eq!(words(&html_to_markdown(&html)), want.clone(), "markdown of {}", html);
        #[cfg(feature = "html-markkit")]
        prop_assert_eq!(words(&markkit_markdown(&html)), want, "markkit of {}", html);
    }

    /// Arbitrary input never panics in any entry point, and output is deterministic.
    #[test]
    fn arbitrary_input_never_panics(s in "(\\PC|[<>/!\"'=-]){0,400}") {
        let first = outputs(&s);
        let _ = extract_metadata(&s);
        let _ = extract_headings(&s);
        let _ = fetchkit::extract_readable_content(&s);
        prop_assert_eq!(first, outputs(&s));
    }
}

/// Page shapes from real sites that broke, or could break, the scanners.
#[test]
fn framework_patterns_keep_content() {
    let cases = [
        // Mintlify / Next.js: minified JS with comparisons before the content.
        (
            r#"<script>self.__next_f.push([1,"a"]);for(var i=0;i<st.length;i++){}</script><main><h1>Intro</h1><p>Body text</p></main>"#,
            &["Intro", "Body text"][..],
        ),
        // Alpine.js / Vue directives with comparison operators.
        (
            r#"<div x-data="{open:false}" x-show="items.length > 0" :class="{a: n>1}"><p>Alpine body</p></div>"#,
            &["Alpine body"][..],
        ),
        // Inline handlers (markkit drops button labels as UI chrome).
        (
            r#"<a onclick="if(a>b){go()}">Click</a><p>After button</p>"#,
            &["Click", "After button"][..],
        ),
        // WordPress-era conditional comments and `--!>`.
        (
            "<!--[if lt IE 9]><script src=\"h.js\"></script><![endif]--><!-- x --!><p>WP body</p>",
            &["WP body"][..],
        ),
        // Math in text.
        (
            "<p>If x<3 and y < 5 then x<=y</p>",
            &["If x<3 and y < 5 then x<=y"][..],
        ),
        // XHTML void elements.
        ("<p>line one<br/>line two</p>", &["line one\nline two"][..]),
    ];
    for (html, wanted) in cases {
        for md in [
            html_to_markdown(html),
            #[cfg(feature = "html-markkit")]
            markkit_markdown(html),
        ] {
            // Markdown escapes and hard-break spellings differ between renderers.
            let plain = md
                .replace("\\<", "<")
                .replace("\\\n", "\n")
                .replace("  \n", "\n");
            for want in wanted {
                assert!(
                    plain.contains(want),
                    "{want:?} missing from {md:?} for {html}"
                );
            }
            assert!(!md.contains("x-show") && !md.contains("onclick"), "{md:?}");
        }
    }
}
