#!/usr/bin/env python3
"""Offline extraction-quality benchmark on pinned WCXB pages, with a regression gate.

  python3 scripts/bench/wcxb.py prepare            # download + verify the 70 pinned pages
  cargo run --release -p fetchkit --example wcxb_bench   # convert every page in every focus mode
  python3 scripts/bench/wcxb.py score              # score, compare with baseline.json
  python3 scripts/bench/wcxb.py score --write-baseline

Decisions:
- Inputs are immutable: each HTML/annotation file is checked against its pinned git
  blob SHA-1 from the WCXB repository at a fixed commit. A bad cache is repaired only
  from that pinned URL. The page selection is markkit's public-benchmark PR slice
  (ten per page type, test-split duplicates excluded), so the two projects' numbers
  are comparable.
- Scoring uses WCXB's own scorer (vendor/wcxb/evaluate.py, CC-BY-4.0): word-level
  F1 against the annotated main content, plus "with" snippets (must appear) and
  "without" snippets (boilerplate that must not). Markdown is rendered and reduced
  to visible text first, as markkit does, so link URLs and syntax don't count.
- Only quality is gated (absolute tolerance 0.005 per metric and mode). Throughput
  depends on the machine, so it is recorded in the baseline but never gated.
- The pages double as a real-site robustness corpus without committing third-party
  HTML: `empty` counts outputs with almost no text (the `i<st.length` failure blanked
  whole sites), `markup_leaks` counts outputs where tags, comments or attributes leaked
  outside code (`x-show="n > 0"` style bugs). Neither may rise above the baseline;
  offending pages are listed. A few leaks are the source's own visible text (a stray
  `class="..."` in a page body), which browsers show too.
"""
import argparse
import gzip
import hashlib
import importlib.util
import io
import json
import re
import statistics
import sys
import urllib.request
from html.parser import HTMLParser
from pathlib import Path

ROOT = Path(__file__).resolve().parent
REPO = ROOT.parents[1]
CACHE = REPO / "target/bench/wcxb"
PAGES = json.loads((ROOT / "wcxb-pages.json").read_text())
BASELINE = ROOT / "baseline.json"
MODES = ["full", "main", "readable", "agent"]
METRICS = ["f1", "precision", "recall", "with_recall", "boilerplate_exclusion"]
TOLERANCE = 0.005
MAX_BYTES = 50 * 1024 * 1024


def git_sha1(data):
    return hashlib.sha1(f"blob {len(data)}\0".encode() + data).hexdigest()


def fetch(path, url, expected):
    if path.is_file() and git_sha1(path.read_bytes()) == expected:
        return path.read_bytes()
    if not url.startswith("https://raw.githubusercontent.com/Murrough-Foley/web-content-extraction-benchmark/"):
        raise ValueError("not the pinned corpus host")
    request = urllib.request.Request(url, headers={"User-Agent": "fetchkit-bench/1"})
    with urllib.request.urlopen(request, timeout=60) as response:
        data = response.read(MAX_BYTES + 1)
    if len(data) > MAX_BYTES or git_sha1(data) != expected:
        raise ValueError(f"checksum mismatch: {url}")
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_suffix(path.suffix + ".tmp")
    tmp.write_bytes(data)
    tmp.replace(path)
    return data


def page_id(page):
    if not page["id"].isdigit():
        raise ValueError("invalid page id")
    return page["id"]


def prepare(_args):
    base = f"https://raw.githubusercontent.com/Murrough-Foley/web-content-extraction-benchmark/{PAGES['commit']}"
    manifest = []
    for page in PAGES["pages"]:
        pid, split = page_id(page), page["split"]
        if split not in {"dev", "test"}:
            raise ValueError("invalid split")
        zipped = fetch(CACHE / f"src/{pid}.html.gz", f"{base}/{split}/html/{pid}.html.gz", page["html_sha1"])
        with gzip.GzipFile(fileobj=io.BytesIO(zipped)) as stream:
            html = stream.read(MAX_BYTES + 1)
        if len(html) > MAX_BYTES:
            raise ValueError("decompressed HTML exceeds 50 MiB")
        (CACHE / "html").mkdir(parents=True, exist_ok=True)
        (CACHE / f"html/{pid}.html").write_bytes(html)
        fetch(CACHE / f"truth/{pid}.json", f"{base}/{split}/ground-truth/{pid}.json", page["truth_sha1"])
        manifest.append({"id": pid, "category": page["category"]})
    (CACHE / "manifest.json").write_text(json.dumps({"commit": PAGES["commit"], "pages": manifest}, indent=1))
    print(f"{len(manifest)} pages ready in {CACHE}")


