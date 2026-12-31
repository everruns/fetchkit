---
type: Subsystem Design
title: Fetcher System
description: URL-specific fetchers, content processors, transport policy, extension points, and tests.
tags:
  - fetchkit
  - fetching
  - architecture
---

# Fetcher System

## Abstract

Fetcher system enables specialized content retrieval based on URL patterns. A sibling content
processor system transforms already-retrieved response bytes based on media type. This keeps
network policy in fetchers while allowing formats such as HTML and PDF to produce structured responses
optimized for LLM consumption.

## Requirements

### Fetcher Trait

Each fetcher must implement:

1. **`name()`** - Unique identifier string for logging/debugging
2. **`matches(url)`** - Returns true if this fetcher handles the URL
3. **`fetch(request, options)`** - Async fetch returning `FetchResponse` or error
4. **`fetch_to_file(request, options, saver)`** - Optional. Path validation runs before fetching. Default implementation then calls `fetch()` and saves string content via `FileSaver`. Fetchers may override for binary-aware saving (e.g., `DefaultFetcher` accepts binary content when saving to file).

### Fetcher Registry

Central dispatcher that:

1. Maintains ordered list of fetchers (most specific first)
2. Iterates fetchers, uses first matching one
3. Falls back to default fetcher if none match
4. Provides `register()` for adding custom fetchers
5. Validates URL scheme and host/port/allow/block URL policy before dispatching
6. Provides shared URL-policy validation for fetchers that derive secondary API URLs; every outbound destination must satisfy the same policy before transport execution
7. Provides `fetch_to_file()` that dispatches to matched fetcher's `fetch_to_file()`

### Content Processor Trait And Registry

Each content processor must implement:

1. **`name()`** - Unique identifier for logging/debugging.
2. **`matches(url, content_type)`** - Returns true when response metadata identifies
   a supported format. Matching occurs before a body that would otherwise be rejected
   as binary is downloaded.
3. **`supports_output(output_format)`** - Returns whether the processor supports
   Markdown, text, or focused raw output. Markdown-only is the default.
4. **`accepts_truncated_input()`** - Returns whether partial bounded input is useful.
   False is the default.
5. **`process(input)`** - Async processing of final URL, Content-Type, body bytes,
   requested output, and content focus.
   Input bytes have already passed fetchkit's timeout and decompressed-size limits.

6. **`max_input_bytes()`** - Optional download cap overriding `max_body_size` for
   matched responses. `None` is the default.

`ContentProcessorRegistry` is ordered and uses the first matching processor. It provides
`new()`, `with_defaults()`, `with_document_conversion()`, `for_options()`, `register()`,
`find()`, and `find_for_output()`. Custom processors from `FetchOptions::content_processors`
(`ToolBuilder::content_processor`) are consulted before the built-ins. Processors other
than remote document converters do not perform network requests. `FetcherRegistry::with_content_processors()` retains the built-in fetchers while
allowing callers to replace the default content processor registry.

#### HtmlProcessor

- Matches `text/html` and `application/xhtml+xml`; body sniffing can dispatch HTML
  served without an accurate Content-Type after bounded download.
- Extracts metadata before applying `full`, `main`, `readable`, or `agent` focus.
- Produces Markdown through a replaceable `HtmlToMarkdownConverter`, plain text,
  or focused raw HTML.
- Renders Markdown with `MarkkitHtmlToMarkdownConverter` (feature `html-markkit`, on by
  default): fetchkit's focus mode picks the HTML, markkit (html5ever) renders it, with
  markkit's nav/header/footer excludes cleared so `full` stays the whole page. Hidden
  content is skipped unless `include_hidden_content(true)` (TM-CONV-006); a markkit error
  falls back to the built-in converter. Without the feature, or by passing
  `BuiltinHtmlToMarkdownConverter` to `HtmlProcessor::new`, the built-in scanner
  converter renders. Choice measured with the `html_backends` example on 1,358 WCXB
  pages: markkit rendering word F1 0.81 vs 0.73 built-in (main focus).
