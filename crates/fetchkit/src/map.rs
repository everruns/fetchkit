//! Site maps: the URLs of a site, found without fetching its pages.
//!
//! DECISION: sources in order of authority: sitemaps (from robots.txt, else
//! `/sitemap.xml`, following sitemap indexes), `/llms.txt`, then the links of the start
//! page. URLs stay on the start URL's host (optionally its subdomains), robots.txt rules
//! apply unless ignored, and every request goes through the same URL/DNS policy as a
//! fetch. Bounded: [`MAX_SITEMAP_FILES`] sitemap files, [`MAX_SCANNED_URLS`] URLs read,
//! [`MAX_MAP_LIMIT`] returned. A sitemap on another host is read only over https.

use crate::client::FetchOptions;
use crate::error::FetchError;
use crate::fetchers::default::{
    build_headers, read_body_with_timeout, send_request_following_redirects, BODY_TIMEOUT,
};
use crate::fetchers::FetcherRegistry;
use crate::robots::{Robots, MAX_ROBOTS_BYTES};
use crate::types::FetchRequest;
use regex::Regex;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::{HashSet, VecDeque};
use std::time::Duration;
use url::Url;

/// Default and largest number of URLs a map returns.
pub const DEFAULT_MAP_LIMIT: usize = 100;
/// Largest `limit` accepted.
pub const MAX_MAP_LIMIT: usize = 5000;
/// Sitemap files read per map, indexes included.
pub const MAX_SITEMAP_FILES: usize = 20;
/// URLs read from all sources before filtering stops.
pub const MAX_SCANNED_URLS: usize = 50_000;
const MAX_SITEMAP_BYTES: usize = 10 * 1024 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// Whether sitemaps are used.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum SitemapMode {
    /// Sitemaps plus llms.txt and page links (default).
    #[default]
    Include,
    /// No sitemaps.
    Skip,
    /// Sitemaps only.
    Only,
}

/// What to map.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct MapRequest {
    /// Start URL; its host bounds the map.
    pub url: String,
    /// Most URLs returned (default 100, max 5000).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    /// Keep only URLs (or titles) containing this text, case-insensitively.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search: Option<String>,
    /// Regexes; when set, a URL's path must match one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub include_paths: Vec<String>,
    /// Regexes; a URL whose path matches one is left out.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude_paths: Vec<String>,
    /// Sitemap use.
    #[serde(default)]
    pub sitemap: SitemapMode,
    /// Also keep subdomains of the start host.
    #[serde(default)]
    pub include_subdomains: bool,
    /// Keep URLs robots.txt disallows.
    #[serde(default)]
    pub ignore_robots: bool,
}

impl MapRequest {
    /// Map `url` with defaults.
    pub fn new(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            ..Default::default()
        }
    }
}

/// One URL of a site.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MapLink {
    /// Absolute URL.
    pub url: String,
    /// Where it was found: `start`, `sitemap`, `llms-txt` or `page`.
    pub source: String,
    /// Link text or llms.txt title, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// `<lastmod>` from the sitemap, when given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_modified: Option<String>,
}

/// The URLs found for a site.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MapResult {
    /// Start URL after normalization.
    pub url: String,
    /// URLs, start URL first, then by source authority.
    pub links: Vec<MapLink>,
    /// More URLs matched than `limit` allowed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
    /// Sitemap files read.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sitemaps: Vec<String>,
    /// `Crawl-delay` from robots.txt, in seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crawl_delay: Option<f64>,
    /// What could not be read, and other notes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

impl MapResult {
    /// The map as a Markdown list.
    pub fn to_markdown(&self) -> String {
        let mut out = String::new();
        for link in &self.links {
            match &link.title {
                Some(title) => out.push_str(&format!(
                    "- [{}]({})\n",
                    title.replace(['[', ']'], ""),
                    link.url
                )),
                None => out.push_str(&format!("- {}\n", link.url)),
            }
        }
        if self.truncated {
            out.push_str("\n(more URLs matched than the limit)\n");
        }
        out
    }
}

