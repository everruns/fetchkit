# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- The CLI command is now `fk` (like markkit's `mk`). `fetchkit` stays installed as the same program; `cargo install fetchkit-cli` installs both. Releases attach prebuilt `fk` binaries for macOS (arm64, x86_64) and Linux x86_64 and update the Homebrew formula: `brew install everruns/tap/fetchkit`.

### Changed

- Markdown from HTML is now rendered by markkit (html5ever-based, new default feature `html-markkit`); fetchkit still chooses the content with its focus modes. On 1,358 WCXB pages word F1 rises from 0.73 to 0.81 (main focus), at about 1 ms more per page. Hidden content (`display:none`, `hidden`, `aria-hidden`, `opacity:0`) is now skipped as a prompt-injection guard; `MarkkitHtmlToMarkdownConverter::new().include_hidden_content(true)` keeps it. `HtmlProcessor::new(Box::new(BuiltinHtmlToMarkdownConverter))`, or building without `html-markkit`, restores the previous converter. Requires markkit 0.4.0. On the 70-page CI slice F1 rises from 0.50 to 0.66 (full) and from 0.66 to 0.77 (agent).

- **Breaking:** Markdown and text output now default to `agent` content focus instead of `full` (library, CLI, MCP tool, Python). Pages lose navigation, footers and other boilerplate unless you pass `content_focus: "full"` / `--content-focus full`. Raw HTML output still defaults to `full`. On the WCXB slice, agent scores F1 0.656 against 0.497 for full.

### Testing

- Offline extraction-quality benchmark on 70 pinned WCXB pages (`scripts/bench/wcxb.py`, `wcxb_bench` example): word F1, boilerplate and lost-content counts per focus mode, plus conversion and end-to-end throughput. CI gates quality against the committed baseline.

### Performance