- Markdown without include/exclude selectors goes through
  `HtmlToMarkdownConverter::render_page`: the markkit converter parses the raw page once
  (`markkit::Markkit::parse_html_page`, `html_renderer = auto`), and fetchkit walks its
  events for metadata, headings, links and the readable/main candidate counts, picks a
  node with the same rules and thresholds as the scanner path, and has markkit render
  that node with boilerplate elements skipped by a filter (`html_page.rs`). fetchkit
  does not tokenize the page on this path. Text and Raw output, selectors, custom
  converters and a markkit error use the scanner path (`canonicalize` + `convert.rs`).
  Known differences from the scanner path: `&nbsp;` stays U+00A0, CRLF in attribute
  values is normalized, links inside `<template>` are not reported, misnested `<a>` is
  repaired by the HTML5 rules. Gate: WCXB no regression (not byte identity).
- `DefaultFetcher::with_content_processors()` appends the built-in HTML processor
  when the supplied registry has no processor named `html`, preserving HTML
  conversion for registries that only customize binary formats. Register an
  `HtmlProcessor` with a custom converter to replace it.
- Accepts truncated input and returns useful partial content with truncation signals.
- Runs after optional rendering; it performs no rendering or network requests.

#### DocumentProcessor and document converters

`DocumentProcessor` (name `document`) is the single content processor for binary
documents. It delegates to an ordered chain of `DocumentConverter` backends
configured by `DocumentConversion`.

- **Detection**: `FormatDetector` maps Content-Type to a `DocumentFormat`; the URL
  extension is used only for missing or generic binary types (`application/octet-stream`,
  `application/zip`, download types). After download the format is confirmed by magic
  bytes (`%PDF-`, ZIP, OLE2, RTF); a mismatch is an error and no converter runs.
- **Chain**: per-format order by converter name (`chain(format, names)`), otherwise
  registration order. Converters that do not support the format are skipped. The next
  converter runs on `Unsupported`, `TooLarge`, `Failed`, or a result with no text or
  OCR-required pages. The first partial result is returned when nothing does better.
  Later converters add a `fallback_converter` quality warning.
- **Remote gating**: converters report `Locality`. `Remote` converters run only with
  `allow_remote(true)`; `ToolBuilder::hardened()` forces it off at build time.
- **Limits**: `max_document_bytes` (default 25 MB) replaces `max_body_size` as the
  download cap for responses `DocumentProcessor` matches, via
  `ContentProcessor::max_input_bytes`. Output is still capped by `max_body_size`;
  truncated downloads are never converted. A converter may declare its own
  `max_input_bytes`.
- **Concurrency**: local converters share one blocking-task path with at most two
  documents parsed per process; the blocking task owns its permit so caller
  cancellation cannot admit replacement work while parsing continues.
- **Configuration**: `ToolBuilder::document_conversion`, `FetchOptions::document_conversion`,
  `DocumentConversionSettings` (string form used by CLI, MCP and Python), and
  `ContentProcessorRegistry::with_document_conversion` / `for_options`.
  `DocumentConversion::empty()` disables all built-in converters.

Built-in converters (Cargo features):

| Converter | Feature | Default | Locality | Formats |
| --- | --- | --- | --- | --- |
| `pdf-inspector` (`PdfInspectorConverter`) | `docs-pdf` | on | local | PDF |
| `markkit` (`MarkkitConverter`) | `docs-markkit` | on | local | DOCX, XLSX/XLSM, XLS, ODS |
| `office` (`OfficeConverter`, deprecated) | `docs-office` | off | local | DOCX, PPTX, XLSX/XLSM, XLSB, XLS, ODS |
| `cloudflare` (`CloudflareConverter`) | `docs-cloudflare` | off | remote | PDF, DOCX, XLSX, XLSB, XLS, ODT, ODS |
| any name (`HttpConverter`) | `docs-http` | off | remote unless set local | configured |

- `pdf-inspector`: classifies and extracts Markdown from bounded in-memory bytes; no
  OCR. OCR-required pages produce `pdf_requires_ocr` and `suggested_next_action: "use_ocr"`
  unless a later converter returns usable text.
  The backend uses `pdf-inspector` 1.25 or newer within the 1.x line (0.1.8 was the
  first release whose `lopdf` parser bounds nested PDF objects). Deeply nested input must return control to
  the caller without aborting; the converter regression exercises that boundary
  in memory, allowing rejection or removal of the invalid nested object.
