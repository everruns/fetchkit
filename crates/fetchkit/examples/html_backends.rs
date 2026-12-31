//! Experiment: compare HTML backends on the pinned WCXB pages, quality and speed.
//!
//! Run `python3 scripts/bench/wcxb.py prepare`, then
//! `cargo run --release -p fetchkit --example html_backends`, then
//! `python3 scripts/bench/html_backends.py` to score every backend.
//!
//! Backends (each one runs all four focus modes):
//! - `current`: fetchkit's pipeline as shipped (tokenizer pass + string scanners).
//! - `c_html5ever`: option C, stage 1. html5ever parses the page and serializes the tree;
//!   fetchkit's focus and Markdown rules then run on that well-formed HTML. Fixes
//!   structure-level cases (implied end tags, misnesting, foreign content) without
//!   rewriting any heuristic. A tree-native port pays at least the same parse cost.
//! - `d_markkit_render`: option D, half way. fetchkit picks the content (focus modes),
//!   markkit renders the Markdown (`HtmlProcessor::new` with a markkit converter).
//! - `d_markkit_render_noexcl`: the same with markkit's default nav/header/footer
//!   excludes cleared, since the focus mode already chose the content.
//! - `d_markkit`: option D, full. markkit does both: `main_content(true)` for
//!   main/readable/agent, `main_content(false)` for full. No fetchkit heuristics.
//!
//! Timing is in-process, one thread, median of `--rounds` passes over all pages, so
//! it isolates conversion from networking. `parse_only` is html5ever parsing alone,
//! the floor for any tree-based backend.

