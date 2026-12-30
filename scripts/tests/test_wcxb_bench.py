"""Contract tests for scripts/bench/wcxb.py (no network, no markdown dependency)."""
import importlib.util
import json
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1] / "bench"
spec = importlib.util.spec_from_file_location("wcxb_bench", ROOT / "wcxb.py")
wcxb = importlib.util.module_from_spec(spec)
spec.loader.exec_module(wcxb)


class WcxbBenchTests(unittest.TestCase):
    def test_pinned_selection_is_ten_per_type(self):
        pages = json.loads((ROOT / "wcxb-pages.json").read_text())["pages"]
        self.assertEqual(len(pages), 70)
        self.assertEqual(len({p["id"] for p in pages}), 70)
        counts = {}
        for page in pages:
            counts[page["category"]] = counts.get(page["category"], 0) + 1
        self.assertEqual(set(counts.values()), {10})

    def test_git_blob_sha1(self):
        self.assertEqual(wcxb.git_sha1(b"hello\n"), "ce013625030ba8dba906f756967f9e9ca394464a")

    def test_page_ids_cannot_escape_the_cache(self):
        for bad in ["../x", "1/2", "", "0001.html"]:
            with self.assertRaises(ValueError):
                wcxb.page_id({"id": bad})
        self.assertEqual(wcxb.page_id({"id": "0042"}), "0042")

    def test_cached_file_with_wrong_checksum_is_not_trusted(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "x"
            path.write_bytes(b"tampered")
            with self.assertRaises(ValueError):
                wcxb.fetch(path, "https://example.com/not-pinned", "0" * 40)

    def test_gate_flags_regressions_and_lost_pages(self):
        mode = {m: 0.5 for m in wcxb.METRICS} | {"lost_half": 2}
        baseline = {"modes": {m: dict(mode) for m in wcxb.MODES}}
        same = {"modes": {m: dict(mode) for m in wcxb.MODES}}
        wcxb.gate(same, baseline)
        worse = {"modes": {m: dict(mode) for m in wcxb.MODES}}
        worse["modes"]["agent"]["f1"] = 0.49
        with self.assertRaises(SystemExit):
            wcxb.gate(worse, baseline)
        lost = {"modes": {m: dict(mode) for m in wcxb.MODES}}
        lost["modes"]["main"]["lost_half"] = 3
        with self.assertRaises(SystemExit):
            wcxb.gate(lost, baseline)

        leaky = {"modes": {m: dict(mode) for m in wcxb.MODES}}
        leaky["modes"]["full"]["markup_leaks"] = 1
        with self.assertRaises(SystemExit):
            wcxb.gate(leaky, baseline)
        empty = {"modes": {m: dict(mode) for m in wcxb.MODES}}
        empty["modes"]["agent"]["empty"] = 1
        with self.assertRaises(SystemExit):
            wcxb.gate(empty, baseline)

    def test_markup_leak_ignores_code(self):
        self.assertIsNone(wcxb.markup_leak("Use `<div class=\"x\">` and\n\n```html\n<script>x()</script>\n```\n"))
        self.assertIsNotNone(wcxb.markup_leak('text b)go()" x-show="n'))
        self.assertIsNotNone(wcxb.markup_leak("before <!-- hidden"))
        self.assertIsNotNone(wcxb.markup_leak("a </div> b"))
        self.assertIsNone(wcxb.markup_leak("x < 3 and a > b, [link](/x)"))


if __name__ == "__main__":
    unittest.main()