Markkit is a registry dependency with a minimum of 0.3.1. There is no root-only
Cargo patch: packaged downstream consumers resolve the same published parser source.
Existing downstream lockfiles still need dependency updates for transitive TLS fixes.

- Default registration order: `pdf-inspector`, `markkit`, then `office` when the
  deprecated `docs-office` feature is enabled, so markkit converts Office formats
  first and `office` is the fallback and the only PPTX/XLSB backend. `docs-all`
  excludes `docs-office`.
- `markkit`: the [markkit](https://crates.io/crates/markkit) crate (features `docx`,
  `spreadsheet`; no `http_client`, so no reqwest of its own) parses the bounded bytes
  with `extract_document_sync` on the shared blocking path. The confirmed format's
  canonical media type and the sanitised file name are the hint. `extraction_method`
  is `markkit_<format>` (`markkit_docx`, `markkit_xlsx`, `markkit_xls`,
  `markkit_ods`). markkit warnings (`code: detail`) surface as their stable code only
  (`truncated_sheet`, `hidden_sheet_skipped`, `sheet_error`), since details carry
  document-controlled text. `UnsupportedFormat` maps to `Unsupported` (chain falls
  through), `ResourceLimit` and parse errors to `Failed`. `max_input_bytes` is
  markkit's `max_input_size`. Limits (archive entries and sizes, rows/columns per
  sheet, cell grid, hidden sheets) are markkit's defaults, tunable with
  `MarkkitConverter::with_markkit` (`fetchkit::documents::{Markkit, MarkkitBuilder}`).
  Spreadsheet titles are not reported (markkit returns none).
  DOCX gets a Fetchkit archive/XML preflight because markkit's sheet limits do
  not constrain Word tables: 1,000 rows, 50 columns and a cumulative 50,000
  source/padded cells per XML part, including nested tables (at most 50 levels)
  and merged-cell spans.
  The standard main part and all internal `officeDocument` relationship targets
  are checked, including nonstandard paths. The preflight honors tighter configured archive budgets and
  caps them at markkit's defaults. It admits padding bytes before backend rendering;
  other markkit output remains bounded by its input/archive controls and the final
  response cap, rather than an incremental output writer.
- `office` (deprecated, "not necessarily correct"; kept one release): DOCX and PPTX XML parts via `quick-xml`, spreadsheets via `calamine`. Zip
  containers are checked against an entry-count and total uncompressed-size budget
  before any part is inflated, and each part is read through a size cap (TM-DOS-008).
  Output caps: 1,000 slides, 1,000 rows and 50 columns per sheet. DOCX uses the same
  table dimensions plus 50,000 collected/padded cells per table. Every rendered
  table (including sheets) has a 10 MiB byte ceiling. Paragraph/cell text
  and cumulative Markdown are capped at 10 MiB. A single output buffer admits
  exact UTF-8/escaped bytes, padding and block separators before reservation;
  limit failures are converter errors, not silent table truncation.
- `cloudflare`: Workers AI `toMarkdown` REST endpoint, one multipart file per request,
  bearer token held in `SecretString`. Images are not routed (billed by Cloudflare).
- `HttpConverter`: multipart upload to an operator-configured URL; Markdown from the raw
  body or a JSON pointer. Covers self-hosted services such as Docling or MarkItDown.
- Remote uploads go through `ConverterClient` (default `ReqwestConverterClient`:
  redirects off, proxy env ignored unless enabled, response capped at 32 MB), not
  `HttpTransport`, which stays GET/HEAD for user URLs. Converter endpoints are operator
  configuration and are never derived from fetched content (TM-LEAK-006).

When no converter is enabled for a recognised document format, the binary rejection
error names the format and says conversion is not enabled.

### Built-in Fetchers

#### DefaultFetcher (lowest priority)

- Matches: All HTTP/HTTPS URLs
- Behavior: Standard HTTP fetch with HTML conversion support
- Features:
  - GET and HEAD methods
  - HTML processor dispatch for markdown/text conversion (when enabled)
  - Content processor dispatch before unsupported binary detection
  - Binary content detection (returns metadata only when no processor matches)
  - Timeout handling with partial content support
  - Binary-aware file saving via `fetch_to_file()` override (accepts binary content when saving)
  - Decompressed body size cap with partial content truncation
