//! Safe Markdown and ProseMirror/TipTap HTML rendering with heading ID generation,
//! Table of Contents extraction, plain-text normalization, and `ammonia` XSS sanitization.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use pulldown_cmark::{CowStr, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Pre-built `ammonia::Builder` initialized once and reused across all HTML sanitizations
/// (eliminating per-call `HashSet`/`HashMap` allowlist construction).
static MARKDOWN_SANITIZER: LazyLock<ammonia::Builder<'static>> = LazyLock::new(|| {
    let mut builder = ammonia::Builder::default();
    for heading_tag in ["h1", "h2", "h3", "h4", "h5", "h6"] {
        builder.add_tag_attributes(heading_tag, &["id"]);
    }
    builder.add_tag_attributes("code", &["class"]);
    builder.add_tag_attributes("pre", &["class"]);
    builder.add_tag_attributes("a", &["target"]);
    builder.add_tags(&["input"]);
    builder.add_tag_attributes("input", &["checked"]);
    builder.set_tag_attribute_value("input", "type", "checkbox");
    builder.set_tag_attribute_value("input", "disabled", "");
    builder.attribute_filter(|element, attribute, value| {
        if element == "a" && attribute == "target" {
            return (value == "_blank").then_some(Cow::Borrowed("_blank"));
        }
        Some(Cow::Borrowed(value))
    });
    builder
});

fn markdown_parser_options() -> Options {
    Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_HEADING_ATTRIBUTES
}

/// Maximum recursion depth when rendering ProseMirror/TipTap JSON trees to HTML.
const MAX_PROSEMIRROR_RENDER_DEPTH: usize = 64;

/// Maximum number of inline marks applied to a single ProseMirror/TipTap text node.
const MAX_PROSEMIRROR_MARKS: usize = 16;

/// A single heading entry extracted from rendered Markdown for Table of Contents navigation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TocHeading {
    /// Heading level (`1` through `6`).
    pub level: u8,
    /// Deterministic, URL-safe, deduplicated HTML `id` attribute injected on the heading tag.
    pub id: String,
    /// Normalized plain-text heading label.
    pub text: String,
}

/// Result of rendering and sanitizing a Markdown document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenderedMarkdown {
    /// XSS-sanitized HTML output with `id` attributes injected on headings.
    pub html: String,
    /// Ordered Table of Contents headings (`H1`..`H6`).
    pub toc: Vec<TocHeading>,
    /// Normalized plain-text extraction suitable for search, word count, and excerpts.
    pub plain_text: String,
}

/// Extracts normalized plain text from Markdown without generating TOC heading IDs,
/// rendering HTML, or running `ammonia` DOM sanitization.
#[must_use]
pub fn extract_markdown_plain_text(markdown: &str) -> String {
    if markdown.trim().is_empty() {
        return String::new();
    }
    let events: Vec<Event<'_>> = Parser::new_ext(markdown, markdown_parser_options()).collect();
    extract_plain_text_from_events(&events)
}

