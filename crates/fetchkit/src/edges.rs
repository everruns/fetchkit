//! Trimming navigation and copyright blocks left at the edges of converted Markdown.
//!
//! DECISION: boilerplate removal in HTML misses menus that aren't marked up as `<nav>`
//! (link rows in plain `<div>`s) and footer lines. After conversion, blocks before the
//! first and after the last paragraph of prose are dropped when they are rows of short
//! links, and a closing copyright line is dropped. Only pages with enough prose are touched,
//! code and headings never are, and a block right under a subheading stays (it is a list
//! the page means). Runs for `main`, `readable` and `agent` focus; `full` keeps everything.
//! Idea from Firecrawl's `strip_edge_link_blocks` as described by firecrawl-blood.

/// Prose characters (outside links) a page needs before its edges are looked at.
const ENOUGH_PROSE: usize = 500;

#[derive(Debug, Default, Clone, Copy)]
struct Block {
    start: usize,
    end: usize,
    code: bool,
    heading: bool,
    visible: usize,
    link_text: usize,
    links: usize,
    images: bool,
    listish: bool,
}

impl Block {
    fn prose_chars(&self) -> usize {
        self.visible.saturating_sub(self.link_text)
    }

    fn is_prose(&self) -> bool {
        !self.code && !self.heading && !self.listish && self.prose_chars() >= 60
    }

    /// A row of short links: a menu, breadcrumbs, social buttons.
    fn is_link_row(&self) -> bool {
        !self.code
            && !self.heading
            && !self.images
            && self.links >= 3
            && self.visible <= ENOUGH_PROSE
            && self.link_text * 100 >= self.visible * 80
            && self.link_text / self.links <= 30
    }
}

/// Lengths of the fence that `line` opens or closes, or 0.
fn fence_len(line: &str) -> usize {
    let trimmed = line.trim_start_matches([' ', '>', '-']);
    let ticks = trimmed.bytes().take_while(|b| *b == b'`').count();
    let tildes = trimmed.bytes().take_while(|b| *b == b'~').count();
    if ticks >= 3 {
        ticks
    } else if tildes >= 3 {
        tildes
    } else {
        0
    }
}

/// Blank-line separated blocks, keeping fenced code whole.
fn split_blocks(md: &str) -> Vec<Block> {
    let mut blocks = Vec::new();
    let mut fence = 0;
    let mut open: Option<usize> = None;
    let mut offset = 0;
    for line in md.split_inclusive('\n') {
        let len = fence_len(line);
        if len > 0 {
            if fence == 0 {
                fence = len;
            } else if len >= fence {
                fence = 0;
            }
        }
        if line.trim().is_empty() && fence == 0 {
            if let Some(start) = open.take() {
                blocks.push(Block {
                    start,
                    end: offset,
                    ..Block::default()
                });
            }
        } else if open.is_none() {
            open = Some(offset);
        }
        offset += line.len();
    }
    if let Some(start) = open {
        blocks.push(Block {
            start,
            end: md.len(),
            ..Block::default()
        });
    }
    for block in &mut blocks {
        measure(&md[block.start..block.end], block);
    }
    blocks
}

fn measure(text: &str, block: &mut Block) {
    let first = text.trim_start();
    block.code = fence_len(first.lines().next().unwrap_or("")) > 0;
    block.heading = first.starts_with('#');
    block.listish = first.starts_with(['-', '*', '|', '+'])
        || first
            .split('.')
            .next()
            .is_some_and(|n| n.len() < 4 && n.chars().all(|c| c.is_ascii_digit()) && !n.is_empty());
    block.images = text.contains("![");
    if block.code {
        return;
    }
    let bytes = text.as_bytes();
    let mut depth = 0usize;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        match b {
            b'[' => depth += 1,
            b']' if depth > 0 => {
                depth -= 1;
                if bytes.get(i + 1) == Some(&b'(') {
                    // Skip the destination; it is not visible text.
                    let mut parens = 0usize;
                    let mut j = i + 1;
                    while j < bytes.len() {
                        match bytes[j] {
                            b'(' => parens += 1,
                            b')' => {
                                parens -= 1;
                                if parens == 0 {
                                    break;
                                }
                            }
                            _ => {}
                        }
                        j += 1;
                    }
                    if depth == 0 {
                        block.links += 1;
                    }
                    i = j + 1;
                    continue;
                }
            }
            _ if b.is_ascii_whitespace()
                || matches!(b, b'*' | b'_' | b'`' | b'|' | b'!' | b'-' | b'>') => {}
            // Count characters, not bytes: skip UTF-8 continuation bytes.
            _ if b & 0xC0 == 0x80 => {}
            _ => {
                block.visible += 1;
                if depth > 0 {
                    block.link_text += 1;
                }
            }
        }
        i += 1;
    }
}