- Returns: Standard `FetchResponse` with format `"markdown"`, `"text"`, or `"raw"`

#### GitHubCommitFetcher

- Matches canonical GitHub commit and comparison URLs (`/{owner}/{repo}/commit/{ref}` and `/{owner}/{repo}/compare/{base}...{head}`)
- Uses GitHub's REST API for commit metadata, authorship, signature verification, changed-file statistics, and patches
- Comparison responses include ahead/behind counts, merge base, and included commits
- Limits each patch excerpt to 2,000 Unicode characters and enforces the configured overall response limit
- Enforces full URL policy on the derived `https://api.github.com` request before transport execution
- Response format field: `"github_commit"` or `"github_compare"`

#### GitHubActionsRunFetcher

- Matches canonical GitHub Actions workflow run URLs (`/{owner}/{repo}/actions/runs/{id}`)
- Uses GitHub's REST API to retrieve public workflow run metadata and up to 100 jobs
- Includes workflow status, conclusion, trigger, actor, branch/SHA, timing, and job details
- Highlights failed or incomplete steps without downloading potentially large log archives
- Response format field: `"github_actions_run"`

#### GitHubReleaseFetcher

- Matches: `https://github.com/{owner}/{repo}/releases/tag/{tag}`
- Behavior: Fetches tagged release metadata, notes, and assets through the public GitHub API
- Enforces the configured maximum response body size
- Applies configured host, port, allow-prefix, and block-prefix policy to the derived `api.github.com` request before transport
- Response format field: `"github_release"`

#### GitHubRepoFetcher

- Matches: `https://github.com/{owner}/{repo}` (exactly 2 path segments)
- Excludes: Reserved paths (settings, explore, trending, etc.)
- Behavior:
  1. Fetch repo metadata via GitHub API (`/repos/{owner}/{repo}`)
  2. Fetch README content if exists (`/repos/{owner}/{repo}/readme`)
  3. Decode base64 README content
  4. Combine into structured markdown response
- Returns: Markdown with repo metadata + README content
- Response format field: `"github_repo"`
- Metadata includes: stars, forks, issues, language, license, topics, dates

#### GitLabFetcher

- Matches public `gitlab.com` project pages and project URLs for source blobs, issues, merge requests, and releases
- Supports nested GitLab groups
- Uses the public GitLab v4 API without authentication
- Converts structured metadata and source content to bounded Markdown
- Response format fields: `"gitlab_project"`, `"gitlab_blob"`, `"gitlab_issue"`, `"gitlab_merge_request"`, or `"gitlab_release"`
- Self-managed GitLab instances are not matched

#### TwitterFetcher

- Matches: `https://x.com/{user}/status/{id}` and `https://twitter.com/{user}/status/{id}`
- Excludes: Reserved paths (i, settings, explore, search, etc.), non-numeric tweet IDs
- Behavior:
  1. Try syndication API (`cdn.syndication.twimg.com/tweet-result?id={id}`)
  2. Fallback to oEmbed API (`publish.x.com/oembed?url={tweet_url}`)
  3. Format as structured markdown
- Returns: Markdown with tweet text, author info, engagement metrics
- Response format field: `"twitter_tweet"`
- Article tweets: Title as heading, preview text, cover image, link to full article
- Regular tweets: Author heading, tweet text with expanded URLs, media attachments
- Quoted tweets rendered as blockquotes
- Both APIs are unauthenticated; syndication API is undocumented but widely used

#### JupyterNotebookFetcher

- Matches `.ipynb` source blob URLs on GitHub and GitLab
- Runs before generic GitHub and GitLab source fetchers
- Renders Markdown, code, raw cells, execution counts, and textual outputs as Markdown
- Omits binary display payloads such as base64-encoded images
- Uses collision-safe Markdown fences and enforces the configured maximum response size
- Response format field: `"jupyter_notebook"`

#### GitHubCodeFetcher

- Matches: `https://github.com/{owner}/{repo}/blob/{ref}/{path}`
- Excludes: Reserved owner paths (settings, issues, pulls, etc.)
- Behavior: Fetches raw source files via GitHub API, detects language from extension, handles base64 decoding, returns metadata for files >1MB or binary
- Response format field: `"github_file"`

