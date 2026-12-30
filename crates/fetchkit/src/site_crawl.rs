//! Site crawl: fetch every page of a site, breadth first, within a scope.
//!
//! DECISIONS:
//! - Separate from the agent tool's `crawl: true`, which stays a bounded discovery of
//!   at most 20 pages. This is for the library and CLI (`fetchkit crawl`), where an
//!   operator asks for a whole site and pages stream to a callback, not into memory.
//! - Scope, robots.txt and sitemaps are shared with [`crate::map`]: same host (or
//!   subdomains), path regexes, robots.txt rules for fetchkit's product token.
//! - Politeness: `Crawl-delay` (capped at 30 s) and `delay` space request starts;
//!   a throttled page (429/503 with a long `Retry-After`) pauses the crawl, up to 60 s,
//!   and is retried once.
//! - Resume: the caller persists each [`SitePage`] (URL, depth, in-scope links) and
//!   passes them back as [`ResumedPage`]s; done pages aren't fetched again and their
//!   links refill the frontier.

use crate::client::FetchOptions;
use crate::error::FetchError;
use crate::fetchers::{validate_url_policy, FetcherRegistry};
use crate::map::{fetch_robots, host_of, sitemap_urls, url_key, Scope, SitemapMode};
use crate::types::{FetchRequest, FetchResponse};
use futures::stream::{FuturesUnordered, StreamExt};
use serde::{Deserialize, Serialize};
use std::collections::{HashSet, VecDeque};
use std::time::Duration;
use tokio::time::Instant;
use url::Url;

/// Default page limit.
pub const DEFAULT_SITE_CRAWL_LIMIT: usize = 100;
/// Largest page limit.
pub const MAX_SITE_CRAWL_LIMIT: usize = 50_000;
/// Default link depth from the start page.
pub const DEFAULT_SITE_CRAWL_DEPTH: usize = 3;
/// Largest link depth.
pub const MAX_SITE_CRAWL_DEPTH: usize = 64;
/// Default concurrent requests.
pub const DEFAULT_SITE_CRAWL_CONCURRENCY: usize = 4;
/// Most concurrent requests.
pub const MAX_SITE_CRAWL_CONCURRENCY: usize = 16;
/// Longest delay between requests honoured, from `delay` or `Crawl-delay`.
pub const MAX_SITE_CRAWL_DELAY: Duration = Duration::from_secs(60);
const MAX_ROBOTS_CRAWL_DELAY: Duration = Duration::from_secs(30);
const MAX_THROTTLE_PAUSE: Duration = Duration::from_secs(60);
const MAX_LINKS_PER_PAGE: usize = 1000;
/// Most URLs ever queued, done or pending.
const MAX_KNOWN_URLS: usize = 100_000;

/// What to crawl.
#[derive(Debug, Clone, Default)]
pub struct SiteCrawlRequest {
    /// Start URL; its host bounds the crawl.
    pub url: String,
    /// Most pages fetched, including resumed ones (default 100, max 50,000).
    pub limit: Option<usize>,
    /// Most link hops from the start page (default 3, max 64). Sitemap URLs are depth 1.
    pub max_depth: Option<usize>,
    /// Regexes; when set, a URL's path must match one (the start page is always fetched).
    pub include_paths: Vec<String>,
    /// Regexes; a URL whose path matches one is skipped.
    pub exclude_paths: Vec<String>,
    /// Sitemap use: `Include` adds sitemap URLs to the frontier, `Only` follows no links.
    pub sitemap: SitemapMode,
    /// Also crawl subdomains of the start host.
    pub include_subdomains: bool,
    /// Fetch URLs robots.txt disallows and ignore its `Crawl-delay`.
    pub ignore_robots: bool,
    /// Least time between request starts (max 60 s).
    pub delay: Option<Duration>,
    /// Concurrent requests (default 4, max 16).
    pub concurrency: Option<usize>,
    /// Template for each page request (format, focus, selectors); its URL is ignored.
    /// Markdown with `content_focus = "agent"` when unset.
    pub page: FetchRequest,
    /// Pages of an earlier run, to continue it.
    pub resume: Vec<ResumedPage>,
}

impl SiteCrawlRequest {
    /// Crawl `url` with defaults.
    pub fn new(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            ..Default::default()
        }
    }
}

/// A page done in an earlier run.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResumedPage {
    /// Final URL of the page.
    pub url: String,
    /// Link depth.
    pub depth: usize,
    /// Its in-scope links.
    #[serde(default)]
    pub links: Vec<String>,
}