/// Compiled filters of a request.
pub(crate) struct Scope {
    host: String,
    include_subdomains: bool,
    include: Vec<Regex>,
    exclude: Vec<Regex>,
    search: Option<String>,
    robots: Option<Robots>,
}

impl Scope {
    pub(crate) fn new(
        seed: &Url,
        include_subdomains: bool,
        include_paths: &[String],
        exclude_paths: &[String],
        search: Option<&str>,
    ) -> Result<Self, FetchError> {
        let compile = |patterns: &[String]| -> Result<Vec<Regex>, FetchError> {
            if patterns.len() > 32 {
                return Err(FetchError::FetcherError(
                    "at most 32 path patterns".to_string(),
                ));
            }
            patterns
                .iter()
                .map(|p| {
                    // THREAT[TM-DOS-012]: bounded regex size; the regex crate is linear-time.
                    regex::RegexBuilder::new(p)
                        .size_limit(1 << 20)
                        .build()
                        .map_err(|e| {
                            FetchError::FetcherError(format!("invalid path pattern `{p}`: {e}"))
                        })
                })
                .collect()
        };
        Ok(Self {
            host: host_of(seed).unwrap_or_default(),
            include_subdomains,
            include: compile(include_paths)?,
            exclude: compile(exclude_paths)?,
            search: search
                .map(|s| s.trim().to_lowercase())
                .filter(|s| !s.is_empty()),
            robots: None,
        })
    }

    pub(crate) fn set_robots(&mut self, robots: Option<Robots>) {
        self.robots = robots;
    }

    /// Whether `url` belongs to the map (search aside).
    pub(crate) fn accepts(&self, url: &Url) -> bool {
        if !matches!(url.scheme(), "http" | "https") || !url.username().is_empty() {
            return false;
        }
        let Some(host) = host_of(url) else {
            return false;
        };
        let same_site = host == self.host
            || (self.include_subdomains && host.ends_with(&format!(".{}", self.host)));
        if !same_site || !is_page_like(url) {
            return false;
        }
        let path = url.path();
        if !self.include.is_empty() && !self.include.iter().any(|r| r.is_match(path)) {
            return false;
        }
        if self.exclude.iter().any(|r| r.is_match(path)) {
            return false;
        }
        if let Some(robots) = &self.robots {
            let target = match url.query() {
                Some(q) => format!("{path}?{q}"),
                None => path.to_string(),
            };
            // Rules apply to the host they came from.
            if host == self.host && !robots.allows(&target) {
                return false;
            }
        }
        true
    }

    fn matches_search(&self, link: &MapLink) -> bool {
        self.search.as_ref().is_none_or(|needle| {
            link.url.to_lowercase().contains(needle)
                || link
                    .title
                    .as_ref()
                    .is_some_and(|t| t.to_lowercase().contains(needle))
        })
    }
}

pub(crate) fn host_of(url: &Url) -> Option<String> {
    url.host_str()
        .map(|h| h.trim_end_matches('.').to_ascii_lowercase())
}

/// Not an asset: pages, documents and feeds are kept, images, scripts and styles aren't.
pub(crate) fn is_page_like(url: &Url) -> bool {
    let path = url.path().to_ascii_lowercase();
    ![
        ".avif", ".css", ".gif", ".ico", ".jpeg", ".jpg", ".js", ".mjs", ".png", ".svg", ".webp",
        ".woff", ".woff2", ".ttf", ".mp4", ".mp3", ".webm", ".zip", ".gz", ".tar", ".dmg", ".exe",
    ]
    .iter()
    .any(|suffix| path.ends_with(suffix))
}

/// Key under which two spellings of one URL are the same: no fragment, no trailing slash.
pub fn url_key(url: &Url) -> String {
    let mut url = url.clone();
    url.set_fragment(None);
    let mut key = url.to_string();
    if url.path().len() > 1 && url.query().is_none() && key.ends_with('/') {
        key.pop();
    }
    key
}