- markkit main (#170, 2.5x faster HTML to Markdown): fetchkit HTML processing 1.65 → 1.25 ms per docs page with identical output; ~1,000 → ~1,200 pages/s on the saved-docs benchmark.

- On the markkit page path, JSON-LD blocks come from markkit's parsed page instead of a second scan of the raw HTML (about 3% less processing per page). JSON-LD inside HTML comments or `<template>` is no longer read there, as a browser would not run it either. Output identical on 372 test pages.

- Markdown output (without include/exclude selectors) is read from markkit's parsed page: markkit parses the raw HTML once and fetchkit picks the content and metadata from its events, instead of running its own tokenizer, boilerplate strip and readable scan and then having markkit parse the picked HTML again. Docs pages: ~3.3 → ~2.5 ms per page, 758 → 855 pages/s end to end at 64 in flight. WCXB quality unchanged (agent F1 0.775). Small output differences: `&nbsp;` stays a no-break space in titles, headings and link text, links inside `<template>` are no longer listed, and misnested links are repaired as browsers do. New `HtmlToMarkdownConverter::render_page` hook and `RenderedPage` type. Metadata and content picking share one walk over markkit's events. Requires markkit 0.5.0.

- **Breaking:** `ContentProcessorInput` has a new `text` field: the body already decoded by fetchkit's charset rules, or `None`. The fetcher passes the text it decoded for HTML sniffing, so the HTML processor no longer decodes the same bytes again (~0.1 ms per 330 KB page). Code that builds `ContentProcessorInput` adds `text: None`.

- The paywall check searches the body with prebuilt SIMD `memmem` finders (~40% faster than 13 `str::contains` scans), and body reads arm one timeout timer instead of one per chunk.

- HTML processing reads the page once for metadata and headings (was twice), finds JSON-LD scripts with a SIMD substring search, and the readable scan counts words per text run without copying candidates. Agent-mode processing on docs pages: ~3.9 → ~3.3 ms per page; output unchanged.

- The HTML canonicalizer scans with `memchr` and byte checks instead of char patterns, and collects a tag's attributes only when the tag must be rewritten: ~60% fewer instructions, same output.

- Boilerplate stripping copies kept HTML in runs and finds tags with `memchr`; the per-tag `role` check no longer scans every attribute window. Focused-page processing uses ~19% fewer instructions with identical output.

- Before markkit renders focused HTML, fetchkit drops the attributes markkit never reads (utility classes, `data-*`, event handlers), which were over half the bytes html5ever tokenized on docs pages. Markdown output is unchanged (byte-identical on the WCXB slice in every focus mode); rendering takes about 25% less time. Converters get this through the new `HtmlToMarkdownConverter::convert_canonical` hook (defaults to `convert`).

- The paywall check lowercased the whole page with Unicode case mapping on every fetch, about a fifth of fetch CPU on large pages; it now lowercases ASCII only (all indicators are ASCII). The `<main>`/`<article>`/`role="main"` lookup walks slices instead of rebuilding every tag. Full focus again hands the Markdown converter the page as served (the previous change gave it the tokenizer-cleaned page, which cost markkit 0.005 precision on WCXB). About 30% more pages per second on firecrawl-blood's saved-docs benchmark (398 to 518 on 4 cores).

- HTML pages are tokenized once per fetch instead of once per stage (metadata, headings, focus), focus modes share one boilerplate-stripped copy, and the metadata/heading passes read slices instead of building a string per tag. HTML processing in `agent` focus drops from 12.6 to 6.1 ms on a 335 KB docs page with identical output.

- `agent`/`readable` focus picks its main block about 10x faster (28 to 2.7 ms on a 335 KB docs page, same output): candidates are scored from one pass of running word/link counts instead of converting each candidate's text, and boilerplate stripping copies slices instead of single characters.

- `Tool` caches each site's agent-resource probes (`/llms.txt`, `/.well-known/...`) for 10 minutes (up to 256 sites) instead of sending ten extra HEAD requests with every Markdown fetch. `ToolBuilder::agent_probe_ttl` changes it; `Duration::ZERO` probes every time. `FetchOptions::agent_probe_cache` (new field) opts library callers in.

- `ReqwestTransport` builds its TLS config once per process instead of once per request, which reloaded every system root certificate each time. Still a fresh client per request, with TLS session resumption off. About 2x the pages per second on the firecrawl-blood saved-docs benchmark (170 to 360 on 4 cores).

### Added

- Custom request headers: `headers` on requests and in the tool, `-H/--header` in the CLI, `headers=` in Python. They go to the URL's origin only and are dropped on redirects to other sites; `Host`, framing, proxy and signature headers are refused.
- `fetchkit fetch` takes several URLs (or `--urls-file`) and fetches them concurrently (`--concurrency`), printing results in order (JSON lines with `-o json`).
- `fetchkit crawl <url>` (and `fetchkit::site_crawl`, `Tool::crawl_site`) crawls a whole site breadth first within its host, honouring robots.txt, Crawl-delay and Retry-After, with limits, depth, path regexes, sitemaps and concurrency. `--out DIR` writes one Markdown file per page plus a journal, and `--resume` continues an interrupted crawl.
- `fetchkit map <url>` (and `map: true` in the tool, `Tool::map`, `fetchkit::map`) lists a site's URLs from robots.txt sitemaps (indexes and gzip included), `/llms.txt` and the start page's links, honouring robots.txt, with path regexes, search and limits.
- Code fences pick up the language from more highlighters (GitHub, Sphinx/Pygments, MediaWiki, SyntaxHighlighter, Pandoc, `data-lang`) and from wrapper elements.
- `main`, `readable` and `agent` focus drop link-row menus and copyright lines left at the top and bottom of the Markdown.
- `include_selectors` / `exclude_selectors` request fields (CLI `--include-selector` / `--exclude-selector`, tool, Python) keep or drop HTML elements by CSS selector before conversion. Supports tag, `#id`, `.class`, attribute tests, descendant and `>` combinators; other syntax is rejected up front.
- Page metadata: `site_name`, `image`, `favicon`, `keywords`, `page_type` and the page's JSON-LD (`json_ld`, bounded to 16 KiB). JSON-LD also fills a missing title, description, author, dates and image.
- Throttled fetches (429/503) wait out a short `Retry-After` (up to `max_retry_wait`, default 10 s; `ToolBuilder::max_retry_wait`) and ask once more. A longer wait is reported as `retry_after_seconds` on the response and in the CLI frontmatter.
- A 4xx answer to `Accept: text/markdown` is asked once more with the HTML Accept, for sites and CDNs that refuse the Markdown Accept.

### Fixed

- `main`, `readable` and `agent` focus no longer return one card, post or teaser when the page's text lives elsewhere: a picked block holding under a quarter of the page's non-boilerplate words falls back to the wider page. Server-rendered forum bodies inside `<noscript>` (Discourse) are kept instead of dropped. On the 70-page WCXB slice, agent F1 0.628 to 0.656 and pages losing over half their content 6 to 2 (full: 3 to 1).
- HTML attribute values holding `>` (`x-show="items.length > 0"`, `onclick="if(a>b)..."`, `title="a>b"`) no longer leak attribute text into Markdown and text output.
- Text with a bare `<` (`x<3`, `a < b`) is kept instead of being dropped up to the next `>`; `<title>` and `<textarea>` text containing `<` survives too.
- Comments closed with `--!>`, bogus comments (`<! ... >`, `<? ... >`) and tags cut off at end of input are handled like browsers; a `--!>` comment no longer hides the rest of the page.
- `<br/>` and `<hr/>` written without a space now break lines; block elements opened after inline text (`<span>a</span><p>b</p>`) start a new paragraph instead of gluing words (`ab`); `html_to_text` breaks lines at all block elements and separates table cells.
- Attribute lookups match whole names: `class` no longer picks up `data-class`, `href` no longer picks up `data-href`.
- Pages whose inline JavaScript or CSS contains `<` (`for(i=0;i<st.length;i++)`) no longer convert to empty Markdown: script, style and iframe bodies are raw text, and comments are dropped whole even when they hold `>`. Every docs.firecrawl.dev page (Mintlify) came back empty before.
- Layout tables (page grids, single-row headers, nested tables) are written as their content instead of as broken Markdown tables; a table inside a cell no longer ends the outer cell early.
- HTML character references decode like browsers: all 2,231 WHATWG named references (`&eacute;` was left as-is), legacy forms without `;` (`&copy 2026`), `&#146;`-style windows-1252 numbers, and references in attributes (`href="?a=1&amp;b=2"`). Text after a bare `&` is no longer dropped (`AT&T` came out as `AT&`).
- Pages in legacy charsets (Shift_JIS, GBK, EUC-KR, windows-1251, ISO-8859-x, ...) are decoded instead of garbled: the charset comes from the BOM, the `Content-Type` header, or a `<meta>`/`<?xml?>` declaration, with UTF-8 then windows-1252 as fallbacks. Applies to HTML, plain text, feeds, docs sites and custom content processors.

## [0.7.3] - 2026-12-27

### Highlights

- Markkit 0.3.5: XLS allocation hardening, code blocks stay inside lists and quotes, PDF text in simple fonts with a two-byte `ToUnicode` codespace no longer garbled.
- Lockfile refresh clears RUSTSEC-2026-0620 (curve25519-dalek, `bot-auth`).
- Known issue documented: opt-in `render-rakers` still links rquickjs 0.8 (RUSTSEC-2026-0709).

### Changed

- Dependencies: Markkit 0.3.5, pdf-inspector 1.27.2, calamine 0.41 (deprecated `docs-office` converter), tokio 1.55.1; lockfile refreshed, which clears RUSTSEC-2026-0620 (curve25519-dalek 5.0.0, `bot-auth`) and the yanked pin-project-lite 0.2.17.
- CI: every `actions/checkout` sets `persist-credentials: false`.
- README install snippets point at 0.7.

### Security

- Known issue: `render-rakers` (opt-in, off by default) runs page JavaScript in rakers' QuickJS, and rakers 0.1.7 still requires rquickjs 0.8 (RUSTSEC-2026-0709, use-after-free in the vendored quickjs-ng). Render untrusted pages only in a sandboxed process until rakers upgrades (TM-CONV-005).

### What's Changed

- chore(maintenance): bump deps, harden CI checkouts, track rakers advisory ([#201](https://github.com/everruns/fetchkit/pull/201))
- chore(deps): bump the rust-dependencies group with 6 updates ([#200](https://github.com/everruns/fetchkit/pull/200))
- chore(deps): bump the rust-dependencies group with 3 updates ([#199](https://github.com/everruns/fetchkit/pull/199))
- chore(deps): bump the rust-dependencies group with 10 updates ([#198](https://github.com/everruns/fetchkit/pull/198))
- chore(ci): bump the github-actions group with 2 updates ([#197](https://github.com/everruns/fetchkit/pull/197))
- chore(ci): add Dependabot config for cargo and GitHub Actions ([#196](https://github.com/everruns/fetchkit/pull/196))

**Full Changelog**: https://github.com/everruns/fetchkit/compare/v0.7.2...v0.7.3

## [0.7.2] - 2026-11-10

### Highlights

- Security fix: readable/agent content focus no longer goes quadratic on hostile nesting, so a crafted page cannot burn minutes of CPU past the fetch deadline.

### Fixed

- Readable/agent content focus runs in linear time on hostile nesting (`'<article>' * N + '</article>'` was quadratic) (TM-DOS-009).

### What's Changed

- fix(convert): make readable extraction linear on hostile nesting ([#193](https://github.com/everruns/fetchkit/pull/193))
- docs: describe fetchkit as part of the Everruns community ecosystem ([#194](https://github.com/everruns/fetchkit/pull/194))

**Full Changelog**: https://github.com/everruns/fetchkit/compare/v0.7.1...v0.7.2

## [0.7.1] - 2026-11-03

### Highlights

- Require Markkit 0.3.1, the latest Markkit release.
- Move PDF extraction to `pdf-inspector` 1.25 (lopdf 0.45) with nested-object recursion still bounded.
- Dependency maintenance: quick-xml 0.42, calamine 0.38, ed25519-dalek 3, base64 0.23, PyO3 0.30, refreshed lockfile.

### Changed

- Require Markkit 0.3.1.
- Update PDF parsing to `pdf-inspector` 1.25 (lopdf 0.45); nested-object recursion stays bounded.
- Update quick-xml 0.42, calamine 0.38, ed25519-dalek 3, base64 0.23 and the Python bindings to PyO3 0.30; refresh the lockfile.
- CI: move setup-python, upload-artifact and action-gh-release to their Node 24 major versions.

### What's Changed

- chore(deps): maintenance — markkit 0.3.1, pdf-inspector 1.25, quick-xml 0.42 ([#191](https://github.com/everruns/fetchkit/pull/191))

**Full Changelog**: https://github.com/everruns/fetchkit/compare/v0.7.0...v0.7.1

## [0.7.0] - 2026-11-01

### Highlights

- Embed the exact `fetchkit` CLI in another program with `fetchkit_cli::run(args, &dyn CliHost)`; bashkit uses it for a sandboxed `fetchkit` builtin.
- Fetch public TikTok, Vimeo, and SoundCloud metadata through oEmbed, and YouTube Shorts, live, and embed URLs.
- Build without a TLS stack when you supply your own `HttpTransport`; require Markkit 0.3.

### Breaking Changes

- reqwest TLS, HTTP/2, proxy discovery, and body decompression are behind the new default `reqwest-tls` feature. Builds with `default-features = false` that use the built-in `ReqwestTransport` over HTTPS must enable `reqwest-tls`. `fetchkit-cli` gained matching `reqwest-tls` and `docs-pdf` features (on by default).

### Added

- Public TikTok, Vimeo, and SoundCloud metadata fetching through oEmbed, available automatically in the library, CLI, MCP server, and Python bindings.
- YouTube Shorts, live, embed, and privacy-enhanced embed URL support, with validated video IDs.
- `fetchkit_cli` library: `run(args, &dyn CliHost)` runs the exact `fetchkit` CLI inside another program (used by bashkit's `fetchkit` builtin), with stdout/stderr, environment, MCP, and egress supplied by the host.

### Changed

- Require Markkit 0.3.
- clap is built without color and suggestions; CLI help and errors are plain text.

### What's Changed

- feat(cli): embeddable CLI library + optional reqwest TLS ([#189](https://github.com/everruns/fetchkit/pull/189))
- feat(fetchers): add public social media metadata support ([#188](https://github.com/everruns/fetchkit/pull/188))
- ci: publish Rust crates with trusted OIDC ([#187](https://github.com/everruns/fetchkit/pull/187))

## [0.6.0] - 2026-10-23

### Highlights

- Fetch and convert PDF and Office documents with bounded, pluggable local converters.
- Discover agent-facing resources and preserve richer HTML semantics through replaceable content processors.
- Update PDF/TLS dependencies, require published Markkit 0.1.1 and Tokio 1.54.1, and publish from the tested lockfile.

### Breaking Changes

- `FetchOptions` gained `document_conversion` and `content_processors`. Add the fields or use `..Default::default()` in struct literals.
- `DefaultFetcher` now stores a processor registry. Replace the unit value `DefaultFetcher` with `DefaultFetcher::new()` or `DefaultFetcher::default()`.
- Default Office conversion now uses Markkit. Enable deprecated `docs-office` explicitly if PPTX/XLSB conversion is required; those formats are not converted by the default backend.
- HTML conversion now uses the content processor registry and may produce richer Markdown. Custom processors constructing `ContentProcessorInput` must populate its output-format and content-focus fields.

### Added

- Replace the specification directory with an indexed OKF v0.2 knowledge
  bundle, maintenance contract, update log, and CI conformance checks.
- Route HTML extraction and Markdown/text conversion through the pluggable
  `ContentProcessor` registry with a built-in `HtmlProcessor` and replaceable
  `HtmlToMarkdownConverter`.
- Preserve richer HTML semantics in Markdown, including collision-safe code
  fences, footnotes, math, callouts, highlights, strikethrough, image sources,
  figure captions, task checkboxes, and valid tables with formatted cells.
- Add a pluggable post-download `ContentProcessor` registry.
- Add pluggable document conversion: `DocumentProcessor` runs an ordered,
  per-format chain of `DocumentConverter` backends configured with
  `DocumentConversion` (formats, chain order, 25 MB document cap, remote opt-in)
  through `ToolBuilder`, the CLI/MCP flags `--convert`, `--converter`,
  `--allow-remote-conversion`, `--max-document-bytes`, and Python keyword arguments.
- Built-in converters behind Cargo features: `pdf-inspector` for text-based PDFs
  (`docs-pdf`, default) and `office` for Word (DOCX), PowerPoint (PPTX) and
  spreadsheets (XLSX, XLSM, XLSB, XLS, ODS) with zip-bomb limits (`docs-office`,
  now deprecated and off by default; see Deprecated), plus opt-in remote `CloudflareConverter` (Workers AI `toMarkdown`,
  `docs-cloudflare`) and generic `HttpConverter` (`docs-http`). Remote converters
  run only when explicitly allowed and never under `ToolBuilder::hardened()`.
- Add `MarkkitConverter` (`markkit`, `docs-markkit` feature, default): local
  DOCX, XLSX/XLSM, XLS and ODS conversion through the
  [markkit](https://crates.io/crates/markkit) crate, with configurable limits via
  `MarkkitConverter::with_markkit` (`fetchkit::documents::Markkit`). It is the
  default Office backend; `extraction_method` is `markkit_docx`, `markkit_xlsx`,
  `markkit_xls` or `markkit_ods`.
- `ToolBuilder::content_processor` adds custom processors ahead of the built-ins,
  and `FetchOptions` carries `document_conversion` and `content_processors`.
- Discover agent-facing resources from HTTP and HTML declarations plus bounded
  conventional probes, including `llms.txt`, `auth.md`, OAuth metadata, MCP
  server cards, A2A agent cards, and Agent Skills indexes. Markdown responses
  include a compact navigation appendix.

### Deprecated

- `OfficeConverter` (`office`, `docs-office` feature) is deprecated in favour of
  `MarkkitConverter` and no longer a default feature or part of `docs-all`. It
  still works when `docs-office` is enabled explicitly and remains the only
  built-in PPTX and XLSB converter for this release; PPTX and XLSB responses are
  rejected as unconverted binaries under default features.

### Changed

- Markdown requests now ask for `text/markdown` first in the `Accept` header, so
  sites that serve Markdown on request return it instead of HTML.
- `ContentProcessorInput` now includes the requested output format and HTML
  content focus. Custom processors constructing this public input must populate
  the new fields.

### Fixed

- Use the patched PDF parser and TLS dependency graph for untrusted document fetching; require registry Markkit 0.1.1 and Tokio 1.54.1 (RUSTSEC-2026-0386).

- Redact Cloudflare API tokens in `DocumentConversionSettings` Debug output,
  including pretty formatting, cloned settings and settings retained after build,
  independently of enabled document backends.

- Bound DOCX table dimensions and padded cell work before local conversion,
  including the default markkit backend. The deprecated Office renderer admits
  Markdown bytes before escaping or padding into one capped buffer.

### What's Changed

* chore(release): prepare v0.6.0 ([#186](https://github.com/everruns/fetchkit/pull/186))
* fix(documents): redact credentials in settings debug ([#185](https://github.com/everruns/fetchkit/pull/185))
* fix(documents): bound DOCX table rendering ([#184](https://github.com/everruns/fetchkit/pull/184))
* feat(documents): markkit as default Office converter, deprecate office ([#183](https://github.com/everruns/fetchkit/pull/183))
* feat(documents): pluggable document conversion with converter chain ([#182](https://github.com/everruns/fetchkit/pull/182))
* feat(content): convert Office documents to Markdown locally ([#181](https://github.com/everruns/fetchkit/pull/181))
* fix(fetch): retain PDF permits until parsing completes ([#180](https://github.com/everruns/fetchkit/pull/180))
* fix(fetch): enforce URL policy on agent probes ([#179](https://github.com/everruns/fetchkit/pull/179))
* feat(convert)!: add pluggable HTML content processing ([#178](https://github.com/everruns/fetchkit/pull/178))
* chore(knowledge): migrate specs to OKF ([#177](https://github.com/everruns/fetchkit/pull/177))
* feat(fetch): process PDF content as markdown ([#176](https://github.com/everruns/fetchkit/pull/176))
* chore(ship): prompt for PR evidence in the ship skill ([#175](https://github.com/everruns/fetchkit/pull/175))
* feat(fetch): discover agent resources ([#174](https://github.com/everruns/fetchkit/pull/174))
* fix(fetchers): enforce release API URL policy ([#173](https://github.com/everruns/fetchkit/pull/173))
* fix(fetchers): enforce GitLab API URL policy ([#172](https://github.com/everruns/fetchkit/pull/172))
* fix(fetchers): validate notebook raw URLs ([#171](https://github.com/everruns/fetchkit/pull/171))
* fix(fetchers): enforce policy on PubMed API requests ([#170](https://github.com/everruns/fetchkit/pull/170))
* fix(fetchers): validate Crossref API policy ([#169](https://github.com/everruns/fetchkit/pull/169))
* fix(fetchers): enforce policy for RFC source URLs ([#168](https://github.com/everruns/fetchkit/pull/168))
* fix(fetchers): enforce policy for API subrequests ([#167](https://github.com/everruns/fetchkit/pull/167))
* fix(fetchers): enforce GitHub commit API URL policy ([#166](https://github.com/everruns/fetchkit/pull/166))

**Full Changelog**: https://github.com/everruns/fetchkit/compare/v0.5.0...v0.6.0

## [0.5.0] - 2026-07-14

### Highlights

- Added opt-in lightweight JavaScript/DOM rendering through the `render-rakers` feature, with subresource network requests denied.
- Restored Stack Overflow question and answer extraction, including code snippets.
- Hardened local file saving by rejecting invalid destinations before fetching or downloading content.

### What's Changed

* feat(render): add opt-in rakers backend ([#145](https://github.com/everruns/fetchkit/pull/145))
* fix(fetchers): restore Stack Overflow extraction ([#144](https://github.com/everruns/fetchkit/pull/144))
* fix(fetchkit): preflight local save destinations ([#143](https://github.com/everruns/fetchkit/pull/143))

**Full Changelog**: https://github.com/everruns/fetchkit/compare/v0.4.1...v0.5.0

## [0.4.1] - 2026-07-04

### Highlights

- Bare host inputs such as `example.com` are now accepted and normalized before fetching.
- URL handling is more consistent across direct and specialized fetcher paths, including docs pages.
- Vulnerable Rust dependencies were updated.

### What's Changed

* fix: normalize direct fetcher URLs ([#141](https://github.com/everruns/fetchkit/pull/141))
* fix(fetcher): respect docs page URLs ([#140](https://github.com/everruns/fetchkit/pull/140))
* fix(deps): update vulnerable Rust dependencies ([#139](https://github.com/everruns/fetchkit/pull/139))
* fix: accept bare host URLs ([#138](https://github.com/everruns/fetchkit/pull/138))

**Full Changelog**: https://github.com/everruns/fetchkit/compare/v0.4.0...v0.4.1

## [0.4.0] - 2026-06-12

### Highlights

- Pluggable HTTP transport: host applications can route all of fetchkit's outbound HTTP through their own egress boundary via `FetchOptions::transport` or `ToolBuilder::transport`, while fetchkit retains URL validation, DNS policy (resolve-then-check with pinned addresses), manual redirect following, bot-auth signing, and body-size/timeout caps. Default behavior is unchanged (`ReqwestTransport`).
- Policy hardening alongside the transport refactor: YouTube and HackerNews API hosts are now DNS-pinned, Wikipedia/package-registry/arXiv/HackerNews redirects are validated per hop instead of delegated to reqwest, and specialized-fetcher JSON reads are capped at `max_body_size`.
- Local file saver symlink handling hardened.

### Breaking Changes

- `FetchOptions` gained a public `transport` field. Code constructing `FetchOptions` with an exhaustive struct literal must add the field or switch to `..Default::default()`. No behavior change when `transport` is `None`.
- `FetchOptions`, `Tool`, and `ToolBuilder` now have manual `Debug` impls (the transport renders as `"<custom>"` or `"None"`); derived-`Debug` output formats changed accordingly.

### What's Changed

* feat(transport): pluggable HttpTransport abstraction ([#135](https://github.com/everruns/fetchkit/pull/135))
* fix(fetchkit): harden local file saver symlink handling ([f857737](https://github.com/everruns/fetchkit/commit/f857737))

**Full Changelog**: https://github.com/everruns/fetchkit/compare/v0.3.0...v0.4.0

## [0.3.0] - 2026-05-18

### Highlights

- Hardened outbound fetch policy across every built-in fetcher: SSRF safeguards, body-size caps, redirect re-validation, and symlink-escape protection
- Bot-auth headers are re-signed on every redirect hop so authenticated fetches survive policy-validated hops
- Enhanced fetchers: YouTube transcript extraction, Wikipedia redirect resolution, HackerNews timestamp display, ArXiv PDF binary indication, RSS content-type detection with HTML-to-Markdown
- Tool JSON contract now exposes conditional-fetch and quality fields (word count, redirect chain, paywall) in the output schema
- Dependency refresh including major bumps for the optional `bot-auth` feature (`sha2` 0.11, `rand` 0.10)

### What's Changed

* fix(cli): quote YAML frontmatter scalar values ([#132](https://github.com/everruns/fetchkit/pull/132))
* fix(fetchers): enforce policy for GitHub API subrequests ([#131](https://github.com/everruns/fetchkit/pull/131))
* fix(ci): avoid shell interpolation of release tags ([#130](https://github.com/everruns/fetchkit/pull/130))
* fix(tool): align JSON contract with conditional fetch fields ([#129](https://github.com/everruns/fetchkit/pull/129))
* fix(tool): include quality fields in output schema ([#128](https://github.com/everruns/fetchkit/pull/128))
* fix(ci): pin maturin version in python workflow ([#127](https://github.com/everruns/fetchkit/pull/127))
* fix(docs): avoid printing GITHUB_TOKEN in cloud quickcheck ([#126](https://github.com/everruns/fetchkit/pull/126))
* fix(fetchkit): tighten content-type checks for markdown and text ([#125](https://github.com/everruns/fetchkit/pull/125))
* fix(fetchers): enforce twitter fetch hardening limits ([#124](https://github.com/everruns/fetchkit/pull/124))
* fix(fetchkit): re-sign bot-auth headers on redirect hops ([#123](https://github.com/everruns/fetchkit/pull/123))
* fix(fetchers): enforce policy on GitHub API redirect target ([#122](https://github.com/everruns/fetchkit/pull/122))
* fix(fetchers): enforce max_body_size in GitHub issue fetcher ([#121](https://github.com/everruns/fetchkit/pull/121))
* fix(fetchers): enforce SSRF safeguards in StackOverflow API fetcher ([#120](https://github.com/everruns/fetchkit/pull/120))
* fix(fetchers): enforce body size limits for registry JSON ([#119](https://github.com/everruns/fetchkit/pull/119))
* fix(fetchers): enforce body size limits in wikipedia fetcher ([#118](https://github.com/everruns/fetchkit/pull/118))
* fix(fetchers): enforce fetch options on YouTube secondary requests ([#117](https://github.com/everruns/fetchkit/pull/117))
* fix(fetchers): harden arxiv fetcher input and body limits ([#116](https://github.com/everruns/fetchkit/pull/116))
* fix(fetchers): avoid utf-8 panic in hn html stripping ([#115](https://github.com/everruns/fetchkit/pull/115))
* fix(convert): avoid unicode offset panic in attribute extraction ([#114](https://github.com/everruns/fetchkit/pull/114))
* fix(client): cap batch fetch concurrency ([#112](https://github.com/everruns/fetchkit/pull/112))
* fix(ci): bind publish workflow to release tag ([#111](https://github.com/everruns/fetchkit/pull/111))
* fix(fetchers): harden youtube transcript handling ([#110](https://github.com/everruns/fetchkit/pull/110))
* fix(fetchers): bound HN timestamp formatting ([#109](https://github.com/everruns/fetchkit/pull/109))
* fix(ci): pin publish workflow actions in secret-bearing jobs ([#108](https://github.com/everruns/fetchkit/pull/108))
* fix(fetchers): enforce RSS body size and timeout limits ([#107](https://github.com/everruns/fetchkit/pull/107))
* chore(deps): apply available major bumps (sha2 0.11, rand 0.10) and tighten maintenance spec ([#106](https://github.com/everruns/fetchkit/pull/106))
* chore: periodic maintenance — deps refresh and spec/doc alignment ([#105](https://github.com/everruns/fetchkit/pull/105))
* fix(fetchers): surface malformed body errors ([#104](https://github.com/everruns/fetchkit/pull/104))
* fix(file-saver): block symlink escapes on save ([#103](https://github.com/everruns/fetchkit/pull/103))
* fix(python): preserve hardened redirect policy ([#102](https://github.com/everruns/fetchkit/pull/102))
* fix(fetchers): cap direct llms bodies ([#101](https://github.com/everruns/fetchkit/pull/101))
* fix(fetchers): enforce docs site outbound policy ([#100](https://github.com/everruns/fetchkit/pull/100))
* fix(fetchers): enforce rss feed outbound policy ([#99](https://github.com/everruns/fetchkit/pull/99))
* docs(readme): list built-in fetchers ([#92](https://github.com/everruns/fetchkit/pull/92))
* feat(fetchers): enhance RSSFeedFetcher with content-type detection and html_to_markdown ([#91](https://github.com/everruns/fetchkit/pull/91))
* feat(fetchers): enhance HackerNewsFetcher with timestamp display ([#90](https://github.com/everruns/fetchkit/pull/90))
* feat(fetchers): enhance ArXivFetcher with PDF binary indication ([#89](https://github.com/everruns/fetchkit/pull/89))
* feat(fetchers): enhance YouTubeFetcher with transcript extraction ([#88](https://github.com/everruns/fetchkit/pull/88))
* feat(fetchers): enhance WikipediaFetcher with redirect resolution ([#87](https://github.com/everruns/fetchkit/pull/87))
* fix(ci): trigger publish workflow explicitly from release ([#86](https://github.com/everruns/fetchkit/pull/86))

**Full Changelog**: https://github.com/everruns/fetchkit/compare/v0.2.0...v0.3.0

## [0.2.0] - 2026-03-27

### Highlights

- Pluggable fetchers for GitHub, Wikipedia, YouTube, ArXiv, StackOverflow, HackerNews, RSS, package registries, docs sites, and Twitter
- Batch fetching for concurrent multi-URL requests
- Content-focused extraction with boilerplate stripping and structured metadata
- Conditional fetching with ETag and If-Modified-Since support
- Improved HTML-to-Markdown conversion quality
- Content quality signals: word count, redirect chain, paywall detection
- Optional Web Bot Authentication support
- Hardened outbound fetch policy with proxy isolation and SSRF mitigations
- Live integration test suite behind feature flag

### Breaking Changes

- Ambient proxy environment variables are now ignored by default; set them explicitly if needed

### What's Changed

* test(fetchers): add live integration tests behind feature flag ([#84](https://github.com/everruns/fetchkit/pull/84))
* chore: periodic maintenance — deps update and spec sync ([#83](https://github.com/everruns/fetchkit/pull/83))
* feat(fetch): add content quality signals (word_count, redirect_chain, is_paywall) ([#82](https://github.com/everruns/fetchkit/pull/82))
* feat(client): add batch_fetch for concurrent multi-URL fetching ([#81](https://github.com/everruns/fetchkit/pull/81))
* feat(fetch): add conditional fetching with ETag and If-Modified-Since ([#80](https://github.com/everruns/fetchkit/pull/80))
* feat(convert): improve HTML-to-Markdown conversion quality ([#79](https://github.com/everruns/fetchkit/pull/79))
* feat(convert): add content-focused extraction with boilerplate stripping ([#78](https://github.com/everruns/fetchkit/pull/78))
* feat(convert): add structured metadata extraction from HTML pages ([#77](https://github.com/everruns/fetchkit/pull/77))
* feat(fetchers): add RSSFeedFetcher for structured feed parsing ([#70](https://github.com/everruns/fetchkit/pull/70))
* feat(fetchers): add HackerNewsFetcher for structured thread extraction ([#69](https://github.com/everruns/fetchkit/pull/69))
* feat(fetchers): add ArXivFetcher for paper metadata and abstract ([#68](https://github.com/everruns/fetchkit/pull/68))
* feat(fetchers): add YouTubeFetcher for video metadata extraction ([#67](https://github.com/everruns/fetchkit/pull/67))
* feat(fetchers): add WikipediaFetcher for article extraction ([#66](https://github.com/everruns/fetchkit/pull/66))
* feat(fetchers): add PackageRegistryFetcher for PyPI, crates.io, npm ([#65](https://github.com/everruns/fetchkit/pull/65))
* feat(fetchers): add StackOverflowFetcher for clean Q&A extraction ([#64](https://github.com/everruns/fetchkit/pull/64))
* feat(fetchers): add DocsSiteFetcher with llms.txt support ([#63](https://github.com/everruns/fetchkit/pull/63))
* feat(fetchers): add GitHubCodeFetcher for source file fetching ([#62](https://github.com/everruns/fetchkit/pull/62))
* feat(fetchers): add GitHubIssueFetcher for structured issue/PR fetching ([#61](https://github.com/everruns/fetchkit/pull/61))
* feat: add process-issues skill for e2e GitHub issue resolution ([#60](https://github.com/everruns/fetchkit/pull/60))
* feat: add optional Web Bot Authentication support ([#49](https://github.com/everruns/fetchkit/pull/49))
* feat(fetchers): add TwitterFetcher for tweet URL handling ([#47](https://github.com/everruns/fetchkit/pull/47))
* feat: skip HTML conversion for non-HTML responses ([#48](https://github.com/everruns/fetchkit/pull/48))
* chore(deps): update workspace dependencies and fix flaky proxy tests ([#46](https://github.com/everruns/fetchkit/pull/46))
* feat(toolkit): align fetchkit with toolkit library contract ([#45](https://github.com/everruns/fetchkit/pull/45))
* fix(security): harden outbound fetch policy ([#43](https://github.com/everruns/fetchkit/pull/43))
* docs: clarify latest-main requirement for worktrees ([#44](https://github.com/everruns/fetchkit/pull/44))
* fix(security): isolate proxy env in shared runtimes ([#42](https://github.com/everruns/fetchkit/pull/42))
* fix(security): block IPv4-compatible and 6to4 IPv6 addresses in SSRF protection ([#41](https://github.com/everruns/fetchkit/pull/41))
* fix(security): sanitize reqwest error messages to prevent hostname leakage ([#40](https://github.com/everruns/fetchkit/pull/40))
* fix: resolve threat model issues ([#37](https://github.com/everruns/fetchkit/pull/37))

**Full Changelog**: https://github.com/everruns/fetchkit/compare/v0.1.3...v0.2.0

## [0.1.3] - 2026-03-12

### Highlights

- Hardened redirect handling to revalidate every hop against Fetchkit's SSRF policy
- Tightened allow/block prefix matching to use parsed URL components instead of raw string prefixes
- Added FileSaver trait for saving fetched content to files
- Mitigated 6 open threats from threat model
- Added CLI integration tests and doc tests

### What's Changed

* fix(security): harden redirect validation and URL policy matching ([#23](https://github.com/everruns/fetchkit/pull/23))
* fix(security): mitigate 6 open threats from threat model ([#24](https://github.com/everruns/fetchkit/pull/24))
* fix(cli): disable bin rustdoc to avoid doc collision ([#25](https://github.com/everruns/fetchkit/pull/25))
* feat: add FileSaver trait for saving fetched content to files ([#27](https://github.com/everruns/fetchkit/pull/27))
* fix(ci): replace external HTTP calls with wiremock in fetch_urls example ([#29](https://github.com/everruns/fetchkit/pull/29))
* test: add CLI integration tests, doc tests, Python example, and CI improvements ([#31](https://github.com/everruns/fetchkit/pull/31))
* docs: add cargo install from crates.io to README ([#22](https://github.com/everruns/fetchkit/pull/22))
* docs: remove duplicate release-process from public docs ([#30](https://github.com/everruns/fetchkit/pull/30))
* docs: add git user config requirement to attribution section ([#32](https://github.com/everruns/fetchkit/pull/32))
* ci: adopt bashkit release process ([#26](https://github.com/everruns/fetchkit/pull/26))
* feat(skills): add /processing-issues skill ([#28](https://github.com/everruns/fetchkit/pull/28))
* feat: add /ship command and .agents symlinks ([#21](https://github.com/everruns/fetchkit/pull/21))
* chore: add Doppler secrets management and cloud init script ([#20](https://github.com/everruns/fetchkit/pull/20))
* chore: add attribution settings and agent attribution policy ([#19](https://github.com/everruns/fetchkit/pull/19))

**Full Changelog**: https://github.com/everruns/fetchkit/compare/v0.1.2...v0.1.3

## [0.1.2] - 2026-02-16

### Highlights

- Added SSRF protection with safe-by-default DNS resolution policy
- Private/reserved IP ranges are now blocked by default to prevent server-side request forgery

### What's Changed

* feat(security)!: add SSRF protection with safe-by-default DNS policy ([#17](https://github.com/everruns/fetchkit/pull/17))

**Full Changelog**: https://github.com/everruns/fetchkit/compare/v0.1.1...v0.1.2

## [0.1.1] - 2026-02-12

### Highlights

- Updated dependencies to latest versions
- Added maintenance spec for periodic upkeep
- Documentation improvements

### What's Changed

* chore: periodic maintenance - update deps, docs, and add maintenance spec ([#15](https://github.com/everruns/fetchkit/pull/15)) by @chaliy

**Full Changelog**: https://github.com/everruns/fetchkit/compare/v0.1.0...v0.1.1

## [0.1.0] - 2026-02-12

### Highlights

- AI-friendly web content fetching with HTML-to-Markdown and HTML-to-Text conversion
- CLI and MCP server for AI tool integration
- Pluggable fetcher system for URL-specific handling
- Python bindings via PyO3

### What's Changed

* feat: add pluggable fetcher system for URL-specific handling ([#9](https://github.com/everruns/fetchkit/pull/9)) by @chaliy
* docs: add LangChain example for MCP integration ([#8](https://github.com/everruns/fetchkit/pull/8)) by @chaliy
* refactor(cli): unified md-first output format ([#7](https://github.com/everruns/fetchkit/pull/7)) by @chaliy
* docs: clarify test classification in AGENTS.md ([#6](https://github.com/everruns/fetchkit/pull/6)) by @chaliy
* docs: add cloud agent env and complete AGENTS.md placeholders ([#5](https://github.com/everruns/fetchkit/pull/5)) by @chaliy
* refactor: rename project from webfetch to fetchkit ([#4](https://github.com/everruns/fetchkit/pull/4)) by @chaliy
* docs: add comprehensive README with installation and usage guide ([#3](https://github.com/everruns/fetchkit/pull/3)) by @chaliy
* feat: implement webfetch library, CLI, MCP server, and Python bindings ([#1](https://github.com/everruns/fetchkit/pull/1)) by @chaliy
* feat: add initial webfetch spec and guidance by @chaliy

**Full Changelog**: https://github.com/everruns/fetchkit/commits/v0.1.0

[Unreleased]: https://github.com/everruns/fetchkit/compare/v0.7.3...HEAD
[0.7.3]: https://github.com/everruns/fetchkit/compare/v0.7.2...v0.7.3
[0.7.2]: https://github.com/everruns/fetchkit/compare/v0.7.1...v0.7.2
[0.7.1]: https://github.com/everruns/fetchkit/compare/v0.7.0...v0.7.1
[0.7.0]: https://github.com/everruns/fetchkit/compare/v0.6.0...v0.7.0
[0.6.0]: https://github.com/everruns/fetchkit/compare/v0.5.0...v0.6.0
[0.5.0]: https://github.com/everruns/fetchkit/compare/v0.4.1...v0.5.0
[0.4.1]: https://github.com/everruns/fetchkit/compare/v0.4.0...v0.4.1
[0.4.0]: https://github.com/everruns/fetchkit/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/everruns/fetchkit/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/everruns/fetchkit/compare/v0.1.3...v0.2.0
[0.1.3]: https://github.com/everruns/fetchkit/compare/v0.1.2...v0.1.3
[0.1.2]: https://github.com/everruns/fetchkit/compare/v0.1.1...v0.1.2
[0.1.1]: https://github.com/everruns/fetchkit/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/everruns/fetchkit/releases/tag/v0.1.0
