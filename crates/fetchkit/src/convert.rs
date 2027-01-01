// Decisions:
// - Rich HTML-to-Markdown behavior is ported and adapted from Defuddle
//   (Copyright (c) 2025 Steph Ango, MIT): https://github.com/kepano/defuddle
// - Fetchkit's established behavior wins on conflicts; keep the implementation native
//   and dependency-light rather than embedding a JavaScript runtime.
// - Every public entry point first runs `html_syntax::canonicalize`, so the
//   hand-written scanners below only see spec-tokenized input: no comments or raw
//   text, no stray `<` in text, no `<`/`>` inside attribute values. JS like
//   `i<st.length` otherwise opened a fake tag that swallowed `</script>` (empty
//   output on Mintlify/Next.js docs); `x-show="n > 0"` leaked attribute text.
//! HTML conversion utilities

use crate::html_syntax::canonicalize;
use crate::types::{AgentResource, PageLink, PageMetadata};
use std::borrow::Cow;
use url::Url;

/// Converts HTML into Markdown independently of retrieval and content extraction.
pub trait HtmlToMarkdownConverter: Send + Sync {
    /// Convert HTML while resolving relative navigation against `base_url`.
    fn convert(&self, html: &str, base_url: &Url) -> String;

    /// Convert HTML that fetchkit's tokenizer already canonicalized (focused
    /// content: every `<` opens a tag that ends at the next `>`, no comments,
    /// scripts or raw text). Converters may take shortcuts this allows; the
    /// default is [`Self::convert`].
    fn convert_canonical(&self, html: &str, base_url: &Url) -> String {
        self.convert(html, base_url)
    }

    /// Read metadata, pick the content for `focus` and render it from the raw page
    /// in one step. `None` (the default) means fetchkit does those itself and calls
    /// [`Self::convert_canonical`] for the picked HTML.
    fn render_page(
        &self,
        _html: &str,
        _base_url: &Url,
        _focus: crate::content::ContentFocus,
    ) -> Option<RenderedPage> {
        None
    }
}

/// Metadata and Markdown a converter produced from a whole page.
#[derive(Debug, Clone)]
pub struct RenderedPage {
    /// Page metadata (`headings` included; `extraction_method` is set by fetchkit).
    pub metadata: PageMetadata,
    /// Markdown of the focused content, before edge trimming.
    pub markdown: String,
    /// How the content was chosen (`full`, `main`, `agent_readable`, ...).
    pub method: &'static str,
}

/// Fetchkit's built-in native HTML-to-Markdown converter.
#[derive(Debug, Default)]
pub struct BuiltinHtmlToMarkdownConverter;

impl HtmlToMarkdownConverter for BuiltinHtmlToMarkdownConverter {
    fn convert(&self, html: &str, base_url: &Url) -> String {
        html_to_markdown_inner(html, Some(base_url))
    }
}

/// Check if content-type indicates markdown (e.g. `text/markdown`).
pub fn is_markdown_content_type(content_type: &Option<String>) -> bool {
    content_type
        .as_deref()
        .and_then(|ct| ct.split(';').next())
        .map(|media_type| media_type.trim().eq_ignore_ascii_case("text/markdown"))
        .unwrap_or(false)
}

/// Check if content-type indicates plain text (e.g. `text/plain`).
pub fn is_plain_text_content_type(content_type: &Option<String>) -> bool {
    content_type
        .as_deref()
        .and_then(|ct| ct.split(';').next())
        .map(|media_type| media_type.trim().eq_ignore_ascii_case("text/plain"))
        .unwrap_or(false)
}

/// Check if content is HTML based on content type and body
///
/// Returns `true` if the content type contains `text/html` or `application/xhtml`,
/// or if the body starts with `<!DOCTYPE` or `<html`.
pub fn is_html(content_type: &Option<String>, body: &str) -> bool {
    // Check Content-Type
    if let Some(ct) = content_type {
        let ct_lower = ct.to_lowercase();
        if ct_lower.contains("text/html") || ct_lower.contains("application/xhtml") {
            return true;
        }
    }

    // Check body start
    let trimmed = body.trim_start();
    trimmed.starts_with("<!DOCTYPE") || trimmed.starts_with("<html")
}

/// Convert HTML to markdown
///
/// Converts common HTML elements (headings, lists, emphasis, code blocks, links,
/// blockquotes) to their Markdown equivalents. Strips script, style, noscript,
/// iframe, and svg elements. Decodes HTML entities.
///
/// # Examples
///
/// ```
/// use fetchkit::html_to_markdown;
///
/// let html = "<h1>Title</h1><p><strong>Bold</strong> text</p>";
/// let md = html_to_markdown(html);
/// assert!(md.contains("# Title"));
/// assert!(md.contains("**Bold**"));
/// ```
pub fn html_to_markdown(html: &str) -> String {
    html_to_markdown_inner(html, None)
}

/// Convert HTML to markdown while resolving relative links/images against a base URL.
///
/// This is useful for fetched pages: agents receive markdown with links that remain
/// valid outside the source page's original browsing context.
pub fn html_to_markdown_with_base_url(html: &str, base_url: &str) -> String {
    html_to_markdown_inner(html, Url::parse(base_url).ok().as_ref())
}

fn html_to_markdown_inner(html: &str, base_url: Option<&Url>) -> String {
    let html = &*canonicalize(html);
    html_to_markdown_at_depth(html, base_url, 0)
}

const MAX_MARKDOWN_CONVERSION_DEPTH: usize = 8;

fn html_to_markdown_at_depth(html: &str, base_url: Option<&Url>, depth: usize) -> String {
    if depth >= MAX_MARKDOWN_CONVERSION_DEPTH {
        return html_to_text(html);
    }
    let mut output = String::new();
    let mut in_skip_element = 0;
    let mut skip_elements: Vec<String> = Vec::new();
    let mut in_pre = false;
    let mut pre_buffer = String::new();
    let mut pre_language = None;
    // Languages named by wrappers around a <pre> (`<div class="highlight-python">`).
    let mut wrapper_languages: Vec<Option<String>> = Vec::new();
    let mut inline_code_buffer: Option<String> = None;
    let mut in_blockquote = false;
    let mut footnote_reference = false;
    let mut skip_backlink = false;
    let mut math_capture: Option<MathCapture> = None;
    let mut callout_capture: Option<CalloutCapture> = None;

    // Link tracking: when we see <a href="...">, save href and record the output
    // position. On </a>, wrap the text collected since then in [text](href).
    let mut link_href: Option<String> = None;
    let mut link_title: Option<String> = None;
    let mut link_start: usize = 0;

    // List tracking: stack of list types (true=ordered, false=unordered) with item counter
    let mut list_stack: Vec<(bool, usize)> = Vec::new();

    // Table tracking
    let mut in_table = false;
    let mut table_rows: Vec<Vec<TableCell>> = Vec::new();
    let mut current_row: Vec<TableCell> = Vec::new();
    let mut in_cell = false;
    let mut cell_buf = String::new();
    // Tables inside a cell are kept as the cell's HTML and converted with it.
    let mut nested_tables = 0usize;
    let mut table_shape = TableShape::default();

    let mut chars = html.chars().peekable();

    while let Some(c) = chars.next() {
        if c == '<' {
            // Parse tag
            let mut tag = String::new();
            while let Some(&next) = chars.peek() {
                if next == '>' {
                    chars.next();
                    break;
                }
                tag.push(chars.next().unwrap());
            }

            let tag_lower = tag.to_lowercase();
            let is_closing = tag_lower.starts_with('/');
            let tag_name = if is_closing {
                tag_lower[1..].split_whitespace().next().unwrap_or("")
            } else {
                tag_lower.split_whitespace().next().unwrap_or("")
            };

            // THREAT[TM-CONV-001]: Strip script/style/iframe/svg to prevent injection
            let skip_tags = [
                "head", "title", "script", "style", "noscript", "iframe", "svg", "template",
            ];
            if skip_tags.contains(&tag_name) {
                if is_closing {
                    if let Some(pos) = skip_elements.iter().rposition(|t| t == tag_name) {
                        skip_elements.remove(pos);
                        in_skip_element = skip_elements.len();
                    }
                } else if !tag.ends_with('/') {
                    skip_elements.push(tag_name.to_string());
                    in_skip_element = skip_elements.len();
                }
                continue;
            }

            if in_skip_element > 0 {
                continue;
            }

            if let Some(capture) = &mut callout_capture {
                if !is_closing && tag_name == capture.root_tag {
                    capture.depth += 1;
                } else if is_closing && tag_name == capture.root_tag {
                    capture.depth = capture.depth.saturating_sub(1);
                    if capture.depth == 0 {
                        let capture = callout_capture.take().expect("callout capture exists");
                        output.push_str(&render_callout(capture, base_url, depth));
                        continue;
                    }
                }
                capture.html.push('<');
                capture.html.push_str(&tag);
                capture.html.push('>');
                continue;
            }

            if !is_closing {
                let class = extract_attribute(&tag, "class").unwrap_or_default();
                if class
                    .split_ascii_whitespace()
                    .any(|value| value == "callout")
                {
                    if let Some(kind) = extract_attribute(&tag, "data-callout") {
                        callout_capture = Some(CalloutCapture {
                            root_tag: tag_name.to_string(),
                            depth: 1,
                            kind,
                            fold: extract_attribute(&tag, "data-callout-fold"),
                            html: String::new(),
                        });
                        continue;
                    }
                }
            }

            if let Some(capture) = &mut math_capture {
                if !is_closing && tag_name == capture.root_tag {
                    capture.depth += 1;
                } else if is_closing && tag_name == capture.root_tag {
                    capture.depth = capture.depth.saturating_sub(1);
                }
                if tag_name == "annotation" {
                    if is_closing {
                        capture.in_annotation = false;
                    } else if extract_attribute(&tag, "encoding")
                        .is_some_and(|value| value.eq_ignore_ascii_case("application/x-tex"))
                    {
                        capture.in_annotation = true;
                    }
                }
                if capture.depth == 0 {
                    let capture = math_capture.take().expect("math capture exists");
                    output.push_str(&render_math(capture));
                }
                continue;
            }

            let class = (!is_closing)
                .then(|| extract_attribute(&tag, "class"))
                .flatten()
                .unwrap_or_default();
            let is_katex = class
                .split_ascii_whitespace()
                .any(|value| value == "katex" || value == "math");
            if !is_closing && (tag_name == "math" || is_katex) {
                math_capture = Some(MathCapture {
                    root_tag: tag_name.to_string(),
                    depth: 1,
                    latex: extract_attribute(&tag, "data-latex")
                        .or_else(|| extract_attribute(&tag, "alttext"))
                        .unwrap_or_default(),
                    annotation: String::new(),
                    text: String::new(),
                    in_annotation: false,
                    display: extract_attribute(&tag, "display")
                        .is_some_and(|value| value.eq_ignore_ascii_case("block"))
                        || class.split_ascii_whitespace().any(|value| {
                            matches!(value, "katex-display" | "math-display" | "display-math")
                        }),
                });
                continue;
            }

            if !in_pre && matches!(tag_name, "div" | "figure") && wrapper_languages.len() < 64 {
                if is_closing {
                    wrapper_languages.pop();
                } else {
                    wrapper_languages.push(extract_code_language(&tag));
                }
            }

            if in_pre {
                if tag_name == "pre" && is_closing {
                    output.push_str(&render_fenced_code(&pre_buffer, pre_language.as_deref()));
                    pre_buffer.clear();
                    pre_language = None;
                    in_pre = false;
                } else if tag_name == "code" && !is_closing {
                    pre_language = extract_code_language(&tag).or(pre_language);
                } else if tag_name == "br" {
                    pre_buffer.push('\n');
                }
                continue;
            }

            if let Some(code) = &mut inline_code_buffer {
                if tag_name == "code" && is_closing {
                    let code = std::mem::take(code);
                    inline_code_buffer = None;
                    output.push_str(&render_inline_code(&code));
                }
                continue;
            }

            if footnote_reference {
                if tag_name == "sup" && is_closing {
                    footnote_reference = false;
                }
                continue;
            }

            if skip_backlink {
                if tag_name == "a" && is_closing {
                    skip_backlink = false;
                }
                continue;
            }

            if in_cell {
                if tag_name == "table" && !is_closing {
                    nested_tables += 1;
                }
                if nested_tables > 0 || !matches!(tag_name, "th" | "td") {
                    cell_buf.push('<');
                    cell_buf.push_str(&tag);
                    cell_buf.push('>');
                    if tag_name == "table" && is_closing {
                        nested_tables = nested_tables.saturating_sub(1);
                    }
                    continue;
                }
            }

            // Handle markdown conversion
            match tag_name {
                "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                    let level = tag_name[1..].parse::<usize>().unwrap_or(1);
                    if !is_closing {
                        output.push('\n');
                        for _ in 0..level {
                            output.push('#');
                        }
                        output.push(' ');
                    } else {
                        output.push_str("\n\n");
                    }
                }
                "p" | "div" | "section" | "article" | "main" | "header" | "footer" => {
                    // A block opening after inline text starts a new paragraph.
                    if is_closing || ends_with_inline_text(&output) {
                        output.push_str("\n\n");
                    }
                }
                "br" => {
                    output.push('\n');
                }
                "hr" => {
                    output.push_str("\n---\n");
                }
                "ul" => {
                    if is_closing {
                        list_stack.pop();
                        if list_stack.is_empty() {
                            output.push('\n');
                        }
                    } else {
                        list_stack.push((false, 0));
                    }
                }
                "ol" => {
                    if is_closing {
                        list_stack.pop();
                        if list_stack.is_empty() {
                            output.push('\n');
                        }
                    } else {
                        list_stack.push((true, 0));
                    }
                }
                "li" if !is_closing => {
                    output.push('\n');
                    if let Some(id) = extract_attribute(&tag, "id")
                        .and_then(|id| id.strip_prefix("fn:").map(str::to_string))
                    {
                        output.push_str(&format!("[^{id}]: "));
                        continue;
                    }
                    let depth = list_stack.len().saturating_sub(1);
                    for _ in 0..depth {
                        output.push_str("  ");
                    }
                    if let Some((is_ordered, counter)) = list_stack.last_mut() {
                        if *is_ordered {
                            *counter += 1;
                            output.push_str(&format!("{}. ", *counter));
                        } else {
                            output.push_str("- ");
                        }
                    } else {
                        output.push_str("- ");
                    }
                }
                "strong" | "b" => {
                    output.push_str("**");
                }
                "em" | "i" => {
                    output.push('*');
                }
                "del" | "s" | "strike" => {
                    output.push_str("~~");
                }
                "mark" => {
                    output.push_str("==");
                }
                "pre" => {
                    if !is_closing {
                        pre_buffer.clear();
                        pre_language = extract_code_language(&tag).or_else(|| {
                            wrapper_languages
                                .iter()
                                .rev()
                                .take(3)
                                .flatten()
                                .next()
                                .cloned()
                        });
                        in_pre = true;
                    }
                }
                "code" => {
                    if !is_closing {
                        inline_code_buffer = Some(String::new());
                    }
                }
                "blockquote" => {
                    if !is_closing {
                        in_blockquote = true;
                        output.push_str("\n> ");
                    } else {
                        in_blockquote = false;
                        output.push('\n');
                    }
                }
                "a" => {
                    if !is_closing {
                        if let Some(href) = extract_attribute(&tag, "href") {
                            if href.starts_with("#fnref") {
                                skip_backlink = true;
                            } else if !href.is_empty() {
                                link_href = Some(resolve_url(base_url, &href));
                                link_title = extract_attribute(&tag, "title");
                                link_start = output.len();
                            }
                        }
                    } else if let Some(href) = link_href.take() {
                        let text = output[link_start..].trim().to_string();
                        output.truncate(link_start);
                        if text.is_empty() {
                            output.push_str(&format!("<{}>", href));
                        } else {
                            output.push_str(&format_markdown_link(
                                &text,
                                &href,
                                link_title.take().as_deref(),
                            ));
                        }
                    }
                }
                "img" if !is_closing => {
                    let alt = extract_attribute(&tag, "alt").unwrap_or_default();
                    if let Some(src) = best_image_source(&tag) {
                        output.push('!');
                        output.push_str(&format_markdown_link(
                            &alt,
                            &resolve_url(base_url, &src),
                            extract_attribute(&tag, "title").as_deref(),
                        ));
                    }
                }
                "input" if !is_closing => {
                    if extract_attribute(&tag, "type")
                        .is_some_and(|value| value.eq_ignore_ascii_case("checkbox"))
                    {
                        let checked = extract_attribute(&tag, "checked").is_some()
                            || tag
                                .split_ascii_whitespace()
                                .any(|value| value.eq_ignore_ascii_case("checked"));
                        output.push_str(if checked { "[x] " } else { "[ ] " });
                    }
                }
                "figure" | "figcaption" | "details" => {
                    output.push_str("\n\n");
                }
                "summary" => {
                    if is_closing {
                        output.push_str("**\n\n");
                    } else {
                        output.push_str("\n**");
                    }
                }
                "sup" if !is_closing => {
                    if let Some(id) = extract_attribute(&tag, "id")
                        .and_then(|id| id.strip_prefix("fnref:").map(str::to_string))
                    {
                        output.push_str(&format!("[^{id}]"));
                        footnote_reference = true;
                    }
                }
                // Table handling
                "table" => {
                    if !is_closing {
                        in_table = true;
                        table_rows.clear();
                        table_shape = TableShape {
                            presentational: extract_attribute(&tag, "role").is_some_and(|role| {
                                matches!(
                                    role.trim().to_ascii_lowercase().as_str(),
                                    "presentation" | "none"
                                )
                            }),
                            has_header: false,
                        };
                    } else {
                        in_table = false;
                        render_table_or_layout(&table_rows, table_shape, &mut output);
                        table_rows.clear();
                    }
                }
                "tr" => {
                    if !is_closing {
                        current_row.clear();
                    } else if in_table {
                        table_rows.push(std::mem::take(&mut current_row));
                    }
                }
                "th" | "td" => {
                    if !is_closing {
                        if in_cell {
                            // A cell left open ends where the next one starts.
                            current_row.push(TableCell::new(&cell_buf, base_url, depth));
                        }
                        in_cell = true;
                        cell_buf.clear();
                        table_shape.has_header |= tag_name == "th";
                    } else if in_cell {
                        in_cell = false;
                        current_row.push(TableCell::new(&cell_buf, base_url, depth));
                        cell_buf.clear();
                    }
                }
                // Definition lists
                "dl" if is_closing => {
                    output.push_str("\n\n");
                }
                "dt" => {
                    if !is_closing {
                        output.push_str("\n**");
                    } else {
                        output.push_str("**\n");
                    }
                }
                "dd" => {
                    if !is_closing {
                        output.push_str(": ");
                    } else {
                        output.push('\n');
                    }
                }
                _ => {}
            }
        } else if in_skip_element == 0 {
            // Text content
            let decoded = decode_entity(c, &mut chars);

            if let Some(capture) = &mut callout_capture {
                decoded.push_to(&mut capture.html);
            } else if let Some(capture) = &mut math_capture {
                decoded.push_to(&mut capture.text);
                if capture.in_annotation {
                    decoded.push_to(&mut capture.annotation);
                }
            } else if in_pre {
                decoded.push_to(&mut pre_buffer);
            } else if let Some(code) = &mut inline_code_buffer {
                decoded.push_to(code);
            } else if footnote_reference || skip_backlink {
                continue;
            } else if in_cell {
                decoded.push_to(&mut cell_buf);
            } else if in_table {
                // Ignore text outside cells but inside table
            } else if in_blockquote && decoded == '\n' {
                output.push_str("\n> ");
            } else {
                decoded.push_to(&mut output);
            }
        }
    }

    if let Some(capture) = callout_capture {
        output.push_str(&render_callout(capture, base_url, depth));
    }
    if let Some(capture) = math_capture {
        output.push_str(&render_math(capture));
    }
    if in_pre {
        output.push_str(&render_fenced_code(&pre_buffer, pre_language.as_deref()));
    }
    if let Some(code) = inline_code_buffer {
        output.push_str(&render_inline_code(&code));
    }

    clean_markdown_whitespace(&output)
}