/// Product token for robots.txt groups: `fetchkit`, or the first token of a custom User-Agent.
pub(crate) fn robots_product(options: &FetchOptions) -> String {
    options
        .user_agent
        .as_deref()
        .and_then(|ua| ua.split(['/', ' ']).find(|t| !t.is_empty()))
        .map(str::to_ascii_lowercase)
        .unwrap_or_else(|| "fetchkit".to_string())
}

/// GET `url` through fetchkit's policy and transport. `None` on any failure or non-2xx.
pub(crate) async fn get_text(
    url: &Url,
    accept: &str,
    options: &FetchOptions,
    max_bytes: usize,
) -> Option<(String, Url)> {
    let request = FetchRequest::new(url.as_str());
    let headers = build_headers(options, accept, &request);
    let (response, _) = send_request_following_redirects(
        url.clone(),
        reqwest::Method::GET,
        headers,
        options,
        REQUEST_TIMEOUT,
    )
    .await
    .ok()?;
    if !(200..300).contains(&response.status) {
        return None;
    }
    let final_url = response.url.clone();
    let content_type = response
        .headers
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case("content-type"))
        .map(|(_, v)| v.clone());
    let (body, _) = read_body_with_timeout(response, BODY_TIMEOUT, max_bytes)
        .await
        .ok()?;
    let body = gunzip_if_needed(&body, max_bytes)?;
    Some((
        crate::charset::decode(&body, content_type.as_deref()),
        final_url,
    ))
}

/// `.xml.gz` sitemaps are served as gzip files, not with `Content-Encoding`.
fn gunzip_if_needed(body: &[u8], max_bytes: usize) -> Option<Vec<u8>> {
    if !body.starts_with(&[0x1f, 0x8b]) {
        return Some(body.to_vec());
    }
    use std::io::Read;
    let mut out = Vec::new();
    // THREAT[TM-DOS-003]: decompressed size capped like any body.
    flate2::read::GzDecoder::new(body)
        .take(max_bytes as u64)
        .read_to_end(&mut out)
        .ok()?;
    Some(out)
}

/// Entries of a sitemap: page URLs with `<lastmod>`, and child sitemaps of an index.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Sitemap {
    pub(crate) pages: Vec<(String, Option<String>)>,
    pub(crate) children: Vec<String>,
}

/// Parse an XML sitemap, a sitemap index, or a plain-text list of URLs.
pub(crate) fn parse_sitemap(body: &str) -> Sitemap {
    let mut sitemap = Sitemap::default();
    let lower = body.to_ascii_lowercase();
    if !lower.contains("<loc") {
        for line in body.lines().map(str::trim) {
            if line.starts_with("http://") || line.starts_with("https://") {
                sitemap.pages.push((line.to_string(), None));
            }
            if sitemap.pages.len() >= MAX_SCANNED_URLS {
                break;
            }
        }
        return sitemap;
    }
    let is_index = lower.contains("<sitemapindex");
    let entry_tag = if is_index { "<sitemap" } else { "<url" };
    let mut from = 0;
    while let Some(start) = find_tag(&lower, entry_tag, from) {
        let end = lower[start..]
            .find(if is_index { "</sitemap" } else { "</url" })
            .map_or(lower.len(), |i| start + i);
        let entry = &body[start..end];
        let entry_lower = &lower[start..end];
        if let Some(loc) = element_text(entry, entry_lower, "loc") {
            if is_index {
                sitemap.children.push(loc);
            } else {
                sitemap
                    .pages
                    .push((loc, element_text(entry, entry_lower, "lastmod")));
            }
        }
        if sitemap.pages.len() + sitemap.children.len() >= MAX_SCANNED_URLS {
            break;
        }
        from = end.max(start + 1);
    }
    sitemap
}

/// `<tag` followed by `>` or whitespace (so `<url` doesn't match `<urlset`).
fn find_tag(lower: &str, tag: &str, from: usize) -> Option<usize> {
    let mut at = from;
    while let Some(i) = lower[at..].find(tag) {
        let pos = at + i;
        match lower.as_bytes().get(pos + tag.len()) {
            Some(b'>' | b' ' | b'\t' | b'\n' | b'\r' | b'/') => return Some(pos),
            _ => at = pos + tag.len(),
        }
    }
    None
}