/// Renders Markdown to XSS-sanitized HTML with deterministic heading IDs, TOC extraction,
/// and normalized plain text.
#[must_use]
pub fn render_markdown(markdown: &str) -> RenderedMarkdown {
    let options = markdown_parser_options();

    let mut events: Vec<Event<'_>> = Parser::new_ext(markdown, options).collect();
    let mut toc = Vec::new();
    let mut used_ids: HashSet<String> = HashSet::new();
    let mut base_counts: HashMap<String, usize> = HashMap::new();

    // Pass 1: Extract heading text, generate unique slug IDs, and inject `id` on heading events.
    let mut idx = 0;
    while idx < events.len() {
        let heading_info = match &events[idx] {
            Event::Start(Tag::Heading { level, id, .. }) => {
                Some((*level, id.as_ref().map(|s| s.to_string())))
            }
            _ => None,
        };

        if let Some((level, explicit_id)) = heading_info {
            let mut raw_text = String::new();
            let mut end_idx = idx + 1;
            while end_idx < events.len() {
                match &events[end_idx] {
                    Event::End(TagEnd::Heading(_)) => break,
                    Event::Text(t) | Event::Code(t) => raw_text.push_str(t),
                    Event::SoftBreak | Event::HardBreak => raw_text.push(' '),
                    _ => {}
                }
                end_idx += 1;
            }

            let heading_text = normalize_whitespace(&raw_text);
            let base_slug = explicit_id
                .as_deref()
                .map(slugify_heading)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| slugify_heading(&heading_text));
            let unique_id = deduplicate_slug(&base_slug, &mut used_ids, &mut base_counts);

            if let Event::Start(Tag::Heading { id, .. }) = &mut events[idx] {
                *id = Some(CowStr::from(unique_id.clone()));
            }

            toc.push(TocHeading {
                level: heading_level_to_u8(level),
                id: unique_id,
                text: heading_text,
            });

            idx = end_idx.saturating_add(1);
        } else {
            idx += 1;
        }
    }

    // Pass 2: Extract clean plain text (excluding raw HTML tags/scripts).
    let plain_text = extract_plain_text_from_events(&events);

    // Pass 3: Render HTML and sanitize with `ammonia`.
    let mut raw_html = String::with_capacity(markdown.len().saturating_mul(2));
    pulldown_cmark::html::push_html(&mut raw_html, events.into_iter());
    let html = sanitize_html(&raw_html);

    RenderedMarkdown {
        html,
        toc,
        plain_text,
    }
}

/// Recursively renders a TipTap / ProseMirror JSON node (`AesopNode::Prose`) into XSS-sanitized HTML.
#[must_use]
pub fn render_prose_node_to_html(node: &Value) -> String {
    let mut raw_html = String::new();
    render_prose_node_inner(node, &mut raw_html, 0);
    sanitize_html(&raw_html)
}

/// Sanitizes arbitrary HTML using Stoke's locked `ammonia` allowlist.
///
/// Permits `id` on `h1`..`h6`, `class` on `code`/`pre`, `target="_blank"` on `<a>` (with
/// `rel="noopener noreferrer"` enforced by `ammonia`), and forced disabled checkbox `<input>`
/// elements for Markdown tasklists while stripping `<script>`, `<iframe>`, `<object>`, `<embed>`,
/// `javascript:`, `vbscript:`, `data:text/html`, and all `on*` event handler attributes.
#[must_use]
pub fn sanitize_html(raw_html: &str) -> String {
    MARKDOWN_SANITIZER.clean(raw_html).to_string()
}

/// Generates a deterministic, URL-safe ASCII slug from heading text (`"section"` if empty).
#[must_use]
pub fn slugify_heading(text: &str) -> String {
    let mut slug = String::with_capacity(text.len());
    let mut prev_dash = false;

    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !slug.is_empty() && !prev_dash {
            slug.push('-');
            prev_dash = true;
        }
    }

    while slug.ends_with('-') {
        slug.pop();
    }

    if slug.is_empty() {
        "section".to_owned()
    } else {
        slug
    }
}

fn deduplicate_slug(
    base: &str,
    used_ids: &mut HashSet<String>,
    base_counts: &mut HashMap<String, usize>,
) -> String {
    if used_ids.insert(base.to_owned()) {
        base_counts.entry(base.to_owned()).or_insert(1);
        return base.to_owned();
    }

    let counter = base_counts.entry(base.to_owned()).or_insert(1);
    loop {
        let candidate = format!("{base}-{}", *counter);
        *counter += 1;
        if used_ids.insert(candidate.clone()) {
            return candidate;
        }
    }
}

