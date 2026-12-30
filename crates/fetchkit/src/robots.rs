//! robots.txt (RFC 9309) for site discovery: which paths a crawler may fetch, the sitemaps
//! a site lists, and the pause it asks for.
//!
//! DECISION: the group for our product token wins over `*`; within a group the longest
//! matching rule wins and `Allow` wins a tie; `*` and `$` wildcards; rules match the path
//! plus query. Unparseable lines are ignored. Bounded: 512 KiB of input, 2,048 rules.

/// Most robots.txt read (RFC 9309 asks for at least 500 KiB).
pub(crate) const MAX_ROBOTS_BYTES: usize = 512 * 1024;
const MAX_RULES: usize = 2048;
const MAX_SITEMAPS: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Rule {
    allow: bool,
    pattern: String,
}

/// The parts of a robots.txt that apply to one user agent.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Robots {
    rules: Vec<Rule>,
    /// `Sitemap:` lines, in file order.
    pub sitemaps: Vec<String>,
    /// `Crawl-delay` in seconds for our group, when given.
    pub crawl_delay: Option<f64>,
}

impl Robots {
    /// Parse `body` for `product` (e.g. `fetchkit`), matched case-insensitively.
    pub fn parse(body: &str, product: &str) -> Self {
        let body = &body[..floor_char_boundary(body, MAX_ROBOTS_BYTES)];
        let product = product.to_ascii_lowercase();

        // Groups: (agents, rules, delay). Consecutive user-agent lines share a group.
        let mut groups: Vec<(Vec<String>, Vec<Rule>, Option<f64>)> = Vec::new();
        let mut sitemaps = Vec::new();
        let mut collecting_agents = false;
        let mut total_rules = 0;
        for raw in body.lines() {
            let line = raw.split('#').next().unwrap_or("");
            let Some((key, value)) = line.split_once(':') else {
                continue;
            };
            // Some files put a no-break space or tab before the colon.
            let key = key
                .trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
                .to_ascii_lowercase();
            let value = value.trim();
            match key.as_str() {
                "user-agent" => {
                    if !collecting_agents {
                        groups.push((Vec::new(), Vec::new(), None));
                        collecting_agents = true;
                    }
                    if let Some(group) = groups.last_mut() {
                        group.0.push(value.to_ascii_lowercase());
                    }
                }
                "allow" | "disallow" => {
                    collecting_agents = false;
                    if total_rules >= MAX_RULES {
                        continue;
                    }
                    if let Some(group) = groups.last_mut() {
                        // `Disallow:` with nothing allows everything; it adds no rule.
                        if !value.is_empty() {
                            group.1.push(Rule {
                                allow: key == "allow",
                                pattern: value.to_string(),
                            });
                            total_rules += 1;
                        }
                    }
                }
                "crawl-delay" => {
                    collecting_agents = false;
                    if let (Some(group), Ok(delay)) = (groups.last_mut(), value.parse::<f64>()) {
                        if delay.is_finite() && delay >= 0.0 {
                            group.2 = Some(delay);
                        }
                    }
                }
                "sitemap" => {
                    if sitemaps.len() < MAX_SITEMAPS && !value.is_empty() {
                        sitemaps.push(value.to_string());
                    }
                }
                _ => {
                    collecting_agents = false;
                }
            }
        }

        let matches_product = |agents: &Vec<String>| {
            agents.iter().any(|agent| {
                agent != "*" && !agent.is_empty() && product.starts_with(agent.as_str())
            })
        };
        let mut rules = Vec::new();
        let mut crawl_delay = None;
        let specific: Vec<_> = groups.iter().filter(|g| matches_product(&g.0)).collect();
        let chosen = if specific.is_empty() {
            groups
                .iter()
                .filter(|g| g.0.iter().any(|a| a == "*"))
                .collect()
        } else {
            specific
        };
        for (_, group_rules, delay) in chosen {
            rules.extend(group_rules.iter().cloned());
            crawl_delay = crawl_delay.or(*delay);
        }
        Self {
            rules,
            sitemaps,
            crawl_delay,
        }
    }

    /// Whether `path_and_query` (starting with `/`) may be fetched.
    pub fn allows(&self, path_and_query: &str) -> bool {
        let mut best: Option<(usize, bool)> = None;
        for rule in &self.rules {
            if pattern_matches(&rule.pattern, path_and_query) {
                let len = rule.pattern.len();
                best = match best {
                    Some((best_len, best_allow))
                        if best_len > len || (best_len == len && best_allow) =>
                    {
                        Some((best_len, best_allow))
                    }
                    _ => Some((len, rule.allow)),
                };
            }
        }
        best.is_none_or(|(_, allow)| allow)
    }
}