fn element_text(entry: &str, entry_lower: &str, name: &str) -> Option<String> {
    let open = find_tag(entry_lower, &format!("<{name}"), 0)?;
    let content_start = open + entry_lower[open..].find('>')? + 1;
    let content_end = content_start + entry_lower[content_start..].find(&format!("</{name}"))?;
    let raw = entry[content_start..content_end].trim();
    let raw = raw
        .strip_prefix("<![CDATA[")
        .and_then(|r| r.strip_suffix("]]>"))
        .unwrap_or(raw);
    let text = crate::convert::decode_attribute_entities(raw.trim());
    (!text.is_empty()).then_some(text)
}

/// Markdown links `[title](url)` in an llms.txt.
pub(crate) fn llms_txt_links(body: &str) -> Vec<(String, String)> {
    let mut links = Vec::new();
    let mut rest = body;
    while let Some(open) = rest.find('[') {
        let after = &rest[open + 1..];
        let Some(close) = after.find("](") else {
            break;
        };
        let title = &after[..close];
        let target = &after[close + 2..];
        let Some(end) = target.find(')') else {
            break;
        };
        if !title.contains('\n') && title.len() <= 300 {
            links.push((title.trim().to_string(), target[..end].trim().to_string()));
        }
        rest = &target[end..];
        if links.len() >= MAX_SCANNED_URLS {
            break;
        }
    }
    links
}

/// Read robots.txt for the seed's origin.
pub(crate) async fn fetch_robots(seed: &Url, options: &FetchOptions) -> Option<Robots> {
    let robots_url = seed.join("/robots.txt").ok()?;
    let (body, _) = get_text(
        &robots_url,
        "text/plain, */*;q=0.5",
        options,
        MAX_ROBOTS_BYTES,
    )
    .await?;
    // An HTML "robots.txt" is a soft 404.
    if body.trim_start().starts_with('<') {
        return None;
    }
    Some(Robots::parse(&body, &robots_product(options)))
}

/// Collects links in source order, deduplicated and filtered.
struct Collector<'a> {
    scope: &'a Scope,
    limit: usize,
    seen: HashSet<String>,
    links: Vec<MapLink>,
    scanned: usize,
    truncated: bool,
}

impl Collector<'_> {
    /// Nothing more is needed: one URL past the limit was seen, or enough were read.
    fn full(&self) -> bool {
        self.truncated || self.scanned >= MAX_SCANNED_URLS
    }

    fn offer(
        &mut self,
        url: Url,
        source: &str,
        title: Option<String>,
        last_modified: Option<String>,
    ) {
        self.scanned += 1;
        if !self.scope.accepts(&url) || !self.seen.insert(url_key(&url)) {
            return;
        }
        let mut url = url;
        url.set_fragment(None);
        let link = MapLink {
            url: url.to_string(),
            source: source.to_string(),
            title: title.filter(|t| !t.trim().is_empty()),
            last_modified,
        };
        if !self.scope.matches_search(&link) {
            return;
        }
        if self.links.len() >= self.limit {
            self.truncated = true;
            return;
        }
        self.links.push(link);
    }
}