def load_scorer():
    spec = importlib.util.spec_from_file_location("wcxb_evaluate", ROOT / "vendor/wcxb/evaluate.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class VisibleText(HTMLParser):
    BLOCKS = {"p", "div", "li", "td", "th", "tr", "h1", "h2", "h3", "h4", "h5", "h6", "pre"}

    def __init__(self):
        super().__init__(convert_charrefs=True)
        self.parts = []

    def handle_data(self, value):
        self.parts.append(value)

    def handle_starttag(self, tag, attrs):
        if tag == "br":
            self.parts.append("\n")

    def handle_endtag(self, tag):
        if tag in self.BLOCKS:
            self.parts.append("\n")


def visible_text(markdown):
    from markdown_it import MarkdownIt
    parser = VisibleText()
    parser.feed(MarkdownIt("commonmark").enable("table").render(markdown))
    return "".join(parser.parts)


def score_page(scorer, markdown, truth):
    gt = truth["ground_truth"]
    text = visible_text(markdown)
    precision, recall, f1 = scorer.word_f1(text, gt.get("main_content") or "")
    row = {"f1": f1, "precision": precision, "recall": recall}
    if gt.get("with"):
        row["with_recall"] = scorer.snippet_check(text, gt["with"])
    if gt.get("without"):
        row["boilerplate_exclusion"] = 1 - scorer.snippet_check(text, gt["without"])
    return row


LEAK = re.compile(
    r"</?(script|style|div|span|iframe|noscript|template|svg|button|input|select)\b[^>]*>"
    r"|<!--|\s(on[a-z]+|x-[a-z]+|data-[a-z-]+|class|style)\s*=\s*[\"']",
    re.I,
)
EMPTY_CHARS = 40


def markup_leak(markdown):
    """First leaked tag/comment/attribute outside code, or None."""
    prose = re.sub(r"(```|~~~).*?\1", "", markdown, flags=re.S)
    prose = re.sub(r"`[^`\n]*`", "", prose)
    match = LEAK.search(prose)
    return prose[max(0, match.start() - 40):match.end() + 20] if match else None


def mean(rows, key):
    values = [r[key] for r in rows if key in r]
    return round(statistics.mean(values), 4) if values else None


def score(args):
    scorer = load_scorer()
    manifest = json.loads((CACHE / "manifest.json").read_text())
    out = CACHE / "out"
    timing = json.loads((out / "timing.json").read_text())
    if timing.get("pages") != len(manifest["pages"]):
        raise SystemExit("run the wcxb_bench example on the prepared corpus first")
    result = {"pages": len(manifest["pages"]), "commit": manifest["commit"], "modes": {}}
    for mode in MODES:
        rows = []
        for page in manifest["pages"]:
            pid = page_id(page)
            path = out / mode / f"{pid}.md"
            if not path.is_file():
                raise SystemExit(f"missing output {path}")
            truth = json.loads((CACHE / f"truth/{pid}.json").read_text())
            markdown = path.read_text(encoding="utf-8")
            row = dict(score_page(scorer, markdown, truth), category=page["category"], id=pid)
            row["leak"] = markup_leak(markdown)
            row["empty"] = len(visible_text(markdown).strip()) < EMPTY_CHARS
            rows.append(row)
        summary = {m: mean(rows, m) for m in METRICS}
        summary["lost_half"] = sum(1 for r in rows if r["recall"] < 0.5)
        summary["empty"] = sum(1 for r in rows if r["empty"])
        summary["markup_leaks"] = sum(1 for r in rows if r["leak"])
        summary["leak_pages"] = {r["id"]: r["leak"] for r in rows if r["leak"]}
        summary["f1_by_type"] = {c: mean([r for r in rows if r["category"] == c], "f1")
                                 for c in sorted({r["category"] for r in rows})}
        result["modes"][mode] = summary
    result["throughput"] = timing["throughput"]
    report(result)
    if args.write_baseline:
        BASELINE.write_text(json.dumps(result, indent=1) + "\n")
        print(f"baseline written to {BASELINE.relative_to(REPO)}")
        return
    gate(result, json.loads(BASELINE.read_text()))


def report(result):
    print(f"WCXB, {result['pages']} pages (word F1 vs annotated main content)\n")
    print(f"| mode | F1 | precision | recall | with | boilerplate out | lost >half | empty | markup leaks |")
    print(f"|---|---:|---:|---:|---:|---:|---:|---:|---:|")
    for mode, s in result["modes"].items():
        print(f"| {mode} | {s['f1']:.3f} | {s['precision']:.3f} | {s['recall']:.3f} | {s['with_recall']:.3f} | {s['boilerplate_exclusion']:.3f} | {s['lost_half']} | {s['empty']} | {s['markup_leaks']} |")
    for mode, s in result["modes"].items():
        for pid, snippet in s["leak_pages"].items():
            print(f"  leak {mode} {pid}: {snippet!r}")
    t = result["throughput"]
    print(f"\nthroughput (not gated): {json.dumps(t)}")


def gate(result, baseline):
    failures = []
    for mode in MODES:
        for metric in METRICS:
            now, then = result["modes"][mode][metric], baseline["modes"][mode][metric]
            if now is not None and then is not None and now < then - TOLERANCE:
                failures.append(f"{mode} {metric}: {now:.4f} < baseline {then:.4f}")
        for count in ["lost_half", "empty", "markup_leaks"]:
            now, then = result["modes"][mode].get(count, 0), baseline["modes"][mode].get(count, 0)
            if now > then:
                failures.append(f"{mode} {count}: {now} > baseline {then}")
    if failures:
        print("\nREGRESSION:\n  " + "\n  ".join(failures))
        raise SystemExit(1)
    better = [f"{m} f1 +{result['modes'][m]['f1'] - baseline['modes'][m]['f1']:.4f}" for m in MODES
              if result["modes"][m]["f1"] > baseline["modes"][m]["f1"] + TOLERANCE]
    print("\nno regression" + (f"; improved: {', '.join(better)} (refresh with --write-baseline)" if better else ""))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = parser.add_subparsers(dest="command", required=True)
    sub.add_parser("prepare").set_defaults(run=prepare)
    s = sub.add_parser("score")
    s.add_argument("--write-baseline", action="store_true")
    s.set_defaults(run=score)
    args = parser.parse_args()
    args.run(args)