fn floor_char_boundary(s: &str, max: usize) -> usize {
    if s.len() <= max {
        return s.len();
    }
    let mut i = max;
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// Escapes compare case-insensitively (`%2f` matches `%2F`).
fn normalize(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            out.push('%');
            out.push(bytes[i + 1].to_ascii_uppercase() as char);
            out.push(bytes[i + 2].to_ascii_uppercase() as char);
            i += 3;
        } else {
            let ch = s[i..].chars().next().unwrap_or('\0');
            out.push(ch);
            i += ch.len_utf8().max(1);
        }
    }
    out
}

/// `*` matches any run, `$` at the end anchors. Linear-time greedy matching with backtracking
/// to the last `*` only.
fn pattern_matches(pattern: &str, path: &str) -> bool {
    let pattern = normalize(pattern);
    let path = normalize(path);
    let (pattern, anchored) = match pattern.strip_suffix('$') {
        Some(p) => (p.to_string(), true),
        None => (pattern, false),
    };
    let p = pattern.as_bytes();
    let t = path.as_bytes();
    let (mut pi, mut ti) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    loop {
        if pi == p.len() {
            if !anchored || ti == t.len() {
                return true;
            }
        } else if p[pi] == b'*' {
            star = Some((pi, ti));
            pi += 1;
            continue;
        } else if ti < t.len() && p[pi] == t[ti] {
            pi += 1;
            ti += 1;
            continue;
        }
        // Mismatch: let the last `*` take one more byte.
        match star {
            Some((sp, st)) if st < t.len() => {
                star = Some((sp, st + 1));
                pi = sp + 1;
                ti = st + 1;
            }
            _ => return false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn longest_match_wins_and_allow_wins_ties() {
        let robots = Robots::parse(
            "User-agent: *\nDisallow: /private\nAllow: /private/public\nDisallow: /x\nAllow: /x\n",
            "fetchkit",
        );
        assert!(!robots.allows("/private/secret"));
        assert!(robots.allows("/private/public/page"));
        assert!(robots.allows("/x/y"));
        assert!(robots.allows("/other"));
    }

    #[test]
    fn wildcards_and_anchors() {
        let robots = Robots::parse(
            "User-agent: *\nDisallow: /*.pdf$\nDisallow: /search?*q=\nDisallow: /*/edit\n",
            "fetchkit",
        );
        assert!(!robots.allows("/files/a.pdf"));
        assert!(robots.allows("/files/a.pdf?x=1"));
        assert!(!robots.allows("/search?lang=en&q=rust"));
        assert!(!robots.allows("/wiki/Page/edit"));
        assert!(robots.allows("/wiki/Page"));
    }

    #[test]
    fn product_group_wins_over_star() {
        let body = "User-agent: *\nDisallow: /\n\nUser-agent: FetchKit\nUser-agent: other\nDisallow: /admin\nCrawl-delay: 2\n";
        let robots = Robots::parse(body, "fetchkit");
        assert!(robots.allows("/docs"));
        assert!(!robots.allows("/admin"));
        assert_eq!(robots.crawl_delay, Some(2.0));
        assert!(!Robots::parse(body, "somebot").allows("/docs"));
    }

    #[test]
    fn sitemaps_and_odd_spacing() {
        let robots = Robots::parse(
            "\u{feff}Sitemap: https://e.com/a.xml\nUser-agent\u{a0}: *\nDisallow\t: /tmp # comment\nsitemap:https://e.com/b.xml\n",
            "fetchkit",
        );
        assert_eq!(
            robots.sitemaps,
            vec!["https://e.com/a.xml", "https://e.com/b.xml"]
        );
        assert!(!robots.allows("/tmp/x"));
    }

    #[test]
    fn empty_disallow_allows_everything() {
        assert!(Robots::parse("User-agent: *\nDisallow:\n", "fetchkit").allows("/"));
        assert!(Robots::parse("", "fetchkit").allows("/anything"));
    }

    #[test]
    fn percent_escapes_compare_case_insensitively() {
        let robots = Robots::parse("User-agent: *\nDisallow: /a%2fb\n", "fetchkit");
        assert!(!robots.allows("/a%2Fb/c"));
    }

    #[test]
    fn hostile_patterns_stay_fast() {
        let pattern = "*a".repeat(200);
        let robots = Robots::parse(
            &format!("User-agent: *\nDisallow: /{pattern}b$\n"),
            "fetchkit",
        );
        let path = format!("/{}", "a".repeat(5000));
        let start = std::time::Instant::now();
        assert!(robots.allows(&path));
        assert!(start.elapsed() < std::time::Duration::from_secs(2));
    }
}