/// Map a site.
pub async fn map_with_options(
    request: MapRequest,
    options: FetchOptions,
) -> Result<MapResult, FetchError> {
    let mut fetch_request = FetchRequest::new(&request.url);
    fetch_request.normalize_url_for_fetch()?;
    let mut seed = Url::parse(&fetch_request.url).map_err(|_| FetchError::InvalidUrlScheme)?;
    crate::fetchers::validate_url_policy(&seed, &options)?;

    // The start page first: a site that moved (`www.` to the apex, http to https) is
    // mapped where it lives now.
    let registry = FetcherRegistry::for_options(&options);
    let mut page_request = FetchRequest::new(seed.as_str()).as_markdown();
    page_request.content_focus = Some("full".to_string());
    let start_page = registry.fetch(page_request, options.clone()).await;
    if let Ok(page) = &start_page {
        if let Ok(final_url) = Url::parse(&page.url) {
            if (200..400).contains(&page.status_code) && host_of(&final_url) != host_of(&seed) {
                seed = final_url;
            }
        }
    }
    let limit = request
        .limit
        .unwrap_or(DEFAULT_MAP_LIMIT)
        .clamp(1, MAX_MAP_LIMIT);
    let mut scope = Scope::new(
        &seed,
        request.include_subdomains,
        &request.include_paths,
        &request.exclude_paths,
        request.search.as_deref(),
    )?;

    let mut result = MapResult {
        url: seed.to_string(),
        ..Default::default()
    };
    let robots = fetch_robots(&seed, &options).await;
    result.crawl_delay = robots.as_ref().and_then(|r| r.crawl_delay);
    let robot_sitemaps = robots
        .as_ref()
        .map(|r| r.sitemaps.clone())
        .unwrap_or_default();
    if !request.ignore_robots {
        scope.set_robots(robots);
    }

    let mut collector = Collector {
        scope: &scope,
        limit,
        seen: HashSet::new(),
        links: Vec::new(),
        scanned: 0,
        truncated: false,
    };
    collector.offer(seed.clone(), "start", None, None);

    if request.sitemap != SitemapMode::Skip {
        read_sitemaps(&seed, robot_sitemaps, &options, &mut collector, &mut result).await;
    }

    if request.sitemap != SitemapMode::Only && !collector.full() {
        if let Ok(llms_url) = seed.join("/llms.txt") {
            if let Some((body, base)) = get_text(
                &llms_url,
                "text/markdown, text/plain;q=0.9",
                &options,
                MAX_SITEMAP_BYTES,
            )
            .await
            {
                if !body.trim_start().starts_with('<') {
                    for (title, target) in llms_txt_links(&body) {
                        if let Ok(url) = base.join(&target) {
                            collector.offer(url, "llms-txt", Some(title), None);
                        }
                        if collector.full() {
                            break;
                        }
                    }
                }
            }
        }
    }

    if request.sitemap != SitemapMode::Only && !collector.full() {
        match start_page {
            Ok(page) => {
                let base = Url::parse(&page.url).unwrap_or_else(|_| seed.clone());
                for link in page.metadata.map(|m| m.links).unwrap_or_default() {
                    if let Ok(url) = base.join(&link.href) {
                        collector.offer(url, "page", Some(link.text), None);
                    }
                    if collector.full() {
                        break;
                    }
                }
            }
            Err(err) => result
                .warnings
                .push(format!("start page could not be read: {err}")),
        }
    }

    result.truncated = collector.truncated;
    result.links = collector.links;
    Ok(result)
}

/// Largest `map_limit` through [`FetchRequest`] (the agent tool); the library and CLI
/// allow up to [`MAX_MAP_LIMIT`].
pub const MAX_TOOL_MAP_LIMIT: usize = 500;

/// A map as a [`FetchResponse`]: Markdown list in `content`, details in `map`.
pub(crate) async fn map_fetch_response(
    request: FetchRequest,
    options: FetchOptions,
) -> Result<crate::FetchResponse, FetchError> {
    let mut map_request = MapRequest::new(&request.url);
    map_request.limit = Some(
        request
            .map_limit
            .unwrap_or(DEFAULT_MAP_LIMIT)
            .clamp(1, MAX_TOOL_MAP_LIMIT),
    );
    map_request.search = request.map_search.clone();
    let result = map_with_options(map_request, options).await?;
    let content = result.to_markdown();
    Ok(crate::FetchResponse {
        url: result.url.clone(),
        status_code: 200,
        format: Some("markdown".to_string()),
        word_count: Some(result.links.len() as u64),
        content: Some(content),
        map: Some(result),
        ..Default::default()
    })
}

