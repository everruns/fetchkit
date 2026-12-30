//! `fetchkit crawl`: whole-site crawl to stdout or to a directory of Markdown files.
//!
//! DECISIONS:
//! - `--out DIR` writes one Markdown file (with frontmatter) per page under
//!   `DIR/<host>/<path>.md` and appends each page to the journal `DIR/.fetchkit-crawl.jsonl`.
//!   `--resume` reads the journal back, so an interrupted crawl continues where it stopped.
//! - File names come from untrusted URLs: every path segment is reduced to
//!   `[A-Za-z0-9._-]`, `.`/`..` and empty segments are dropped, segments and depth are
//!   capped, and a query string becomes a hash suffix. Nothing can escape `DIR`.
//! - Without `--out`, pages stream to stdout (Markdown documents, or JSON lines with `-o json`).

use crate::{fail, format_md_with_frontmatter, writeln_out, CliHost, Exit, OutputFormat};
use fetchkit::site_crawl::{ResumedPage, SiteCrawlRequest, SitePage};
use fetchkit::Tool;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use url::Url;

/// Journal file name inside `--out`.
pub const JOURNAL: &str = ".fetchkit-crawl.jsonl";
const MAX_SEGMENT: usize = 80;
const MAX_SEGMENTS: usize = 16;