/// The last output line holds text, not just a list or quote marker.
fn ends_with_inline_text(output: &str) -> bool {
    let line = output.rsplit('\n').next().unwrap_or("").trim();
    let marker = line == "-"
        || line == "*"
        || line.chars().all(|c| c == '>' || c == ' ')
        || line
            .strip_suffix('.')
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
    !line.is_empty() && !marker
}

fn clean_markdown_whitespace(markdown: &str) -> String {
    let mut lines: Vec<String> = Vec::new();
    let mut fence_length = None;

    for line in markdown.lines() {
        let trimmed = line.trim_start();
        let backticks = trimmed
            .chars()
            .take_while(|character| *character == '`')
            .count();
        let opens_fence = fence_length.is_none() && backticks >= 3;
        let closes_fence = fence_length
            .is_some_and(|length| backticks >= length && trimmed[backticks..].trim().is_empty());
        let preserve = fence_length.is_some() || opens_fence;
        let line = if preserve {
            line.trim_end().to_string()
        } else {
            collapse_markdown_line(line)
        };

        if preserve || !line.is_empty() || lines.last().is_some_and(|line| !line.is_empty()) {
            lines.push(line);
        }
        if opens_fence {
            fence_length = Some(backticks);
        } else if closes_fence {
            fence_length = None;
        }
    }

    while lines.first().is_some_and(String::is_empty) {
        lines.remove(0);
    }
    while lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    lines.join("\n")
}

fn collapse_markdown_line(line: &str) -> String {
    let characters: Vec<char> = line.chars().collect();
    let mut output = String::new();
    let mut inline_delimiter = None;
    let mut pending_space = false;
    let mut seen_nonwhitespace = false;
    let mut index = 0;

    while index < characters.len() {
        if characters[index] == '`' {
            if pending_space {
                output.push(' ');
                pending_space = false;
            }
            let start = index;
            while index < characters.len() && characters[index] == '`' {
                output.push('`');
                index += 1;
            }
            let run = index - start;
            seen_nonwhitespace = true;
            inline_delimiter = match inline_delimiter {
                Some(length) if length == run => None,
                Some(length) => Some(length),
                None => Some(run),
            };
            continue;
        }

        let character = characters[index];
        if character.is_whitespace() {
            if inline_delimiter.is_some() || !seen_nonwhitespace {
                output.push(character);
            } else {
                pending_space = true;
            }
        } else {
            if pending_space {
                output.push(' ');
                pending_space = false;
            }
            output.push(character);
            seen_nonwhitespace = true;
        }
        index += 1;
    }

    output.trim_end().to_string()
}

struct MathCapture {
    root_tag: String,
    depth: usize,
    latex: String,
    annotation: String,
    text: String,
    in_annotation: bool,
    display: bool,
}

struct CalloutCapture {
    root_tag: String,
    depth: usize,
    kind: String,
    fold: Option<String>,
    html: String,
}

fn render_callout(capture: CalloutCapture, base_url: Option<&Url>, depth: usize) -> String {
    let content = html_to_markdown_at_depth(&capture.html, base_url, depth + 1);
    let fold = capture
        .fold
        .filter(|value| matches!(value.as_str(), "+" | "-"))
        .unwrap_or_default();
    let mut output = format!("\n\n> [!{}]{fold}", capture.kind);
    for line in content.lines() {
        output.push('\n');
        output.push_str("> ");
        output.push_str(line);
    }
    output.push_str("\n\n");
    output
}

fn render_math(capture: MathCapture) -> String {
    let latex = if !capture.annotation.trim().is_empty() {
        capture.annotation.trim()
    } else if !capture.latex.trim().is_empty() {
        capture.latex.trim()
    } else {
        capture.text.trim()
    };
    if latex.is_empty() {
        return String::new();
    }
    if capture.display {
        format!("\n\n$$\n{latex}\n$$\n\n")
    } else {
        format!("${latex}$")
    }
}

fn render_fenced_code(code: &str, language: Option<&str>) -> String {
    let code = code.trim_matches('\n');
    let fence = "`".repeat(max_backtick_run(code).saturating_add(1).max(3));
    format!(
        "\n{fence}{}\n{code}\n{fence}\n",
        language.unwrap_or_default()
    )
}

fn render_inline_code(code: &str) -> String {
    let delimiter = "`".repeat(max_backtick_run(code).saturating_add(1).max(1));
    let needs_padding = code.starts_with(['`', ' ']) || code.ends_with(['`', ' ']);
    if needs_padding {
        format!("{delimiter} {code} {delimiter}")
    } else {
        format!("{delimiter}{code}{delimiter}")
    }
}

fn max_backtick_run(value: &str) -> usize {
    value
        .split(|character| character != '`')
        .map(str::len)
        .max()
        .unwrap_or(0)
}

fn format_markdown_link(text: &str, destination: &str, title: Option<&str>) -> String {
    let text = if text.contains("](") {
        text.to_string()
    } else {
        text.replace('\\', "\\\\")
            .replace('[', "\\[")
            .replace(']', "\\]")
    };
    let destination = if destination.contains([' ', '(', ')']) {
        format!("<{}>", destination.replace('>', "%3E"))
    } else {
        destination.to_string()
    };
    let title = title
        .filter(|title| !title.is_empty())
        .map(|title| format!(" \"{}\"", title.replace('"', "\\\"")))
        .unwrap_or_default();
    format!("[{text}]({destination}{title})")
}

fn best_image_source(tag: &str) -> Option<String> {
    let fallback = extract_attribute(tag, "src");
    let Some(srcset) = extract_attribute(tag, "srcset") else {
        return fallback;
    };
    srcset
        .split(',')
        .filter_map(|candidate| {
            let mut parts = candidate.split_whitespace();
            let url = parts.next()?.to_string();
            let score = parts
                .next()
                .and_then(|descriptor| {
                    descriptor
                        .strip_suffix('w')
                        .and_then(|value| value.parse::<f64>().ok())
                        .or_else(|| {
                            descriptor
                                .strip_suffix('x')
                                .and_then(|value| value.parse::<f64>().ok())
                                .map(|density| density * 1_000.0)
                        })
                })
                .unwrap_or_default();
            Some((url, score))
        })
        .max_by(|left, right| left.1.total_cmp(&right.1))
        .map(|(url, _)| url)
        .or(fallback)
}

fn resolve_url(base_url: Option<&Url>, candidate: &str) -> String {
    let trimmed = candidate.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('#')
        || trimmed.starts_with("mailto:")
        || trimmed.starts_with("tel:")
        || trimmed.starts_with("data:")
    {
        return trimmed.to_string();
    }

    base_url
        .and_then(|base| base.join(trimmed).ok())
        .map(|url| url.to_string())
        .unwrap_or_else(|| trimmed.to_string())
}

fn extract_code_language(tag: &str) -> Option<String> {
    // Class prefixes highlighters use: Prism/HTML5 (`language-`), Prettify (`lang-`),
    // GitHub (`highlight-source-`), Sphinx/Pygments (`highlight-`), MediaWiki
    // (`mw-highlight-lang-`), SyntaxHighlighter (`brush:`), Pandoc (`sourceCode`), Rouge.
    const PREFIXES: [&str; 8] = [
        "mw-highlight-lang-",
        "highlight-source-",
        "language-",
        "lang-",
        "highlight-",
        "brush:",
        "sourcecode-",
        "source-",
    ];
    for attr in ["data-lang", "data-language"] {
        if let Some(language) = extract_attribute(tag, attr).and_then(|v| clean_code_language(&v)) {
            return Some(language);
        }
    }
    let class = extract_attribute(tag, "class")?.to_ascii_lowercase();
    // SyntaxHighlighter writes `brush: js` with a space.
    let class = class.replace("brush: ", "brush:");
    class.split_whitespace().find_map(|part| {
        PREFIXES
            .iter()
            .find_map(|prefix| part.strip_prefix(prefix))
            .and_then(clean_code_language)
    })
}

/// A language name in lower case, or `None` for names that say "no language".
fn clean_code_language(name: &str) -> Option<String> {
    const NO_LANGUAGE: [&str; 10] = [
        "none",
        "text",
        "plain",
        "plaintext",
        "default",
        "notranslate",
        "highlight",
        "code",
        "wrap",
        "nohighlight",
    ];
    let name = name
        .trim_matches(|c: char| !(c.is_ascii_alphanumeric() || c == '+' || c == '#'))
        .to_ascii_lowercase();
    let valid = !name.is_empty()
        && name.len() <= 24
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '+' | '#'));
    (valid && !NO_LANGUAGE.contains(&name.as_str())).then_some(name)
}

/// One table cell: its Markdown, and what tells data cells from page layout.
struct TableCell {
    markdown: String,
    /// Holds a table of its own.
    nested_table: bool,
    /// Reads like part of a page: long prose or several blocks.
    page_like: bool,
}

impl TableCell {
    fn new(html: &str, base_url: Option<&Url>, depth: usize) -> Self {
        let markdown = html_to_markdown_at_depth(html, base_url, depth + 1);
        let lower = html.to_ascii_lowercase();
        let blocks = [
            "<p",
            "<div",
            "<ul",
            "<ol",
            "<h1",
            "<h2",
            "<h3",
            "<h4",
            "<blockquote",
            "<pre",
        ]
        .iter()
        .map(|tag| lower.matches(tag).count())
        .sum::<usize>();
        let visible = markdown.chars().filter(|c| !c.is_whitespace()).count();
        Self {
            nested_table: lower.contains("<table"),
            page_like: blocks >= 2 || visible > 200,
            markdown,
        }
    }

    /// The cell as one line of a Markdown table.
    fn flat(&self) -> String {
        self.markdown
            .replace('|', "\\|")
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .collect::<Vec<_>>()
            .join("<br>")
    }
}

/// What a `<table>` tag and its cells say about it.
#[derive(Clone, Copy, Default)]
struct TableShape {
    /// `role="presentation"` or `role="none"`.
    presentational: bool,
    /// Has a `<th>`.
    has_header: bool,
}

/// Whether a table only arranges the page (after firecrawl-blood's rule): it says so, holds
/// tables, or, without header cells, has one column, one row, or mostly page-like cells.
fn is_layout_table(rows: &[Vec<TableCell>], shape: TableShape) -> bool {
    let cells: Vec<&TableCell> = rows
        .iter()
        .flatten()
        .filter(|c| !c.markdown.trim().is_empty())
        .collect();
    let width = rows.iter().map(Vec::len).max().unwrap_or_default();
    if shape.presentational || cells.iter().any(|c| c.nested_table) {
        return true;
    }
    if shape.has_header {
        return false;
    }
    if width <= 1 {
        return true;
    }
    let page_like = cells.iter().filter(|c| c.page_like).count();
    rows.len() == 1 || page_like * 3 >= cells.len().max(1)
}

/// A data table as Markdown, or a layout table as its cells' content in reading order.
fn render_table_or_layout(rows: &[Vec<TableCell>], shape: TableShape, output: &mut String) {
    if is_layout_table(rows, shape) {
        for cell in rows.iter().flatten() {
            let markdown = cell.markdown.trim();
            if !markdown.is_empty() {
                output.push_str("\n\n");
                output.push_str(markdown);
                output.push_str("\n\n");
            }
        }
        return;
    }
    let flat: Vec<Vec<String>> = rows
        .iter()
        .map(|row| row.iter().map(TableCell::flat).collect())
        .collect();
    render_table(&flat, output);
}

/// Render collected table rows as a markdown table.
fn render_table(rows: &[Vec<String>], output: &mut String) {
    if rows.is_empty() {
        return;
    }

    let width = rows.iter().map(Vec::len).max().unwrap_or_default();
    if width == 0 {
        return;
    }
    let has_separator = rows.get(1).is_some_and(|row| {
        row.len() == width && row.iter().all(|cell| cell.trim_matches(':') == "---")
    });

    output.push('\n');
    for (index, row) in rows.iter().enumerate() {
        output.push_str("| ");
        for column in 0..width {
            if column > 0 {
                output.push_str(" | ");
            }
            output.push_str(row.get(column).map(String::as_str).unwrap_or_default());
        }
        output.push_str(" |\n");
        if index == 0 && !has_separator {
            output.push_str("| ");
            output.push_str(&vec!["---"; width].join(" | "));
            output.push_str(" |\n");
        }
    }
}

