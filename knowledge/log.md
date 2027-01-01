# Fetchkit Knowledge Update Log

## 2027-01-01

* **CLI is `fk`**: the command is now `fk`, same as markkit's `mk`; `fetchkit` stays as the same program. Releases also upload prebuilt macOS/Linux binaries and update `everruns/tap/fetchkit` (`cli-binaries.yml`). See [Tool Contract](foundations/tool-contract.md), [Release Process](operations/release-process.md).

* **JSON-LD from markkit's events**: on the markkit page path JSON-LD blocks are read from `ld+json` script text in markkit's events instead of a second scan of the raw page (same block and byte limits). Script text inside comments or `<template>` is no longer read there. Output identical on the 372-page harness.

## 2026-12-31

* **markkit parses, fetchkit picks**: with markkit's `parse_html_page` (markkit #162), Markdown output without selectors no longer runs fetchkit's tokenizer, boilerplate strip or readable scan: markkit parses the raw page once, fetchkit walks its events for metadata and candidate counts, picks a node and markkit renders it. Design agreed with markkit after measuring that fetchkit's five passes cost ~1.8 ms of ~3.3 ms per docs page; a fetchkit-side event tokenizer was dropped in favour of markkit owning HTML parsing. Saved-docs processing 3.32 → 2.53 ms/page; raw pages that markkit's streaming builder rejects fall back to html5ever (~4 ms), so WCXB-type pages got slower (2.80 → 3.35 ms). Gate is WCXB no regression rather than byte identity. See [Fetchers](foundations/fetchers.md), TM-CONV-001.

