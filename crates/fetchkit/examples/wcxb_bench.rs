//! Offline quality + throughput benchmark on pinned WCXB pages.
//!
//! Run `python3 scripts/bench/wcxb.py prepare` first, then
//! `cargo run --release -p fetchkit --example wcxb_bench`, then
//! `python3 scripts/bench/wcxb.py score` (gates quality against scripts/bench/baseline.json).
//!
//! Decisions:
//! - Pages are served from memory by a minimal HTTP/1.1 origin on 127.0.0.1, and fetched
//!   through `Tool` exactly as an agent would (charset sniffing, processors, agent probes,
//!   edge trimming), so the score reflects the real pipeline. No internet access.
//! - Throughput is measured twice: in-process HTML conversion (`HtmlProcessor`, one
//!   thread), and end-to-end `Tool::execute` over loopback at fixed concurrency, which is
//!   the shape of firecrawl-blood's saved-pages benchmark. Machine dependent: reported,
//!   never gated.

use bytes::Bytes;
use fetchkit::{
    ContentFocus, ContentOutputFormat, ContentProcessor, ContentProcessorInput, FetchRequest,
    HtmlProcessor, Tool,
};
use futures::StreamExt;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const MODES: [&str; 4] = ["full", "main", "readable", "agent"];

#[tokio::main]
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
    let rounds: usize = arg("--rounds", "3").parse().expect("--rounds");
    let concurrency: usize = arg("--concurrency", "16").parse().expect("--concurrency");

    let manifest: Value = serde_json::from_slice(
        &std::fs::read(corpus.join("manifest.json"))
            .expect("manifest.json missing: run scripts/bench/wcxb.py prepare"),
    )
    .unwrap();
    let mut pages: HashMap<String, Bytes> = HashMap::new();
    let mut ids = Vec::new();
    for page in manifest["pages"].as_array().unwrap() {
        let id = page["id"].as_str().unwrap().to_string();
        assert!(id.bytes().all(|b| b.is_ascii_digit()), "invalid page id");
        let html = std::fs::read(corpus.join(format!("html/{id}.html"))).unwrap();
        pages.insert(id.clone(), Bytes::from(html));
        ids.push(id);
    }
    let bytes: usize = pages.values().map(Bytes::len).sum();
    let base = serve(Arc::new(pages.clone())).await;
    let tool = Tool::builder().block_private_ips(false).build();

    // Quality: every page in every focus mode.
    let out = corpus.join("out");
    let mut failures = 0;
    for mode in MODES {
        std::fs::create_dir_all(out.join(mode)).unwrap();
        let results: Vec<(String, Option<String>)> = futures::stream::iter(ids.iter().cloned())
            .map(|id| {
                let tool = tool.clone();
                let url = format!("{base}/{id}.html");
                async move {
                    let request = FetchRequest::new(url).as_markdown().content_focus(mode);
                    (id, tool.execute(request).await.ok().and_then(|r| r.content))
                }
            })
            .buffer_unordered(8)
            .collect()
            .await;
        for (id, content) in results {
            failures += usize::from(content.is_none());
            std::fs::write(
                out.join(format!("{mode}/{id}.md")),
                content.unwrap_or_default(),
            )
            .unwrap();
        }
    }

    // Throughput 1: in-process conversion, default focus, one thread.
    let processor = HtmlProcessor::default();
    let started = Instant::now();
    for _ in 0..rounds {
        for id in &ids {
            let input = ContentProcessorInput {
                url: format!("{base}/{id}.html").parse().unwrap(),
                content_type: Some("text/html".into()),
                body: pages[id].clone(),
                text: None,
                output_format: ContentOutputFormat::Markdown,
                content_focus: ContentFocus::Full,
                selection: Default::default(),
            };
            processor.process(input).await.unwrap();
        }
    }
    let convert_secs = started.elapsed().as_secs_f64();
    let converted = (rounds * ids.len()) as f64;

    // Throughput 2: end-to-end Tool::execute over loopback (warm-up round first).
    let mut rates = Vec::new();
    for round in 0..=rounds {
        let started = Instant::now();
        let ok: usize = futures::stream::iter(ids.iter().cloned())
            .map(|id| {
                let tool = tool.clone();
                let url = format!("{base}/{id}.html");
                async move {
                    usize::from(
                        tool.execute(FetchRequest::new(url).as_markdown())
                            .await
                            .is_ok(),
                    )
                }
            })
            .buffer_unordered(concurrency)
            .collect::<Vec<_>>()
            .await
            .into_iter()
            .sum();
        assert_eq!(ok, ids.len(), "end-to-end fetch failed");
        if round > 0 {
            rates.push(ids.len() as f64 / started.elapsed().as_secs_f64());
        }
    }
    rates.sort_by(f64::total_cmp);

    let timing = json!({
        "pages": ids.len(),
        "failed_fetches": failures,
        "throughput": {
            "convert_ms_per_page": round2(convert_secs * 1000.0 / converted),
            "convert_mb_per_s": round2(bytes as f64 * rounds as f64 / 1e6 / convert_secs),
            "e2e_pages_per_s": round2(rates[rates.len() / 2]),
            "e2e_concurrency": concurrency,
            "cpus": std::thread::available_parallelism().map_or(0, |n| n.get()),
        },
    });
    std::fs::write(
        out.join("timing.json"),
        serde_json::to_vec_pretty(&timing).unwrap(),
    )
    .unwrap();
    println!("{}", serde_json::to_string_pretty(&timing).unwrap());
}

fn round2(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

/// Minimal loopback origin: `GET /<id>.html` from memory, 404 for anything else.
async fn serve(pages: Arc<HashMap<String, Bytes>>) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let pages = pages.clone();
            tokio::spawn(async move {
                let mut head = Vec::new();
                let mut buf = [0u8; 4096];
                while !head.windows(4).any(|w| w == b"\r\n\r\n") && head.len() < 64 * 1024 {
                    match socket.read(&mut buf).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => head.extend_from_slice(&buf[..n]),
                    }
                }
                let line = String::from_utf8_lossy(&head);
                let mut parts = line.split_whitespace();
                let method = parts.next().unwrap_or_default().to_string();
                let path = parts.next().unwrap_or_default();
                let body = path
                    .strip_prefix('/')
                    .and_then(|p| p.strip_suffix(".html"))
                    .and_then(|id| pages.get(id));
                let (status, body) = match body {
                    Some(body) => ("200 OK", body.clone()),
                    None => ("404 Not Found", Bytes::from_static(b"not found")),
                };
                let header = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: text/html\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                let _ = socket.write_all(header.as_bytes()).await;
                if method != "HEAD" {
                    let _ = socket.write_all(&body).await;
                }
                let _ = socket.shutdown().await;
            });
        }
    });
    base
}