/// One fetched page, handed to the callback as soon as it is done.
#[derive(Debug)]
pub struct SitePage {
    /// Final URL (after redirects).
    pub url: String,
    /// Link hops from the start page.
    pub depth: usize,
    /// In-scope links found on the page (at most 1,000), whether or not already queued.
    pub links: Vec<String>,
    /// The response, or why the page could not be fetched.
    pub response: Result<FetchResponse, String>,
}

impl SitePage {
    /// What a journal needs to resume after this page.
    pub fn resumed(&self) -> ResumedPage {
        ResumedPage {
            url: self.url.clone(),
            depth: self.depth,
            links: self.links.clone(),
        }
    }
}

/// How a crawl ended.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SiteCrawlSummary {
    /// Start URL after normalization and redirects.
    pub url: String,
    /// Pages handed to the callback in this run (errors included).
    pub pages: usize,
    /// Pages that failed to fetch.
    pub errors: usize,
    /// Pages already done in an earlier run.
    pub resumed: usize,
    /// Pages that redirected out of scope or onto a page already crawled.
    pub skipped: usize,
    /// The limit stopped the crawl with URLs still queued.
    pub truncated: bool,
    /// Sitemap files read.
    pub sitemaps: Vec<String>,
    /// Time between request starts used, in seconds.
    pub delay_seconds: f64,
    /// Notes, such as sitemaps that could not be read.
    pub warnings: Vec<String>,
}

struct Crawl<'a> {
    scope: Scope,
    max_depth: usize,
    follow_links: bool,
    seen: HashSet<String>,
    frontier: VecDeque<(Url, usize, bool)>,
    summary: SiteCrawlSummary,
    on_page: &'a mut (dyn FnMut(SitePage) -> Result<(), String> + Send),
}

impl Crawl<'_> {
    fn enqueue(&mut self, url: Url, depth: usize) {
        if depth > self.max_depth || self.seen.len() >= MAX_KNOWN_URLS {
            return;
        }
        if self.scope.accepts(&url) && self.seen.insert(url_key(&url)) {
            self.frontier.push_back((url, depth, false));
        }
    }

    /// Handle a finished request. `Ok(Some(pause))` asks to wait before the next start.
    fn complete(
        &mut self,
        requested: Url,
        depth: usize,
        retried: bool,
        result: Result<FetchResponse, FetchError>,
    ) -> Result<Option<Duration>, FetchError> {
        let response = match result {
            Ok(response) => response,
            Err(err) => {
                self.summary.errors += 1;
                return self.emit(SitePage {
                    url: requested.to_string(),
                    depth,
                    links: Vec::new(),
                    response: Err(err.to_string()),
                });
            }
        };
        if let (Some(seconds), false) = (response.retry_after_seconds, retried) {
            let pause = Duration::from_secs(seconds).min(MAX_THROTTLE_PAUSE);
            self.frontier.push_front((requested, depth, true));
            return Ok(Some(pause));
        }
        let final_url = Url::parse(&response.url).unwrap_or_else(|_| requested.clone());
        if url_key(&final_url) != url_key(&requested)
            && (!(depth == 0 || self.scope.accepts(&final_url))
                || !self.seen.insert(url_key(&final_url)))
        {
            self.summary.skipped += 1;
            return Ok(None);
        }
        let mut links = Vec::new();
        let mut on_page = HashSet::new();
        for link in response.metadata.iter().flat_map(|m| &m.links) {
            if links.len() >= MAX_LINKS_PER_PAGE {
                break;
            }
            let Ok(mut url) = final_url.join(&link.href) else {
                continue;
            };
            url.set_fragment(None);
            if self.scope.accepts(&url) && on_page.insert(url_key(&url)) {
                links.push(url.to_string());
                if self.follow_links {
                    self.enqueue(url, depth + 1);
                }
            }
        }
        self.emit(SitePage {
            url: final_url.to_string(),
            depth,
            links,
            response: Ok(response),
        })
    }

    fn emit(&mut self, page: SitePage) -> Result<Option<Duration>, FetchError> {
        self.summary.pages += 1;
        (self.on_page)(page).map_err(FetchError::FetcherError)?;
        Ok(None)
    }
}