const fn heading_level_to_u8(level: HeadingLevel) -> u8 {
    match level {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}

fn extract_plain_text_from_events(events: &[Event<'_>]) -> String {
    let mut raw = String::new();
    for event in events {
        match event {
            Event::Text(t) | Event::Code(t) => raw.push_str(t),
            Event::SoftBreak | Event::HardBreak | Event::Rule => raw.push(' '),
            Event::End(
                TagEnd::Paragraph
                | TagEnd::Heading(_)
                | TagEnd::BlockQuote(_)
                | TagEnd::CodeBlock
                | TagEnd::Item
                | TagEnd::TableCell
                | TagEnd::TableRow
                | TagEnd::FootnoteDefinition,
            ) => raw.push(' '),
            _ => {}
        }
    }
    normalize_whitespace(&raw)
}

pub(crate) fn normalize_whitespace(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_ws = true;
    for ch in raw.chars() {
        if ch.is_whitespace() {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

fn render_prose_node_inner(node: &Value, out: &mut String, depth: usize) {
    if depth >= MAX_PROSEMIRROR_RENDER_DEPTH {
        return;
    }

    let Some(obj) = node.as_object() else {
        return;
    };

    let node_type = obj.get("type").and_then(Value::as_str).unwrap_or("");
    let attrs = obj.get("attrs").and_then(Value::as_object);
    let children = obj.get("content").and_then(Value::as_array);

    match node_type {
        "doc" => render_prose_children(children, out, depth + 1),
        "paragraph" => {
            out.push_str("<p>");
            render_prose_children(children, out, depth + 1);
            out.push_str("</p>");
        }
        "heading" => {
            let level = attrs
                .and_then(|a| a.get("level"))
                .and_then(Value::as_u64)
                .map_or(2, |l| l.clamp(1, 6));
            out.push_str(&format!("<h{level}>"));
            render_prose_children(children, out, depth + 1);
            out.push_str(&format!("</h{level}>"));
        }
        "bulletList" => {
            out.push_str("<ul>");
            render_prose_children(children, out, depth + 1);
            out.push_str("</ul>");
        }
        "orderedList" => {
            if let Some(start) = attrs.and_then(|a| a.get("start")).and_then(Value::as_u64) {
                out.push_str(&format!("<ol start=\"{start}\">"));
            } else {
                out.push_str("<ol>");
            }
            render_prose_children(children, out, depth + 1);
            out.push_str("</ol>");
        }
        "listItem" => {
            out.push_str("<li>");
            render_prose_children(children, out, depth + 1);
            out.push_str("</li>");
        }
        "blockquote" => {
            out.push_str("<blockquote>");
            render_prose_children(children, out, depth + 1);
            out.push_str("</blockquote>");
        }
        "codeBlock" => {
            if let Some(lang) = attrs
                .and_then(|a| a.get("language"))
                .and_then(Value::as_str)
                .filter(|l| !l.trim().is_empty())
            {
                let safe_lang = escape_html_attr(lang.trim());
                out.push_str(&format!("<pre><code class=\"language-{safe_lang}\">"));
            } else {
                out.push_str("<pre><code>");
            }
            render_prose_children(children, out, depth + 1);
            out.push_str("</code></pre>");
        }
        "horizontalRule" => out.push_str("<hr>"),
        "hardBreak" => out.push_str("<br>"),
        "image" => {
            let src = attrs
                .and_then(|a| a.get("src"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let alt = attrs
                .and_then(|a| a.get("alt"))
                .and_then(Value::as_str)
                .unwrap_or("");
            out.push_str("<img src=\"");
            out.push_str(&escape_html_attr(src));
            out.push_str("\" alt=\"");
            out.push_str(&escape_html_attr(alt));
            if let Some(title) = attrs.and_then(|a| a.get("title")).and_then(Value::as_str) {
                out.push_str("\" title=\"");
                out.push_str(&escape_html_attr(title));
            }
            out.push_str("\">");
        }
        "table" => {
            out.push_str("<table><tbody>");
            render_prose_children(children, out, depth + 1);
            out.push_str("</tbody></table>");
        }
        "tableRow" => {
            out.push_str("<tr>");
            render_prose_children(children, out, depth + 1);
            out.push_str("</tr>");
        }
        "tableHeader" => {
            out.push_str("<th>");
            render_prose_children(children, out, depth + 1);
            out.push_str("</th>");
        }
        "tableCell" => {
            out.push_str("<td>");
            render_prose_children(children, out, depth + 1);
            out.push_str("</td>");
        }
        "text" => {
            let text = obj.get("text").and_then(Value::as_str).unwrap_or("");
            let mut rendered = escape_html_text(text);

            if let Some(marks) = obj.get("marks").and_then(Value::as_array) {
                for mark in marks.iter().take(MAX_PROSEMIRROR_MARKS) {
                    let Some(mark_obj) = mark.as_object() else {
                        continue;
                    };
                    let mark_type = mark_obj.get("type").and_then(Value::as_str).unwrap_or("");
                    let mark_attrs = mark_obj.get("attrs").and_then(Value::as_object);
                    rendered = match mark_type {
                        "bold" | "strong" => format!("<strong>{rendered}</strong>"),
                        "italic" | "em" => format!("<em>{rendered}</em>"),
                        "code" => format!("<code>{rendered}</code>"),
                        "strike" => format!("<s>{rendered}</s>"),
                        "underline" => format!("<u>{rendered}</u>"),
                        "link" => {
                            let href = mark_attrs
                                .and_then(|a| a.get("href"))
                                .and_then(Value::as_str)
                                .unwrap_or("");
                            let escaped_href = escape_html_attr(href);
                            let target_attr = mark_attrs
                                .and_then(|a| a.get("target"))
                                .and_then(Value::as_str)
                                .filter(|t| *t == "_blank")
                                .map(|_| " target=\"_blank\" rel=\"noopener noreferrer\"")
                                .unwrap_or("");
                            format!("<a href=\"{escaped_href}\"{target_attr}>{rendered}</a>")
                        }
                        _ => rendered,
                    };
                }
            }

            out.push_str(&rendered);
        }
        _ => {
            render_prose_children(children, out, depth + 1);
        }
    }
}

fn render_prose_children(children: Option<&Vec<Value>>, out: &mut String, depth: usize) {
    if let Some(items) = children {
        for child in items {
            render_prose_node_inner(child, out, depth);
        }
    }
}

fn escape_html_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out
}

fn escape_html_attr(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            _ => out.push(ch),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn renders_markdown_with_deduplicated_heading_ids_and_toc() {
        let md = r#"# Welcome to Stoke

Intro paragraph with **bold** and `inline_code`.

## Overview

First section text.

## Overview

Second section text.

### Deep Dive! (2026)

## Overview

Third duplicate heading.

| Feature | Status |
| --- | --- |
| Tables | ~~old~~ **live** |
"#;

        let rendered = render_markdown(md);
        assert_eq!(
            rendered.toc,
            vec![
                TocHeading {
                    level: 1,
                    id: "welcome-to-stoke".to_owned(),
                    text: "Welcome to Stoke".to_owned(),
                },
                TocHeading {
                    level: 2,
                    id: "overview".to_owned(),
                    text: "Overview".to_owned(),
                },
                TocHeading {
                    level: 2,
                    id: "overview-1".to_owned(),
                    text: "Overview".to_owned(),
                },
                TocHeading {
                    level: 3,
                    id: "deep-dive-2026".to_owned(),
                    text: "Deep Dive! (2026)".to_owned(),
                },
                TocHeading {
                    level: 2,
                    id: "overview-2".to_owned(),
                    text: "Overview".to_owned(),
                },
            ]
        );

        assert!(rendered.html.contains("<h1 id=\"welcome-to-stoke\">Welcome to Stoke</h1>"));
        assert!(rendered.html.contains("<h2 id=\"overview\">Overview</h2>"));
        assert!(rendered.html.contains("<h2 id=\"overview-1\">Overview</h2>"));
        assert!(rendered.html.contains("<h3 id=\"deep-dive-2026\">Deep Dive! (2026)</h3>"));
        assert!(rendered.html.contains("<h2 id=\"overview-2\">Overview</h2>"));
        assert!(rendered.html.contains("<table>"));
        assert!(rendered.html.contains("<del>old</del>"));
        assert!(rendered.plain_text.contains("Welcome to Stoke"));
        assert!(rendered.plain_text.contains("inline_code"));
    }

    #[test]
    fn strips_xss_vectors_via_ammonia() {
        let malicious = r#"# Safe Heading

<script>alert('xss')</script>
<img src="x" onerror="alert(1)">
<a href="javascript:alert(2)" onclick="steal()">Click</a>
<a href="vbscript:msgbox(1)">VB</a>
<a href="data:text/html,<script>alert(3)</script>">Data</a>
<iframe src="https://evil.example"></iframe>
<object data="evil.swf"></object>
<embed src="evil.swf">
[Safe Link](https://stoke.rs/docs)
"#;

        let rendered = render_markdown(malicious);
        let lower = rendered.html.to_ascii_lowercase();
        assert!(!lower.contains("<script"));
        assert!(!lower.contains("onerror"));
        assert!(!lower.contains("onclick"));
        assert!(!lower.contains("javascript:"));
        assert!(!lower.contains("vbscript:"));
        assert!(!lower.contains("data:text/html"));
        assert!(!lower.contains("<iframe"));
        assert!(!lower.contains("<object"));
        assert!(!lower.contains("<embed"));
        assert!(rendered.html.contains("https://stoke.rs/docs"));
        assert!(rendered.html.contains("<h1 id=\"safe-heading\">Safe Heading</h1>"));
        assert!(!rendered.plain_text.contains("alert('xss')"));
    }

    #[test]
    fn renders_prosemirror_nodes_and_sanitizes_links() {
        let doc = json!({
            "type": "doc",
            "content": [
                {
                    "type": "heading",
                    "attrs": { "level": 2 },
                    "content": [{ "type": "text", "text": "Rich Prose <escaped>" }]
                },
                {
                    "type": "paragraph",
                    "content": [
                        { "type": "text", "text": "Hello " },
                        { "type": "text", "marks": [{ "type": "bold" }], "text": "Stoke" },
                        { "type": "text", "text": " " },
                        {
                            "type": "text",
                            "marks": [{ "type": "link", "attrs": { "href": "javascript:alert(1)" } }],
                            "text": "bad link"
                        },
                        { "type": "text", "text": " " },
                        {
                            "type": "text",
                            "marks": [{ "type": "link", "attrs": { "href": "https://stoke.rs" } }],
                            "text": "good link"
                        }
                    ]
                },
                {
                    "type": "bulletList",
                    "content": [
                        {
                            "type": "listItem",
                            "content": [{
                                "type": "paragraph",
                                "content": [{ "type": "text", "text": "Item 1" }]
                            }]
                        }
                    ]
                }
            ]
        });

        let html = render_prose_node_to_html(&doc);
        assert!(html.contains("<h2>Rich Prose &lt;escaped&gt;</h2>"));
        assert!(html.contains("<strong>Stoke</strong>"));
        assert!(html.contains("https://stoke.rs"));
        assert!(!html.to_ascii_lowercase().contains("javascript:"));
        assert!(html.contains("<ul><li><p>Item 1</p></li></ul>"));
    }

    #[test]
    fn forces_every_input_tag_to_be_a_disabled_checkbox() {
        let cases = [
            "<input>",
            "<input type=\"text\">",
            "<input type=\"password\" name=\"secret\" value=\"123\">",
            "<input type=\"checkbox\">",
            "<input type=\"checkbox\" checked>",
        ];

        for raw in cases {
            let clean = sanitize_html(raw);
            assert!(
                clean.contains("type=\"checkbox\""),
                "expected forced type=\"checkbox\" for {raw:?}, got {clean:?}"
            );
            assert!(
                clean.contains("disabled=\"\""),
                "expected forced disabled=\"\" for {raw:?}, got {clean:?}"
            );
            assert!(
                !clean.contains("type=\"text\"") && !clean.contains("type=\"password\""),
                "interactive input leaked for {raw:?}: {clean:?}"
            );
            assert!(
                !clean.contains("name=") && !clean.contains("value="),
                "disallowed input attributes leaked for {raw:?}: {clean:?}"
            );
        }

        let checked = sanitize_html("<input type=\"checkbox\" checked>");
        assert!(checked.contains("checked"));

        // Markdown tasklists continue to render as disabled checkboxes.
        let tasklist = render_markdown("- [x] Done\n- [ ] Todo\n");
        assert!(tasklist.html.contains("type=\"checkbox\""));
        assert!(tasklist.html.contains("disabled=\"\""));
        assert!(tasklist.html.contains("checked"));
    }

    #[test]
    fn preserves_blank_link_target_with_noopener_and_strips_other_targets() {
        let doc = json!({
            "type": "doc",
            "content": [
                {
                    "type": "paragraph",
                    "content": [
                        {
                            "type": "text",
                            "marks": [{
                                "type": "link",
                                "attrs": { "href": "https://stoke.rs/external", "target": "_blank" }
                            }],
                            "text": "External"
                        }
                    ]
                }
            ]
        });

        let prose_html = render_prose_node_to_html(&doc);
        assert!(
            prose_html.contains("target=\"_blank\""),
            "expected target=\"_blank\" to survive sanitization, got: {prose_html}"
        );
        assert!(
            prose_html.contains("rel=\"noopener noreferrer\""),
            "expected rel=\"noopener noreferrer\", got: {prose_html}"
        );

        let raw_links = r#"<a href="https://a.test" target="_blank">ok</a> <a href="https://b.test" target="_top">top</a> <a href="https://c.test" target="evil">evil</a> <a href="https://d.test" target="_self">self</a> <a href="https://e.test" target="_parent">parent</a>"#;
        let sanitized = sanitize_html(raw_links);
        assert!(sanitized.contains("target=\"_blank\""));
        assert!(sanitized.contains("rel=\"noopener noreferrer\""));
        assert!(!sanitized.contains("target=\"_top\""));
        assert!(!sanitized.contains("target=\"evil\""));
        assert!(!sanitized.contains("target=\"_self\""));
        assert!(!sanitized.contains("target=\"_parent\""));
    }

    #[test]
    fn caps_excessive_prosemirror_inline_marks() {
        let marks: Vec<Value> = std::iter::repeat_n(json!({ "type": "bold" }), 500).collect();
        let doc = json!({
            "type": "doc",
            "content": [
                {
                    "type": "paragraph",
                    "content": [
                        {
                            "type": "text",
                            "marks": marks,
                            "text": "Bounded"
                        }
                    ]
                }
            ]
        });

        let html = render_prose_node_to_html(&doc);
        let strong_count = html.matches("<strong>").count();
        assert!(
            strong_count <= MAX_PROSEMIRROR_MARKS,
            "expected at most {MAX_PROSEMIRROR_MARKS} <strong> tags, got {strong_count}"
        );
        assert_eq!(strong_count, MAX_PROSEMIRROR_MARKS);
        assert!(html.contains("Bounded"));
    }

    #[test]
    fn preserves_explicit_heading_attributes_in_html_toc_and_plain_text() {
        let md = "## Intro {#custom-id}\n\nBody copy.";
        let rendered = render_markdown(md);
        assert!(
            rendered.html.contains(r#"id="custom-id""#),
            "expected explicit heading id in HTML, got: {}",
            rendered.html
        );
        assert_eq!(rendered.toc.len(), 1);
        assert_eq!(rendered.toc[0].id, "custom-id");
        assert_eq!(rendered.toc[0].text, "Intro");
        assert_eq!(extract_markdown_plain_text(md), "Intro Body copy.");
    }
}