#### GitHubIssueFetcher

- Matches: `https://github.com/{owner}/{repo}/issues/{number}` and `https://github.com/{owner}/{repo}/pull/{number}`
- Excludes: Reserved owner paths, non-numeric IDs
- Behavior: Fetches issue/PR metadata, labels, assignees, milestone, and up to 100 comments; PRs include diff stats and merge status
- Response format field: `"github_issue"` or `"github_pull_request"`

#### StackOverflowFetcher

- Matches: `https://{stackoverflow.com|serverfault.com|superuser.com|askubuntu.com|mathoverflow.net|*.stackexchange.com}/questions/{id}`
- Behavior: Fetches question and top 10 answers sorted by votes via Stack Exchange API
- Response format field: `"stackoverflow_qa"`

#### PackageRegistryFetcher

- Matches: `https://pypi.org/project/{name}`, `https://crates.io/crates/{name}`, `https://www.npmjs.com/package/{name}` (including @scope/name)
- Behavior: Fetches package metadata from respective registry APIs
- Response format field: `"package_registry"`

#### WikipediaFetcher

- Matches: `https://{lang}.wikipedia.org/wiki/{title}`
- Behavior: Fetches article summary via MediaWiki REST API and full HTML, converts to markdown
- Response format field: `"wikipedia"`

#### YouTubeFetcher

- Matches watch, Shorts, live, embed and `youtu.be` video URLs; privacy-enhanced `youtube-nocookie.com/embed/{id}` is also supported
- Video IDs allow only ASCII alphanumerics, `_` and `-`; extra path segments and query-injection characters are rejected
- Behavior: Fetches video metadata via oEmbed API and best-effort English captions via the legacy timedtext endpoint
- Response format field: `"youtube_video"`

#### SocialMediaFetcher

- Matches canonical TikTok `@user/video/{id}`, Vimeo `/{id}` and player embed URLs,
  and SoundCloud `/{user}/{track}` and `/{user}/sets/{playlist}` URLs.
- Uses fixed official oEmbed endpoints without credentials; no endpoint discovery.
- Returns provider-supplied title, author, description and thumbnail URL when available; HTML descriptions are converted to Markdown.
  TikTok may return only embed metadata; this produces a platform heading and canonical URL.
- Formats: `tiktok_video`, `vimeo_video`, `soundcloud_track`, `soundcloud_playlist`.
- Always labels output as public metadata only. Does not download media, obtain
  transcripts, execute embed HTML, or fetch returned thumbnail/author URLs.
- Query parameters and userinfo are not sent to the oEmbed provider. Short links,
  profiles, private sharing paths and unsupported routes use the default fetcher.
- Validates the original and fully constructed API URLs against host/port and
  prefix policy; uses the shared bounded transport with DNS pinning and no redirects.
- Preserves non-2xx API status as an error response; invalid/oversized JSON is an
  error, while rendered output is UTF-8 safely capped with size/truncation metadata.
- HEAD requests use HEAD on the oEmbed endpoint and return no body.
- Unit and injected-transport tests cover matching, registration, metadata-only
  responses, policy denial before transport, provider errors, HEAD and size caps.

#### ArXivFetcher

- Matches: `https://arxiv.org/abs/{id}` and `https://arxiv.org/pdf/{id}`
- Behavior: Fetches paper metadata via arXiv Atom XML API
- Response format field: `"arxiv_paper"`

#### IetfRfcFetcher

- Matches canonical RFC URLs on IETF Datatracker, RFC Editor, IETF, and legacy IETF Tools hosts
- Normalizes the RFC number and retrieves the canonical plain-text publication from RFC Editor
- Preserves section numbering, ASCII diagrams, references, and status boilerplate
- Normalizes line endings and enforces the configured response limit
- Response format field: `"ietf_rfc"`

#### CrossrefFetcher

- Matches DOI resolver URLs on `doi.org` and legacy `dx.doi.org`
- Validates and normalizes DOI identifiers, then queries the Crossref works API
- Returns citation metadata, authors, subjects, license, and abstract when available
- Converts JATS/HTML abstracts to Markdown and enforces the configured response limit
- Response format field: `"crossref_work"`