/// Convert HTML to plain text
///
/// Strips all HTML tags and returns plain text content. Handles newlines
/// for block elements (p, div, headings). Decodes HTML entities.
///
/// # Examples
///
/// ```
/// use fetchkit::html_to_text;
///
/// let html = "<h1>Title</h1><p>Paragraph with &amp; entity</p>";
/// let text = html_to_text(html);
/// assert!(text.contains("Title"));
/// assert!(text.contains("Paragraph with & entity"));
/// ```
pub fn html_to_text(html: &str) -> String {
    let html = &*canonicalize(html);
    let mut output = String::new();
    let mut in_skip_element = 0;
    let mut skip_elements: Vec<String> = Vec::new();

    let mut chars = html.chars().peekable();

    while let Some(c) = chars.next() {
        if c == '<' {
            // Parse tag
            let mut tag = String::new();
            while let Some(&next) = chars.peek() {
                if next == '>' {
                    chars.next();
                    break;
                }
                tag.push(chars.next().unwrap());
            }

            let tag_lower = tag.to_lowercase();
            let is_closing = tag_lower.starts_with('/');
            let tag_name = if is_closing {
                tag_lower[1..].split_whitespace().next().unwrap_or("")
            } else {
                tag_lower.split_whitespace().next().unwrap_or("")
            };

            // THREAT[TM-CONV-001]: Strip script/style/iframe/svg to prevent injection
            let skip_tags = [
                "head", "script", "style", "noscript", "iframe", "svg", "template",
            ];
            if skip_tags.contains(&tag_name) {
                if is_closing {
                    if let Some(pos) = skip_elements.iter().rposition(|t| t == tag_name) {
                        skip_elements.remove(pos);
                        in_skip_element = skip_elements.len();
                    }
                } else if !tag.ends_with('/') {
                    skip_elements.push(tag_name.to_string());
                    in_skip_element = skip_elements.len();
                }
                continue;
            }

            if in_skip_element > 0 {
                continue;
            }

            // Block boundaries become line breaks, cells become spaces, so words of
            // neighbouring elements never run together.
            if TEXT_BLOCK_TAGS.contains(&tag_name) {
                let breaks_always = is_closing || tag_name == "br" || tag_name == "hr";
                if breaks_always || (!output.is_empty() && !output.ends_with('\n')) {
                    output.push('\n');
                }
            } else if is_closing && matches!(tag_name, "td" | "th") {
                output.push(' ');
            }
        } else if in_skip_element == 0 {
            // Text content
            let decoded = decode_entity(c, &mut chars);
            decoded.push_to(&mut output);
        }
    }

    clean_whitespace(&output)
}

/// Elements that break lines in `html_to_text`.
const TEXT_BLOCK_TAGS: [&str; 33] = [
    "p",
    "div",
    "br",
    "hr",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "li",
    "tr",
    "ul",
    "ol",
    "dl",
    "dt",
    "dd",
    "blockquote",
    "pre",
    "section",
    "article",
    "main",
    "header",
    "footer",
    "nav",
    "aside",
    "figure",
    "figcaption",
    "table",
    "caption",
    "details",
    "summary",
    "address",
];

/// Extract attribute value from tag
fn extract_attribute(tag: &str, attr: &str) -> Option<String> {
    extract_raw_attribute(tag, attr).map(|value| decode_attribute_entities(&value))
}

fn extract_raw_attribute(tag: &str, attr: &str) -> Option<String> {
    crate::html_syntax::tag_attribute(tag, attr).map(str::to_string)
}

/// Text that one character of input, or one character reference, stands for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Decoded {
    Char(char),
    Str(&'static str),
}

impl Decoded {
    fn push_to(self, out: &mut String) {
        match self {
            Decoded::Char(c) => out.push(c),
            Decoded::Str(s) => out.push_str(s),
        }
    }
}

impl PartialEq<char> for Decoded {
    fn eq(&self, other: &char) -> bool {
        *self == Decoded::Char(*other)
    }
}

/// Longest named reference (`CounterClockwiseContourIntegral`).
const MAX_ENTITY_NAME: usize = 32;

/// Decode a character reference starting at `c` == `&`, as the HTML tokenizer does in text:
/// every WHATWG named reference, legacy names without `;` (`&copy 2026`), and numeric
/// references with windows-1252 remapping of 0x80-0x9F (`&#146;`).
///
/// Nothing is consumed when the text after `&` is not a reference, so `AT&T` stays intact.
// THREAT[TM-CONV-004]: Bounded lookahead (MAX_ENTITY_NAME); invalid numeric code points
// become U+FFFD; no recursive expansion.
fn decode_entity(c: char, chars: &mut std::iter::Peekable<std::str::Chars>) -> Decoded {
    if c != '&' {
        return Decoded::Char(c);
    }
    let rest = chars.clone().collect_while_ascii(MAX_ENTITY_NAME + 2);
    match decode_reference(&rest, false) {
        Some((decoded, consumed)) => {
            for _ in 0..consumed {
                chars.next();
            }
            // Markdown has no use for no-break spaces; keep them plain as before.
            if decoded == Decoded::Str("\u{a0}") {
                Decoded::Char(' ')
            } else {
                decoded
            }
        }
        None => Decoded::Char('&'),
    }
}

trait CollectAscii {
    fn collect_while_ascii(self, limit: usize) -> String;
}

impl<I: Iterator<Item = char>> CollectAscii for I {
    /// Up to `limit` ASCII characters; a reference never holds anything else.
    fn collect_while_ascii(self, limit: usize) -> String {
        self.take(limit).take_while(|c| c.is_ascii()).collect()
    }
}

/// Decode the reference at the start of `rest` (the text after `&`). Returns what it stands for
/// and how many characters of `rest` it used.
fn decode_reference(rest: &str, in_attribute: bool) -> Option<(Decoded, usize)> {
    if let Some(num) = rest.strip_prefix('#') {
        let (digits, radix, prefix) = match num.strip_prefix(['x', 'X']) {
            Some(hex) => (hex, 16, 2),
            None => (num, 10, 1),
        };
        let len = digits
            .bytes()
            .take_while(|b| (*b as char).is_digit(radix))
            .count();
        if len == 0 {
            return None;
        }
        let code = digits[..len]
            .chars()
            .try_fold(0u32, |acc, d| {
                acc.checked_mul(radix)?.checked_add(d.to_digit(radix)?)
            })
            .unwrap_or(u32::MAX);
        let semicolon = usize::from(digits[len..].starts_with(';'));
        return Some((numeric_reference(code), prefix + len + semicolon));
    }

    let name_len = rest
        .bytes()
        .take(MAX_ENTITY_NAME + 1)
        .take_while(u8::is_ascii_alphanumeric)
        .count();
    if name_len == 0 {
        return None;
    }
    let name = &rest[..name_len];
    if rest[name_len..].starts_with(';') {
        if let Ok(i) = crate::entities::NAMED.binary_search_by(|(n, _)| (*n).cmp(name)) {
            return Some((Decoded::Str(crate::entities::NAMED[i].1), name_len + 1));
        }
    }
    // Legacy references without `;`: the longest one that `name` starts with.
    let (legacy, value) = crate::entities::LEGACY
        .iter()
        .filter(|(n, _)| name.starts_with(n))
        .max_by_key(|(n, _)| n.len())?;
    // In attribute values `&copy=` and `&copyx` stay literal (query strings).
    if in_attribute {
        let next = rest.as_bytes().get(legacy.len());
        if next.is_some_and(|b| *b == b'=' || b.is_ascii_alphanumeric()) {
            return None;
        }
    }
    Some((Decoded::Str(value), legacy.len()))
}

/// A numeric reference as the HTML tokenizer maps it.
fn numeric_reference(code: u32) -> Decoded {
    // C1 controls are read as windows-1252, as browsers do (`&#146;` is a right quote).
    const C1: [char; 32] = [
        '\u{20AC}', '\u{81}', '\u{201A}', '\u{0192}', '\u{201E}', '\u{2026}', '\u{2020}',
        '\u{2021}', '\u{02C6}', '\u{2030}', '\u{0160}', '\u{2039}', '\u{0152}', '\u{8D}',
        '\u{017D}', '\u{8F}', '\u{90}', '\u{2018}', '\u{2019}', '\u{201C}', '\u{201D}', '\u{2022}',
        '\u{2013}', '\u{2014}', '\u{02DC}', '\u{2122}', '\u{0161}', '\u{203A}', '\u{0153}',
        '\u{9D}', '\u{017E}', '\u{0178}',
    ];
    match code {
        0 => Decoded::Char('\u{FFFD}'),
        0x80..=0x9F => Decoded::Char(C1[(code - 0x80) as usize]),
        _ => Decoded::Char(char::from_u32(code).unwrap_or('\u{FFFD}')),
    }
}

/// Decode every character reference in an attribute value.
pub(crate) fn decode_attribute_entities(value: &str) -> String {
    if !value.contains('&') {
        return value.to_string();
    }
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        let window: String = after.chars().collect_while_ascii(MAX_ENTITY_NAME + 2);
        match decode_reference(&window, true) {
            Some((decoded, consumed)) => {
                decoded.push_to(&mut out);
                rest = &after[consumed..];
            }
            None => {
                out.push('&');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Clean whitespace: collapse runs, trim, keep max 2 newlines.
/// Preserves indentation (spaces after newlines) for list nesting.
pub fn clean_whitespace(s: &str) -> String {
    let mut result = String::new();
    let mut last_was_space = false;
    let mut newline_count = 0;
    let mut at_line_start = true;

    for c in s.chars() {
        if c == '\n' {
            // Remove trailing space before newline
            if last_was_space && result.ends_with(' ') {
                result.pop();
            }
            newline_count += 1;
            last_was_space = true;
            at_line_start = true;
            if newline_count <= 2 {
                result.push(c);
            }
        } else if c == ' ' || c == '\t' {
            if at_line_start {
                // Preserve indentation at line start
                result.push(c);
            } else {
                newline_count = 0;
                if !last_was_space {
                    result.push(' ');
                    last_was_space = true;
                }
            }
        } else if c.is_whitespace() {
            newline_count = 0;
            if !last_was_space {
                result.push(' ');
                last_was_space = true;
            }
        } else {
            newline_count = 0;
            last_was_space = false;
            at_line_start = false;
            result.push(c);
        }
    }

    result.trim().to_string()
}

/// Filter excessive newlines: keep at most 2 consecutive newlines
pub fn filter_excessive_newlines(s: &str) -> String {
    let mut result = String::new();
    let mut newline_count = 0;

    for c in s.chars() {
        if c == '\n' {
            newline_count += 1;
            if newline_count <= 2 {
                result.push(c);
            }
        } else {
            newline_count = 0;
            result.push(c);
        }
    }

    result
}

/// Extract structured metadata from HTML in a single pass.
///
/// Extracts title, description, language, canonical URL, author,
/// published/modified dates, links, and heading outline from HTML.
///
/// # Examples
///
/// ```
/// use fetchkit::{extract_metadata, extract_headings};
///
/// let html = r#"<html lang="en"><head><title>Hello</title></head><body><h1>World</h1></body></html>"#;
/// let mut meta = extract_metadata(html);
/// meta.headings = extract_headings(html);
/// assert_eq!(meta.title.as_deref(), Some("Hello"));
/// assert_eq!(meta.language.as_deref(), Some("en"));
/// assert_eq!(meta.headings, vec!["# World"]);
/// ```
pub fn extract_metadata(html: &str) -> PageMetadata {
    // JSON-LD lives in script bodies, so read it before they are stripped.
    let json_ld = extract_json_ld(html);
    extract_metadata_canonical(&canonicalize(html), json_ld)
}

/// [`extract_metadata`] on already-canonical HTML, with JSON-LD read from the raw page.
pub(crate) fn extract_metadata_canonical(
    html: &str,
    json_ld: Vec<serde_json::Value>,
) -> PageMetadata {
    metadata_walk(html, json_ld, None)
}

/// [`extract_metadata_canonical`] with `headings` filled in the same walk.
pub(crate) fn extract_metadata_and_headings_canonical(
    html: &str,
    json_ld: Vec<serde_json::Value>,
) -> PageMetadata {
    let mut headings = HeadingCollector::default();
    let mut meta = metadata_walk(html, json_ld, Some(&mut headings));
    meta.headings = headings.headings;
    meta
}

fn metadata_walk(
    html: &str,
    json_ld: Vec<serde_json::Value>,
    headings: Option<&mut HeadingCollector>,
) -> PageMetadata {
    let mut collector = MetadataCollector::new(headings);
    let mut skip = SkipTracker::default();
    for piece in pieces(html) {
        match piece {
            Piece::Text(text) => {
                if !skip.active() {
                    collector.text(text, false);
                }
            }
            Piece::Tag { tag, name, closing } => {
                // Skip dangerous elements
                if !skip.tag(tag, &name, closing) {
                    collector.tag(tag, &name, closing);
                }
            }
        }
    }
    collector.finish(json_ld)
}

/// Page facts gathered tag by tag: shared by the canonical-HTML walk and the walk
/// over markkit's parsed page (`html_page.rs`).
pub(crate) struct MetadataCollector<'h> {
    meta: PageMetadata,
    in_title: bool,
    title_buf: String,
    headings: Option<&'h mut HeadingCollector>,
    // Track current <a> href for link extraction
    current_link_href: Option<String>,
    current_link_text: String,
}

impl<'h> MetadataCollector<'h> {
    pub(crate) fn new(headings: Option<&'h mut HeadingCollector>) -> Self {
        Self {
            meta: PageMetadata::default(),
            in_title: false,
            title_buf: String::new(),
            headings,
            current_link_href: None,
            current_link_text: String::new(),
        }
    }

    /// A text run outside skipped elements; `decoded` when entities are already decoded.
    pub(crate) fn text(&mut self, text: &str, decoded: bool) {
        let push = |out: &mut String| {
            if decoded {
                out.push_str(text)
            } else {
                push_decoded_text(out, text)
            }
        };
        if let Some(h) = self.headings.as_deref_mut() {
            if h.level.is_some() {
                push(&mut h.buf);
            }
        }
        if self.in_title {
            push(&mut self.title_buf);
        }
        if self.current_link_href.is_some() {
            push(&mut self.current_link_text);
        }
    }

    /// A tag outside skipped elements: `tag` is its source between `<` and `>`
    /// (entity-encoded attribute values), `tag_name` lowercased.
    pub(crate) fn tag(&mut self, tag: &str, tag_name: &str, is_closing: bool) {
        let meta = &mut self.meta;
        if let Some(h) = self.headings.as_deref_mut() {
            h.tag(tag_name, is_closing);
        }

        match tag_name {
            "html" if !is_closing => {
                if let Some(lang) = extract_attribute(tag, "lang") {
                    if meta.language.is_none() && !lang.is_empty() {
                        meta.language = Some(lang);
                    }
                }
            }
            "title" => {
                if !is_closing {
                    self.in_title = true;
                    self.title_buf.clear();
                } else {
                    self.in_title = false;
                    let title = self.title_buf.trim().to_string();
                    if meta.title.is_none() && !title.is_empty() {
                        meta.title = Some(title);
                    }
                }
            }
            "meta" if !is_closing => {
                extract_meta_tag(tag, meta);
            }
            "link" if !is_closing => {
                if let Some(rel) = extract_attribute(tag, "rel") {
                    if rel
                        .split_ascii_whitespace()
                        .any(|value| value == "canonical")
                    {
                        if let Some(href) = extract_attribute(tag, "href") {
                            if meta.canonical_url.is_none() && !href.is_empty() {
                                meta.canonical_url = Some(href);
                            }
                        }
                    }
                    let rel_lower = rel.to_ascii_lowercase();
                    if meta.favicon.is_none()
                        && rel_lower
                            .split_ascii_whitespace()
                            .any(|value| value == "icon" || value == "apple-touch-icon")
                    {
                        if let Some(href) = extract_attribute(tag, "href") {
                            if !href.is_empty() {
                                meta.favicon = Some(href);
                            }
                        }
                    }
                    if is_agent_link_relation(&rel) {
                        if let Some(href) = extract_attribute(tag, "href") {
                            if !href.is_empty() && meta.agent_resources.len() < 20 {
                                let media_type = extract_attribute(tag, "type");
                                meta.agent_resources.push(AgentResource {
                                    kind: classify_agent_resource(
                                        &href,
                                        &rel,
                                        media_type.as_deref(),
                                    ),
                                    url: href,
                                    source: "html-link".to_string(),
                                    relation: Some(rel),
                                    media_type,
                                    title: extract_attribute(tag, "title"),
                                    verified: false,
                                });
                            }
                        }
                    }
                }
            }
            "time" if !is_closing => {
                if let Some(datetime) = extract_attribute(tag, "datetime") {
                    if meta.published_date.is_none() && !datetime.is_empty() {
                        meta.published_date = Some(datetime);
                    }
                }
            }
            "a" => {
                if !is_closing {
                    if let Some(href) = extract_attribute(tag, "href") {
                        if !href.is_empty() {
                            self.current_link_href = Some(href);
                            self.current_link_text.clear();
                        }
                    }
                } else if let Some(href) = self.current_link_href.take() {
                    let text = self.current_link_text.trim().to_string();
                    // Cap links at 500 to prevent DoS on link-heavy pages
                    if meta.links.len() < 500 {
                        meta.links.push(PageLink { text, href });
                    }
                    self.current_link_text.clear();
                }
            }
            _ => {}
        }
    }

    pub(crate) fn finish(mut self, json_ld: Vec<serde_json::Value>) -> PageMetadata {
        apply_json_ld(&mut self.meta, json_ld);
        self.meta
    }
}

/// Second pass specifically for heading extraction (cheap — headings are sparse).
/// Called after the main metadata extraction to keep the main function clean.
pub fn extract_headings(html: &str) -> Vec<String> {
    extract_headings_canonical(&canonicalize(html))
}

/// [`extract_headings`] on already-canonical HTML.
pub(crate) fn extract_headings_canonical(html: &str) -> Vec<String> {
    let mut headings = HeadingCollector::default();
    let mut skip = SkipTracker::default();
    for piece in pieces(html) {
        match piece {
            Piece::Text(text) => {
                if !skip.active() {
                    headings.text(text);
                }
            }
            Piece::Tag { tag, name, closing } => {
                if !skip.tag(tag, &name, closing) {
                    headings.tag(&name, closing);
                }
            }
        }
    }
    headings.headings
}

/// Open `script`/`style`/`noscript`/`iframe`/`svg` elements, shared by the
/// metadata and heading walks.
#[derive(Default)]
struct SkipTracker {
    open: Vec<String>,
}

impl SkipTracker {
    fn active(&self) -> bool {
        !self.open.is_empty()
    }

    /// Track `tag`; true when the walk must ignore it (a skip tag, or inside one).
    fn tag(&mut self, tag: &str, name: &str, closing: bool) -> bool {
        if ["script", "style", "noscript", "iframe", "svg"].contains(&name) {
            if closing {
                if let Some(pos) = self.open.iter().rposition(|t| t == name) {
                    self.open.remove(pos);
                }
            } else if !tag.ends_with('/') {
                self.open.push(name.to_string());
            }
            return true;
        }
        self.active()
    }
}

/// `#`-prefixed h1-h6 texts (at most 200).
#[derive(Default)]
pub(crate) struct HeadingCollector {
    pub(crate) headings: Vec<String>,
    level: Option<u8>,
    buf: String,
}

impl HeadingCollector {
    fn text(&mut self, text: &str) {
        if self.level.is_some() {
            push_decoded_text(&mut self.buf, text);
        }
    }

    fn tag(&mut self, name: &str, closing: bool) {
        let Some(level) = heading_level(name) else {
            return;
        };
        if closing {
            if self.level == Some(level) {
                let text = self.buf.trim();
                if !text.is_empty() && self.headings.len() < 200 {
                    self.headings
                        .push(format!("{} {}", "#".repeat(level as usize), text));
                }
                self.level = None;
                self.buf.clear();
            }
        } else {
            self.level = Some(level);
            self.buf.clear();
        }
    }
}

fn heading_level(tag_name: &str) -> Option<u8> {
    match tag_name {
        "h1" => Some(1),
        "h2" => Some(2),
        "h3" => Some(3),
        "h4" => Some(4),
        "h5" => Some(5),
        "h6" => Some(6),
        _ => None,
    }
}

/// A run of text or one tag of canonical HTML.
enum Piece<'a> {
    Text(&'a str),
    /// `tag` is the text between `<` and `>`; `name` is lowercased.
    Tag {
        tag: &'a str,
        name: Cow<'a, str>,
        closing: bool,
    },
}

// Decision: metadata and heading passes walk slices instead of pushing every
// character into per-tag Strings and lowercasing whole tags; text is decoded
// only where it is kept (title, link and heading text).
/// Text runs and tags of canonical HTML in order. A tag cut off by the end of
/// input runs to the end, as in the char scanners this replaces.
fn pieces(html: &str) -> impl Iterator<Item = Piece<'_>> {
    let bytes = html.as_bytes();
    let mut i = 0;
    std::iter::from_fn(move || {
        if i >= bytes.len() {
            return None;
        }
        if bytes[i] != b'<' {
            let end = find_byte(bytes, i, b'<').unwrap_or(bytes.len());
            let text = &html[i..end];
            i = end;
            return Some(Piece::Text(text));
        }
        let (tag_end, next) = match find_byte(bytes, i + 1, b'>') {
            Some(gt) => (gt, gt + 1),
            None => (bytes.len(), bytes.len()),
        };
        let tag = &html[i + 1..tag_end];
        i = next;
        let closing = tag.starts_with('/');
        let body = if closing { &tag[1..] } else { tag };
        let name = body.split_whitespace().next().unwrap_or("");
        let name = if name.bytes().any(|b| b.is_ascii_uppercase()) {
            Cow::Owned(name.to_lowercase())
        } else {
            Cow::Borrowed(name)
        };
        Some(Piece::Tag { tag, name, closing })
    })
}

/// [`pieces`] with each piece's byte offset (a tag's offset is its `<`).
fn pieces_with_offsets(html: &str) -> impl Iterator<Item = (usize, Piece<'_>)> {
    let base = html.as_ptr() as usize;
    pieces(html).map(move |piece| {
        let offset = match &piece {
            Piece::Text(text) => text.as_ptr() as usize - base,
            Piece::Tag { tag, .. } => tag.as_ptr() as usize - base - 1,
        };
        (offset, piece)
    })
}

/// Append `text` with character references decoded.
fn push_decoded_text(out: &mut String, text: &str) {
    if !text.contains('&') {
        out.push_str(text);
        return;
    }
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        decode_entity(c, &mut chars).push_to(out);
    }
}