* **markkit renders HTML Markdown**: `HtmlProcessor` defaults to `MarkkitHtmlToMarkdownConverter` (`html-markkit` feature); fetchkit's focus modes still choose the content. Picked from the `html_backends` experiment on 1,358 WCXB dev pages: html5ever under fetchkit's own rules changed nothing and doubled time; markkit end to end (its own main-content detection) scored lower; fetchkit focus + markkit rendering scored best after markkit fixes for form, span, noscript, card and sibling-div wrappers (markkit #143). New threat TM-CONV-006 (hidden-text injection): hidden content skipped by default. See [Fetchers](foundations/fetchers.md), [Threat Model](security/threat-model.md).

## 2026-12-30

* **Converter testing rule**: AGENTS.md now requires HTML converter changes to go through `html_syntax::canonicalize`, add a generator case to `tests/html_robustness.rs`, and keep the WCXB `empty`/`markup_leaks` counts flat.
* **HTML fuzzing and real-page checks**: nightly cargo-fuzz target `html` (prefix-invariance oracle, modelled on markkit's fuzz setup); the WCXB gate now also counts empty outputs and markup leaks, so the 70 licensed pages act as a real-site corpus without committing third-party HTML. The leak check flags the pre-#218 attribute leaks.
* **HTML tokenizer pass**: after the `i<st.length` miss, an audit of the hand-written scanners found the same bug family elsewhere: `>` inside quoted attributes (`x-show="n > 0"`, `onclick`, `title`) leaked attribute text into output, `x<3`/`a < b` text was swallowed, `--!>` comments hid the rest of the page, `<br/>` was not a line break, `class=` matched `data-class=`. Root cause: each scanner splits tags itself (first `>` ends a tag, every `<` opens one). `strip_raw_text` became `html_syntax::canonicalize`, a single spec-shaped pass that rewrites input into the subset the scanners read correctly (TM-CONV-001). Tests moved from examples to properties: metamorphic noise invariance and a differential check against html5ever; both fail on the old code. The pass keeps the substantial-`<noscript>` unwrapping from the focus-fallback change; treating noscript as raw text cost 1.5 F1 points on WCXB, which the gate caught. WCXB F1 after: full 0.501, main 0.644, agent 0.662 (was 0.497/0.637/0.656). Replacing the scanners with html5ever (as markkit does) remains the larger alternative.
* **Headers and several URLs**: custom request headers (`headers`, CLI `-H`), kept to the first origin across redirects (TM-INPUT-012). `fetchkit fetch` takes several URLs or `--urls-file` and fetches them concurrently.

* **Crawl**: `fetchkit crawl` / `site_crawl` crawls a whole site breadth first within the map scope, politely (delay, Crawl-delay, Retry-After pause), streaming pages; `--out DIR` writes Markdown files plus a resumable journal. The agent tool's bounded `crawl: true` is unchanged. Threats TM-INPUT-011, TM-DOS-013.
* **Default focus**: unset `content_focus` now means `agent` for Markdown/text (raw HTML stays `full`), after the focus-fallback fix cut agent's lost-half pages to 2 of 70 (full: 1) at F1 0.656 vs 0.497. The `full` default returned menus and footers to agents.

* **Focus fallback**: readable/agent picked tiny blocks (recall ~0.02 on WCXB service and article pages) and `main` trusted any `<main>`/`<article>`; both now need a quarter of the page's non-boilerplate words. Substantial `<noscript>` bodies are kept (Discourse forums served full mode an empty page). Agent F1 0.628 to 0.656, lost-half pages 6 to 2; baseline refreshed.

* **Benchmarks**: new offline WCXB quality gate + throughput ([Benchmarks](operations/benchmarks.md)), baseline on d3a0643: agent F1 0.628, full 0.480; 116 pages/s end to end. Reader_bench (live pages) stays as is.

* **Agent probe cache**: every Markdown fetch sent ten HEAD probes to the page's origin, so a 1,478-page site took ~16,000 requests. `Tool` now caches probe results per origin (bounded, TTL, shared in-flight); new threat TM-DOS-013.
* **TLS config reuse**: building a reqwest client per request rebuilt rustls' platform verifier, which reloads all system root certificates; with 10 agent probes per Markdown fetch that was ~46% of CPU per page (callgrind, firecrawl-blood saved-docs benchmark). The rustls config is now built once per process; clients stay per request (TM-NET-003) and session resumption is off.

* **Raw text and comments**: the tag scanners read `<` inside JavaScript (`i<st.length`) as a tag start; the fake tag ate `</script>`, so the converter stayed in skip mode and returned empty Markdown for every docs.firecrawl.dev (Mintlify) page. Public converter entry points now strip comments and `script`/`style`/`iframe` raw text first (TM-CONV-001). Found by running firecrawl-blood's saved-docs benchmark.

* **Map**: `map` lists a site's URLs from robots.txt sitemaps, `/llms.txt` and start-page links within the start host, honouring robots.txt (new `robots` module). Agents get it as `map: true`. Threats TM-SSRF-012, TM-DOS-012. Prompted by the Firecrawl surface comparison.

* **Conversion polish**: layout tables (presentation role, nested, single column/row, page-like cells) become their content instead of Markdown tables; nested tables convert inside their cell; code fence language from common highlighter conventions and wrappers; non-`full` focus trims menu link rows and copyright lines at the Markdown edges. Ideas from firecrawl-blood / Firecrawl Local.

* **Selectors**: `include_selectors` / `exclude_selectors` (Firecrawl `includeTags`/`excludeTags`) via a streaming CSS-subset matcher, no DOM dependency. New threat TM-DOS-011.

* **Metadata**: `PageMetadata` gains `site_name`, `image`, `favicon`, `keywords`, `page_type` and bounded `json_ld`; JSON-LD only fills fields the HTML left empty. Taken from firecrawl-blood 0.4.0 / Firecrawl metadata.

* **Retries**: a 4xx to `Accept: text/markdown` is asked again for HTML (some sites/CDNs refuse the Markdown Accept, as react.dev did), and a short `Retry-After` on 429/503 is waited out once (`max_retry_wait`, default 10 s); longer waits surface as `retry_after_seconds`. New threat TM-DOS-010. Lessons taken from firecrawl-blood 0.3.1/0.4.1.

* **Character references**: the converter knew ~40 named entities and dropped the text after an `&` that was not one (`AT&T` lost the `T`). It now uses the full WHATWG table (generated by `scripts/gen_html_entities.py`), legacy references without `;`, windows-1252 for `&#128;`-`&#159;`, and decodes attribute values (hrefs with `&amp;`). Lesson taken from firecrawl-blood 0.3.2/0.4.0.
* **Charset decoding**: fetched text bodies were decoded as UTF-8 only, so Shift_JIS, GBK, windows-1251 and other legacy pages came out garbled. Bodies now follow the WHATWG sniffing order (BOM, header, meta/XML declaration, UTF-8, windows-1252) via `encoding_rs`. Lesson taken from firecrawl-blood 0.3.1.

## 2026-12-27

* **Release 0.7.3**: patch release of the maintenance pass with Markkit 0.3.5 as the minimum; no public API change.

* **Maintenance**: Markkit 0.3.4, pdf-inspector 1.27.2, calamine 0.41, tokio 1.55.1; lockfile refresh clears RUSTSEC-2026-0620 (curve25519-dalek) and a yanked pin-project-lite. All checkouts drop persisted credentials. New open threat TM-CONV-005: rakers 0.1.7 pins rquickjs 0.8 (RUSTSEC-2026-0709); its `boa` engine alternative carries a `fast-float` advisory, so `render-rakers` stays opt-in with a sandboxing note until rakers upgrades.

## 2026-11-10

* **Release 0.7.2**: patch release of the linear readable-extraction fix (TM-DOS-009) so bashkit can pick it up; no public API change.

## 2026-11-07

* **Linear readable extraction**: a bashkit security audit found `--content-focus readable`/`agent` quadratic on `'<article>' * N + '</article>'` (each nested open rescanned the rest of the body, and each nested candidate re-scored the same text). Closes are matched in one stack pass, searches resume from cached positions, and scored bytes are capped at 8x the document. See [Threat Model](security/threat-model.md), TM-DOS-009.

## 2026-11-03

* **Release 0.7.1**: patch release of the dependency maintenance pass (Markkit 0.3.1, pdf-inspector 1.25); no public API change.

* **Maintenance**: Markkit minimum 0.3.1; `pdf-inspector` moves to the 1.x line (1.25, `lopdf` 0.45) keeping the nested-object bound; quick-xml 0.42 (string-typed names) for the deprecated `office` converter and DOCX table limits; calamine 0.38, ed25519-dalek 3, base64 0.23, pyo3 0.30. CI actions on Node 24 majors.

## 2026-11-01

* **Release 0.7.0**: ships the embeddable CLI library for bashkit's `fetchkit` builtin; Markkit 0.3 so bashkit links one Markkit. Minor bump for the `reqwest-tls` feature split.

* **Embeddable CLI**: The CLI moved into the `fetchkit_cli` library (`run(args, &dyn CliHost)`) so bashkit can ship a `fetchkit` builtin with the identical interface. Hosts own stdio, env, MCP, and egress, and can refuse host-only flags. reqwest TLS/compression moved behind the default `reqwest-tls` feature; clap default features off; Markkit 0.2.

## 2026-10-27

* **Social media**: Add public TikTok/Vimeo/SoundCloud oEmbed metadata fetching with fixed endpoints, policy enforcement, bounded output and explicit media limits. Extend YouTube URL matching to Shorts/live/embeds and validate IDs before API query construction.

## 2026-10-25

* **Publishing authentication**: Bind both Rust crates to GitHub OIDC in `publish.yml`; publishing jobs use short-lived tokens from a pinned official auth action, with no legacy secret fallback. Document recovery from current main with the original immutable release source tag and actual registry consumer verification.

## 2026-10-23

* **Release 0.6.0**: Replace the temporary Markkit git override with registry minimum 0.1.1; require Tokio 1.54.1 for RUSTSEC-2026-0386. Publish both Rust crates with `--locked`. The minor bump reflects public `FetchOptions` changes already accumulated since 0.5.0; see the changelog migration notes.

## 2026-10-22

* **Parser security**: Require PDF inspector 0.1.8 with bounded nested-object parsing and preserve ZIP 9 Office lookup compatibility. The exact patched Markkit source revision is temporary until its registry release; Fetchkit publication must first replace the root-only override with a patched registry minimum.

## 2026-10-13

* **Credential redaction**: `DocumentConversionSettings` now redacts present Cloudflare tokens in compact/pretty `Debug`, including clones and after build, independently of backend features. Public string storage remains unchanged; explicit field logging and downstream diagnostic access remain caller responsibilities (TM-LEAK-007).

## 2026-10-12

* **DOCX table budgets**: Both local backends now admit table dimensions and padded cell work before conversion; the deprecated renderer additionally admits exact Markdown bytes before allocation. Tiny offline fixtures cover limits, escaping and normal output under TM-DOS-008.

* **Office backend**: `markkit` (`MarkkitConverter`, `docs-markkit`, default) is now the Office converter for DOCX/XLSX/XLS/ODS; the in-crate `office` converter is deprecated, off by default, excluded from `docs-all`, and remains the only PPTX/XLSB backend when enabled. TM-DOS-008 now describes markkit's limits.
* **Document conversion**: Replaced the PDF and Office processors with one `DocumentProcessor` running a configurable, per-format `DocumentConverter` chain; added feature-gated converters (`docs-pdf`, `docs-office`, `docs-cloudflare`, `docs-http`), a separate 25 MB document cap, remote-converter opt-in, and threats TM-LEAK-006/007.
* **Office documents**: Added the local Office processor (DOCX, PPTX, XLSX, XLS, ODS) to the fetchers and tool contract, its zip-bomb threat TM-DOS-008, and the Markdown-first `Accept` header.

## 2026-08-08

* **HTML processing**: Routed HTML extraction and Markdown/text conversion through the content processor registry, added a replaceable native converter, expanded structural fidelity for code, tables, footnotes, math, callouts, and related rich content, and bounded nested conversion depth.
* **Migration**: Replaced the unindexed specification directory with an OKF v0.2 bundle organized by foundations, integrations, security, and operations.
* **Process**: Added a maintenance contract and automated conformance checks so durable engineering knowledge changes with the implementation.
