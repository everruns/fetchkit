---
type: Interface Contract
title: Fetchkit Tool Contract
description: Public library, CLI, MCP, and Python behavior for fetching and converting web content.
tags:
  - fetchkit
  - api
  - fetching
---

# Decisions:
# - Contract mirrors current Fetchkit tool behavior (no new features) unless noted below.
# - Rust is the source of truth: library + CLI + MCP server + Python bindings.
# - HTML conversion is built-in (no external HTML conversion deps).
# - `FetchRequest` and `FetchResponse` are defined in this crate (no external dependency).

# Fetchkit Tool Contract

## Abstract

Define a standalone Rust crate named `fetchkit` that implements the existing Fetchkit tool
behavior: fetch URL content, optional HTML and document conversion, strict timeouts, and
metadata-only responses for unsupported binary content. The crate also ships a CLI, an MCP
server, and Python bindings that expose the same tool contract.

## Requirements

### Scope

- Product name in prose, generated user-facing text, and new API identifiers is
  `Fetchkit`, not `FetchKit`. Existing `FetchKit` identifiers may remain only as
  deprecated compatibility shims with warnings.
- Provide a reusable library API and a CLI wrapper.
- Provide an MCP server exposing the tool.
- Provide Python bindings that expose the same tool contract.
- No JS execution, no cookies, no auth. Crawl support is bounded same-origin
  discovery only.

### Library

#### Tool Contract

The library defines a tool contract that can be exposed via CLI, MCP, and Python bindings.

- Input schema (args schema): JSON schema equivalent of `FetchRequest`.
- Output schema: JSON schema equivalent of `FetchResponse`.
- Schemas are derived programmatically at runtime and reflect tool builder options
  (disabled options are omitted).
- Async executor: accepts input and produces output.
- Executor streams status updates during fetch/conversion.
- Status protocol is generic and includes estimated completion percentage and ETA.
- Status should be available as a class/object so it can be streamed and also queried.
- Executor can be canceled (Rust-only for now).
- `description`: description applicable for tool execution.
- `system_prompt`: empty string for this tool.
- `docs` / `llmtxt`: full description with examples on how to use the tool.

#### Tool Builder

Provide a builder to configure tool options, including:
- Support for `as_markdown` argument.
- Support allow/block list of URL prefixes.
- Support enabling/disabling request options (feature gating).
- Support User-Agent override (e.g., `user_agent`).
- Support `block_private_ips(bool)` for SSRF prevention (default: `true`).
- Support `max_body_size(usize)` for bounded response bodies.
- Support `max_body_size(usize)` for bounded response bodies.
- Support `respect_proxy_env(bool)` to opt in to `HTTP_PROXY` / `HTTPS_PROXY` / `NO_PROXY`
  (default: `false`).
- Support port allow-listing via repeated `allow_port(u16)` calls.
- Support hostname blocking before DNS via exact host rules and suffix rules.
- Support `same_host_redirects_only(bool)` for stricter redirect handling.
- Support `hardened()` preset for production-facing data plane deployments.
- Support `enable_save_to_file(bool)` for file download (default: `false`).
  When enabled, adds `save_to_file` to input schema and `saved_path`/`bytes_written` to output.
  Requires a `FileSaver` implementation at execution time.

#### Types

- `FetchRequest`
  - `url: String` (required; explicit `http://` and `https://` are accepted as-is;
    bare domain URLs such as `example.com/docs` are normalized to `https://example.com/docs`)
  - `method: HttpMethod` (optional, default GET)
  - `as_markdown: bool` (optional, feature-gated)
  - `as_text: bool` (optional, feature-gated)
  - `save_to_file: Option<String>` (optional, feature-gated via `enable_save_to_file`;
    when present, must contain at least one non-whitespace character)
  - `content_focus: Option<String>` controls extraction before HTML conversion:
    - unset means `"agent"` for Markdown/text output and `"full"` for raw HTML
      (unknown values mean `"full"`); chosen from the WCXB benchmark, where agent
      scores F1 0.656 vs full 0.497 ([Benchmarks](../operations/benchmarks.md))
    - `"full"` returns everything
    - `"main"` strips semantic boilerplate; a `<main>`/`<article>` holding under a
      quarter of the page's non-boilerplate words is ignored (one card or teaser)
    - `"readable"` selects the densest article-like content block, falling back to `"main"`
      when that block holds under a quarter of the page's non-boilerplate words
    - `"agent"` selects the best low-noise strategy for AI agents, currently readable-first then `"main"`
  - `if_none_match: Option<String>` (sets `If-None-Match` for conditional requests)
  - `if_modified_since: Option<String>` (sets `If-Modified-Since` for conditional requests)
  - `crawl: Option<bool>` enables bounded same-origin discovery after fetching the seed URL
  - `max_pages: Option<usize>` caps crawl discovery, including the seed page (default 5, max 20)