use bytes::Bytes;
use fetchkit::{
    ContentFocus, ContentOutputFormat, ContentProcessor, ContentProcessorInput, HtmlProcessor,
    HtmlToMarkdownConverter,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Instant;
use url::Url;

const MODES: [(&str, ContentFocus); 4] = [
    ("full", ContentFocus::Full),
    ("main", ContentFocus::Main),
    ("readable", ContentFocus::Readable),
    ("agent", ContentFocus::Agent),
];
const BACKENDS: [&str; 5] = [
    "current",
    "c_html5ever",
    "d_markkit_render",
    "d_markkit_render_noexcl",
    "d_markkit",
];

/// markkit renders what fetchkit's focus mode picked. `keep_excludes: false` clears
/// markkit's default nav/header/footer excludes: the focus mode already chose.
struct MarkkitConverter {
    keep_excludes: bool,
}

impl HtmlToMarkdownConverter for MarkkitConverter {
    fn convert(&self, html: &str, base_url: &Url) -> String {
        let mut builder = markkit::Markkit::builder().base_url(base_url.as_str());
        if !self.keep_excludes {
            builder.exclude_selectors = vec!["script".into(), "style".into()];
        }
        builder.build().extract_html_sync(html).unwrap_or_default()
    }
}

struct Backends {
    current: HtmlProcessor,
    markkit_render: HtmlProcessor,
    markkit_render_noexcl: HtmlProcessor,
}

/// Parse with scripting disabled: fetchkit runs no JavaScript, so `<noscript>` content is
/// what the reader sees (Discourse serves whole threads there). html5ever's default
/// (scripting on) makes it raw text, and the serializer then escapes it.
fn parse(html: &str) -> scraper::Html {
    use html5ever::tendril::TendrilSink;
    let opts = html5ever::ParseOpts {
        tree_builder: html5ever::tree_builder::TreeBuilderOpts {
            scripting_enabled: false,
            ..Default::default()
        },
        ..Default::default()
    };
    html5ever::driver::parse_document(
        scraper::HtmlTreeSink::new(scraper::Html::new_document()),
        opts,
    )
    .one(html)
}

fn html5ever_roundtrip(html: &str) -> String {
    parse(html).html()
}

async fn run(
    backends: &Backends,
    backend: &str,
    focus: ContentFocus,
    url: &Url,
    body: &Bytes,
) -> String {
    let input = |body: Bytes| ContentProcessorInput {
        url: url.clone(),
        content_type: Some("text/html".into()),
        body,
        text: None,
        output_format: ContentOutputFormat::Markdown,
        content_focus: focus,
        selection: Default::default(),
    };
    match backend {
        "current" => backends.current.process(input(body.clone())).await,
        "c_html5ever" => {
            let html = fetchkit::charset::decode(body, Some("text/html"));
            let html = html5ever_roundtrip(&html);
            backends.current.process(input(Bytes::from(html))).await
        }
        "d_markkit_render" => backends.markkit_render.process(input(body.clone())).await,
        "d_markkit_render_noexcl" => {
            backends
                .markkit_render_noexcl
                .process(input(body.clone()))
                .await
        }
        "d_markkit" => {
            let html = fetchkit::charset::decode(body, Some("text/html"));
            let markdown = markkit::Markkit::builder()
                .base_url(url.as_str())
                .main_content(focus != ContentFocus::Full)
                .build()
                .extract_html_sync(&html)
                .unwrap_or_default();
            return markdown;
        }
        _ => unreachable!(),
    }
    .ok()
    .and_then(|r| r.content)
    .unwrap_or_default()
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    let arg = |name: &str, default: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1).cloned())
            .unwrap_or_else(|| default.to_string())
    };
    let corpus = PathBuf::from(arg(
        "--corpus",
        concat!(env!("CARGO_MANIFEST_DIR"), "/../../target/bench/wcxb"),
    ));
    let out = PathBuf::from(arg("--out", &corpus.join("backends").to_string_lossy()));
    let rounds: usize = arg("--rounds", "5").parse().expect("--rounds");
    // `--only d_markkit --label d_markkit_patched` reruns one backend under another name,
    // e.g. after `[patch.crates-io]` points markkit at a local checkout.
    let only = arg("--only", "");
    let label = arg("--label", "");

    let manifest: Value =
        serde_json::from_slice(&std::fs::read(corpus.join("manifest.json")).expect("manifest"))
            .unwrap();
    let mut pages = Vec::new();
    for page in manifest["pages"].as_array().unwrap() {
        let id = page["id"].as_str().unwrap().to_string();
        assert!(id.bytes().all(|b| b.is_ascii_digit()), "invalid page id");
        let html = std::fs::read(corpus.join(format!("html/{id}.html"))).unwrap();
        let url: Url = format!("https://example.test/{id}.html").parse().unwrap();
        pages.push((id, url, Bytes::from(html)));
    }
    let bytes: usize = pages.iter().map(|p| p.2.len()).sum();

    let backends = Backends {
        current: HtmlProcessor::default(),
        markkit_render: HtmlProcessor::new(Box::new(MarkkitConverter {
            keep_excludes: true,
        })),
        markkit_render_noexcl: HtmlProcessor::new(Box::new(MarkkitConverter {
            keep_excludes: false,
        })),
    };

    let mut timing: BTreeMap<String, Value> = std::fs::read(out.join("timing.json"))
        .ok()
        .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
        .and_then(|v| serde_json::from_value(v["backends"].clone()).ok())
        .filter(|_| !only.is_empty())
        .unwrap_or_default();
    for backend in BACKENDS
        .into_iter()
        .filter(|b| only.is_empty() || *b == only)
    {
        let name = if label.is_empty() {
            backend.to_string()
        } else {
            label.clone()
        };
        let mut modes = serde_json::Map::new();
        for (mode, focus) in MODES {
            let dir = out.join(&name).join(mode);
            std::fs::create_dir_all(&dir).unwrap();
            for (id, url, body) in &pages {
                let md = run(&backends, backend, focus, url, body).await;
                std::fs::write(dir.join(format!("{id}.md")), md).unwrap();
            }
            let mut passes = Vec::new();
            for _ in 0..rounds {
                let started = Instant::now();
                for (_, url, body) in &pages {
                    std::hint::black_box(run(&backends, backend, focus, url, body).await);
                }
                passes.push(started.elapsed().as_secs_f64() * 1000.0 / pages.len() as f64);
            }
            passes.sort_by(f64::total_cmp);
            modes.insert(mode.into(), json!(round2(passes[passes.len() / 2])));
            eprintln!("{name} {mode}: {:.2} ms/page", passes[passes.len() / 2]);
        }
        timing.insert(name, json!({ "ms_per_page": modes }));
    }

    let mut passes = Vec::new();
    for _ in 0..rounds {
        let started = Instant::now();
        for (_, _, body) in &pages {
            let html = fetchkit::charset::decode(body, Some("text/html"));
            std::hint::black_box(parse(&html));
        }
        passes.push(started.elapsed().as_secs_f64() * 1000.0 / pages.len() as f64);
    }
    passes.sort_by(f64::total_cmp);
    timing.insert(
        "parse_only".into(),
        json!({ "ms_per_page": round2(passes[passes.len() / 2]) }),
    );

    let report = json!({
        "pages": pages.len(),
        "mean_page_kb": round2(bytes as f64 / pages.len() as f64 / 1024.0),
        "rounds": rounds,
        "backends": timing,
    });
    std::fs::write(
        out.join("timing.json"),
        serde_json::to_vec_pretty(&report).unwrap(),
    )
    .unwrap();
    println!("{}", serde_json::to_string_pretty(&report).unwrap());
}

fn round2(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}