/// Crawl a site, handing each page to `on_page` as it completes.
///
/// `on_page` returning `Err` stops the crawl with that error (e.g. a full disk).
pub async fn crawl_site<F>(
    request: SiteCrawlRequest,
    options: FetchOptions,
    mut on_page: F,
) -> Result<SiteCrawlSummary, FetchError>
where
    F: FnMut(SitePage) -> Result<(), String> + Send,
{
    let mut seed_request = FetchRequest::new(&request.url);
    seed_request.normalize_url_for_fetch()?;
    let mut seed = Url::parse(&seed_request.url).map_err(|_| FetchError::InvalidUrlScheme)?;
    validate_url_policy(&seed, &options)?;

    let limit = request
        .limit
        .unwrap_or(DEFAULT_SITE_CRAWL_LIMIT)
        .clamp(1, MAX_SITE_CRAWL_LIMIT);
    let max_depth = request
        .max_depth
        .unwrap_or(DEFAULT_SITE_CRAWL_DEPTH)
        .min(MAX_SITE_CRAWL_DEPTH);
    let concurrency = request
        .concurrency
        .unwrap_or(DEFAULT_SITE_CRAWL_CONCURRENCY)
        .clamp(1, MAX_SITE_CRAWL_CONCURRENCY);

    let mut template = request.page.clone();
    template.crawl = None;
    template.max_pages = None;
    template.map = None;
    if template.as_markdown.is_none() && template.as_text.is_none() {
        template.as_markdown = Some(true);
    }
    if template.content_focus.is_none() {
        template.content_focus = Some("agent".to_string());
    }
    // Selectors are checked once, before any request.
    crate::select::ContentSelection::from_request(&template)
        .map_err(|e| FetchError::InvalidSelector(e.to_string()))?;
    if let Some(custom) = &template.headers {
        crate::headers::parse_headers(custom)?;
    }
    let page_request = |url: &Url| {
        let mut req = template.clone();
        req.url = url.to_string();
        req
    };

    let registry = FetcherRegistry::for_options(&options);

    // The start page first: a site that moved is crawled where it lives now.
    let resumed = !request.resume.is_empty();
    let seed_result = if resumed {
        if let Ok(url) = Url::parse(&request.resume[0].url) {
            seed = url;
        }
        None
    } else {
        let result = registry.fetch(page_request(&seed), options.clone()).await;
        if let Ok(page) = &result {
            if let Ok(final_url) = Url::parse(&page.url) {
                if (200..400).contains(&page.status_code) && host_of(&final_url) != host_of(&seed) {
                    seed = final_url;
                }
            }
        }
        Some(result)
    };

    let mut scope = Scope::new(
        &seed,
        request.include_subdomains,
        &request.include_paths,
        &request.exclude_paths,
        None,
    )?;
    let robots = fetch_robots(&seed, &options).await;
    let mut delay = request.delay.unwrap_or_default();
    let robot_sitemaps = robots
        .as_ref()
        .map(|r| r.sitemaps.clone())
        .unwrap_or_default();
    if !request.ignore_robots {
        if let Some(seconds) = robots.as_ref().and_then(|r| r.crawl_delay) {
            if seconds.is_finite() && seconds > 0.0 {
                delay = delay.max(Duration::from_secs_f64(seconds).min(MAX_ROBOTS_CRAWL_DELAY));
            }
        }
        scope.set_robots(robots);
    }
    let delay = delay.min(MAX_SITE_CRAWL_DELAY);

    let mut crawl = Crawl {
        scope,
        max_depth,
        follow_links: request.sitemap != SitemapMode::Only,
        seen: HashSet::from([url_key(&seed)]),
        frontier: VecDeque::new(),
        summary: SiteCrawlSummary {
            url: seed.to_string(),
            delay_seconds: delay.as_secs_f64(),
            ..Default::default()
        },
        on_page: &mut on_page,
    };

    let mut started = 0usize;
    let mut pause_until = Instant::now();
    if let Some(result) = seed_result {
        started += 1;
        if let Some(pause) = crawl.complete(seed.clone(), 0, false, result)? {
            pause_until = Instant::now() + pause;
            started -= 1;
        }
    } else {
        for page in &request.resume {
            if let Ok(url) = Url::parse(&page.url) {
                crawl.seen.insert(url_key(&url));
            }
        }
        crawl.summary.resumed = request.resume.len();
        started = request.resume.len();
        for page in &request.resume {
            if !crawl.follow_links {
                break;
            }
            for link in &page.links {
                if let Ok(url) = Url::parse(link) {
                    crawl.enqueue(url, page.depth + 1);
                }
            }
        }
    }

    if request.sitemap != SitemapMode::Skip && max_depth >= 1 && started < limit {
        let (urls, found) =
            sitemap_urls(&seed, robot_sitemaps, &options, &crawl.scope, limit).await;
        crawl.summary.sitemaps = found.sitemaps;
        crawl.summary.warnings.extend(found.warnings);
        for url in urls {
            crawl.enqueue(url, 1);
        }
    }

    let mut in_flight = FuturesUnordered::new();
    let mut next_start = pause_until;
    loop {
        let can_start =
            started < limit && !crawl.frontier.is_empty() && in_flight.len() < concurrency;
        if !can_start && in_flight.is_empty() {
            break;
        }
        tokio::select! {
            biased;
            Some((url, depth, retried, result)) = in_flight.next(), if !in_flight.is_empty() => {
                if let Some(pause) = crawl.complete(url, depth, retried, result)? {
                    started -= 1;
                    next_start = next_start.max(Instant::now() + pause);
                }
            }
            _ = tokio::time::sleep_until(next_start), if can_start => {
                let Some((url, depth, retried)) = crawl.frontier.pop_front() else {
                    continue;
                };
                started += 1;
                next_start = Instant::now() + delay;
                let req = page_request(&url);
                let options = options.clone();
                let registry = &registry;
                in_flight.push(async move {
                    let result = registry.fetch(req, options).await;
                    (url, depth, retried, result)
                });
            }
        }
    }

    crawl.summary.truncated = !crawl.frontier.is_empty();
    Ok(crawl.summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dns::DnsPolicy;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn options() -> FetchOptions {
        FetchOptions {
            dns_policy: DnsPolicy::allow_all(),
            enable_markdown: true,
            ..Default::default()
        }
    }

    async fn page(server: &MockServer, at: &str, body: &str) {
        Mock::given(method("GET"))
            .and(path(at))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "text/html")
                    .set_body_string(format!("<html><body><main>{body}</main></body></html>")),
            )
            .mount(server)
            .await;
    }

    async fn site(server: &MockServer) {
        page(
            server,
            "/",
            r#"<h1>Home</h1><a href="/a">A</a><a href="/b#x">B</a><a href="https://other.test/">X</a><a href="/logo.png">L</a>"#,
        )
        .await;
        page(
            server,
            "/a",
            r#"<h1>A</h1><a href="/a/deep">Deep</a><a href="/">Home</a>"#,
        )
        .await;
        page(server, "/b", r#"<h1>B</h1><a href="/private/x">P</a>"#).await;
        page(
            server,
            "/a/deep",
            r#"<h1>Deep</h1><a href="/a/deeper">Deeper</a>"#,
        )
        .await;
        page(server, "/a/deeper", "<h1>Deeper</h1>").await;
        page(server, "/private/x", "<h1>Private</h1>").await;
        Mock::given(method("GET"))
            .and(path("/robots.txt"))
            .respond_with(
                ResponseTemplate::new(200).set_body_string("User-agent: *\nDisallow: /private\n"),
            )
            .mount(server)
            .await;
    }

    async fn run(request: SiteCrawlRequest) -> (SiteCrawlSummary, Vec<SitePage>) {
        let mut pages = Vec::new();
        let summary = crawl_site(request, options(), |page| {
            pages.push(page);
            Ok(())
        })
        .await
        .unwrap();
        (summary, pages)
    }

    fn paths(pages: &[SitePage]) -> Vec<String> {
        let mut paths: Vec<String> = pages
            .iter()
            .map(|p| Url::parse(&p.url).unwrap().path().to_string())
            .collect();
        paths.sort();
        paths
    }

    #[tokio::test]
    async fn crawls_breadth_first_within_scope_and_robots() {
        let server = MockServer::start().await;
        site(&server).await;
        let (summary, pages) = run(SiteCrawlRequest::new(server.uri())).await;
        assert_eq!(paths(&pages), ["/", "/a", "/a/deep", "/a/deeper", "/b"]);
        assert_eq!(pages[0].depth, 0);
        let content = pages[0].response.as_ref().unwrap().content.clone().unwrap();
        assert!(content.contains("# Home"), "{content}");
        assert_eq!(summary.pages, 5);
        assert!(!summary.truncated);
    }

    #[tokio::test]
    async fn depth_limit_paths_and_ignore_robots() {
        let server = MockServer::start().await;
        site(&server).await;
        let mut request = SiteCrawlRequest::new(server.uri());
        request.max_depth = Some(1);
        let (_, pages) = run(request).await;
        assert_eq!(paths(&pages), ["/", "/a", "/b"]);

        let mut request = SiteCrawlRequest::new(server.uri());
        request.ignore_robots = true;
        request.exclude_paths = vec!["^/a".to_string()];
        let (_, pages) = run(request).await;
        assert_eq!(paths(&pages), ["/", "/b", "/private/x"]);
    }

    #[tokio::test]
    async fn limit_truncates() {
        let server = MockServer::start().await;
        site(&server).await;
        let mut request = SiteCrawlRequest::new(server.uri());
        request.limit = Some(2);
        let (summary, pages) = run(request).await;
        assert_eq!(pages.len(), 2);
        assert!(summary.truncated);
    }

    #[tokio::test]
    async fn resume_skips_done_pages_and_follows_their_links() {
        let server = MockServer::start().await;
        site(&server).await;
        let mut request = SiteCrawlRequest::new(server.uri());
        request.limit = Some(2);
        let (_, first) = run(request).await;
        let mut request = SiteCrawlRequest::new(server.uri());
        request.resume = first.iter().map(SitePage::resumed).collect();
        let (summary, second) = run(request).await;
        let mut all = paths(&first);
        all.extend(paths(&second));
        all.sort();
        assert_eq!(all, ["/", "/a", "/a/deep", "/a/deeper", "/b"]);
        assert_eq!(summary.resumed, 2);
    }

    #[tokio::test]
    async fn sitemap_urls_join_the_frontier() {
        let server = MockServer::start().await;
        page(&server, "/", "<h1>Home</h1>").await;
        page(&server, "/hidden", "<h1>Hidden</h1>").await;
        let sitemap = format!(
            "<urlset><url><loc>{}/hidden</loc></url></urlset>",
            server.uri()
        );
        Mock::given(method("GET"))
            .and(path("/sitemap.xml"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "application/xml")
                    .set_body_string(sitemap),
            )
            .mount(&server)
            .await;
        let (summary, pages) = run(SiteCrawlRequest::new(server.uri())).await;
        assert_eq!(paths(&pages), ["/", "/hidden"]);
        assert_eq!(summary.sitemaps.len(), 1);
    }

    #[tokio::test]
    async fn errors_are_pages_and_callback_errors_stop() {
        let server = MockServer::start().await;
        page(
            &server,
            "/",
            r#"<a href="/gone">Gone</a><a href="/ok">Ok</a>"#,
        )
        .await;
        page(&server, "/ok", "ok").await;
        Mock::given(method("GET"))
            .and(path("/gone"))
            .respond_with(ResponseTemplate::new(404).set_body_string("missing"))
            .mount(&server)
            .await;
        let (_, pages) = run(SiteCrawlRequest::new(server.uri())).await;
        assert_eq!(pages.len(), 3);
        let gone = pages.iter().find(|p| p.url.ends_with("/gone")).unwrap();
        assert_eq!(gone.response.as_ref().unwrap().status_code, 404);

        let err = crawl_site(SiteCrawlRequest::new(server.uri()), options(), |_| {
            Err("disk full".to_string())
        })
        .await
        .unwrap_err();
        assert!(err.to_string().contains("disk full"));
    }

    #[tokio::test]
    async fn throttled_page_is_retried_once_after_a_pause() {
        let server = MockServer::start().await;
        page(&server, "/", r#"<a href="/slow">Slow</a>"#).await;
        Mock::given(method("GET"))
            .and(path("/slow"))
            .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "1"))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        page(&server, "/slow", "<h1>Slow</h1>").await;
        let options = FetchOptions {
            max_retry_wait: Some(Duration::ZERO),
            ..options()
        };
        let started = std::time::Instant::now();
        let mut pages = Vec::new();
        crawl_site(SiteCrawlRequest::new(server.uri()), options, |p| {
            pages.push(p);
            Ok(())
        })
        .await
        .unwrap();
        let slow = pages.iter().find(|p| p.url.ends_with("/slow")).unwrap();
        assert_eq!(slow.response.as_ref().unwrap().status_code, 200);
        assert!(started.elapsed() >= Duration::from_millis(900));
    }

    #[tokio::test]
    async fn blocked_start_is_never_requested() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;
        let options = FetchOptions {
            block_prefixes: vec!["http://127.0.0.1".to_string()],
            ..options()
        };
        assert!(
            crawl_site(SiteCrawlRequest::new(server.uri()), options, |_| Ok(()))
                .await
                .is_err()
        );
    }
}