#[derive(Serialize, Deserialize)]
struct JournalEntry {
    #[serde(flatten)]
    page: ResumedPage,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    status: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

/// Run a crawl. `out` is the output directory, if any.
pub(crate) async fn run_crawl(
    host: &dyn CliHost,
    tool: Tool,
    mut request: SiteCrawlRequest,
    output: OutputFormat,
    out: Option<String>,
    resume: bool,
) -> Result<(), Exit> {
    let out = out.map(|dir| dir.trim_end_matches('/').to_string());
    let mut used_files = HashSet::new();
    if let Some(dir) = &out {
        let journal = format!("{dir}/{JOURNAL}");
        match host.read_file(&journal) {
            Ok(text) if !resume && !text.trim().is_empty() => {
                return Err(fail(
                    host,
                    format!("{dir} already holds a crawl; pass --resume or choose a new --out"),
                ));
            }
            Ok(text) => {
                for line in text.lines().filter(|l| !l.trim().is_empty()) {
                    // A torn last line (crash mid-write) is skipped and refetched.
                    if let Ok(entry) = serde_json::from_str::<JournalEntry>(line) {
                        if let Some(file) = &entry.file {
                            used_files.insert(file.clone());
                        }
                        request.resume.push(entry.page);
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(fail(host, format!("cannot read {journal}: {e}"))),
        }
    } else if resume {
        return Err(fail(host, "--resume needs --out"));
    }

    let mut stdout_error = None;
    let summary = tool
        .crawl_site(request, |page: SitePage| match &out {
            Some(dir) => save_page(host, dir, &page, &mut used_files),
            None => {
                let text = match output {
                    OutputFormat::Md => match &page.response {
                        Ok(response) => format_md_with_frontmatter(response),
                        Err(error) => format!(
                            "---\nurl: {}\nerror: {}\n---\n",
                            crate::yaml_quote(&page.url),
                            crate::yaml_quote(error)
                        ),
                    },
                    OutputFormat::Json => json_line(&page),
                };
                writeln_out(host, &text).map_err(|Exit(code)| {
                    stdout_error = Some(code);
                    "stdout closed".to_string()
                })
            }
        })
        .await;
    if let Some(code) = stdout_error {
        return Err(Exit(code));
    }
    let summary = summary.map_err(|e| fail(host, e))?;
    for warning in &summary.warnings {
        host.write_stderr(&format!("warning: {warning}\n"));
    }
    let mut line = format!(
        "crawled {} pages ({} errors, {} skipped",
        summary.pages, summary.errors, summary.skipped
    );
    if summary.resumed > 0 {
        line.push_str(&format!(", {} from earlier runs", summary.resumed));
    }
    line.push(')');
    if summary.truncated {
        line.push_str("; stopped at --limit with URLs left");
    }
    if let Some(dir) = &out {
        line.push_str(&format!(" into {dir}"));
    }
    host.write_stderr(&format!("{line}\n"));
    Ok(())
}

fn json_line(page: &SitePage) -> String {
    let value = match &page.response {
        Ok(response) => serde_json::json!({ "depth": page.depth, "response": response }),
        Err(error) => serde_json::json!({ "url": page.url, "depth": page.depth, "error": error }),
    };
    value.to_string()
}

fn save_page(
    host: &dyn CliHost,
    dir: &str,
    page: &SitePage,
    used_files: &mut HashSet<String>,
) -> Result<(), String> {
    let mut entry = JournalEntry {
        page: page.resumed(),
        status: None,
        file: None,
        error: None,
    };
    match &page.response {
        Ok(response) => {
            entry.status = Some(response.status_code);
            if let Ok(url) = Url::parse(&page.url) {
                let mut file = file_for(&url);
                if !used_files.insert(file.clone()) {
                    file = format!(
                        "{}-{:08x}.md",
                        file.trim_end_matches(".md"),
                        fnv(page.url.as_bytes())
                    );
                    used_files.insert(file.clone());
                }
                host.write_file(
                    &format!("{dir}/{file}"),
                    format_md_with_frontmatter(response).as_bytes(),
                )
                .map_err(|e| format!("cannot write {dir}/{file}: {e}"))?;
                entry.file = Some(file);
            }
        }
        Err(error) => entry.error = Some(error.clone()),
    }
    let line = serde_json::to_string(&entry).map_err(|e| e.to_string())? + "\n";
    host.append_file(&format!("{dir}/{JOURNAL}"), &line)
        .map_err(|e| format!("cannot write {dir}/{JOURNAL}: {e}"))
}

/// Relative file for a page: `<host>[_port]/<segments>.md`, `index.md` for a directory.
pub fn file_for(url: &Url) -> String {
    let mut host = clean(url.host_str().unwrap_or("site"));
    if let Some(port) = url.port() {
        host.push_str(&format!("_{port}"));
    }
    let mut parts = vec![host];
    let segments: Vec<String> = url
        .path_segments()
        .into_iter()
        .flatten()
        .map(clean)
        .filter(|s| !s.is_empty() && s != "." && s != "..")
        .take(MAX_SEGMENTS)
        .collect();
    let directory = url.path().ends_with('/') || segments.is_empty();
    parts.extend(segments);
    let mut file = parts.join("/");
    if directory {
        file.push_str("/index");
    } else {
        for ext in [".html", ".htm", ".md", ".php", ".aspx"] {
            if file.to_ascii_lowercase().ends_with(ext) && file.len() > ext.len() {
                file.truncate(file.len() - ext.len());
                break;
            }
        }
    }
    if let Some(query) = url.query() {
        file.push_str(&format!("-{:08x}", fnv(query.as_bytes())));
    }
    file + ".md"
}

fn clean(segment: &str) -> String {
    let decoded = percent_decode(segment);
    let mut out: String = decoded
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .take(MAX_SEGMENT)
        .collect();
    // No hidden files, and nothing that is all dots.
    while out.starts_with('.') {
        out.remove(0);
    }
    out
}

fn percent_decode(segment: &str) -> String {
    let bytes = segment.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(b) = u8::from_str_radix(&segment[i + 1..i + 3], 16) {
                out.push(b);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn fnv(bytes: &[u8]) -> u32 {
    bytes.iter().fold(0x811c_9dc5u32, |hash, b| {
        (hash ^ u32::from(*b)).wrapping_mul(0x0100_0193)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(url: &str) -> String {
        file_for(&Url::parse(url).unwrap())
    }

    #[test]
    fn files_mirror_paths() {
        assert_eq!(
            file("https://docs.example.com/"),
            "docs.example.com/index.md"
        );
        assert_eq!(
            file("https://example.com/guide/intro"),
            "example.com/guide/intro.md"
        );
        assert_eq!(
            file("https://example.com/guide/"),
            "example.com/guide/index.md"
        );
        assert_eq!(file("https://example.com/a.html"), "example.com/a.md");
        assert_eq!(file("http://localhost:8080/x"), "localhost_8080/x.md");
        assert_ne!(
            file("https://example.com/s?q=1"),
            file("https://example.com/s?q=2")
        );
    }

    #[test]
    fn hostile_urls_stay_inside_the_directory() {
        for url in [
            "https://example.com/%2e%2e/%2e%2e/etc/passwd",
            "https://example.com/..%2f..%2fetc/passwd",
            "https://example.com/a/%2F%2Froot",
            "https://example.com/.ssh/authorized_keys",
            "https://example.com/C:%5Cwindows",
            "https://example.com/%00nul",
        ] {
            let f = file(url);
            assert!(f.starts_with("example.com/"), "{url} -> {f}");
            for part in f.split('/') {
                assert!(!part.is_empty() && !part.starts_with('.'), "{url} -> {f}");
                assert!(
                    part.chars()
                        .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c)),
                    "{url} -> {f}"
                );
            }
        }
        let deep = format!("https://example.com/{}", "a/".repeat(500));
        assert!(file(&deep).split('/').count() <= MAX_SEGMENTS + 2);
        let long = format!("https://example.com/{}", "x".repeat(5000));
        assert!(file(&long).len() < 200);
    }
}