/// Page URLs of the site's sitemaps (robots.txt `Sitemap:` lines, else `/sitemap.xml`)
/// within `scope`, at most `limit`, with the sitemap files read and warnings.
pub(crate) async fn sitemap_urls(
    seed: &Url,
    listed: Vec<String>,
    options: &FetchOptions,
    scope: &Scope,
    limit: usize,
) -> (Vec<Url>, MapResult) {
    let mut collector = Collector {
        scope,
        limit,
        seen: HashSet::new(),
        links: Vec::new(),
        scanned: 0,
        truncated: false,
    };
    let mut result = MapResult::default();
    read_sitemaps(seed, listed, options, &mut collector, &mut result).await;
    let urls = collector
        .links
        .iter()
        .filter_map(|link| Url::parse(&link.url).ok())
        .collect();
    (urls, result)
}

async fn read_sitemaps(
    seed: &Url,
    listed: Vec<String>,
    options: &FetchOptions,
    collector: &mut Collector<'_>,
    result: &mut MapResult,
) {
    let mut queue: VecDeque<Url> = listed.iter().filter_map(|s| seed.join(s).ok()).collect();
    if queue.is_empty() {
        if let Ok(default) = seed.join("/sitemap.xml") {
            queue.push_back(default);
        }
    }
    let mut visited = HashSet::new();
    while let Some(sitemap_url) = queue.pop_front() {
        if visited.len() >= MAX_SITEMAP_FILES || collector.full() {
            if !queue.is_empty() || visited.len() >= MAX_SITEMAP_FILES {
                result
                    .warnings
                    .push(format!("stopped after {} sitemap files", visited.len()));
            }
            break;
        }
        if !visited.insert(url_key(&sitemap_url)) {
            continue;
        }
        // THREAT[TM-SSRF-011]: a sitemap on another host only over https; the DNS policy
        // still applies to every request.
        if host_of(&sitemap_url) != host_of(seed) && sitemap_url.scheme() != "https" {
            continue;
        }
        let Some((body, _)) = get_text(
            &sitemap_url,
            "application/xml, text/xml;q=0.9, text/plain;q=0.8, */*;q=0.5",
            options,
            MAX_SITEMAP_BYTES,
        )
        .await
        else {
            continue;
        };
        result.sitemaps.push(sitemap_url.to_string());
        let parsed = parse_sitemap(&body);
        for child in parsed.children {
            if let Ok(url) = sitemap_url.join(&child) {
                queue.push_back(url);
            }
        }
        for (loc, lastmod) in parsed.pages {
            if let Ok(url) = sitemap_url.join(&loc) {
                collector.offer(url, "sitemap", None, lastmod);
            }
            if collector.full() {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dns::DnsPolicy;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn options() -> FetchOptions {
        FetchOptions {
            enable_markdown: true,
            dns_policy: DnsPolicy::allow_all(),
            ..Default::default()
        }
    }

    async fn serve(server: &MockServer, at: &str, content_type: &str, body: impl Into<Vec<u8>>) {
        Mock::given(method("GET"))
            .and(path(at))
            .respond_with(ResponseTemplate::new(200).set_body_raw(body.into(), content_type))
            .mount(server)
            .await;
    }

    #[test]
    fn parses_urlsets_indexes_and_text() {
        let urlset = r#"<?xml version="1.0"?><urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">
            <url><loc>https://e.com/a?x=1&amp;y=2</loc><lastmod>2026-12-01</lastmod></url>
            <url><loc><![CDATA[https://e.com/b]]></loc></url></urlset>"#;
        let parsed = parse_sitemap(urlset);
        assert_eq!(
            parsed.pages,
            vec![
                (
                    "https://e.com/a?x=1&y=2".to_string(),
                    Some("2026-12-01".to_string())
                ),
                ("https://e.com/b".to_string(), None)
            ]
        );
        let index =
            "<sitemapindex><sitemap><loc>https://e.com/s1.xml</loc></sitemap></sitemapindex>";
        assert_eq!(parse_sitemap(index).children, vec!["https://e.com/s1.xml"]);
        assert_eq!(parse_sitemap("https://e.com/x\nnot a url\n").pages.len(), 1);
    }

    #[test]
    fn llms_txt_links_are_read() {
        let body = "# Site\n\n- [Intro](/intro.md): start here\n- [API](https://e.com/api.md)\n";
        assert_eq!(
            llms_txt_links(body),
            vec![
                ("Intro".to_string(), "/intro.md".to_string()),
                ("API".to_string(), "https://e.com/api.md".to_string())
            ]
        );
    }

    #[test]
    fn url_keys_ignore_fragment_and_trailing_slash() {
        let a = Url::parse("https://e.com/docs/#x").unwrap();
        let b = Url::parse("https://e.com/docs").unwrap();
        assert_eq!(url_key(&a), url_key(&b));
        assert_eq!(
            url_key(&Url::parse("https://e.com").unwrap()),
            "https://e.com/"
        );
    }

    #[tokio::test]
    async fn maps_sitemaps_llms_txt_and_links_within_scope() {
        let server = MockServer::start().await;
        let base = server.uri();
        serve(
            &server,
            "/robots.txt",
            "text/plain",
            format!("User-agent: *\nDisallow: /private\nCrawl-delay: 1\nSitemap: {base}/sitemap_index.xml\n"),
        )
        .await;
        serve(
            &server,
            "/sitemap_index.xml",
            "application/xml",
            format!("<sitemapindex><sitemap><loc>{base}/s1.xml</loc></sitemap></sitemapindex>"),
        )
        .await;
        serve(
            &server,
            "/s1.xml",
            "application/xml",
            format!(
                "<urlset><url><loc>{base}/docs/</loc><lastmod>2026-01-01</lastmod></url>\
                 <url><loc>{base}/private/x</loc></url><url><loc>https://other.example/y</loc></url>\
                 <url><loc>{base}/logo.png</loc></url></urlset>"
            ),
        )
        .await;
        serve(
            &server,
            "/llms.txt",
            "text/plain",
            "- [Guide](/guide)\n- [Docs](/docs)\n",
        )
        .await;
        serve(
            &server,
            "/",
            "text/html",
            r#"<a href="/blog">Blog</a><a href="/docs#top">Docs</a><a href="mailto:x@e.com">Mail</a>"#,
        )
        .await;

        let result = map_with_options(MapRequest::new(&base), options())
            .await
            .unwrap();
        let urls: Vec<_> = result
            .links
            .iter()
            .map(|l| {
                (
                    l.url.trim_start_matches(&base).to_string(),
                    l.source.as_str(),
                )
            })
            .collect();
        assert_eq!(
            urls,
            vec![
                ("/".to_string(), "start"),
                ("/docs/".to_string(), "sitemap"),
                ("/guide".to_string(), "llms-txt"),
                ("/blog".to_string(), "page"),
            ]
        );
        assert_eq!(result.crawl_delay, Some(1.0));
        assert_eq!(result.sitemaps.len(), 2);
        assert_eq!(result.links[1].last_modified.as_deref(), Some("2026-01-01"));
    }

    #[tokio::test]
    async fn filters_limit_and_search() {
        let server = MockServer::start().await;
        let base = server.uri();
        let urls: String = (0..50)
            .map(|i| format!("<url><loc>{base}/docs/page-{i}</loc></url><url><loc>{base}/blog/{i}</loc></url>"))
            .collect();
        serve(
            &server,
            "/sitemap.xml",
            "application/xml",
            format!("<urlset>{urls}</urlset>"),
        )
        .await;

        let mut request = MapRequest::new(&base);
        request.include_paths = vec!["^/docs/".to_string()];
        request.exclude_paths = vec!["-1\\d$".to_string()];
        request.limit = Some(5);
        request.sitemap = SitemapMode::Only;
        let result = map_with_options(request, options()).await.unwrap();
        assert_eq!(result.links.len(), 5);
        assert!(result.truncated);
        assert!(result.links.iter().all(|l| l.url.contains("/docs/page-")));
        assert!(!result.links.iter().any(|l| l.url.ends_with("page-10")));

        let mut request = MapRequest::new(&base);
        request.search = Some("PAGE-4".to_string());
        request.sitemap = SitemapMode::Only;
        let result = map_with_options(request, options()).await.unwrap();
        let found: Vec<_> = result.links.iter().map(|l| l.url.clone()).collect();
        assert_eq!(found.len(), 11, "{found:?}");
    }

    #[tokio::test]
    async fn gzip_sitemaps_and_ignore_robots() {
        use std::io::Write;
        let server = MockServer::start().await;
        let base = server.uri();
        serve(
            &server,
            "/robots.txt",
            "text/plain",
            format!("User-agent: *\nDisallow: /\nSitemap: {base}/s.xml.gz\n"),
        )
        .await;
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(format!("<urlset><url><loc>{base}/a</loc></url></urlset>").as_bytes())
            .unwrap();
        serve(
            &server,
            "/s.xml.gz",
            "application/gzip",
            gz.finish().unwrap(),
        )
        .await;

        let mut request = MapRequest::new(&base);
        request.sitemap = SitemapMode::Only;
        let result = map_with_options(request.clone(), options()).await.unwrap();
        assert!(result.links.is_empty(), "{:?}", result.links);
        request.ignore_robots = true;
        let result = map_with_options(request, options()).await.unwrap();
        assert!(result.links.iter().any(|l| l.url.ends_with("/a")));
    }

    #[tokio::test]
    async fn follows_a_site_that_moved() {
        let old = MockServer::start().await;
        let new = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(301).insert_header(
                "location",
                format!("{}/", new.uri().replace("127.0.0.1", "localhost")),
            ))
            .mount(&old)
            .await;
        serve(&new, "/", "text/html", r#"<a href="/docs">Docs</a>"#).await;
        let result = map_with_options(MapRequest::new(old.uri()), options())
            .await
            .unwrap();
        let urls: Vec<_> = result.links.iter().map(|l| l.url.clone()).collect();
        assert!(
            urls.iter()
                .any(|u| u.starts_with("http://localhost") && u.ends_with("/docs")),
            "{urls:?}"
        );
    }

    #[tokio::test]
    async fn map_through_fetch_request() {
        let server = MockServer::start().await;
        serve(
            &server,
            "/",
            "text/html",
            r#"<a href="/a">A</a><a href="/b">B</a>"#,
        )
        .await;
        let response =
            crate::fetch_with_options(FetchRequest::new(server.uri()).map(true), options())
                .await
                .unwrap();
        let content = response.content.unwrap();
        assert!(
            content.contains("[A](") && content.contains("/b)"),
            "{content}"
        );
        assert_eq!(response.map.unwrap().links.len(), 3);
    }

    #[tokio::test]
    async fn blocked_hosts_are_never_requested() {
        let options = FetchOptions {
            block_prefixes: vec!["http://127.0.0.1".to_string()],
            ..options()
        };
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;
        assert!(map_with_options(MapRequest::new(server.uri()), options)
            .await
            .is_err());
    }

    #[tokio::test]
    async fn invalid_pattern_is_an_error() {
        let mut request = MapRequest::new("https://example.com");
        request.include_paths = vec!["(".to_string()];
        assert!(map_with_options(request, options()).await.is_err());
    }

    #[test]
    fn hostile_sitemaps_do_not_panic() {
        for body in [
            "<loc",
            "<url><loc>",
            "<urlset><url><loc></loc></url>",
            "<sitemapindex><sitemap>",
            "\u{feff}<loc>é</loc>",
        ] {
            let _ = parse_sitemap(body);
        }
        let many = "<url><loc>https://e.com/x</loc></url>".repeat(60_000);
        assert!(
            parse_sitemap(&format!("<urlset>{many}</urlset>"))
                .pages
                .len()
                <= MAX_SCANNED_URLS
        );
    }
}