- `HttpMethod` enum: `Get`, `Head`
  - Case-insensitive parser accepts only GET/HEAD.
- `FetchResponse`
  - `url: String`
  - `status_code: u16`
  - `content_type: Option<String>`
  - `size: Option<u64>` (see Size rules)
  - `last_modified: Option<String>`
  - `etag: Option<String>` (ETag header value; useful for conditional requests)
  - `filename: Option<String>`
  - `format: Option<String>` ("markdown" | "text" | "raw"; omitted for HEAD/binary)
  - `content: Option<String>` (omitted for HEAD/binary)
  - `truncated: Option<bool>` (omitted for HEAD/binary)
  - `method: Option<String>` (set to "HEAD" for HEAD)
  - `error: Option<String>` (binary content only)
  - `saved_path: Option<String>` (set when save_to_file succeeds)
  - `bytes_written: Option<u64>` (set when save_to_file succeeds)
  - `metadata: Option<PageMetadata>` (structured page metadata; populated for HTML)
  - `quality: Option<PageQuality>` (agent-facing quality score, warnings, link density,
    extraction method, and suggested next action)
  - `crawl: Option<CrawlResult>` (bounded same-origin discovery result)
  - `word_count: Option<u64>` (word count of final content)
  - `redirect_chain: Vec<String>` (URLs followed during redirects; empty if none)
  - `is_paywall: Option<bool>` (heuristic paywall signal; not guaranteed)
  - `retry_after_seconds: Option<u64>` (a 429/503 `Retry-After` fetchkit did not wait out)