fn is_copyright(text: &str) -> bool {
    let lower = text.to_lowercase();
    lower.contains('©') || lower.contains("all rights reserved") || lower.contains("(c) 20")
}

/// `md` without link rows before the first and after the last paragraph of prose, and without
/// a closing copyright line. Pages with little prose come back unchanged.
pub(crate) fn trim_edges(md: &str) -> String {
    let blocks = split_blocks(md);
    let Some(first) = blocks.iter().position(Block::is_prose) else {
        return md.to_string();
    };
    let last = blocks.iter().rposition(Block::is_prose).unwrap_or(first);
    let prose: usize = blocks
        .iter()
        .filter(|b| b.is_prose())
        .map(Block::prose_chars)
        .sum();
    if prose < ENOUGH_PROSE {
        return md.to_string();
    }

    let mut out = String::with_capacity(md.len());
    let mut dropped = false;
    for (i, block) in blocks.iter().enumerate() {
        let text = md[block.start..block.end].trim_end();
        let at_edge = i < first || i > last;
        let under_subheading = i > 0 && md[blocks[i - 1].start..].starts_with("##");
        let drop = at_edge
            && !block.code
            && !under_subheading
            && (block.is_link_row()
                || (i > last
                    && !block.heading
                    && block.visible <= 200
                    && block.links <= 6
                    && is_copyright(text)));
        if drop {
            dropped = true;
            continue;
        }
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(text);
    }
    if !dropped {
        return md.to_string();
    }
    out.push('\n');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prose() -> String {
        "This paragraph is the actual article text and it goes on for a while. ".repeat(10)
    }

    #[test]
    fn drops_menus_and_copyright_at_edges() {
        let md = format!(
            "[Home](/) [Docs](/docs) [Blog](/blog) [Pricing](/pricing)\n\n# Title\n\n{p}\n\n{p}\n\n[Twitter](https://t) · [GitHub](https://g) · [Discord](https://d)\n\n© 2026 Example Inc. All rights reserved.\n",
            p = prose()
        );
        let out = trim_edges(&md);
        assert!(out.starts_with("# Title"), "{out}");
        assert!(
            !out.contains("Pricing") && !out.contains("Discord") && !out.contains('©'),
            "{out}"
        );
        assert_eq!(out.matches("actual article").count(), 20);
    }

    #[test]
    fn short_pages_are_left_alone() {
        let md = "[Home](/) [Docs](/docs) [Blog](/blog)\n\nShort text.\n\n© 2026\n";
        assert_eq!(trim_edges(md), md);
    }

    #[test]
    fn link_lists_under_a_subheading_stay() {
        let md = format!(
            "{p}\n\n## Related\n\n[One](/1) [Two](/2) [Three](/3)\n",
            p = prose()
        );
        assert_eq!(trim_edges(&md), md);
    }

    #[test]
    fn links_inside_prose_stay() {
        let md = format!(
            "{p}\n\nSee [one](/1), [two](/2) and [three](/3) for the long explanations that follow here in detail.\n\n{p}\n",
            p = prose()
        );
        assert_eq!(trim_edges(&md), md);
    }

    #[test]
    fn code_blocks_are_never_dropped() {
        let md = format!(
            "```\n[a](/a) [b](/b) [c](/c)\n\n[d](/d)\n```\n\n{p}\n\n```\n© 2026 code\n```\n",
            p = prose()
        );
        assert_eq!(trim_edges(&md), md);
    }

    #[test]
    fn hostile_input_does_not_panic() {
        for md in ["", "\n\n\n", "[", "](", "[a](", "```", "é[é](é)é", "© ©"] {
            let _ = trim_edges(md);
        }
        let deep = "[".repeat(10_000) + &"](x)".repeat(10_000);
        let _ = trim_edges(&deep);
    }
}