#### PubMedFetcher

- Matches canonical PubMed article URLs and PubMed Central article URLs on NCBI hosts
- PubMed responses use Europe PMC structured metadata and include citation details, authors, abstract, and keywords
- PubMed Central responses use NCBI BioC JSON and preserve full-text section order
- Search pages and malformed identifiers are not matched
- Response format fields: `"pubmed_article"` or `"pmc_article"`

#### HackerNewsFetcher

- Matches: `https://news.ycombinator.com/item?id={id}`
- Behavior: Fetches item via HN Firebase API with top 20 comments and one level of replies
- Response format field: `"hackernews"`

#### RSSFeedFetcher

- Matches: URLs ending with `/feed`, `/rss`, `/atom`, `.rss`, `.xml` variants
- Behavior: Detects RSS 2.0 or Atom 1.0, parses up to 20 entries
- Response format field: `"rss_feed"`

#### DocsSiteFetcher

- Matches: Direct `/llms.txt` or `/llms-full.txt` URLs, or known docs sites (ReadTheDocs, docs.rs, GitBook, etc.)
- Behavior: Direct `/llms.txt` or `/llms-full.txt` URLs fetch that file. Root docs site URLs probe for `llms-full.txt`/`llms.txt` at origin; if not found, fetch the root page. Specific docs page URLs fetch the requested page and convert HTML to markdown.
- Response format field: `"documentation"` or `"markdown"`

### Response Extensions

`FetchResponse.format` values:
- `"markdown"` - HTML converted to markdown
- `"text"` - HTML converted to plain text
- `"raw"` - Original content unchanged
- `"github_repo"` - GitHub repository metadata + README
- `"github_file"` - GitHub source file content
- `"github_issue"` - GitHub issue content
- `"github_pull_request"` - GitHub pull request content
- `"twitter_tweet"` - Twitter/X tweet content with metadata
- `"stackoverflow_qa"` - Stack Overflow Q&A
- `"package_registry"` - Package registry metadata
- `"wikipedia"` - Wikipedia article
- `"youtube_video"` - YouTube video metadata
- `"arxiv_paper"` - arXiv paper metadata
- `"hackernews"` - Hacker News item with comments
- `"rss_feed"` - RSS/Atom feed entries
- `"documentation"` - Documentation site content

### HTTP Transport

All fetchers perform their outbound HTTP exclusively through a pluggable
`HttpTransport` (see `transport.rs`). Specialized fetchers that rewrite a matched
URL to a secondary API URL MUST apply the configured host, port, allow-prefix, and
block-prefix policy to the rewritten URL before handing it to transport. The
transport is a single-hop socket adapter:
it never follows redirects and never performs DNS policy resolution. fetchkit owns
URL validation, DNS policy (resolve-then-check, producing `TransportRequest.pinned_addrs`),
manual per-hop redirect following, specialized-fetcher API subrequest policy
checks, bot-auth signing, and body-size/timeout caps; only the socket-level send
is delegated.