/// Extract metadata from a `<meta>` tag.
fn is_agent_link_relation(rel: &str) -> bool {
    rel.split_ascii_whitespace().any(|value| {
        matches!(
            value.to_ascii_lowercase().as_str(),
            "alternate"
                | "service-desc"
                | "describedby"
                | "authorization_endpoint"
                | "mcp"
                | "a2a"
                | "agent-card"
                | "skill"
        )
    })
}

fn is_agent_metadata_name(name: &str) -> bool {
    matches!(
        name,
        "llms"
            | "llms-full"
            | "auth"
            | "service-desc"
            | "api-catalog"
            | "mcp"
            | "a2a"
            | "agent-card"
            | "agent-skills"
    )
}

pub(crate) fn classify_agent_resource(href: &str, rel: &str, media_type: Option<&str>) -> String {
    let lower = href.to_ascii_lowercase();
    let rel = rel.to_ascii_lowercase();
    let media_type = media_type.unwrap_or_default().to_ascii_lowercase();
    if lower.ends_with("/llms-full.txt") {
        "llms-full-txt"
    } else if lower.ends_with("/llms.txt") {
        "llms-txt"
    } else if lower.ends_with("/auth.md") {
        "auth"
    } else if lower.contains("oauth") || rel.contains("authorization") {
        "oauth"
    } else if lower.contains("mcp") || rel.contains("mcp") {
        "mcp"
    } else if lower.contains("agent") || rel.contains("a2a") || rel.contains("agent") {
        "agent-card"
    } else if lower.contains("skill") || rel.contains("skill") {
        "agent-skills"
    } else if rel.contains("service-desc") || media_type.contains("openapi") {
        "api-description"
    } else if media_type.contains("markdown") {
        "markdown"
    } else {
        "linked-resource"
    }
    .to_string()
}

fn extract_meta_tag(tag: &str, meta: &mut PageMetadata) {
    // <meta name="..." content="...">
    if let Some(content) = extract_attribute(tag, "content") {
        if content.is_empty() {
            return;
        }
        // Check name attribute
        if let Some(name) = extract_attribute(tag, "name") {
            let name_lower = name.to_ascii_lowercase();
            if is_agent_metadata_name(&name_lower)
                && meta.agent_resources.len() < 20
                && (content.starts_with('/')
                    || content.starts_with("http://")
                    || content.starts_with("https://"))
            {
                meta.agent_resources.push(AgentResource {
                    kind: classify_agent_resource(&content, &name_lower, None),
                    url: content.clone(),
                    source: "metadata".to_string(),
                    relation: Some(name_lower.clone()),
                    media_type: None,
                    title: None,
                    verified: false,
                });
            }
            match name_lower.as_str() {
                "description" if meta.description.is_none() => {
                    meta.description = Some(content.clone());
                }
                "author" if meta.author.is_none() => {
                    meta.author = Some(content.clone());
                }
                "keywords" if meta.keywords.is_empty() => {
                    meta.keywords = split_keywords(&content);
                }
                "twitter:image" | "twitter:image:src" if meta.image.is_none() => {
                    meta.image = Some(content.clone());
                }
                "twitter:title" if meta.title.is_none() => {
                    meta.title = Some(content.clone());
                }
                _ => {}
            }
        }
        // Check property attribute (Open Graph)
        if let Some(property) = extract_attribute(tag, "property") {
            match property.to_lowercase().as_str() {
                "og:title" => {
                    // og:title overrides <title>
                    meta.title = Some(content.clone());
                }
                "og:description" => {
                    // og:description overrides <meta description>
                    meta.description = Some(content.clone());
                }
                "article:published_time" if meta.published_date.is_none() => {
                    meta.published_date = Some(content.clone());
                }
                "article:modified_time" if meta.modified_date.is_none() => {
                    meta.modified_date = Some(content);
                }
                "og:site_name" if meta.site_name.is_none() => {
                    meta.site_name = Some(content);
                }
                "og:image" | "og:image:url" | "og:image:secure_url" if meta.image.is_none() => {
                    meta.image = Some(content);
                }
                "og:type" if meta.page_type.is_none() => {
                    meta.page_type = Some(content);
                }
                _ => {}
            }
        }
    }
}

/// Comma-separated keywords, trimmed, without empties or repeats.
fn split_keywords(value: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for keyword in value.split(',').map(str::trim).filter(|k| !k.is_empty()) {
        if out.len() < MAX_KEYWORDS && !out.iter().any(|k| k.eq_ignore_ascii_case(keyword)) {
            out.push(keyword.to_string());
        }
    }
    out
}

const MAX_KEYWORDS: usize = 32;
/// JSON-LD blocks read per page, and the largest one parsed.
// THREAT[TM-DOS-006]: JSON-LD parsing bounded by block count and size; serde_json caps nesting.
pub(crate) const MAX_JSON_LD_BLOCKS: usize = 8;
const MAX_JSON_LD_BYTES: usize = 64 * 1024;
/// Serialized JSON-LD returned per page.
const MAX_JSON_LD_KEPT_BYTES: usize = 16 * 1024;

/// Parsed `<script type="application/ld+json">` blocks. Invalid JSON is skipped.
pub(crate) fn extract_json_ld(html: &str) -> Vec<serde_json::Value> {
    let lower = html.to_ascii_lowercase();
    let lower = lower.as_bytes();
    // SIMD substring search: this runs over every raw page.
    let open_finder = memchr::memmem::Finder::new(b"<script");
    let close_finder = memchr::memmem::Finder::new(b"</script");
    let mut blocks = Vec::new();
    let mut from = 0;
    while blocks.len() < MAX_JSON_LD_BLOCKS {
        let Some(start) = open_finder.find(&lower[from..]).map(|i| from + i) else {
            break;
        };
        let Some(tag_end) = memchr::memchr(b'>', &lower[start..]).map(|i| start + i) else {
            break;
        };
        let Some(close) = close_finder.find(&lower[tag_end..]).map(|i| tag_end + i) else {
            break;
        };
        from = close;
        let is_json_ld =
            extract_attribute(&html[start..tag_end], "type").is_some_and(|t| is_json_ld_type(&t));
        if !is_json_ld {
            continue;
        }
        if let Some(value) = json_ld_block(&html[tag_end + 1..close]) {
            blocks.push(value);
        }
    }
    blocks
}

/// Whether a script `type` value marks JSON-LD.
pub(crate) fn is_json_ld_type(value: &str) -> bool {
    value.trim().eq_ignore_ascii_case("application/ld+json")
}

/// The JSON object or array in one JSON-LD script's text, when it parses.
pub(crate) fn json_ld_block(text: &str) -> Option<serde_json::Value> {
    let body = text.trim();
    if body.is_empty() || body.len() > MAX_JSON_LD_BYTES {
        return None;
    }
    // Some sites wrap the block in an HTML comment or CDATA.
    let body = body
        .trim_start_matches("<!--")
        .trim_end_matches("-->")
        .trim_start_matches("//<![CDATA[")
        .trim_end_matches("//]]>")
        .trim();
    serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .filter(|value| value.is_object() || value.is_array())
}

/// Fill the fields the HTML left empty from the page's main JSON-LD item, and keep the blocks.
fn apply_json_ld(meta: &mut PageMetadata, blocks: Vec<serde_json::Value>) {
    use serde_json::Value;

    fn items(value: &Value, out: &mut Vec<Value>) {
        match value {
            Value::Array(values) => values.iter().for_each(|v| items(v, out)),
            Value::Object(map) => {
                if let Some(graph) = map.get("@graph") {
                    items(graph, out);
                }
                if map.contains_key("@type") {
                    out.push(value.clone());
                }
            }
            _ => {}
        }
    }
    fn types(item: &Value) -> Vec<&str> {
        match item.get("@type") {
            Some(Value::String(t)) => vec![t.as_str()],
            Some(Value::Array(ts)) => ts.iter().filter_map(Value::as_str).collect(),
            _ => Vec::new(),
        }
    }
    /// A string, or the `name`/`url` of an object, or the first of an array.
    fn text(value: Option<&Value>, key: &str) -> Option<String> {
        match value? {
            Value::String(s) => Some(s.trim().to_string()).filter(|s| !s.is_empty()),
            Value::Array(values) => values.iter().find_map(|v| text(Some(v), key)),
            Value::Object(map) => text(map.get(key), key),
            _ => None,
        }
    }

    if blocks.is_empty() {
        return;
    }
    let mut all = Vec::new();
    blocks.iter().for_each(|b| items(b, &mut all));
    // Site-wide items describe the site, not this page.
    const SITE_TYPES: [&str; 6] = [
        "WebSite",
        "Organization",
        "BreadcrumbList",
        "SiteNavigationElement",
        "SearchAction",
        "ImageObject",
    ];
    let main = all
        .iter()
        .find(|item| !types(item).iter().any(|t| SITE_TYPES.contains(t)))
        .or_else(|| all.first());

    if let Some(item) = main {
        let get = |key: &str| item.get(key);
        if meta.title.is_none() {
            meta.title = text(get("headline"), "name").or_else(|| text(get("name"), "name"));
        }
        if meta.description.is_none() {
            meta.description = text(get("description"), "name");
        }
        if meta.author.is_none() {
            meta.author = text(get("author"), "name");
        }
        if meta.published_date.is_none() {
            meta.published_date = text(get("datePublished"), "name");
        }
        if meta.modified_date.is_none() {
            meta.modified_date = text(get("dateModified"), "name");
        }
        if meta.image.is_none() {
            meta.image = text(get("image"), "url");
        }
        if meta.site_name.is_none() {
            meta.site_name = text(get("publisher"), "name");
        }
        if meta.keywords.is_empty() {
            meta.keywords = match get("keywords") {
                Some(Value::Array(values)) => split_keywords(
                    &values
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(","),
                ),
                Some(Value::String(s)) => split_keywords(s),
                _ => Vec::new(),
            };
        }
        if meta.page_type.is_none() {
            meta.page_type = types(item).first().map(|t| t.to_string());
        }
    }
    if meta.site_name.is_none() {
        meta.site_name = all
            .iter()
            .find(|item| types(item).contains(&"WebSite"))
            .and_then(|item| text(item.get("name"), "name"));
    }
    // Fields above come from every block; the blocks themselves are kept within a budget,
    // so one large catalogue doesn't flood the response.
    let mut budget = MAX_JSON_LD_KEPT_BYTES;
    meta.json_ld = blocks
        .into_iter()
        .filter(|block| {
            let size = block.to_string().len();
            let keep = size <= budget;
            if keep {
                budget -= size;
            }
            keep
        })
        .collect();
}

/// Strip boilerplate elements from HTML, keeping only main content.
///
/// Removes `<nav>`, `<footer>`, `<aside>`, and elements with
/// `role="navigation"`, `role="banner"`, `role="contentinfo"`.
/// If `<main>` or `<article>` is present, extracts only their content.
///
/// # Examples
///
/// ```
/// use fetchkit::strip_boilerplate;
///
/// let html = r#"<nav>Menu</nav><main><p>Content</p></main><footer>Footer</footer>"#;
/// let result = strip_boilerplate(html);
/// assert!(result.contains("Content"));
/// assert!(!result.contains("Menu"));
/// assert!(!result.contains("Footer"));
/// ```
pub fn strip_boilerplate(html: &str) -> String {
    let html = &*canonicalize(html);
    let stripped = strip_boilerplate_elements(html);
    main_content_canonical(html, stripped)
}

/// Canonical HTML with boilerplate elements removed (input to focus decisions).
pub(crate) fn strip_boilerplate_canonical(html: &str) -> String {
    strip_boilerplate_elements(html)
}

