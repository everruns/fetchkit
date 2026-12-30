---
type: Playbook
title: Benchmarks
description: Offline WCXB extraction-quality gate and throughput measurement, with the committed baseline and how to refresh it.
tags:
  - fetchkit
  - benchmarks
  - quality
  - operations
---

# Benchmarks

## Abstract

`scripts/bench/` plus the `wcxb_bench` example measure how well fetchkit extracts
main content and how fast it does it, offline and reproducibly. CI gates quality
against `scripts/bench/baseline.json`; throughput is recorded, never gated.

## Requirements

1. **Corpus**: 70 pinned pages from WCXB (Web Content Extraction Benchmark) at a
   fixed commit, ten per page type (article, collection, documentation, forum,
   listing, product, service). Same selection as markkit's public-benchmark PR
   slice, so the two projects compare directly. Each file is checked against its
   git blob SHA-1; a bad cache is repaired only from the pinned URL.
2. **Pipeline**: pages are served from memory over 127.0.0.1 and fetched with
   `Tool::execute` in each focus mode (`full`, `main`, `readable`, `agent`), so the
   score covers charset sniffing, processors, agent probes and edge trimming. No
   internet during the run.
3. **Scoring**: WCXB's own scorer (vendored, CC-BY-4.0): word F1 against the
   annotated main content, `with` snippets (content that must appear) and
   `without` snippets (boilerplate that must not). Markdown is rendered and
   reduced to visible text first. `lost_half` counts pages with recall < 0.5,
   the failure an agent can't recover from. The same pages are the real-site
   robustness corpus (no third-party HTML is committed): `empty` counts outputs
   with under 40 visible characters, `markup_leaks` counts outputs where a tag,
   comment or attribute (`class="`, `x-show="`, `onclick="`) appears outside code.
   The leak check flags the pre-#218 attribute leaks (Alpine `x-data`, Shopify
   attributes); the 1-2 left in the baseline are the pages' own visible text.
4. **Gate**: any metric of any mode more than 0.005 below the baseline, or more
   `lost_half`, `empty` or `markup_leaks` pages, fails. Improvements are recorded with `--write-baseline`
   in the same PR, never by CI.
5. **Throughput**: in-process `HtmlProcessor` conversion (ms/page, MB/s, one
   thread) and end-to-end `Tool::execute` pages/s at concurrency 16 over
   loopback. Reported with the CPU count; compare only on the same machine.

## Run

```bash
python3 -m pip install --require-hashes -r scripts/bench/requirements.txt
python3 scripts/bench/wcxb.py prepare
cargo run --release -p fetchkit --example wcxb_bench
python3 scripts/bench/wcxb.py score                  # gate
python3 scripts/bench/wcxb.py score --write-baseline # after an intended improvement
```

## Baseline

2026-12-30, focus-fallback change on `1ed695a`, 4 CPUs:

| mode | F1 | precision | recall | boilerplate out | lost > half |
|---|---:|---:|---:|---:|---:|
| full | 0.497 | 0.385 | 0.976 | 0.132 | 1 |
| main | 0.637 | 0.531 | 0.961 | 0.604 | 2 |
| readable / agent | 0.656 | 0.552 | 0.954 | 0.687 | 2 |

`agent` is the default focus for Markdown/text since this change.
Before it (`d3a0643`): agent 0.628 F1 with 6 lost-half pages, main 0.624 / 8,
full 0.480 / 3. Throughput: 6.3-7.4 ms/page in-process, 90-115 pages/s end to
end (noisy on a shared 4-core VM). The remaining lost page with gold text,
`0581`, is a product page whose readable pick drops the spec tables.

## External comparisons

Same-machine comparisons against firecrawl-blood (fcb) used its own saved-pages
harness (`bench/load.ts`, docs.firecrawl.dev corpus) plus a 172-page WCXB run:
fcb's main-content default scored F1 0.859; fetchkit's best mode 0.749 (2026-12-30).

## See also

- [Agent Resource Discovery](../integrations/agent-discovery.md) — probes included in end-to-end throughput
- [Fetcher System](../foundations/fetchers.md) — pipeline exercised by the benchmark