`FetchOptions.transport` selects the implementation (`None` => default
`ReqwestTransport`). reqwest is built with default features off; the default
`reqwest-tls` feature adds rustls (reqwest's default provider), HTTP/2, system
proxy discovery, and gzip/brotli/deflate decoding for `ReqwestTransport`.
`ReqwestTransport` builds a fresh client per request but shares one process-wide
rustls config (same provider and platform verifier reqwest would pick, resumption
off), so system root certificates are loaded once rather than per request.
Embedders that supply their own transport (bashkit: ring-only rustls) disable
default features so fetchkit adds no second TLS stack or aws-lc-sys. A host application can supply its own transport to route
fetchkit through a dedicated egress boundary without weakening any security policy.
When `pinned_addrs` is non-empty a transport MUST connect only to those addresses
(TM-SSRF-001, TM-SSRF-005).

Hosts that consume fetchkit through the `Tool` surface inject the transport with
`ToolBuilder::transport(Arc<dyn HttpTransport>)`; every Tool execution path
(`execute`, `execute_with_status`, `execute_with_saver`, JSON `execution`/service)
honors it, so the host keeps Tool's description/schema/llmtxt and FetchOptions
assembly while owning egress.

### Browser-Rendered Fetching

Browser-rendered fetching is optional and MUST NOT be enabled by default.
It is a fetcher/render-backend concern, not an `HttpTransport` concern:
rendering needs page lifecycle, JavaScript execution, subresource policy,
DOM snapshotting, and wait strategy, while `HttpTransport` remains a
single-hop socket adapter.

The first lightweight rendered mode MUST be exposed explicitly behind a
Cargo feature named `render-rakers`. It may use the rakers-style approach:
parse HTML, execute JavaScript in a lightweight runtime with a partial DOM,
serialize the post-execution DOM, then pass that HTML through the existing
markdown/text conversion path.

`render-rakers` requirements:
- Disabled unless the `render-rakers` Cargo feature is enabled.
- Not part of default features.
- Documented as partial browser rendering, not a full browser engine.
- Best-effort for SPAs and client-rendered docs; no guarantee for pages that
  require real layout, WebGL, service workers, browser fingerprinting, or a
  complete DOM/CSS engine.
- Must honor fetchkit URL validation, allow/block lists, DNS policy, proxy
  policy, timeout policy, and body-size limits for the initial page.
- Must re-apply the configured body-size limit to rendered HTML before
  metadata extraction, boilerplate stripping, or markdown/text conversion.
- Must not let the rakers runtime bypass fetchkit egress policy. Until
  subresource fetches can be routed through fetchkit policy, rakers-initiated
  external script, fetch, and XHR requests must be denied.
- Must expose an explicit request/config switch; enabling the Cargo feature
  only makes the backend available and does not change default fetch behavior.

Future real-browser rendering MUST be a separate backend and feature flag, for
example `render-servo`. Servo support must not reuse the `render-rakers` feature
because it has different dependency, fidelity, security, and platform tradeoffs.

### Configuration

Fetchers receive `FetchOptions` for:
- `user_agent` - Custom User-Agent string
- `allow_prefixes` - URL prefix allow list
- `block_prefixes` - URL prefix block list
- `enable_markdown` - Enable markdown conversion
- `enable_text` - Enable text conversion
- `enable_save_to_file` - Enable file saving support
- `dns_policy` - DNS resolution policy for SSRF prevention (default: block private IPs)
- `max_body_size` - Maximum response body size after decompression
  (default: 10 MB)
- `respect_proxy_env` - Whether to honor `HTTP_PROXY`/`HTTPS_PROXY`/`NO_PROXY`
  from the process environment (default: disabled)

Fetchers that derive secondary outbound URLs from a matched page URL must apply
the same configured URL policy (`allow_prefixes`, `block_prefixes`,
`blocked_hosts`, and `allowed_ports`) to each derived URL before sending it.

### Extensibility

Design supports hundreds of fetchers by:
- Each fetcher in separate file under `fetchers/` module
- Simple registration pattern via `registry.register()`
- No compile-time limit on fetcher count
- Priority determined by registration order

### Error Handling

- Fetcher errors bubble up as `FetchError`
- If specialized fetcher fails, does NOT fall back to default (explicit failure)
- `FetchError::FetcherError(String)` for fetcher-specific errors
- GitHub API errors return response with error field set

### SSRF Protection

Both built-in fetchers integrate resolve-then-check DNS validation:
- Resolve hostname to IP before connecting
- Validate IP against blocked ranges (private, loopback, link-local, etc.)
- Pin validated IP via `reqwest::ClientBuilder::resolve()` to prevent DNS rebinding
- Enabled by default via `DnsPolicy::default()` (blocks private IPs)
- Ignore ambient proxy env by default so shared runtimes do not silently route
  traffic through operator-provided proxies unless explicitly enabled
- See the [Threat Model](../security/threat-model.md) for threat IDs: TM-SSRF-001 through TM-SSRF-010.

## Module Structure

```
crates/fetchkit/src/
├── content.rs           # ContentProcessor trait, registry, HTML processor
├── documents/           # DocumentProcessor, DocumentConverter chain and config
│   ├── mod.rs           # formats, detection, chain, DocumentConversion
│   ├── settings.rs      # string settings for CLI, MCP, Python
│   ├── pdf_inspector.rs # local PDF converter (docs-pdf)
│   ├── markkit.rs       # local DOCX/spreadsheet converter via markkit (docs-markkit)
│   ├── office.rs        # deprecated DOCX/PPTX/spreadsheet converter (docs-office)
│   ├── remote.rs        # ConverterClient, multipart, SecretString
│   ├── cloudflare.rs    # Cloudflare toMarkdown converter (docs-cloudflare)
│   └── http.rs          # generic HTTP converter (docs-http)
├── dns.rs               # DnsPolicy - SSRF prevention via resolve-then-check
├── file_saver.rs        # FileSaver trait, LocalFileSaver, SaveResult, FileSaveError
├── fetchers/
│   ├── mod.rs           # Fetcher trait, FetcherRegistry
│   ├── arxiv.rs         # ArXivFetcher
│   ├── default.rs       # DefaultFetcher (with binary-aware fetch_to_file override)
│   ├── docs_site.rs     # DocsSiteFetcher
│   ├── github_code.rs   # GitHubCodeFetcher
│   ├── github_issue.rs  # GitHubIssueFetcher
│   ├── github_repo.rs   # GitHubRepoFetcher
│   ├── hackernews.rs    # HackerNewsFetcher
│   ├── package_registry.rs # PackageRegistryFetcher
│   ├── rss_feed.rs      # RSSFeedFetcher
│   ├── stackoverflow.rs # StackOverflowFetcher
│   ├── twitter.rs       # TwitterFetcher
│   ├── wikipedia.rs     # WikipediaFetcher
│   └── youtube.rs       # YouTubeFetcher
```

## API

```rust
// Fetcher trait
#[async_trait]
pub trait Fetcher: Send + Sync {
    fn name(&self) -> &'static str;
    fn matches(&self, url: &Url) -> bool;
    async fn fetch(&self, request: &FetchRequest, options: &FetchOptions)
        -> Result<FetchResponse, FetchError>;
    async fn fetch_to_file(&self, request: &FetchRequest, options: &FetchOptions,
        saver: &dyn FileSaver) -> Result<FetchResponse, FetchError>;
        // Default: delegates to fetch(), then saves content through saver
}

// Registry
pub struct FetcherRegistry {
    fetchers: Vec<Box<dyn Fetcher>>,
}

impl FetcherRegistry {
    pub fn new() -> Self;           // Empty registry
    pub fn with_defaults() -> Self; // Pre-populated with built-in fetchers
    pub fn register(&mut self, fetcher: Box<dyn Fetcher>);
    pub async fn fetch(&self, request: FetchRequest, options: FetchOptions)
        -> Result<FetchResponse, FetchError>;
    pub async fn fetch_to_file(&self, request: FetchRequest, options: FetchOptions,
        saver: &dyn FileSaver) -> Result<FetchResponse, FetchError>;
}

// Convenience functions
pub async fn fetch(req: FetchRequest) -> Result<FetchResponse, FetchError>;
pub async fn fetch_with_options(req: FetchRequest, options: FetchOptions)
    -> Result<FetchResponse, FetchError>;
```

Built-in fetchers normalize `FetchRequest::url` before parsing, so direct calls to
`Fetcher::fetch` accept the same URL forms as the registry and tool surfaces:
explicit `http://`, explicit `https://`, or bare domain URLs normalized to
`https://`.

## Testing

### Unit Tests
- Per-fetcher tests with mocked HTTP (wiremock)
- URL matching logic tests
- Response parsing tests

### Integration Tests
- Registry dispatch tests
- End-to-end fetch tests with mock server

### Example-based Tests
Run with: `cargo run -p fetchkit --example fetch_urls`

Tests real URLs:
- Simple HTML pages (example.com)
- JSON endpoints (httpbin.org)
- GitHub repositories
- Raw file content

## Adding a New Fetcher

1. Create `crates/fetchkit/src/fetchers/{name}.rs`
2. Implement `Fetcher` trait
3. Add `mod {name};` and `pub use {name}::*;` to `mod.rs`
4. Register in `FetcherRegistry::with_defaults()` (before DefaultFetcher)
5. Add test cases to `examples/fetch_urls.rs`

## See also

- [Fetchkit Tool Contract](tool-contract.md) — shared request, response, and policy behavior
- [Threat Model](../security/threat-model.md) — network and SSRF requirements applied to every fetcher