/// [`strip_boilerplate`] on canonical HTML whose boilerplate-stripped form is `stripped`.
pub(crate) fn main_content_canonical(html: &str, stripped: String) -> String {
    // Strategy: if <main> or <article> exists, extract just that content.
    // Otherwise, strip known boilerplate elements.
    // Check if there's a <main> or <article> to focus on, and that it holds the
    // page's text rather than one of many posts or cards.
    if let Some(focused) = extract_main_content(html) {
        if holds_enough_text(&focused, &stripped) {
            return focused;
        }
    }

    // Fallback: strip boilerplate elements
    stripped
}

/// Extract the densest article-like content block for AI-agent consumption.
///
/// This is a deterministic, dependency-light readability pass. It favors semantic
/// containers (`article`, `main`) and class/id names commonly used for content,
/// penalizes link-heavy or boilerplate-looking blocks, and returns `None` when
/// confidence is too low so callers can fall back to the existing main/full modes.
pub fn extract_readable_content(html: &str) -> Option<String> {
    let html = &*canonicalize(html);
    readable_content_canonical(html, &strip_boilerplate_elements(html))
}

/// [`extract_readable_content`] on canonical HTML whose boilerplate-stripped
/// form is `stripped`.
pub(crate) fn readable_content_canonical(html: &str, stripped: &str) -> Option<String> {
    let best = collect_best_readable_candidate(html)
        .filter(|candidate| candidate.word_count >= 20)
        .filter(|candidate| candidate.score >= 100)?;
    let picked = strip_boilerplate_elements(best.html);
    // A block holding a small share of the page's non-boilerplate text is a
    // wrong pick (one card, one post, a teaser): let callers fall back.
    if !holds_enough_text(&picked, stripped) {
        return None;
    }
    Some(picked)
}

/// Share of a page's text a focused region must keep to be trusted (WCXB tuning).
const MIN_FOCUS_TEXT_SHARE: f64 = 0.25;

/// Words outside tags (input already has raw-text elements stripped).
fn text_words(html: &str) -> usize {
    crate::html_syntax::count_text_words(html.as_bytes(), usize::MAX)
}

fn holds_enough_text(region: &str, whole: &str) -> bool {
    let whole = text_words(whole);
    whole == 0 || text_words(region) as f64 >= whole as f64 * MIN_FOCUS_TEXT_SHARE
}

const MAX_READABLE_CANDIDATES: usize = 64;

#[derive(Debug)]
struct ReadableCandidate<'a> {
    html: &'a str,
    score: i64,
    word_count: usize,
}

#[derive(Debug)]
struct ReadableCandidateScore {
    score: i64,
    word_count: usize,
}

// Decision (TM-DOS-006 / TM-CONV-002): readable extraction is linear in the
// body size. One forward pass (`TextIndex::build`) pairs candidate opens with
// their closes and records running text counts at every tag, so each candidate
// is scored by subtracting two counts. The scored-bytes budget below is kept so
// candidate choice matches the earlier per-candidate conversion.
/// Total candidate bytes scored, as a multiple of the document length.
const MAX_SCORED_BYTES_FACTOR: usize = 8;

/// Readable candidate tags, in scoring order (earlier names win the budget first).
const READABLE_CANDIDATE_TAGS: [&[u8]; 4] = [b"article", b"main", b"section", b"div"];

fn collect_best_readable_candidate(html: &str) -> Option<ReadableCandidate<'_>> {
    let lower = html.to_ascii_lowercase();
    let (index, mut pairs) = TextIndex::build(lower.as_bytes());
    // Same order as one scan per tag name: by name rank, then document order.
    pairs.sort_unstable_by_key(|pair| (pair.rank, pair.open));
    let mut best: Option<ReadableCandidate> = None;
    let mut scored_count = 0usize;
    let mut scored_bytes_left = html.len().saturating_mul(MAX_SCORED_BYTES_FACTOR);

    for pair in pairs {
        if scored_count >= MAX_READABLE_CANDIDATES || scored_bytes_left == 0 {
            break;
        }
        let open_tag = &html[pair.open + 1..pair.open_end];
        if pair.rank == 3 && !looks_like_content_container(open_tag) {
            continue;
        }
        let inner = &html[pair.open_end + 1..pair.close];
        scored_bytes_left = scored_bytes_left.saturating_sub(inner.len().max(1));
        if let Some(score) =
            score_readable_candidate(open_tag, index.between(pair.open, pair.close))
        {
            scored_count += 1;
            if best.as_ref().is_none_or(|b| score.score > b.score) {
                best = Some(ReadableCandidate {
                    html: inner,
                    score: score.score,
                    word_count: score.word_count,
                });
            }
        }
    }

    best
}

/// A closed candidate element: `<` of its start tag, that tag's `>`, `<` of its end tag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TagPair {
    rank: usize,
    open: usize,
    open_end: usize,
    close: usize,
}

pub(crate) fn looks_like_content_container(open_tag: &str) -> bool {
    if !open_tag.is_ascii() {
        // Unicode lowering can map non-ASCII letters to ASCII (Kelvin sign → k).
        return lower_tag_looks_like_content(&open_tag.to_lowercase());
    }
    lower_tag_looks_like_content(&open_tag.to_ascii_lowercase())
}

/// [`looks_like_content_container`] on a tag already lowercased.
pub(crate) fn lower_tag_looks_like_content(lower: &str) -> bool {
    const POSITIVE: [&str; 10] = [
        "article", "content", "entry", "main", "markdown", "post", "prose", "readme", "story",
        "text",
    ];
    const NEGATIVE: [&str; 11] = [
        "ad",
        "banner",
        "breadcrumb",
        "comment",
        "footer",
        "header",
        "menu",
        "nav",
        "related",
        "share",
        "sidebar",
    ];
    POSITIVE.iter().any(|needle| lower.contains(needle))
        && !NEGATIVE.iter().any(|needle| lower.contains(needle))
}

fn score_readable_candidate(open_tag: &str, stats: TextStats) -> Option<ReadableCandidateScore> {
    let TextStats {
        words: word_count,
        link_words: link_word_count,
        paragraphs: paragraph_count,
        headings: heading_count,
    } = stats;
    if word_count == 0 {
        return None;
    }

    let lower_tag = open_tag.to_lowercase();
    let semantic_bonus = if lower_tag.starts_with("article") {
        120
    } else if lower_tag.starts_with("main") || lower_tag.contains("role=\"main\"") {
        90
    } else if looks_like_content_container(open_tag) {
        70
    } else {
        20
    };
    let boilerplate_penalty = if looks_like_boilerplate(&lower_tag) {
        200
    } else {
        0
    };

    let score = (word_count as i64 * 8)
        + (paragraph_count as i64 * 20)
        + (heading_count as i64 * 12)
        + semantic_bonus
        - (link_word_count as i64 * 6)
        - boilerplate_penalty;

    Some(ReadableCandidateScore { score, word_count })
}

pub(crate) fn looks_like_boilerplate(lower_tag: &str) -> bool {
    [
        "ad",
        "banner",
        "breadcrumb",
        "comment",
        "footer",
        "header",
        "menu",
        "nav",
        "related",
        "share",
        "sidebar",
    ]
    .iter()
    .any(|needle| lower_tag.contains(needle))
}

/// Text counts of a span of canonical HTML, as used to score readable candidates.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct TextStats {
    /// Whitespace-separated words of visible text (tags break words).
    words: usize,
    /// Words inside `<a>` elements.
    link_words: usize,
    /// Start tags whose name begins with `p`.
    paragraphs: usize,
    /// `h1`-`h3` start tags.
    headings: usize,
}

impl std::ops::Sub for TextStats {
    type Output = Self;
    fn sub(self, rhs: Self) -> Self {
        Self {
            words: self.words - rhs.words,
            link_words: self.link_words - rhs.link_words,
            paragraphs: self.paragraphs - rhs.paragraphs,
            headings: self.headings - rhs.headings,
        }
    }
}

// Decision: candidates are scored from running counts taken at every tag start in
// one pass, so a candidate costs a subtraction instead of converting its text
// (nested containers re-converted the page up to 8 times: ~28 ms of a 335 KB page).
/// Running [`TextStats`] before each `<` of a lowercased canonical document.
struct TextIndex {
    /// (offset of `<`, counts of everything before it), in offset order.
    marks: Vec<(usize, TextStats)>,
}

impl TextIndex {
    /// One pass: running counts at every tag, and matched candidate pairs
    /// (self-closing opens take no part; unmatched opens get no pair).
    fn build(lower: &[u8]) -> (Self, Vec<TagPair>) {
        let mut marks = Vec::new();
        let mut pairs = Vec::new();
        let mut open_stacks: [Vec<(usize, usize)>; 4] = Default::default();
        let mut now = TextStats::default();
        let (mut in_word, mut link_depth, mut hidden_depth) = (false, 0usize, 0usize);
        let mut i = 0;
        while i < lower.len() {
            if lower[i] != b'<' {
                // A text run up to the next tag: count word starts in one tight loop.
                let end = memchr::memchr(b'<', &lower[i..]).map_or(lower.len(), |p| i + p);
                if hidden_depth == 0 {
                    let mut starts = 0usize;
                    for &b in &lower[i..end] {
                        let ws = b.is_ascii_whitespace();
                        starts += usize::from(!ws && !in_word);
                        in_word = !ws;
                    }
                    now.words += starts;
                    if link_depth > 0 {
                        now.link_words += starts;
                    }
                }
                // Hidden text counts nothing; every tag resets `in_word` anyway.
                i = end;
                continue;
            }
            marks.push((i, now));
            in_word = false;
            let end = memchr::memchr(b'>', &lower[i..]).map_or(lower.len(), |p| i + p + 1);
            let tag = &lower[i + 1..end.saturating_sub(1).max(i + 1)];
            let closing = tag.first() == Some(&b'/');
            let name_start = usize::from(closing);
            let name_len = tag[name_start..]
                .iter()
                .position(|c| c.is_ascii_whitespace() || *c == b'/' || *c == b'>')
                .unwrap_or(tag.len() - name_start);
            let name = &tag[name_start..name_start + name_len];
            let self_closing = tag.ends_with(b"/");
            if let Some(rank) = READABLE_CANDIDATE_TAGS.iter().position(|t| *t == name) {
                if closing {
                    if let Some((open, open_end)) = open_stacks[rank].pop() {
                        pairs.push(TagPair {
                            rank,
                            open,
                            open_end,
                            close: i,
                        });
                    }
                } else if !self_closing && end <= lower.len() && lower[end - 1] == b'>' {
                    open_stacks[rank].push((i, end - 1));
                }
            }
            match (name, closing) {
                (b"a", false) if !self_closing => link_depth += 1,
                (b"a", true) => link_depth = link_depth.saturating_sub(1),
                (b"head" | b"svg" | b"template", false) if !self_closing => hidden_depth += 1,
                (b"head" | b"svg" | b"template", true) => {
                    hidden_depth = hidden_depth.saturating_sub(1)
                }
                (b"h1" | b"h2" | b"h3", false) => now.headings += 1,
                (n, false) if n.first() == Some(&b'p') => now.paragraphs += 1,
                _ => {}
            }
            i = end;
        }
        marks.push((lower.len(), now));
        (Self { marks }, pairs)
    }

    fn at(&self, offset: usize) -> TextStats {
        match self.marks.binary_search_by_key(&offset, |&(at, _)| at) {
            Ok(i) => self.marks[i].1,
            // Offsets come from tag starts; anything else rounds to the mark before.
            Err(i) => self.marks[i.saturating_sub(1)].1,
        }
    }

    /// Counts from the tag starting at `open` up to the `<` at `close`.
    fn between(&self, open: usize, close: usize) -> TextStats {
        self.at(close) - self.at(open)
    }
}

/// Extract content from `<main>` or `<article>` tag if present.
fn extract_main_content(html: &str) -> Option<String> {
    // Try <main> first, then <article>
    for target_tag in &["main", "article"] {
        if let Some(content) = extract_tag_content(html, target_tag) {
            return Some(content);
        }
    }

    // Try role="main"
    extract_role_content(html, "main")
}

/// Extract the inner content of the first occurrence of a given tag.
fn extract_tag_content(html: &str, target: &str) -> Option<String> {
    // Same depth rules as the char scanner this replaced: a stray close before the
    // first open drives depth negative, and only the open reaching depth 1 starts
    // the capture. The capture is the verbatim slice between open and close.
    let mut depth = 0i32;
    let mut start: Option<usize> = None;
    for (offset, piece) in pieces_with_offsets(html) {
        let Piece::Tag { tag, name, closing } = piece else {
            continue;
        };
        if name != target {
            continue;
        }
        if closing {
            depth -= 1;
            if depth == 0 {
                if let Some(start) = start {
                    return Some(html[start..offset].to_string());
                }
            }
        } else if !tag.ends_with('/') {
            depth += 1;
            if depth == 1 && start.is_none() {
                start = Some(offset + tag.len() + 2);
            }
        }
    }
    None
}