- `PageMetadata`
  - `title: Option<String>` (from `<title>` or `og:title`)
  - `description: Option<String>` (from `<meta name="description">` or `og:description`)
  - `language: Option<String>` (from `<html lang="...">`)
  - `canonical_url: Option<String>` (from `<link rel="canonical">`)
  - `author: Option<String>` (from `<meta name="author">`)
  - `published_date: Option<String>` (from `article:published_time` or `<time>`)
  - `modified_date: Option<String>` (from `article:modified_time`)
  - `links: Vec<PageLink>` (extracted anchors with text + href)
  - `headings: Vec<String>` (outline like `["# Title", "## Section 1"]`)
  - `extraction_method: Option<String>` (`"full"`, `"main"`, `"readable"`,
    `"readable_fallback_main"`, `"agent_readable"`, `"agent_main"`, `"native_markdown"`,
    `"native_text"`, or `"raw"`)
  - `site_name: Option<String>` (`og:site_name`, JSON-LD `publisher.name` or `WebSite.name`)
  - `image: Option<String>` (`og:image`, `twitter:image`, JSON-LD `image`)
  - `favicon: Option<String>` (`<link rel="icon">`, `shortcut icon`, `apple-touch-icon`)
  - `keywords: Vec<String>` (`<meta name="keywords">` or JSON-LD `keywords`; max 32)
  - `page_type: Option<String>` (`og:type` or the main JSON-LD `@type`)
  - `json_ld: Vec<Value>` (`application/ld+json` blocks: at most 8 parsed, 64 KiB each, 16 KiB
    kept). The main JSON-LD item (first that isn't `WebSite`/`Organization`/breadcrumbs)
    fills title, description, author, dates, image, site name and keywords only where the
    HTML left them empty.
- `PageQuality`
  - `score: f32` (0.0 poor to 1.0 good)
  - `warnings: Vec<String>` (machine-readable labels such as `low_content`, `truncated`,
    `too_many_links`, `possible_login_wall`, `possible_consent_wall`, `possible_paywall`,
    `javascript_required`, `http_error`, or `binary_content`)
  - `link_density: Option<f32>` (approximate markdown link count divided by word count)
  - `extraction_method: Option<String>` (mirrors returned extraction method for convenience)
  - `suggested_next_action: Option<String>` (agent hint such as
    `retry_with_browser_rendering`, `authenticate_or_use_browser`,
    `try_alternate_source`, `retry_with_larger_limit_or_narrower_scope`,
    `retry_with_agent_focus_or_crawl`, `check_url_or_retry_later`, or `use_save_to_file`)
- `CrawlResult`
  - `seed_url: String`
  - `max_pages: usize`
  - `pages: Vec<CrawlPage>` in discovery order
  - `truncated: Option<bool>` when more candidates existed than the page budget allowed
- `CrawlPage`
  - `url: String`
  - `status_code: Option<u16>`
  - `title: Option<String>`
  - `description: Option<String>`
  - `content_type: Option<String>`
  - `word_count: Option<u64>`
  - `quality_score: Option<f32>`
  - `error: Option<String>`
- `FetchError` enum
  - Missing url
  - Invalid url scheme
  - Invalid method
  - Blocked URL (prefix list or DNS policy)
  - Client build failure
  - Request error (timeout/connect/other)
  - Save error (file save failure)
  - Saver not available (save_to_file requested but feature disabled or no saver)
- `ToolStatus` (or equivalent)
  - `phase: String` (generic label, e.g., "validate", "connect", "fetch", "convert")
  - `message: Option<String>`
  - `percent_complete: Option<f32>`
  - `eta_ms: Option<u64>`

#### Function

- `async fn fetch(req: FetchRequest) -> Result<FetchResponse, FetchError>`
  - Used by the tool executor implementation.

### CLI

- Command: `fk` (primary). `fetchkit` is the same program under the product name;
  `cargo install fetchkit-cli` and the Homebrew formula (`everruns/tap/fetchkit`)
  install both. Usage text follows argv[0]; `--version` prints `fetchkit X.Y.Z`.
- CLI provides a convenient interface optimized for LLM consumption.
- The CLI is a library: `fetchkit_cli::run(args, &dyn CliHost) -> i32` (crate
  `fetchkit-cli`, lib name `fetchkit_cli`). The binary is a thin wrapper over
  `run` with `NativeHost`. Embedders (bashkit's `fetchkit` builtin) call the same
  `run` with their own host, so flags, help, version, errors, output, and exit
  codes are identical everywhere.
- `CliHost` owns every process-level effect: stdout/stderr, env lookups
  (`CLOUDFLARE_*`), MCP stdio (`serve_mcp`, refused by default), and egress policy
  (`configure_tool`, e.g. a custom `HttpTransport`). `run` never exits the process,
  prints directly, or reads `std::env`.
- Hosts may refuse flags via `CliHost::refuse(HostFeature)`: `--allow-env-proxy`,
  `--render-rakers`, `--bot-auth-key`/`--bot-auth-agent`,
  `--allow-remote-conversion`. Refused flags still parse and show in help; the
  command fails before any request with `Error: <flag> <reason>` and exit 1.
- Exit codes: 0 success / `--help` / `--version` / broken stdout pipe; 1 runtime
  error or refused flag; 2 usage error (clap).
- clap is built with default features off (no color, no suggestions), matching
  bashkit's clap set so feature unification does not change either side's output.
- Subcommands:
  - `fetch <URL>` - Fetch URL and convert to markdown
  - `mcp` - Run as MCP server over stdio
- Fetch subcommand options:
  - `<URL>` (positional, required)
  - `--output <md|json>` / `-o` (optional, default `md`)
  - `--user-agent <UA>` (optional, overrides default User-Agent)
  - `--hardened` (optional, applies the hardened outbound policy profile)
  - `--allow-env-proxy` (optional, opt in to `HTTP_PROXY` / `HTTPS_PROXY` / `NO_PROXY`)
  - `--content-focus <full|main|readable|agent>` (optional, extraction focus)
  - `--crawl` (optional, bounded same-origin discovery)
  - `--max-pages <N>` (optional, crawl page cap, default 5, max 20)
  - `--help` (standard help)
- MCP subcommand options:
  - `--hardened` (optional, applies the hardened outbound policy profile)
  - `--allow-env-proxy` (optional, opt in to `HTTP_PROXY` / `HTTPS_PROXY` / `NO_PROXY`)
- Global options:
  - `--llmtxt` (full help with examples and tool details)
  - `--help` (standard help)
- Output format (default `md`):
  - Markdown with YAML frontmatter containing metadata
  - Frontmatter fields: `url`, `status_code`, `source_content_type`, `source_size`,
    `last_modified`, `filename`, `truncated`, `quality_score`, `quality_warnings`,
    `extraction_method`, `suggested_next_action`, `crawl_pages`, `crawl_truncated`
  - Content follows frontmatter (markdown-converted HTML or error message)
  - When `crawl` is present, append a `Crawl Discovery` markdown list after content
- Output format (`json`):
  - JSON-serialized `FetchResponse` to stdout
- Exit code: non-zero for `FetchError`.
- `--llmtxt` outputs the tool `docs/llmtxt` content and exits.

### MCP Server

- Expose a single `web_fetch` tool over MCP.
- Input schema: derived from `FetchRequest` via tool builder (disabled options omitted).
- Output: Markdown with YAML frontmatter (same format as CLI `--output md`).
- Tool description: "Fetch URL content as text or markdown, including text-based PDFs and Office documents; return metadata for unsupported binary responses or save bytes to file."

### Python Bindings

- Provide a Python package that exposes the tool contract.
- Bindings should surface the same input/output schema and errors.

### Request Validation

- `url` is required.
- Explicit `http://` and `https://` URLs are allowed. Bare domain URLs are
  accepted and normalized to `https://` before validation and fetch.
- Invalid URL: `Invalid URL: must be http://, https://, or a bare domain URL`.
- Invalid method: `Invalid method: must be GET or HEAD`.
- Allow/block list prefixes (if configured) are applied before fetch.
  - If allow list is non-empty, URL must match at least one allow prefix.
  - If block list matches, request is denied even if allow list matches.
  - Matching is URL-aware: scheme and host are normalized, trailing dots are ignored,
    path matches respect segment boundaries, and an explicit prefix port must match.
    If the prefix omits a port, any port on the same scheme+host matches.
- Exact host and hostname suffix block rules (if configured) are applied before DNS resolution.
- If one or more allowed ports are configured, the URL port must match one of them.

### Crawl Discovery

- Crawl discovery is opt-in via `crawl: true` or CLI `--crawl`.
- Fetchkit first fetches the seed URL normally, then inspects extracted page links.
- Only same-origin HTTP(S) links are eligible: same scheme, normalized host, and port.
- Obvious static assets (`.js`, `.css`, images, PDFs, archives) are skipped.
- `max_pages` includes the seed page, defaults to 5, and is clamped to 20.
- Each discovered page is fetched with markdown conversion and `content_focus="agent"`.
- Fetch errors for discovered pages are captured in that page's `error`; they do not fail
  the whole crawl when the seed fetch succeeded.
- URL allow/block lists, host/port policy, DNS policy, redirect validation, body caps, and
  timeout behavior apply to every discovered page.

### Custom Request Headers

- `headers` (request field, tool argument, CLI `-H/--header 'Name: value'`, Python
  `headers=`): at most 32; names are tokens up to 128 bytes, values up to 8 KiB without
  control characters (tab allowed). `Host`, `Content-Length`, `Transfer-Encoding`,
  hop-by-hop, `Expect`, proxy and bot-auth signature headers are refused with
  `InvalidHeader` before any request. A custom `User-Agent`/`Accept` replaces fetchkit's.
- Sent on the first origin only: a redirect to another origin keeps just `User-Agent`,
  `Accept` and `Accept-Language` (bot-auth is re-signed per hop).
- Only the default HTTP fetcher sends them; specialized fetchers build their own requests.
  `crawl` pages carry them; `map` requests don't.

### Several URLs (CLI)

- `fk fetch URL...` or `--urls-file FILE`: concurrent (`--concurrency`, default 5,
  max 20), printed in input order; `-o json` gives JSON lines; a failed URL prints its
  error (frontmatter or `{"url","error"}`), the rest continue, exit code 1. Library:
  `batch_fetch_with_options`.

### Site Map

- `fetchkit::map::map_with_options`, `Tool::map`, CLI `fetchkit map`, and the tool's
  `map: true` (+ `map_limit` default 100 / max 500, `map_search`) list a site's URLs without
  fetching its pages.
- The start page is fetched first; when it redirects to another host (`www.` to apex), that
  host is mapped. Order: start URL, sitemaps, `/llms.txt` links, start-page links.
- Sitemaps: `Sitemap:` lines of robots.txt, else `/sitemap.xml`; indexes followed; gzip and
  plain-text sitemaps read; at most 20 files of 10 MiB. A sitemap on another host is read
  only over https; every request passes URL/DNS policy.
- Scope: same host (`include_subdomains` adds subdomains), http(s), no userinfo, no static
  assets; `include_paths` / `exclude_paths` are regexes on the path (32 each, 1 MiB compiled);
  `search` is a case-insensitive substring of URL or link title.
- robots.txt (RFC 9309, `fetchkit::robots`) rules for the User-Agent's product token
  (`fetchkit` by default) apply unless `ignore_robots`; `Crawl-delay` is returned.
- URLs dedupe without fragment and trailing slash; at most 50,000 URLs are read and
  `limit` (default 100, max 5000) returned, with `truncated` when more matched.

### Site Crawl

- `fetchkit::site_crawl::crawl_site`, `Tool::crawl_site`, CLI `fetchkit crawl`. Not exposed
  to agents: the tool's `crawl: true` stays the bounded discovery above.
- Breadth first from the start page (adopting the host it redirects to), within the map
  scope (host or subdomains, path regexes, robots.txt). Sitemap URLs join at depth 1;
  `sitemap: only` follows no links. Defaults: limit 100 (max 50,000), depth 3 (max 64),
  concurrency 4 (max 16), page focus `agent`, Markdown.
- Politeness: `delay` (max 60 s) and robots.txt `Crawl-delay` (capped 30 s, ignored with
  `ignore_robots`) space request starts. A page whose `Retry-After` exceeds
  `max_retry_wait` pauses the crawl (max 60 s) and is retried once.
- A page redirecting out of scope or onto a crawled page is skipped. Fetch errors and
  4xx/5xx pages are reported as pages. A callback error stops the crawl.
- Pages stream to the callback; resume by passing earlier pages (URL, depth, in-scope
  links) back as `ResumedPage`s.
- CLI `--out DIR`: `DIR/<host>/<path>.md` (directory paths `index.md`, query as hash
  suffix) plus the journal `DIR/.fetchkit-crawl.jsonl`; reusing a directory needs
  `--resume`. Files go through `CliHost::{read_file,write_file,append_file}`; hosts
  without files refuse. Without `--out`: Markdown documents or `-o json` lines on stdout.

### SSRF Prevention (DNS Policy)

By default, Fetchkit blocks connections to private/reserved IP ranges:
- Resolves hostnames to IP addresses before connecting (resolve-then-check).
- Validates resolved IPs against blocked ranges (loopback, private, link-local,
  cloud metadata, carrier-grade NAT, documentation, benchmarking, multicast, broadcast).
- Handles IPv6-mapped IPv4 addresses via canonicalization.
- Pins validated IP via `reqwest::ClientBuilder::resolve()` to prevent DNS rebinding.
- Blocked by default; opt out via `ToolBuilder::block_private_ips(false)`.
- See the [Threat Model](../security/threat-model.md) for full threat analysis.

### HTTP Behavior

- User-Agent: configurable via tool builder or CLI/MCP/Python options
  (default `Everruns Fetchkit/1.0`).
- Ambient proxy environment variables are ignored by default.
  - Opt in via `ToolBuilder::respect_proxy_env(true)` or CLI `--allow-env-proxy`.
- Accept header:
  - Markdown: `text/markdown, text/html;q=0.9, text/plain;q=0.8, */*;q=0.7`, so sites
    that serve Markdown on request (Markdown for Agents) return it instead of HTML
  - Text: `text/html, text/plain, */*;q=0.8`
  - Raw: `*/*`
- HEAD requests use HTTP HEAD method, return metadata only.
- Redirects:
  - Follow at most 10 hops.
  - Each hop is resolved and validated independently against the DNS policy.
  - Each hop is also validated against configured host and port restrictions.
  - Redirects to non-HTTP(S) schemes are rejected.
  - Optional hardened mode restricts redirects to the original host only.

### Timeouts

- First-byte timeout (connect + first response byte): 1s.
- Body timeout: 30s total.
- Maximum response body size: 10 MB by default; configurable via `max_body_size`.
- On body timeout:
  - Return partial body
  - Set `truncated: true`
  - Append truncation marker to content
- On body size limit:
  - Return partial body
  - Set `truncated: true`
  - Append truncation marker to content

### Response Rules

#### Status Handling

- Always return `status_code` when HTTP response received.
- 4xx/5xx are success responses (not tool errors).
- Markdown fetches that get a 4xx (except 401/407/429) to `Accept: text/markdown` are
  asked once more with the HTML Accept; the second answer is returned.
- 429/503 with `Retry-After` (seconds or HTTP-date, counted from the response `Date`)
  within `max_retry_wait` (default 10 s, `Duration::ZERO` disables) is slept and asked
  once more. A longer wait is not slept: `retry_after_seconds` is set on the response.
  Without `Retry-After` nothing is retried.

#### HTML-to-Markdown

- HTML extraction and conversion runs through the built-in `HtmlProcessor` after
  retrieval limits and optional rendering. The processor accepts `full`, `main`,
  `readable`, and `agent` content focus and delegates Markdown serialization to
  `BuiltinHtmlToMarkdownConverter` by default.
- Fetched HTML converted to markdown resolves relative anchor `href` and image `src`
  values against the final response URL after redirects.
- Fragment-only links (`#section`) and non-HTTP navigation schemes such as `mailto:`,
  `tel:`, and `data:` are left unchanged.
- Code block language hints from `<pre class="language-...">` or `<pre class="lang-...">`
  are preserved in fenced markdown when present.

#### Binary Content

- Detect binary by Content-Type prefix:
  - `image/`, `audio/`, `video/`, `application/octet-stream`, `application/pdf`, `application/x-pdf`,
    `application/zip`, `application/gzip`, `application/x-tar`, `application/x-rar`,
    `application/x-7z`, `application/vnd.ms-`, `application/vnd.openxmlformats`,
    `application/vnd.oasis.opendocument`, `application/msword`, `application/epub+zip`, `font/`.
- When `as_markdown` is requested, a matching registered content processor runs
  on the bounded response body before the generic binary response is returned.
  Custom processors (`ToolBuilder::content_processor`) run before the built-ins.
- The built-in `DocumentProcessor` converts documents through the configured
  converter chain (see [Fetcher System](fetchers.md)):
  - Detects the format from Content-Type, or from the URL extension for missing or
    generic binary types, and confirms it by magic bytes after download.
  - Downloads up to `max_document_bytes` (25 MB default); output honors
    `max_body_size`. Partial inputs are never converted.
  - Default converters (`docs-pdf`, `docs-markkit`): `pdf-inspector` for text PDFs
    (`pdf_inspector`; OCR-only pages produce `pdf_requires_ocr` and `use_ocr`) and
    `markkit` for DOCX/XLSX/XLSM/XLS/ODS (`markkit_docx`, `markkit_xlsx`,
    `markkit_xls`, `markkit_ods`; Word headings, lists and tables with the title
    from core properties or the Title style; one table per visible sheet capped at
    10,000 rows and 256 columns by default, warnings `truncated_sheet`,
    `hidden_sheet_skipped`, `sheet_error`). PPTX and XLSB are not converted by
    default.
  - Deprecated `office` converter (`docs-office`, off by default; fallback after
    `markkit` when enabled): DOCX/PPTX/XLSX/XLSM/XLSB/XLS/ODS (`office_docx`,
    `office_pptx`, `office_spreadsheet`; one `## Slide N: title` per slide; sheets
    capped at 1,000 rows and 50 columns with `sheet_truncated`; each rendered
    table has a 10 MiB conversion ceiling).
  - Both local DOCX backends reject tables above 1,000 rows, 50 columns or
    50,000 padded cells before rendering. markkit's admission also counts source
    cells, merged-cell spans and nested tables across an XML part. The deprecated
    Office backend additionally admits all DOCX Markdown into a 10 MiB buffer
    before allocation; a smaller response cap is still applied afterwards.
    Exceeding these limits yields a converter failure and normal chain fallthrough.
  - Remote converters (`cloudflare` -> `cloudflare_tomarkdown`, `HttpConverter`) run
    only when remote conversion is allowed and never under `hardened()`.
  - Converter fallthrough adds `fallback_converter`; quality score is 1.0 clean,
    0.8 with warnings, 0.6 with OCR or encoding issues, 0.0 without text.
- Configuration surfaces: `ToolBuilder::document_conversion`, CLI/MCP
  `--convert`, `--converter`, `--allow-remote-conversion`, `--max-document-bytes`
  (Cloudflare credentials from `CLOUDFLARE_ACCOUNT_ID` / `CLOUDFLARE_API_TOKEN`),
  Python `document_formats`, `converters`, `allow_remote_conversion`,
  `max_document_bytes`, `cloudflare_account_id`, `cloudflare_api_token`.
- `DocumentConversionSettings::Debug` redacts a present Cloudflare token in compact
  and pretty output, including clones and settings retained after `build()`, with
  every backend feature configuration. Other settings remain visible; absent tokens
  are `None`. The public token field remains `Option<String>`: explicit field
  access/formatting is not redacted, and building does not clear it.
- For binary without a matching processor:
  - Return metadata (`content_type`, `size`, `filename`, `last_modified`)
  - Include `error: "Binary content is not supported. Only textual content (HTML, text, JSON, etc.) can be fetched."`,
    followed by `"<FORMAT> conversion is not enabled in this fetchkit configuration; enable a document converter to convert it."`
    when a document format was recognised
  - Omit `content`, `format`, `truncated`

#### HEAD

- Return metadata only.
- Include `method: "HEAD"`.
- Omit `content`, `format`, `truncated`.

#### Save to File

When `save_to_file` is set on the request:
- Empty and whitespace-only destinations are rejected.
- `FileSaver::validate_path` runs before any HTTP request or body download.
- Binary content is NOT rejected (accepted for file saves).
- Raw bytes are saved via the `FileSaver` trait implementation.
- Response includes `saved_path` and `bytes_written` instead of `content`.
- `content` is omitted (no inline content when saving).
- The `FileSaver` trait provides path validation (traversal prevention) and async save.
- `LocalFileSaver` is the built-in implementation for CLI/local use:
  - Resolves paths relative to a configurable base directory.
  - Rejects the configured base directory, root-like paths, and existing directories as destinations.
  - Rejects path traversal via lexical normalization and save-time symlink checks.
  - Creates parent directories as needed.

#### Size

- For binary: `size` from `Content-Length` if present.
- For text/HTML: `size` equals bytes read from body stream (before conversion).
- If body truncation happens, `size` equals the captured byte count after limits are applied.

#### Filename

- Prefer `Content-Disposition` `filename=` (quoted or unquoted).
- Fallback to last URL path segment if it contains `.`.

#### HTML Detection

Content is HTML if:
- `Content-Type` contains `text/html` or `application/xhtml`, OR
- Body starts with `<!DOCTYPE` or `<html`.

#### Include / Exclude Selectors

`include_selectors` / `exclude_selectors` (CLI `--include-selector` / `--exclude-selector`,
repeatable) shape the HTML before `content_focus` and conversion (`fetchkit::select`):
- Subset: type, `*`, `#id`, `.class`, `[attr]`, `[attr=|~=|^=|$=|*=v]`, descendant and `>`
  combinators, `,` lists. Pseudo-classes and sibling combinators are rejected.
- Invalid selectors fail with `InvalidSelector` before any request (tool: user error).
- Include keeps only matching elements (outermost match, newline-joined); exclude drops
  matching elements, also inside included ones. Include that matches nothing returns empty content.
- Metadata (title, JSON-LD, headings) is still read from the whole page.
- Applies to HTML handled by the default fetcher and crawl pages; specialized fetchers
  (Wikipedia, GitHub, ...) and native Markdown responses ignore selectors.
- Limits: 32 selectors per list, 256 chars each, 8 compounds; combinators look at the nearest
  256 ancestors, keeping the pass linear.
#### Text Decoding

Text bodies are decoded by the WHATWG sniffing order (`fetchkit::charset`): byte order
mark, `charset` of `Content-Type`, `<meta charset>` / `<meta http-equiv>` /
`<?xml encoding?>` in the first 4 KiB, UTF-8 when the bytes are valid UTF-8, else
windows-1252. Invalid sequences become U+FFFD; decoding never fails.

### Format Conversion

- `as_markdown` takes precedence over `as_text`.
- If HTML:
  - `as_markdown` -> `format: "markdown"`, convert HTML to markdown
  - `as_text` -> `format: "text"`, strip to plain text
- If not HTML:
  - Always `format: "raw"` and return raw body, even if flags set.

### HTML to Markdown

- Strip content inside: `head`, `script`, `style`, `noscript`, `template`, `iframe`, `svg`.
- `h1`..`h6` -> `#`..`######`.
- Block elements (`p`, `div`, `section`, `article`, `main`, `header`, `footer`):
  - On close, add blank line.
- `br` -> newline, `hr` -> `---`.
- Lists:
  - Track depth for `ul`/`ol`.
  - `li` adds newline and `- ` with two-space indentation per depth.
- `strong`/`b` -> `**`, `em`/`i` -> `*`.
- `del`/`s`/`strike` -> `~~`, `mark` -> `==`.
- `pre` -> collision-safe fenced code block; inline `code` uses a delimiter longer
  than any contained backtick run. The fence language comes from `data-lang`/`data-language`
  or a highlighter class prefix (`language-`, `lang-`, `highlight-source-`, `highlight-`,
  `mw-highlight-lang-`, `brush:`, `sourceCode-`, `source-`) on the `pre`, its `code`, or up to
  three wrapping `div`/`figure`s; `none`, `text`, `plain`, `default` and similar mean none.
- `blockquote` -> `> ` prefix.
- Links and images preserve optional titles. Destinations containing spaces or
  parentheses use angle-bracket Markdown destinations.
- Images prefer the highest-resolution `srcset` candidate and resolve it against
  the final response URL.
- Data tables always include a delimiter row, pad uneven rows, preserve inline cell
  formatting, and escape literal pipes.
- Layout tables are written as their cells' content in reading order, not as Markdown
  tables: `role="presentation"`/`"none"`, a cell holding a table, or, with no `<th>`, one
  column, one row, or at least a third of cells reading like page content (several blocks or
  over 200 visible chars). Nested tables inside cells are converted with their cell.
- `main`, `readable` and `agent` focus trim the Markdown's edges: before the first and after
  the last prose paragraph, rows of 3+ short links (80%+ link text, no images) and a closing
  copyright line are dropped, when the page has 500+ prose chars. Code, headings and blocks
  right under a `##` subheading stay. `full` keeps everything.
- Standardized footnote references/definitions use `[^id]` syntax and omit backlinks.
- Math with `data-latex`, `alttext`, or TeX annotations uses `$...$`/`$$...$$`.
- Standardized callouts use `> [!type]`, including fold markers.
- Figures, captions, details/summary, and checkbox inputs retain readable structure.
- Decode character references as the HTML tokenizer does, in text and attribute values:
  every WHATWG named reference (`src/entities.rs`, regenerate with
  `scripts/gen_html_entities.py`), legacy names without `;`, numeric references with
  windows-1252 for 0x80-0x9F and U+FFFD for invalid code points. `&nbsp;` becomes a plain
  space. An `&` that starts no reference is kept with the text after it.

### HTML to Text

- Strip content inside: `head`, `script`, `style`, `noscript`, `template`, `iframe`, `svg`.
- Newline on: `p`, `div`, `br`, `h1`..`h6`, `li`, `tr`.
- Same entity decoding as markdown.
- Normalize whitespace via `clean_whitespace` (collapse runs, trim, keep max 2 newlines).

### Newline Filtering

- After conversion or raw response, apply `filter_excessive_newlines`:
  - Keep at most 2 consecutive `\n`.
  - Preserve other whitespace (spaces/tabs).

### Error Handling

- Missing url -> tool error string "Missing required parameter: url".
- Invalid URL -> tool error string "Invalid URL: must be http://, https://, or a bare domain URL".
- Invalid method -> tool error string "Invalid method: must be GET or HEAD".
- Blocked URL (prefix or DNS policy) -> tool error string "Blocked URL: not allowed by policy".
- First-byte timeout -> "Request timed out: server did not respond within 1 second".
- Connect error -> "Failed to connect to server".
- Other request errors -> "Request failed: <error>".
- Client build failure -> "Failed to create HTTP client".
- Read errors during streaming: log error, return partial content if any.
- Non-timeout read errors: if partial content is returned, set `truncated: true`.
- Save error -> "Failed to save file: <details>".
- Saver not available -> "File saving not available" (feature disabled or no saver provided).

### Logging

- Emit logging via `tracing` or `log` (best-effort; library must not assume a subscriber).
- Log internal failures with `tracing::error!`.
- Log body timeout with `tracing::warn!`.

### Dependencies

- Use permissive-license deps only.
- Required capabilities: async HTTP client, async runtime, JSON serialization, URL parsing, logging.

### Tests

Unit:
- URL validation, method parsing.
- Binary content detection and content-processor dispatch.
- HTML conversion, entity decoding.
- HTML tokenizer pass (`html_syntax`): spec edge cases plus properties (idempotent; every `<` left opens a tag whose first `>` ends it).

HTML robustness (`tests/html_robustness.rs`, proptest):
- Metamorphic: inserting markup browsers never render (scripts with `<` and `</p>` in strings, styles, every comment form, doctypes, processing instructions, noscript, template, hostile attribute values, `<br/>`) changes no visible word in Markdown, text, main focus, headings or title.
- Differential: visible words and their order match html5ever (dev-dependency only).
- Arbitrary input never panics and output is deterministic.
- Framework page shapes (Next.js/Mintlify scripts, Alpine/Vue directives, inline handlers, conditional comments).

HTML fuzzing (`crates/fetchkit/fuzz`, nightly `.github/workflows/fuzz.yml`, cargo-fuzz):
- `html` target: no panic, deterministic, bounded output, and an unrendered prefix (script with `<` and `</p>`, style, `--!>` comment) changes no converter's output.
- Reproduce: `cargo +nightly fuzz run html <artifact>` from `crates/fetchkit`.

Real pages: the WCXB quality gate also fails on new empty outputs or markup leaks ([Benchmarks](../operations/benchmarks.md)).
- New converter behavior that depends on tag syntax gets a case in the generators, not only an example test.
- Newline filtering behavior.
- DNS policy IP range blocking (IPv4, IPv6, mapped addresses).

Integration (mock HTTP server):
- GET/HEAD with expected fields.
- HTML -> markdown/text conversion.
- PDF-to-Markdown response and unsupported binary metadata response.
- 4xx/5xx status handling.
- Last-Modified extraction.
- Size correctness for text and binary.
- Body timeout truncation.

SSRF security:
- Private IP blocking (loopback, 10.x, 172.16.x, 192.168.x).
- Cloud metadata endpoint blocking (169.254.169.254).
- IPv6 loopback/mapped address blocking.
- Non-HTTP scheme blocking (file, ftp, data, gopher).
- Default-blocks-loopback verification.
- Explicit opt-out verification.
- Script stripping in converted content.

## See also

- [Fetcher System](fetchers.md) — URL-specific retrieval and content processing architecture
- [Threat Model](../security/threat-model.md) — security boundaries and mitigation requirements
