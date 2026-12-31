#!/usr/bin/env python3
"""Score the html_backends experiment (option C vs option D vs current) on WCXB.

  cargo run --release -p fetchkit --example html_backends -- [--corpus DIR]
  python3 scripts/bench/html_backends.py [--corpus DIR]

Uses wcxb.py's scorer, visible-text reduction, leak and empty checks unchanged, so the
numbers line up with the Quality Benchmark gate. Prints one table per focus mode plus
per-page wins/losses against `current`.
"""
import argparse
import json
import statistics
import sys
from concurrent.futures import ProcessPoolExecutor
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import wcxb  # noqa: E402

MODES = ["full", "main", "readable", "agent"]


def score_one(job):
    corpus, backend, mode, pid, category = job
    scorer = wcxb.load_scorer()
    markdown = (corpus / "backends" / backend / mode / f"{pid}.md").read_text(encoding="utf-8")
    truth = json.loads((corpus / f"truth/{pid}.json").read_text())
    row = wcxb.score_page(scorer, markdown, truth)
    row.update(id=pid, category=category, leak=bool(wcxb.markup_leak(markdown)),
               empty=len(wcxb.visible_text(markdown).strip()) < wcxb.EMPTY_CHARS)
    return backend, mode, row


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--corpus", type=Path, default=wcxb.CACHE)
    args = parser.parse_args()
    corpus = args.corpus.resolve()
    manifest = json.loads((corpus / "manifest.json").read_text())
    timing = json.loads((corpus / "backends/timing.json").read_text())
    backends = [b for b in timing["backends"] if b != "parse_only"]
    jobs = [(corpus, b, m, p["id"], p["category"]) for b in backends for m in MODES for p in manifest["pages"]]
    rows = {}
    with ProcessPoolExecutor() as pool:
        for backend, mode, row in pool.map(score_one, jobs, chunksize=32):
            rows.setdefault((backend, mode), []).append(row)

    summary = {"pages": len(manifest["pages"]), "timing": timing, "modes": {}}
    print(f"WCXB, {len(manifest['pages'])} pages; ms/page = one thread, in-process\n")
    for mode in MODES:
        print(f"### {mode}\n")
        print("| backend | F1 | precision | recall | lost >half | empty | leaks | better / worse vs current | ms/page |")
        print("|---|---:|---:|---:|---:|---:|---:|---:|---:|")
        base = {r["id"]: r["f1"] for r in rows[("current", mode)]}
        for b in backends:
            rs = rows[(b, mode)]
            better = sum(1 for r in rs if r["f1"] > base[r["id"]] + 0.05)
            worse = sum(1 for r in rs if r["f1"] < base[r["id"]] - 0.05)
            s = {
                "f1": round(statistics.mean(r["f1"] for r in rs), 4),
                "precision": round(statistics.mean(r["precision"] for r in rs), 4),
                "recall": round(statistics.mean(r["recall"] for r in rs), 4),
                "lost_half": sum(r["recall"] < 0.5 for r in rs),
                "empty": sum(r["empty"] for r in rs),
                "leaks": sum(r["leak"] for r in rs),
                "better": better, "worse": worse,
                "ms": timing["backends"][b]["ms_per_page"][mode],
                "f1_by_type": {c: round(statistics.mean(r["f1"] for r in rs if r["category"] == c), 3)
                               for c in sorted({r["category"] for r in rs})},
            }
            summary["modes"].setdefault(mode, {})[b] = s
            print(f"| {b} | {s['f1']:.3f} | {s['precision']:.3f} | {s['recall']:.3f} | {s['lost_half']} | {s['empty']} | {s['leaks']} | {better} / {worse} | {s['ms']} |")
        print()
    print(f"html5ever parse only: {timing['backends']['parse_only']['ms_per_page']} ms/page, mean page {timing['mean_page_kb']} KB")
    (corpus / "backends/summary.json").write_text(json.dumps(summary, indent=1))


if __name__ == "__main__":
    main()