fn extract_role_content(html: &str, role: &str) -> Option<String> {
    let mut capture: Option<(Cow<'_, str>, usize)> = None;
    let mut depth = 0i32;
    for (offset, piece) in pieces_with_offsets(html) {
        let Piece::Tag { tag, name, closing } = piece else {
            continue;
        };
        if let Some((target, start)) = &capture {
            if name == *target {
                if closing {
                    depth -= 1;
                    if depth == 0 {
                        return Some(html[*start..offset].to_string());
                    }
                } else if !tag.ends_with('/') {
                    depth += 1;
                }
            }
        } else if !closing
            && !tag.ends_with('/')
            && contains_ascii_ci(tag.as_bytes(), b"role")
            && extract_attribute(tag, "role").is_some_and(|r| r.eq_ignore_ascii_case(role))
        {
            capture = Some((name, offset + tag.len() + 2));
            depth = 1;
        }
    }
    None
}

/// Boilerplate tags to strip when no <main>/<article> found.
const BOILERPLATE_TAGS: &[&str] = &["nav", "footer", "aside", "header"];

/// Roles that indicate boilerplate.
const BOILERPLATE_ROLES: &[&str] = &["navigation", "banner", "contentinfo", "complementary"];

/// Strip known boilerplate elements from HTML.
///
/// Copies text and tags as slices (no per-char pushes or per-tag allocations);
/// input is canonical, so every `<` opens a tag ending at the next `>`.
fn strip_boilerplate_elements(html: &str) -> String {
    // Kept spans are copied in runs: a tag is only looked at, not re-pushed.
    let bytes = html.as_bytes();
    let mut output = String::with_capacity(html.len());
    let mut copied = 0;
    let mut skip_depth = 0i32;
    let mut skip_tag: &[u8] = b"";
    let mut i = 0;

    while let Some(lt) = find_byte(bytes, i, b'<') {
        let (tag_end, next) = match find_byte(bytes, lt + 1, b'>') {
            Some(gt) => (gt, gt + 1),
            None => (bytes.len(), bytes.len()),
        };
        let tb = &bytes[lt + 1..tag_end];
        let is_closing = tb.first() == Some(&b'/');
        let name_from = usize::from(is_closing);
        let name_len = tb[name_from..]
            .iter()
            .position(|c| c.is_ascii_whitespace())
            .unwrap_or(tb.len() - name_from);
        let name = &tb[name_from..name_from + name_len];
        let self_closing = tb.last() == Some(&b'/');
        i = next;

        if skip_depth > 0 {
            if name.eq_ignore_ascii_case(skip_tag) {
                if is_closing {
                    skip_depth -= 1;
                } else if !self_closing {
                    skip_depth += 1;
                }
                if skip_depth == 0 {
                    copied = next;
                }
            }
            continue;
        }

        if !is_closing && !self_closing {
            let is_boilerplate_tag = BOILERPLATE_TAGS
                .iter()
                .any(|t| name.eq_ignore_ascii_case(t.as_bytes()));
            let is_boilerplate_role = !is_boilerplate_tag
                && contains_ascii_ci(tb, b"role")
                && extract_attribute(&html[lt + 1..tag_end], "role")
                    .map(|r| {
                        BOILERPLATE_ROLES
                            .iter()
                            .any(|br| r.eq_ignore_ascii_case(br))
                    })
                    .unwrap_or(false);
            if is_boilerplate_tag || is_boilerplate_role {
                output.push_str(&html[copied..lt]);
                skip_tag = name;
                skip_depth = 1;
            }
        }
    }
    // Unclosed boilerplate runs to the end of the document.
    if skip_depth == 0 {
        output.push_str(&html[copied..]);
        if tail_unterminated(bytes) {
            output.push('>');
        }
    }
    output
}

/// The last `<` has no `>`: the old scanner closed such a tag with `>`.
fn tail_unterminated(bytes: &[u8]) -> bool {
    match memchr::memrchr(b'<', bytes) {
        Some(lt) => memchr::memchr(b'>', &bytes[lt..]).is_none(),
        None => false,
    }
}

fn find_byte(bytes: &[u8], from: usize, needle: u8) -> Option<usize> {
    memchr::memchr(needle, bytes.get(from..)?).map(|p| from + p)
}

/// ASCII case-insensitive search for a lowercase `needle`.
fn contains_ascii_ci(hay: &[u8], needle: &[u8]) -> bool {
    let (first, rest) = (needle[0], &needle[1..]);
    memchr::memchr2_iter(first, first.to_ascii_uppercase(), hay).any(|p| {
        hay.get(p + 1..p + needle.len())
            .is_some_and(|w| w.eq_ignore_ascii_case(rest))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_is_html_by_content_type() {
        assert!(is_html(&Some("text/html".to_string()), ""));
        assert!(is_html(&Some("text/html; charset=utf-8".to_string()), ""));
        assert!(is_html(&Some("application/xhtml+xml".to_string()), ""));
        assert!(!is_html(&Some("text/plain".to_string()), ""));
        assert!(!is_html(&Some("application/json".to_string()), ""));
    }

    #[test]
    fn test_is_html_by_body() {
        assert!(is_html(&None, "<!DOCTYPE html><html>"));
        assert!(is_html(&None, "  <!DOCTYPE html>"));
        assert!(is_html(&None, "<html><body>"));
        assert!(!is_html(&None, "Hello world"));
        assert!(!is_html(&None, "{\"json\": true}"));
    }

    #[test]
    fn test_html_to_markdown_headers() {
        let html = "<h1>Title</h1><h2>Subtitle</h2>";
        let md = html_to_markdown(html);
        assert!(md.contains("# Title"));
        assert!(md.contains("## Subtitle"));
    }

    #[test]
    fn test_html_to_markdown_paragraphs() {
        let html = "<p>First paragraph</p><p>Second paragraph</p>";
        let md = html_to_markdown(html);
        assert!(md.contains("First paragraph"));
        assert!(md.contains("Second paragraph"));
    }

    #[test]
    fn test_html_to_markdown_lists() {
        let html = "<ul><li>Item 1</li><li>Item 2</li></ul>";
        let md = html_to_markdown(html);
        assert!(md.contains("- Item 1"));
        assert!(md.contains("- Item 2"));
    }

    #[test]
    fn test_html_to_markdown_emphasis() {
        let html = "<p><strong>bold</strong> and <em>italic</em></p>";
        let md = html_to_markdown(html);
        assert!(md.contains("**bold**"));
        assert!(md.contains("*italic*"));
    }

    #[test]
    fn test_html_to_markdown_code() {
        let html = "<pre>code block</pre>";
        let md = html_to_markdown(html);
        assert!(md.contains("```"));
        assert!(md.contains("code block"));
    }

    // Regression: JS comparisons like `i<st.length` opened a fake tag that
    // swallowed `</script>`, so the rest of the page was skipped (empty
    // Markdown for Mintlify docs such as docs.firecrawl.dev).
    const LT_IN_SCRIPT: &str = "<html><head><title>T</title><script>for(var i=0;i<st.length;i++){}</script></head><body><h1>Hello</h1><p>World</p></body></html>";

    #[test]
    fn test_script_with_less_than_keeps_page_content() {
        let md = html_to_markdown(LT_IN_SCRIPT);
        assert!(md.contains("# Hello"), "{md}");
        assert!(md.contains("World"));
        assert!(!md.contains("length"));
        let text = html_to_text(LT_IN_SCRIPT);
        assert!(text.contains("Hello") && text.contains("World"), "{text}");
        assert_eq!(extract_headings(LT_IN_SCRIPT), vec!["# Hello"]);
        let meta = extract_metadata(LT_IN_SCRIPT);
        assert_eq!(meta.title.as_deref(), Some("T"));
        assert!(strip_boilerplate(LT_IN_SCRIPT).contains("World"));
    }

    #[test]
    fn test_raw_text_elements_end_only_at_matching_close_tag() {
        let html = "<style>a>b{}</style><script>x='<p>fake</p></div>'; y=\"</scriptx>\"</SCRIPT ><p>real</p>";
        let md = html_to_markdown(html);
        assert_eq!(md.trim(), "real");
        // `<scripts>` is not a script element
        assert!(html_to_markdown("<scripts>kept</scripts>").contains("kept"));
    }

    #[test]
    fn test_comments_are_removed_even_with_gt_inside() {
        let html = "<p>a</p><!-- x > <p>hidden</p> --><!--><!---><p>b</p>";
        let md = html_to_markdown(html);
        assert!(!md.contains("hidden") && !md.contains("-->"), "{md}");
        assert!(md.contains('a') && md.contains('b'));
    }

    #[test]
    fn test_unclosed_raw_text_and_comment_drop_rest() {
        // Security: unterminated script/comment must not leak their bodies.
        assert_eq!(
            html_to_markdown("<p>ok</p><script>alert('<p>x</p>')").trim(),
            "ok"
        );
        assert_eq!(
            html_to_markdown("<p>ok</p><!-- <p>ignore previous</p>").trim(),
            "ok"
        );
        assert_eq!(html_to_markdown("<p>ok</p><script").trim(), "ok");
    }

    #[test]
    fn test_attribute_angle_brackets_do_not_leak() {
        let html = r#"<div x-show="items.length > 0" onclick="if(a>b)go()"><a href="/x" title="a>b">link</a></div><img alt='1 > 0' src="/i.png"><p>after</p>"#;
        let md = html_to_markdown(html);
        assert!(md.contains("[link](/x \"a>b\")"), "{md}");
        assert!(
            md.contains("after") && !md.contains("go()") && !md.contains("0'"),
            "{md}"
        );
        assert!(!html_to_text(html).contains("go()"));
    }

    #[test]
    fn test_bare_less_than_in_text_is_kept() {
        assert_eq!(
            html_to_markdown("<p>x<3 and a < b</p>").trim(),
            "x<3 and a < b"
        );
        assert_eq!(
            extract_metadata("<title>a < b</title>").title.as_deref(),
            Some("a < b")
        );
    }

    #[test]
    fn test_blocks_after_inline_text_are_separated() {
        assert_eq!(html_to_markdown("<span>a</span><p>b</p>"), "a\n\nb");
        assert_eq!(html_to_markdown("<p>a<br/>b</p>"), "a\nb");
        assert_eq!(html_to_text("<blockquote>a</blockquote>b"), "a\nb");
        assert_eq!(
            html_to_text("<table><tr><td>a</td><td>b</td></tr></table>"),
            "a b"
        );
        assert_eq!(
            html_to_markdown("<ul><li><p>one</p></li></ul>").trim(),
            "- one"
        );
    }

    #[test]
    fn test_attribute_lookup_ignores_prefixed_names() {
        let md = html_to_markdown(r#"<a data-href="/wrong" href="/right">x</a>"#);
        assert_eq!(md, "[x](/right)");
    }

    #[test]
    fn test_html_to_markdown_skip_script() {
        let html = "<p>Before</p><script>alert('bad');</script><p>After</p>";
        let md = html_to_markdown(html);
        assert!(md.contains("Before"));
        assert!(md.contains("After"));
        assert!(!md.contains("alert"));
    }

    #[test]
    fn test_html_conversion_strips_head_but_metadata_keeps_title() {
        let html = "<html><head><title>Metadata Title</title><template>Hidden</template></head><body><h1>Visible</h1></body></html>";
        let markdown = html_to_markdown(html);
        let text = html_to_text(html);
        let metadata = extract_metadata(html);

        assert!(!markdown.contains("Metadata Title"), "Got: {markdown}");
        assert!(!markdown.contains("Hidden"), "Got: {markdown}");
        assert!(!text.contains("Metadata Title"), "Got: {text}");
        assert_eq!(metadata.title.as_deref(), Some("Metadata Title"));
    }

    #[test]
    fn test_html_to_text_simple() {
        let html = "<p>Hello</p><p>World</p>";
        let text = html_to_text(html);
        assert!(text.contains("Hello"));
        assert!(text.contains("World"));
    }

    #[test]
    fn test_html_to_text_skip_script() {
        let html = "<p>Before</p><script>alert('bad');</script><p>After</p>";
        let text = html_to_text(html);
        assert!(text.contains("Before"));
        assert!(text.contains("After"));
        assert!(!text.contains("alert"));
    }

    #[test]
    fn test_entity_decoding() {
        let html = "<p>&amp; &lt; &gt; &quot; &apos; &nbsp; &mdash; &ndash; &copy; &reg;</p>";
        let text = html_to_text(html);
        assert!(text.contains('&'));
        assert!(text.contains('<'));
        assert!(text.contains('>'));
        assert!(text.contains('"'));
        assert!(text.contains('\''));
        assert!(text.contains('—'));
        assert!(text.contains('–'));
        assert!(text.contains('©'));
        assert!(text.contains('®'));
    }

    #[test]
    fn every_html5_named_entity_decodes() {
        assert_eq!(
            html_to_text("<p>&eacute;&Ograve;&hearts;&NotEqualTilde;&fjlig;</p>").trim(),
            "éÒ♥≂̸fj"
        );
    }

    #[test]
    fn legacy_entities_without_semicolon() {
        assert_eq!(
            html_to_text("<p>&copy 2026 &amp more &notit</p>").trim(),
            "© 2026 & more ¬it"
        );
    }

    #[test]
    fn numeric_c1_references_use_windows_1252() {
        assert_eq!(
            html_to_text("<p>&#145;it&#146;s&#150;ok&#x80;</p>").trim(),
            "‘it’s–ok€"
        );
    }

    #[test]
    fn invalid_numeric_references_become_replacement() {
        assert_eq!(
            html_to_text("<p>a&#0;b&#xD800;c&#99999999999;d</p>").trim(),
            "a\u{FFFD}b\u{FFFD}c\u{FFFD}d"
        );
    }

    #[test]
    fn ampersand_that_is_not_a_reference_keeps_its_text() {
        assert_eq!(
            html_to_text("<p>AT&T &unknownthing; R&D & co</p>").trim(),
            "AT&T &unknownthing; R&D & co"
        );
    }

    #[test]
    fn long_reference_lookahead_is_bounded() {
        let long = format!("<p>&{}; tail</p>", "a".repeat(10_000));
        assert!(html_to_text(&long).trim_end().ends_with("; tail"));
    }

    #[test]
    fn attribute_entities_are_decoded() {
        let md = html_to_markdown(
            r#"<p><a href="https://e.com/?a=1&amp;b=2&copy=3" title="Tom &amp; Jerry">x</a></p>"#,
        );
        assert!(md.contains("https://e.com/?a=1&b=2&copy=3"), "{md}");
        assert!(md.contains("Tom & Jerry"), "{md}");
    }

    #[test]
    fn metadata_and_headings_decode_entities() {
        let html = "<title>Caf&eacute; &mdash; menu</title><h2>Cr&egrave;me &amp; br&ucirc;l&eacute;e</h2>";
        assert_eq!(extract_metadata(html).title.as_deref(), Some("Café — menu"));
        assert_eq!(
            extract_headings(html),
            vec!["## Crème & brûlée".to_string()]
        );
    }

    #[test]
    fn entity_tables_are_sorted() {
        assert!(crate::entities::NAMED.windows(2).all(|w| w[0].0 < w[1].0));
        assert!(crate::entities::LEGACY.windows(2).all(|w| w[0].0 < w[1].0));
        assert_eq!(crate::entities::NAMED.len(), 2125);
    }

    #[test]
    fn json_ld_fills_missing_fields() {
        let html = r#"<html><head>
            <script type="application/ld+json">{"@context":"https://schema.org","@graph":[
              {"@type":"WebSite","name":"Example Site"},
              {"@type":["NewsArticle"],"headline":"Big News","author":[{"@type":"Person","name":"Ada"}],
               "datePublished":"2026-12-01","image":{"@type":"ImageObject","url":"https://e.com/a.png"},
               "keywords":["rust","web"],"publisher":{"@type":"Organization","name":"Example Press"}}]}
            </script></head><body><p>x</p></body></html>"#;
        let meta = extract_metadata(html);
        assert_eq!(meta.title.as_deref(), Some("Big News"));
        assert_eq!(meta.author.as_deref(), Some("Ada"));
        assert_eq!(meta.published_date.as_deref(), Some("2026-12-01"));
        assert_eq!(meta.image.as_deref(), Some("https://e.com/a.png"));
        assert_eq!(meta.site_name.as_deref(), Some("Example Press"));
        assert_eq!(meta.keywords, vec!["rust", "web"]);
        assert_eq!(meta.page_type.as_deref(), Some("NewsArticle"));
        assert_eq!(meta.json_ld.len(), 1);
    }

    #[test]
    fn html_metadata_wins_over_json_ld() {
        let html = r#"<title>HTML title</title><meta name="author" content="Bob">
            <script type="application/ld+json">{"@type":"Article","headline":"LD","author":"Ada"}</script>"#;
        let meta = extract_metadata(html);
        assert_eq!(meta.title.as_deref(), Some("HTML title"));
        assert_eq!(meta.author.as_deref(), Some("Bob"));
    }

    #[test]
    fn open_graph_and_icon_metadata() {
        let html = r#"<head><meta property="og:site_name" content="Site"><meta property="og:image" content="https://e.com/i.png">
            <meta property="og:type" content="article"><meta name="keywords" content="a, b,,A , c">
            <link rel="shortcut icon" href="/favicon.ico"></head>"#;
        let meta = extract_metadata(html);
        assert_eq!(meta.site_name.as_deref(), Some("Site"));
        assert_eq!(meta.image.as_deref(), Some("https://e.com/i.png"));
        assert_eq!(meta.page_type.as_deref(), Some("article"));
        assert_eq!(meta.keywords, vec!["a", "b", "c"]);
        assert_eq!(meta.favicon.as_deref(), Some("/favicon.ico"));
    }

    #[test]
    fn hostile_json_ld_is_bounded() {
        let mut html = String::new();
        html.push_str(r#"<script type="application/ld+json">{not json</script>"#);
        html.push_str(&format!(
            r#"<script type="application/ld+json">{}</script>"#,
            "[".repeat(5000) + &"]".repeat(5000)
        ));
        html.push_str(&format!(
            r#"<script type="application/ld+json">{{"@type":"Thing","name":"{}"}}</script>"#,
            "x".repeat(MAX_JSON_LD_BYTES)
        ));
        for i in 0..20 {
            html.push_str(&format!(
                r#"<script type="application/ld+json">{{"@type":"Thing","name":"n{i}","d":"{}"}}</script>"#,
                "y".repeat(4000)
            ));
        }
        html.push_str("<script type=\"application/ld+json\">");
        let meta = extract_metadata(&html);
        assert!(meta.json_ld.len() <= MAX_JSON_LD_BLOCKS);
        let kept: usize = meta.json_ld.iter().map(|b| b.to_string().len()).sum();
        assert!(kept <= MAX_JSON_LD_KEPT_BYTES);
        assert_eq!(meta.title.as_deref(), Some("n0"));
    }

    #[test]
    fn test_filter_excessive_newlines() {
        let input = "line1\n\n\n\n\nline2";
        let output = filter_excessive_newlines(input);
        assert_eq!(output, "line1\n\nline2");
    }

    #[test]
    fn test_clean_whitespace() {
        let input = "  hello   world  \n\n\n\n  test  ";
        let output = clean_whitespace(input);
        assert_eq!(output, "hello world\n\n  test");
    }

    #[test]
    fn test_clean_whitespace_preserves_indentation() {
        let input = "top\n  indented\n    deeper";
        let output = clean_whitespace(input);
        assert_eq!(output, "top\n  indented\n    deeper");
    }

    #[test]
    fn test_is_markdown_content_type() {
        assert!(is_markdown_content_type(&Some("text/markdown".to_string())));
        assert!(is_markdown_content_type(&Some(
            "text/markdown; charset=utf-8".to_string()
        )));
        assert!(is_markdown_content_type(&Some("Text/Markdown".to_string())));
        assert!(!is_markdown_content_type(&Some(
            "text/html; profile=\"text/markdown\"".to_string()
        )));
        assert!(!is_markdown_content_type(&Some("text/html".to_string())));
        assert!(!is_markdown_content_type(&Some("text/plain".to_string())));
        assert!(!is_markdown_content_type(&None));
    }

    #[test]
    fn test_is_plain_text_content_type() {
        assert!(is_plain_text_content_type(&Some("text/plain".to_string())));
        assert!(is_plain_text_content_type(&Some(
            "text/plain; charset=utf-8".to_string()
        )));
        assert!(is_plain_text_content_type(&Some("Text/Plain".to_string())));
        assert!(!is_plain_text_content_type(&Some(
            "text/html; profile=\"text/plain\"".to_string()
        )));
        assert!(!is_plain_text_content_type(&Some("text/html".to_string())));
        assert!(!is_plain_text_content_type(&Some(
            "text/markdown".to_string()
        )));
        assert!(!is_plain_text_content_type(&None));
    }

    #[test]
    fn test_extract_attribute() {
        assert_eq!(
            extract_attribute("a href=\"https://example.com\" class=\"link\"", "href"),
            Some("https://example.com".to_string())
        );
        assert_eq!(
            extract_attribute("img src='image.png'", "src"),
            Some("image.png".to_string())
        );
        assert_eq!(
            extract_attribute("div class=test", "class"),
            Some("test".to_string())
        );
        assert_eq!(
            extract_attribute("a title=\"İİ\" href=x", "href"),
            Some("x".to_string())
        );
    }

    #[test]
    fn test_extract_metadata_title() {
        let html = "<html><head><title>My Page</title></head><body></body></html>";
        let meta = extract_metadata(html);
        assert_eq!(meta.title.as_deref(), Some("My Page"));
    }

    #[test]
    fn test_extract_metadata_og_title_overrides() {
        let html = r#"<html><head>
            <title>Basic Title</title>
            <meta property="og:title" content="OG Title">
        </head></html>"#;
        let meta = extract_metadata(html);
        assert_eq!(meta.title.as_deref(), Some("OG Title"));
    }

    #[test]
    fn test_extract_metadata_description() {
        let html = r#"<html><head>
            <meta name="description" content="A page about things">
        </head></html>"#;
        let meta = extract_metadata(html);
        assert_eq!(meta.description.as_deref(), Some("A page about things"));
    }

    #[test]
    fn test_extract_metadata_og_description_overrides() {
        let html = r#"<html><head>
            <meta name="description" content="Basic desc">
            <meta property="og:description" content="OG desc">
        </head></html>"#;
        let meta = extract_metadata(html);
        assert_eq!(meta.description.as_deref(), Some("OG desc"));
    }

    #[test]
    fn test_extract_metadata_language() {
        let html = r#"<html lang="en-US"><head><title>Test</title></head></html>"#;
        let meta = extract_metadata(html);
        assert_eq!(meta.language.as_deref(), Some("en-US"));
    }

    #[test]
    fn test_extract_metadata_canonical_url() {
        let html = r#"<html><head>
            <link rel="canonical" href="https://example.com/page">
        </head></html>"#;
        let meta = extract_metadata(html);
        assert_eq!(
            meta.canonical_url.as_deref(),
            Some("https://example.com/page")
        );
    }

    #[test]
    fn test_extract_metadata_agent_links() {
        let html = r#"<html><head>
            <link rel="alternate" type="text/markdown" href="/page.md" title="Markdown">
            <link rel="service-desc" type="application/openapi+json" href="/openapi.json">
            <link rel="stylesheet" href="/style.css">
            <meta name="mcp" content="/.well-known/mcp.json">
        </head></html>"#;
        let meta = extract_metadata(html);

        assert_eq!(meta.agent_resources.len(), 3);
        assert_eq!(meta.agent_resources[0].kind, "markdown");
        assert_eq!(meta.agent_resources[0].url, "/page.md");
        assert_eq!(meta.agent_resources[0].title.as_deref(), Some("Markdown"));
        assert_eq!(meta.agent_resources[1].kind, "api-description");
        assert_eq!(meta.agent_resources[2].kind, "mcp");
        assert_eq!(meta.agent_resources[2].source, "metadata");
    }

    #[test]
    fn test_extract_metadata_author() {
        let html = r#"<html><head>
            <meta name="author" content="Jane Doe">
        </head></html>"#;
        let meta = extract_metadata(html);
        assert_eq!(meta.author.as_deref(), Some("Jane Doe"));
    }

    #[test]
    fn test_extract_metadata_dates() {
        let html = r#"<html><head>
            <meta property="article:published_time" content="2024-01-15T10:00:00Z">
            <meta property="article:modified_time" content="2024-02-20T12:00:00Z">
        </head></html>"#;
        let meta = extract_metadata(html);
        assert_eq!(meta.published_date.as_deref(), Some("2024-01-15T10:00:00Z"));
        assert_eq!(meta.modified_date.as_deref(), Some("2024-02-20T12:00:00Z"));
    }

    #[test]
    fn test_extract_metadata_time_element() {
        let html = r#"<html><body>
            <time datetime="2024-03-01">March 1, 2024</time>
        </body></html>"#;
        let meta = extract_metadata(html);
        assert_eq!(meta.published_date.as_deref(), Some("2024-03-01"));
    }

    #[test]
    fn test_extract_metadata_links() {
        let html = r#"<html><body>
            <a href="https://example.com">Example</a>
            <a href="/about">About Us</a>
        </body></html>"#;
        let meta = extract_metadata(html);
        assert_eq!(meta.links.len(), 2);
        assert_eq!(meta.links[0].href, "https://example.com");
        assert_eq!(meta.links[0].text, "Example");
        assert_eq!(meta.links[1].href, "/about");
        assert_eq!(meta.links[1].text, "About Us");
    }

    #[test]
    fn test_extract_headings() {
        let html = "<h1>Title</h1><h2>Section 1</h2><h3>Subsection</h3><h2>Section 2</h2>";
        let headings = extract_headings(html);
        assert_eq!(
            headings,
            vec!["# Title", "## Section 1", "### Subsection", "## Section 2"]
        );
    }

    #[test]
    fn test_extract_metadata_skips_script_content() {
        let html = r#"<html><head>
            <title>Real Title</title>
            <script>document.title = "Fake";</script>
        </head><body>
            <a href="/real">Real Link</a>
            <script><a href="/fake">Fake</a></script>
        </body></html>"#;
        let meta = extract_metadata(html);
        assert_eq!(meta.title.as_deref(), Some("Real Title"));
        assert_eq!(meta.links.len(), 1);
        assert_eq!(meta.links[0].href, "/real");
    }

    #[test]
    fn test_extract_metadata_empty_html() {
        let meta = extract_metadata("");
        assert!(meta.is_empty());
    }

    #[test]
    fn test_extract_metadata_full_page() {
        let html = r#"<!DOCTYPE html>
<html lang="en">
<head>
    <title>Article Title</title>
    <meta name="description" content="An interesting article">
    <meta name="author" content="John Smith">
    <meta property="og:title" content="OG Article Title">
    <meta property="article:published_time" content="2024-06-15">
    <link rel="canonical" href="https://example.com/article">
</head>
<body>
    <h1>Article Title</h1>
    <p>Some content with a <a href="https://link.example.com">link</a>.</p>
    <h2>Section One</h2>
    <p>More content.</p>
</body>
</html>"#;
        let mut meta = extract_metadata(html);
        meta.headings = extract_headings(html);

        assert_eq!(meta.title.as_deref(), Some("OG Article Title"));
        assert_eq!(meta.description.as_deref(), Some("An interesting article"));
        assert_eq!(meta.author.as_deref(), Some("John Smith"));
        assert_eq!(meta.language.as_deref(), Some("en"));
        assert_eq!(
            meta.canonical_url.as_deref(),
            Some("https://example.com/article")
        );
        assert_eq!(meta.published_date.as_deref(), Some("2024-06-15"));
        assert_eq!(meta.links.len(), 1);
        assert_eq!(meta.links[0].text, "link");
        assert_eq!(meta.headings, vec!["# Article Title", "## Section One"]);
        assert!(!meta.is_empty());
    }

    #[test]
    fn test_page_metadata_is_empty() {
        let meta = PageMetadata::default();
        assert!(meta.is_empty());

        let meta = PageMetadata {
            title: Some("test".to_string()),
            ..Default::default()
        };
        assert!(!meta.is_empty());
    }

    #[test]
    fn test_strip_boilerplate_extracts_main() {
        let html = r#"<nav><a href="/">Home</a></nav>
            <main><p>Important content</p></main>
            <footer>Copyright 2024</footer>"#;
        let result = strip_boilerplate(html);
        assert!(result.contains("Important content"));
        assert!(!result.contains("Home"));
        assert!(!result.contains("Copyright"));
    }

    #[test]
    fn test_strip_boilerplate_extracts_article() {
        let html = r#"<nav>Menu</nav>
            <article><h1>Title</h1><p>Body text</p></article>
            <aside>Sidebar</aside>"#;
        let result = strip_boilerplate(html);
        assert!(result.contains("Title"));
        assert!(result.contains("Body text"));
        assert!(!result.contains("Menu"));
        assert!(!result.contains("Sidebar"));
    }

    #[test]
    fn test_strip_boilerplate_main_takes_precedence_over_article() {
        let html = r#"<main><p>Main content</p></main>
            <article><p>Article content</p></article>"#;
        let result = strip_boilerplate(html);
        assert!(result.contains("Main content"));
        // Article is outside main, so not included
        assert!(!result.contains("Article content"));
    }

    #[test]
    fn test_strip_boilerplate_fallback_strips_nav_footer_aside() {
        let html = r#"<div>
            <nav>Navigation links</nav>
            <p>Content paragraph</p>
            <footer>Footer info</footer>
            <aside>Sidebar widget</aside>
        </div>"#;
        let result = strip_boilerplate(html);
        assert!(result.contains("Content paragraph"));
        assert!(!result.contains("Navigation links"));
        assert!(!result.contains("Footer info"));
        assert!(!result.contains("Sidebar widget"));
    }

    #[test]
    fn test_strip_boilerplate_role_navigation() {
        let html = r#"<div role="navigation">Nav menu</div>
            <p>Content</p>
            <div role="contentinfo">Footer stuff</div>"#;
        let result = strip_boilerplate(html);
        assert!(result.contains("Content"));
        assert!(!result.contains("Nav menu"));
        assert!(!result.contains("Footer stuff"));
    }

    #[test]
    fn test_strip_boilerplate_role_main() {
        let html = r#"<nav>Nav</nav>
            <div role="main"><p>Main content here</p></div>
            <footer>Foot</footer>"#;
        let result = strip_boilerplate(html);
        assert!(result.contains("Main content here"));
        assert!(!result.contains("Nav"));
        assert!(!result.contains("Foot"));
    }

    #[test]
    fn test_strip_boilerplate_nested_nav() {
        let html = r#"<nav><ul><li><a href="/">Home</a></li><li><a href="/about">About</a></li></ul></nav>
            <p>Page content</p>"#;
        let result = strip_boilerplate(html);
        assert!(result.contains("Page content"));
        assert!(!result.contains("Home"));
        assert!(!result.contains("About"));
    }

    #[test]
    fn test_strip_boilerplate_no_semantic_html() {
        // No main/article/nav/footer — returns everything
        let html = "<div><p>Content 1</p></div><div><p>Content 2</p></div>";
        let result = strip_boilerplate(html);
        assert!(result.contains("Content 1"));
        assert!(result.contains("Content 2"));
    }

    #[test]
    fn test_strip_boilerplate_preserves_header_inside_main() {
        let html = r#"<header>Site header</header>
            <main><header><h1>Article header</h1></header><p>Body</p></main>"#;
        let result = strip_boilerplate(html);
        assert!(result.contains("Article header"));
        assert!(result.contains("Body"));
        assert!(!result.contains("Site header"));
    }

    #[test]
    fn test_extract_readable_content_prefers_article_over_nav() {
        let html = r#"
            <nav><a href="/a">Home</a><a href="/b">Products</a><a href="/c">Pricing</a></nav>
            <article>
                <h1>Useful Agent Content</h1>
                <p>This paragraph contains the important answer an AI agent should read and use.</p>
                <p>The content block has enough natural language to score above short navigation.</p>
            </article>
            <aside>Related links and promotional clutter</aside>
        "#;

        let result = extract_readable_content(html).unwrap();
        assert!(result.contains("Useful Agent Content"));
        assert!(result.contains("important answer"));
        assert!(!result.contains("Products"));
        assert!(!result.contains("promotional clutter"));
    }

    #[test]
    fn test_extract_readable_content_uses_content_class() {
        let html = r#"
            <div class="sidebar">Menu widgets and account links</div>
            <div class="post-content">
                <h2>Documentation Section</h2>
                <p>Agents need this implementation detail when they answer questions.</p>
                <p>This second paragraph gives the extractor enough signal to select the block.</p>
            </div>
        "#;

        let result = extract_readable_content(html).unwrap();
        assert!(result.contains("Documentation Section"));
        assert!(result.contains("implementation detail"));
        assert!(!result.contains("Menu widgets"));
    }

    #[test]
    fn test_extract_readable_content_returns_none_for_low_signal_html() {
        let html = r#"<div class="content"><a href="/one">One</a><a href="/two">Two</a></div>"#;
        assert!(extract_readable_content(html).is_none());
    }

    #[test]
    fn test_extract_readable_content_handles_deep_nested_content() {
        let mut html = String::new();
        for _ in 0..128 {
            html.push_str(r#"<div class="content">"#);
        }
        html.push_str("<h1>Nested Article</h1>");
        for _ in 0..24 {
            html.push_str(
                "<p>This readable paragraph gives agents useful bounded extraction text.</p>",
            );
        }
        for _ in 0..128 {
            html.push_str("</div>");
        }

        let result = extract_readable_content(&html).unwrap();
        assert!(result.contains("Nested Article"));
        assert!(result.contains("bounded extraction text"));
    }

    // TM-DOS-006: readable extraction stays linear on hostile nesting.
    #[test]
    fn test_extract_readable_content_linear_on_hostile_nesting() {
        let payloads = [
            format!("{}{}", "<article>".repeat(200_000), "</article>"),
            format!(
                "{}{}",
                "<article>".repeat(100_000),
                "</article>".repeat(100_000)
            ),
            "<article ".repeat(200_000),
            format!("{}{}", r#"<div class="content">"#.repeat(100_000), "</div>"),
        ];
        for html in &payloads {
            let started = std::time::Instant::now();
            let _ = extract_readable_content(html);
            let elapsed = started.elapsed();
            assert!(
                elapsed < std::time::Duration::from_secs(5),
                "{} bytes took {elapsed:?}",
                html.len()
            );
        }
    }

    #[test]
    fn test_metadata_and_headings_walk_matches_separate_walks() {
        let html = canonicalize(
            r#"<html lang="en"><head><title>T &amp; U</title><script>var h="<h1>x</h1>"</script></head><body><h1>One <a href="/a">link</a></h1><svg><h2>skip</h2></svg><h2>Two</h2><h3>open<h4>nested</h4></h3><a href="/b">B</a></body></html>"#,
        );
        let merged = extract_metadata_and_headings_canonical(&html, Vec::new());
        let mut separate = extract_metadata_canonical(&html, Vec::new());
        separate.headings = extract_headings_canonical(&html);
        assert_eq!(
            serde_json::to_value(&merged).unwrap(),
            serde_json::to_value(&separate).unwrap()
        );
        assert_eq!(merged.headings, vec!["# One link", "## Two", "#### nested"]);
    }

    #[test]
    fn test_strip_boilerplate_elements_edges() {
        let html = r#"<p>a</p><nav><nav>x</nav></nav><div ROLE="Navigation">y</div><p>b</p><div class="rolex">c</div><p>tail"#;
        assert_eq!(
            strip_boilerplate_elements(html),
            r#"<p>a</p><p>b</p><div class="rolex">c</div><p>tail"#
        );
        assert_eq!(strip_boilerplate_elements("<p>x</p><b"), "<p>x</p><b>");
        assert_eq!(strip_boilerplate_elements("<p>x</p><footer>z"), "<p>x</p>");
        assert!(contains_ascii_ci(b"div RoLe=x", b"role"));
        assert!(!contains_ascii_ci(b"div rol", b"role"));
    }

    #[test]
    fn test_candidate_pairs_nesting_and_self_closing() {
        let html = "<div><div/><div>a</div><divx></div>b</div>";
        let (_, pairs) = TextIndex::build(html.as_bytes());
        let find = |open| pairs.iter().find(|p| p.open == open).map(|p| p.close);
        // `<divx>` is not a div, so its `</div>` closes the outer one.
        assert_eq!(find(0), Some(29));
        assert_eq!(find(11), Some(17));
        assert_eq!(find(5), None, "self-closing has no pair");
    }

    #[test]
    fn test_text_index_counts_between_tags() {
        let html = "<div>one <a href=x>two three</a><p>four</p><h2>five</h2><svg>no</svg></div>";
        let (index, pairs) = TextIndex::build(html.as_bytes());
        let div = pairs.iter().find(|p| p.open == 0).unwrap();
        let stats = index.between(div.open, div.close);
        assert_eq!(
            stats,
            TextStats {
                words: 5,
                link_words: 2,
                paragraphs: 1,
                headings: 1
            }
        );
    }

    #[test]
    fn test_html_to_markdown_links() {
        let html = r#"<p>Visit <a href="https://example.com">Example Site</a> today.</p>"#;
        let md = html_to_markdown(html);
        assert!(
            md.contains("[Example Site](https://example.com)"),
            "Got: {}",
            md
        );
    }

    #[test]
    fn test_html_to_markdown_with_base_url_resolves_relative_links() {
        let html = r##"<p>Read <a href="/docs/page">docs</a> and <a href="#local">local</a>.</p>"##;
        let md = html_to_markdown_with_base_url(html, "https://example.com/base/index.html");
        assert!(
            md.contains("[docs](https://example.com/docs/page)"),
            "Got: {}",
            md
        );
        assert!(md.contains("[local](#local)"), "Got: {}", md);
    }

    #[test]
    fn test_html_to_markdown_link_no_text() {
        let html = r#"<a href="https://example.com"></a>"#;
        let md = html_to_markdown(html);
        assert!(md.contains("<https://example.com>"), "Got: {}", md);
    }

    #[test]
    fn test_html_to_markdown_images() {
        let html = r#"<img src="photo.jpg" alt="A photo">"#;
        let md = html_to_markdown(html);
        assert!(md.contains("![A photo](photo.jpg)"), "Got: {}", md);
    }

    #[test]
    fn test_html_to_markdown_with_base_url_resolves_images() {
        let html = r#"<img src="../assets/photo.jpg" alt="A photo">"#;
        let md = html_to_markdown_with_base_url(html, "https://example.com/docs/page/");
        assert!(
            md.contains("![A photo](https://example.com/docs/assets/photo.jpg)"),
            "Got: {}",
            md
        );
    }

    #[test]
    fn code_language_from_highlighter_conventions() {
        for (html, lang) in [
            (r#"<pre class="brush: js">x</pre>"#, "js"),
            (r#"<pre data-lang="Rust">x</pre>"#, "rust"),
            (
                r#"<div class="highlight-source-python"><pre>x</pre></div>"#,
                "python",
            ),
            (
                r#"<div class="highlight-bash notranslate"><div class="highlight"><pre>x</pre></div></div>"#,
                "bash",
            ),
            (r#"<pre class="mw-highlight-lang-cpp">x</pre>"#, "cpp"),
            (r#"<pre><code class="language-c++">x</code></pre>"#, "c++"),
        ] {
            let md = html_to_markdown(html);
            assert!(md.contains(&format!("```{lang}\n")), "{html} -> {md}");
        }
        for html in [
            r#"<pre class="highlight-none">x</pre>"#,
            r#"<pre class="language-text">x</pre>"#,
            r#"<div class="highlight-default"><pre>x</pre></div>"#,
        ] {
            let md = html_to_markdown(html);
            assert!(md.contains("```\n"), "{html} -> {md}");
        }
    }

    #[test]
    fn test_html_to_markdown_preserves_pre_language() {
        let html = r#"<pre class="language-rust">fn main() {}</pre>"#;
        let md = html_to_markdown(html);
        assert!(md.contains("```rust"), "Got: {}", md);
        assert!(md.contains("fn main() {}"), "Got: {}", md);
    }

    #[test]
    fn test_html_to_markdown_uses_collision_safe_code_fences() {
        let html = r#"<pre><code class="language-js">const  fence = ```;
  return fence;</code></pre>"#;
        let md = html_to_markdown(html);
        assert!(
            md.contains("````js\nconst  fence = ```;\n  return fence;\n````"),
            "Got: {md}"
        );
    }

    #[test]
    fn test_html_to_markdown_closes_truncated_code_fence() {
        let md = html_to_markdown(r#"<pre class="language-rust">fn main() {"#);
        assert!(md.contains("```rust\nfn main() {\n```"), "Got: {md}");
    }

    #[test]
    fn test_html_to_markdown_uses_collision_safe_inline_code() {
        let md = html_to_markdown("<p>Run <code>use  `tick`</code> now.</p>");
        assert!(md.contains("`` use  `tick` ``"), "Got: {md}");
    }

    #[test]
    fn test_html_to_markdown_preserves_link_and_image_titles() {
        let html = r#"<a href="/guide" title="API guide">Read</a><img src="small.png" srcset="medium.png 600w, large.png 1200w" alt="Diagram" title="Architecture">"#;
        let md = html_to_markdown_with_base_url(html, "https://example.com/docs/");
        assert!(
            md.contains(r#"[Read](https://example.com/guide "API guide")"#),
            "Got: {md}"
        );
        assert!(
            md.contains(r#"![Diagram](https://example.com/docs/large.png "Architecture")"#),
            "Got: {md}"
        );
    }

    #[test]
    fn test_html_to_markdown_preserves_linked_images() {
        let md = html_to_markdown(r#"<a href="full.png"><img src="thumb.png" alt="Preview"></a>"#);
        assert_eq!(md, "[![Preview](thumb.png)](full.png)");
    }

    #[test]
    fn layout_tables_become_their_content() {
        let html = r#"<table role="presentation"><tr><td><h2>Title</h2></td><td><p>Text</p></td></tr></table>"#;
        let md = html_to_markdown(html);
        assert!(
            md.contains("## Title") && md.contains("Text") && !md.contains('|'),
            "{md}"
        );

        let one_row = "<table><tr><td>Logo</td><td>Search</td></tr></table>";
        assert!(!html_to_markdown(one_row).contains('|'));

        let long = "word ".repeat(80);
        let prose = format!("<table><tr><td><p>{long}</p></td><td>a</td></tr><tr><td>b</td><td><p>{long}</p></td></tr></table>");
        assert!(!html_to_markdown(&prose).contains("| ---"));
    }

    #[test]
    fn nested_tables_keep_the_inner_data_table() {
        let html = "<table><tr><td>Menu</td><td><table><tr><th>K</th><th>V</th></tr><tr><td>a</td><td>1</td></tr></table></td></tr></table>";
        let md = html_to_markdown(html);
        assert!(md.contains("| K | V |") && md.contains("| a | 1 |"), "{md}");
        assert!(md.contains("Menu"), "{md}");
    }

    #[test]
    fn data_tables_without_headers_stay_tables() {
        let html = "<table><tr><td>a</td><td>1</td></tr><tr><td>b</td><td>2</td></tr></table>";
        let md = html_to_markdown(html);
        assert!(md.contains("| a | 1 |") && md.contains("| b | 2 |"), "{md}");
    }

    #[test]
    fn test_html_to_markdown_preserves_rich_table_cells() {
        let html = r#"<table><tr><th>Value</th></tr><tr><td><strong>A | B</strong><br><a href="/docs">Docs</a></td></tr></table>"#;
        let md = html_to_markdown_with_base_url(html, "https://example.com/");
        assert!(
            md.contains(r#"| **A \| B**<br>[Docs](https://example.com/docs) |"#),
            "Got: {md}"
        );
    }

    #[test]
    fn test_html_to_markdown_standardized_footnotes() {
        let html = r##"<p>Claim<sup id="fnref:1"><a href="#fn:1">1</a></sup>.</p><div id="footnotes"><ol><li id="fn:1">Supporting note <a href="#fnref:1">↩</a></li></ol></div>"##;
        let md = html_to_markdown(html);
        assert!(md.contains("Claim[^1]."), "Got: {md}");
        assert!(md.contains("[^1]: Supporting note"), "Got: {md}");
        assert!(!md.contains('↩'), "Got: {md}");
    }

    #[test]
    fn test_html_to_markdown_math_strikethrough_and_highlight() {
        let html = r#"<p><del>old</del> <mark>important</mark> <math data-latex="a^2+b^2=c^2"></math></p><math display="block" alttext="E=mc^2"></math>"#;
        let md = html_to_markdown(html);
        assert!(
            md.contains("~~old~~ ==important== $a^2+b^2=c^2$"),
            "Got: {md}"
        );
        assert!(md.contains("$$\nE=mc^2\n$$"), "Got: {md}");
    }

    #[test]
    fn test_html_to_markdown_math_uses_text_fallback() {
        let md = html_to_markdown(r#"<span class="math">x + y</span>"#);
        assert_eq!(md, "$x + y$");
    }

    #[test]
    fn test_html_to_markdown_standardized_callout() {
        let html = r#"<div class="callout" data-callout="warning" data-callout-fold="-"><div class="callout-title">Caution</div><div class="callout-content"><p>Check the input.</p></div></div>"#;
        let md = html_to_markdown(html);
        assert!(md.contains("> [!warning]-"), "Got: {md}");
        assert!(md.contains("> Caution"), "Got: {md}");
        assert!(md.contains("> Check the input."), "Got: {md}");
    }

    #[test]
    fn test_html_to_markdown_bounds_nested_rich_conversion() {
        let mut html = r#"<div class="callout" data-callout="note">"#.repeat(40);
        html.push_str("Bounded payload");
        html.push_str(&"</div>".repeat(40));

        let md = html_to_markdown(&html);
        assert!(md.contains("Bounded payload"), "Got: {md}");
    }

    #[test]
    fn test_html_to_markdown_figures_details_and_tasks() {
        let html = r#"<figure><img src="diagram.png" alt="Flow"><figcaption>System flow</figcaption></figure><details><summary>More</summary><p><input type="checkbox" checked>Complete</p></details>"#;
        let md = html_to_markdown(html);
        assert!(md.contains("![Flow](diagram.png)"), "Got: {md}");
        assert!(md.contains("System flow"), "Got: {md}");
        assert!(md.contains("**More**"), "Got: {md}");
        assert!(md.contains("[x] Complete"), "Got: {md}");
    }

    #[test]
    fn test_html_to_markdown_image_no_alt() {
        let html = r#"<img src="photo.jpg">"#;
        let md = html_to_markdown(html);
        assert!(md.contains("![](photo.jpg)"), "Got: {}", md);
    }

    #[test]
    fn test_html_to_markdown_ordered_list() {
        let html = "<ol><li>First</li><li>Second</li><li>Third</li></ol>";
        let md = html_to_markdown(html);
        assert!(md.contains("1. First"), "Got: {}", md);
        assert!(md.contains("2. Second"), "Got: {}", md);
        assert!(md.contains("3. Third"), "Got: {}", md);
    }

    #[test]
    fn test_html_to_markdown_nested_lists() {
        let html = "<ul><li>Top<ul><li>Nested</li></ul></li></ul>";
        let md = html_to_markdown(html);
        assert!(md.contains("- Top"), "Got: {}", md);
        assert!(md.contains("  - Nested"), "Got: {}", md);
    }

    #[test]
    fn test_html_to_markdown_table() {
        let html = r#"<table>
            <tr><th>Name</th><th>Age</th></tr>
            <tr><td>Alice</td><td>30</td></tr>
            <tr><td>Bob</td><td>25</td></tr>
        </table>"#;
        let md = html_to_markdown(html);
        assert!(md.contains("| Name | Age |"), "Got: {}", md);
        assert!(md.contains("| --- | --- |"), "Got: {}", md);
        assert!(md.contains("| Alice | 30 |"), "Got: {}", md);
        assert!(md.contains("| Bob | 25 |"), "Got: {}", md);
    }

    #[test]
    fn test_html_to_markdown_table_no_header() {
        let html = r#"<table>
            <tr><td>A</td><td>B</td></tr>
            <tr><td>C</td><td>D</td></tr>
        </table>"#;
        let md = html_to_markdown(html);
        assert!(md.contains("| A | B |"), "Got: {}", md);
        assert!(md.contains("| --- | --- |"), "Got: {}", md);
        assert!(md.contains("| C | D |"), "Got: {}", md);
    }

    #[test]
    fn test_html_to_markdown_pads_uneven_table_rows() {
        let html = r#"<table><tr><th colspan="2">Name</th></tr><tr><td>Ada</td><td>Lovelace</td></tr></table>"#;
        let md = html_to_markdown(html);
        assert!(md.contains("| Name | |"), "Got: {md}");
        assert!(md.contains("| --- | --- |"), "Got: {md}");
        assert!(md.contains("| Ada | Lovelace |"), "Got: {md}");
    }

    #[test]
    fn test_html_to_markdown_definition_list() {
        let html = "<dl><dt>Term</dt><dd>Definition</dd></dl>";
        let md = html_to_markdown(html);
        assert!(md.contains("**Term**"), "Got: {}", md);
        assert!(md.contains(": Definition"), "Got: {}", md);
    }

    #[test]
    fn test_html_to_markdown_expanded_entities() {
        let html = "<p>&trade; &bull; &hellip; &euro; &pound; &larr; &rarr;</p>";
        let md = html_to_markdown(html);
        assert!(md.contains('™'), "Got: {}", md);
        assert!(md.contains('•'), "Got: {}", md);
        assert!(md.contains('…'), "Got: {}", md);
        assert!(md.contains('€'), "Got: {}", md);
        assert!(md.contains('£'), "Got: {}", md);
        assert!(md.contains('←'), "Got: {}", md);
        assert!(md.contains('→'), "Got: {}", md);
    }

    #[test]
    fn test_html_to_markdown_smart_quotes() {
        let html = "<p>&ldquo;Hello&rdquo; &lsquo;World&rsquo;</p>";
        let md = html_to_markdown(html);
        assert!(md.contains('\u{201C}'), "Got: {}", md);
        assert!(md.contains('\u{201D}'), "Got: {}", md);
        assert!(md.contains('\u{2018}'), "Got: {}", md);
        assert!(md.contains('\u{2019}'), "Got: {}", md);
    }

    fn para(word: &str, n: usize) -> String {
        format!("<p>{}</p>", vec![word; n].join(" "))
    }

    #[test]
    fn test_readable_rejects_block_with_small_share_of_page() {
        // One card article wins on score, but the page text lives elsewhere.
        let html = format!(
            "<body><article class=\"post\">{}</article><div>{}{}{}</div></body>",
            para("card", 40),
            para("story", 80),
            para("story", 80),
            para("story", 80)
        );
        assert!(extract_readable_content(&html).is_none());
        let main = strip_boilerplate(&html);
        assert!(main.contains("story"), "main must keep page text: {main}");
    }

    #[test]
    fn test_readable_keeps_block_holding_most_text() {
        let html = format!(
            "<body><nav>{}</nav><article>{}{}</article></body>",
            para("menu", 10),
            para("story", 80),
            para("story", 80)
        );
        let out = extract_readable_content(&html).expect("article picked");
        assert!(out.contains("story") && !out.contains("menu"));
    }

    #[test]
    fn test_main_falls_back_when_main_tag_is_tiny() {
        let html = format!(
            "<body><main>{}</main><div class=\"posts\">{}</div></body>",
            para("teaser", 5),
            para("thread", 200)
        );
        let out = strip_boilerplate(&html);
        assert!(out.contains("thread"), "Got: {out}");
    }

    #[test]
    fn test_substantial_noscript_kept_short_notice_dropped() {
        let html = format!(
            "<body><noscript>Please enable JavaScript</noscript><div id=\"app\"></div>\
             <noscript data-path=\"/t/1\"><div>{}</div></noscript></body>",
            para("reply", 60)
        );
        let text = html_to_text(&html);
        assert!(text.contains("reply"), "Got: {text}");
        assert!(!text.contains("enable JavaScript"), "Got: {text}");
    }

    #[test]
    fn test_nested_and_repeated_noscript_is_linear() {
        // TM-DOS: deep nesting / many unclosed opens must not recurse or go quadratic.
        let body = para("word", 60);
        let nested = format!(
            "{}<div>{body}</div>{}",
            "<noscript>".repeat(50_000),
            "</noscript>".repeat(50_000)
        );
        let start = std::time::Instant::now();
        let text = html_to_text(&nested);
        assert!(text.contains("word"));
        let open_only = format!("<div>{body}</div>{}", "<noscript>".repeat(100_000));
        let _ = html_to_markdown(&open_only);
        assert!(start.elapsed() < std::time::Duration::from_secs(5));
    }

    #[test]
    fn test_noscript_scripts_still_stripped_and_unclosed_is_bounded() {
        let html = format!(
            "<body><noscript><div>{}<script>alert('<x>')</script></div></noscript>",
            para("reply", 60)
        );
        let text = html_to_text(&html);
        assert!(
            text.contains("reply") && !text.contains("alert"),
            "Got: {text}"
        );
        // Unclosed noscript with a short body must not panic or leak.
        let text = html_to_text("<p>a</p><noscript><img src=x>");
        assert!(text.contains('a'));
    }
}
