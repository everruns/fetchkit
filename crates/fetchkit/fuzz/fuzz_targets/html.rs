//! HTML converters: no panic, deterministic, bounded output, and prefix invariance.
//!
//! Prefix invariance is the oracle that would have caught `i<st.length`: markup that
//! browsers never render (a script with `<` and `</p>` in strings, a comment holding
//! `>`) placed before any input must not change what any converter returns, because
//! the tokenizer is back in its data state after it.
#![no_main]

use fetchkit::{
    extract_headings, extract_readable_content, html_to_markdown, html_to_text, strip_boilerplate,
};
use libfuzzer_sys::fuzz_target;

/// Inputs above this size are skipped: limits are tested elsewhere.
const MAX_INPUT: usize = 64 * 1024;

const NOISE: &str = "<script>for(var i=0;i<st.length;i++){x='</p><p>';}</script>\
<style>a>b{content:'<div>'}</style><!-- a > <p>b</p> --!>";

fn outputs(html: &str) -> [String; 4] {
    [
        html_to_markdown(html),
        html_to_text(html),
        html_to_markdown(&strip_boilerplate(html)),
        extract_readable_content(html).unwrap_or_default(),
    ]
}

fuzz_target!(|data: &[u8]| {
    if data.len() > MAX_INPUT {
        return;
    }
    let html = String::from_utf8_lossy(data);
    let first = outputs(&html);
    assert_eq!(first, outputs(&html), "non-deterministic");
    let _ = extract_headings(&html);
    let _ = fetchkit::extract_metadata(&html);
    for out in &first {
        // Links and entity expansion can grow text, but never without bound.
        assert!(
            out.len() <= 16 * html.len() + 1024,
            "output blew up: {}",
            out.len()
        );
    }
    let noisy = format!("{NOISE}{html}");
    assert_eq!(outputs(&noisy), first, "unrendered prefix changed output");
});
