//! LLM-optimized GitHub-Flavored Markdown renderer for the arena DOM.

use super::dom::{Dom, NodeId, NodeKind};
use super::meta::collapse_ws;
use url::Url;

/// Elements whose content never appears in Markdown.
const SKIP_TAGS: &[&str] = &[
    "script", "style", "noscript", "template", "svg", "head", "iframe", "canvas", "object",
    "embed", "link", "meta", "title", "audio", "video", "source", "track", "map", "area", "select",
    "option", "optgroup", "datalist", "input", "textarea", "base", "param",
];

/// Elements that start and end a block.
const BLOCK_TAGS: &[&str] = &[
    "address",
    "article",
    "aside",
    "body",
    "center",
    "details",
    "dialog",
    "div",
    "fieldset",
    "figcaption",
    "figure",
    "footer",
    "form",
    "header",
    "hgroup",
    "html",
    "legend",
    "main",
    "nav",
    "section",
    "summary",
    "search",
    "caption",
    "thead",
    "tbody",
    "tfoot",
    "tr",
    "td",
    "th",
    "dt",
    "dd",
    "noframes",
];

/// Any element that produces block structure (used to detect inline
/// elements that wrap blocks).
const BLOCKISH_TAGS: &[&str] = &[
    "address",
    "article",
    "aside",
    "blockquote",
    "center",
    "details",
    "dialog",
    "div",
    "dl",
    "fieldset",
    "figcaption",
    "figure",
    "footer",
    "form",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "header",
    "hgroup",
    "hr",
    "li",
    "main",
    "menu",
    "nav",
    "ol",
    "p",
    "pre",
    "section",
    "summary",
    "table",
    "ul",
];

/// Line-number gutter classes produced by common highlighters.
const GUTTER_CLASSES: &[&str] = &[
    "linenos",
    "lineno",
    "linenodiv",
    "line-numbers-rows",
    "gutter",
    "rouge-gutter",
    "hljs-ln-numbers",
    "hljs-ln-n",
    "ln-num",
    "line-number",
    "linenumber",
    "code-line-number",
    "react-syntax-highlighter-line-number",
];

/// Anchor texts that are permalink decorations inside headings.
const PERMALINK_TEXTS: &[&str] = &["#", "\u{b6}", "\u{a7}", "\u{1f517}", "link", "permalink"];

#[derive(Debug, Clone, Copy, Default)]
struct Ctx {
    in_heading: bool,
    in_link: bool,
    in_table: bool,
}

/// Accumulates inline text into paragraphs and collects finished blocks.
#[derive(Default)]
struct Writer {
    blocks: Vec<String>,
    cur: String,
    pending_space: bool,
}

impl Writer {
    fn text(&mut self, t: &str) {
        for ch in t.chars() {
            if ch.is_whitespace() {
                self.pending_space = true;
            } else {
                if self.pending_space
                    && !self.cur.is_empty()
                    && !self.cur.ends_with('\n')
                    && !self.cur.ends_with(' ')
                {
                    self.cur.push(' ');
                }
                self.pending_space = false;
                self.cur.push(ch);
            }
        }
    }

    /// Appends pre-rendered inline Markdown; leading/trailing whitespace in
    /// `s` signals word boundaries.
    fn inline(&mut self, s: &str) {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            if !s.is_empty() {
                self.pending_space = true;
            }
            return;
        }
        let lead = s.starts_with(char::is_whitespace);
        if (self.pending_space || lead)
            && !self.cur.is_empty()
            && !self.cur.ends_with('\n')
            && !self.cur.ends_with(' ')
        {
            self.cur.push(' ');
        }
        self.cur.push_str(trimmed);
        self.pending_space = s.ends_with(char::is_whitespace);
    }

    fn hard_break(&mut self) {
        while self.cur.ends_with(' ') {
            self.cur.pop();
        }
        if !self.cur.is_empty() && !self.cur.ends_with('\n') {
            self.cur.push('\n');
        }
        self.pending_space = false;
    }

    fn flush(&mut self) {
        let t = self.cur.trim();
        if !t.is_empty() {
            self.blocks.push(t.to_string());
        }
        self.cur.clear();
        self.pending_space = false;
    }

    fn block(&mut self, s: String) {
        self.flush();
        if !s.trim().is_empty() {
            self.blocks.push(s);
        }
    }

    fn finish(mut self) -> Vec<String> {
        self.flush();
        self.blocks
    }
}

struct Renderer<'a> {
    dom: &'a Dom,
    base: &'a Url,
    /// Render links as their text, without the target.
    plain_links: bool,
}

/// Renders the subtree under `root` to Markdown. With `plain_links`, links
/// become their text.
pub fn render_markdown(dom: &Dom, root: NodeId, base: &Url, plain_links: bool) -> String {
    let r = Renderer {
        dom,
        base,
        plain_links,
    };
    let blocks = r.render_blocks(root, Ctx::default());
    finalize(&blocks.join("\n\n"))
}

fn heading_level(tag: &str) -> Option<usize> {
    match tag {
        "h1" => Some(1),
        "h2" => Some(2),
        "h3" => Some(3),
        "h4" => Some(4),
        "h5" => Some(5),
        "h6" => Some(6),
        _ => None,
    }
}

fn is_heading_line(s: &str) -> Option<(&str, &str)> {
    let hashes = s.len() - s.trim_start_matches('#').len();
    if (1..=6).contains(&hashes) && s[hashes..].starts_with(' ') && !s.contains('\n') {
        Some((&s[..hashes], s[hashes..].trim()))
    } else {
        None
    }
}

/// Percent-encodes characters that would break a Markdown link destination.
fn escape_url(u: &str) -> String {
    u.replace(' ', "%20")
        .replace('(', "%28")
        .replace(')', "%29")
}

fn escape_brackets(s: &str) -> String {
    s.replace('[', "\\[").replace(']', "\\]")
}

/// Prefixes the first line with `marker` and indents continuation lines.
fn prefix_item(marker: &str, inner: &str) -> String {
    let indent = " ".repeat(marker.chars().count());
    inner
        .lines()
        .enumerate()
        .map(|(i, l)| {
            if i == 0 {
                format!("{marker}{l}")
            } else if l.is_empty() {
                String::new()
            } else {
                format!("{indent}{l}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn quote(inner: &str) -> String {
    inner
        .lines()
        .map(|l| {
            if l.is_empty() {
                ">".to_string()
            } else {
                format!("> {l}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn longest_backtick_run(s: &str) -> usize {
    let mut best = 0;
    let mut cur = 0;
    for c in s.chars() {
        if c == '`' {
            cur += 1;
            best = best.max(cur);
        } else {
            cur = 0;
        }
    }
    best
}

fn sanitize_lang(raw: &str) -> Option<String> {
    let lang: String = raw
        .trim()
        .trim_end_matches([';', ','])
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '+' | '#' | '.' | '-'))
        .collect::<String>()
        .to_ascii_lowercase();
    if lang.is_empty() || lang.len() > 30 || matches!(lang.as_str(), "none" | "nohighlight") {
        None
    } else {
        Some(lang)
    }
}

/// Extracts a language hint from a class attribute value.
fn lang_from_class(class: &str) -> Option<String> {
    let lower = class.to_ascii_lowercase();
    if let Some(i) = lower.find("brush:") {
        return sanitize_lang(&lower[i + "brush:".len()..]);
    }
    for tok in lower.split_ascii_whitespace() {
        for prefix in ["language-", "lang-", "highlight-source-", "highlight-"] {
            if let Some(rest) = tok.strip_prefix(prefix)
                && let Some(l) = sanitize_lang(rest)
            {
                return Some(l);
            }
        }
    }
    None
}

impl Renderer<'_> {
    fn render_blocks(&self, n: NodeId, ctx: Ctx) -> Vec<String> {
        let mut w = Writer::default();
        self.walk_children(n, &mut w, ctx);
        w.finish()
    }

    /// Inline rendering: blocks joined with spaces, no newlines.
    fn inline_text(&self, n: NodeId, ctx: Ctx) -> String {
        let joined = self.render_blocks(n, ctx).join(" ");
        if joined.contains('\n') {
            collapse_ws(&joined)
        } else {
            joined
        }
    }

    fn walk_children(&self, n: NodeId, w: &mut Writer, ctx: Ctx) {
        for &c in self.dom.children(n) {
            self.walk(c, w, ctx);
        }
    }

    fn has_block_descendant(&self, n: NodeId) -> bool {
        self.dom.has_descendant_tag(n, BLOCKISH_TAGS)
    }

    fn is_gutter(&self, n: NodeId) -> bool {
        let Some(el) = self.dom.element(n) else {
            return false;
        };
        if !el.classes().any(|c| GUTTER_CLASSES.contains(&c)) {
            return false;
        }
        matches!(el.name.as_str(), "td" | "th")
            || self
                .dom
                .ancestor_where(n, |p| matches!(self.dom.tag(p), Some("pre" | "code")))
                .is_some()
    }

    fn walk(&self, n: NodeId, w: &mut Writer, ctx: Ctx) {
        let dom = self.dom;
        let el = match &dom.node(n).kind {
            NodeKind::Text(t) => {
                w.text(t);
                return;
            }
            NodeKind::Element(el) => el,
            NodeKind::Document => {
                self.walk_children(n, w, ctx);
                return;
            }
            _ => return,
        };
        let tag = el.name.as_str();
        if SKIP_TAGS.contains(&tag) || self.is_gutter(n) {
            return;
        }
        if let Some(level) = heading_level(tag) {
            if ctx.in_heading || ctx.in_table {
                self.walk_children(n, w, ctx);
            } else {
                let s = self.heading(n, level, ctx);
                w.block(s);
            }
            return;
        }
        match tag {
            "br" => {
                if ctx.in_heading || ctx.in_table {
                    w.text(" ");
                } else {
                    w.hard_break();
                }
            }
            "wbr" => {}
            "hr" => {
                if !ctx.in_table && !ctx.in_heading {
                    w.block("---".into());
                }
            }
            "p" => {
                w.flush();
                self.walk_children(n, w, ctx);
                w.flush();
            }
            "pre" => {
                if ctx.in_table || ctx.in_heading {
                    if let Some(code) = self.inline_code(n) {
                        w.inline(&code);
                    }
                } else {
                    let s = self.code_block(n);
                    w.block(s);
                }
            }
            "ul" | "ol" | "menu" => {
                let s = self.list(n, ctx);
                w.block(s);
            }
            "dl" => {
                let s = self.definition_list(n, ctx);
                w.block(s);
            }
            "blockquote" => {
                let inner = self.render_blocks(n, ctx).join("\n\n");
                if !inner.trim().is_empty() {
                    if ctx.in_table {
                        w.inline(&format!(" {inner} "));
                    } else {
                        w.block(quote(&inner));
                    }
                }
            }
            "table" => self.table(n, w, ctx),
            "img" => {
                if let Some(s) = self.image(n) {
                    w.inline(&s);
                }
            }
            "a" => self.link(n, w, ctx),
            "code" | "kbd" | "samp" | "tt" => {
                if self.has_block_descendant(n) {
                    self.walk_children(n, w, ctx);
                } else if let Some(s) = self.inline_code(n) {
                    w.inline(&self.with_edge_spaces(n, &s));
                }
            }
            "strong" | "b" => self.emphasis(n, w, ctx, "**"),
            "em" | "i" | "cite" | "dfn" | "var" => self.emphasis(n, w, ctx, "*"),
            "del" | "s" | "strike" => self.emphasis(n, w, ctx, "~~"),
            "q" => {
                let inner = self.inline_text(n, ctx);
                if !inner.is_empty() {
                    w.inline(&self.with_edge_spaces(n, &format!("\"{inner}\"")));
                }
            }
            "li" => {
                // A list item outside a list.
                let inner = self.render_blocks(n, ctx).join("\n");
                if !inner.trim().is_empty() {
                    if ctx.in_table || ctx.in_heading {
                        w.inline(&format!(" {inner} "));
                    } else {
                        w.block(prefix_item("- ", &inner));
                    }
                }
            }
            t if BLOCK_TAGS.contains(&t) => {
                w.flush();
                self.walk_children(n, w, ctx);
                w.flush();
            }
            _ => self.walk_children(n, w, ctx),
        }
    }

    /// Wraps `s` with single spaces where the element's own text begins/ends
    /// with whitespace, preserving word boundaries.
    fn with_edge_spaces(&self, n: NodeId, s: &str) -> String {
        let raw = self.dom.text_content(n);
        let lead = raw.starts_with(char::is_whitespace);
        let trail = raw.ends_with(char::is_whitespace);
        format!(
            "{}{}{}",
            if lead { " " } else { "" },
            s,
            if trail { " " } else { "" }
        )
    }

    fn heading(&self, n: NodeId, level: usize, outer: Ctx) -> String {
        let ctx = Ctx {
            in_heading: true,
            in_link: outer.in_link,
            in_table: false,
        };
        let text = self.inline_text(n, ctx);
        let text = text.trim();
        if text.is_empty() {
            return String::new();
        }
        format!("{} {}", "#".repeat(level), text)
    }

    fn emphasis(&self, n: NodeId, w: &mut Writer, ctx: Ctx, marker: &str) {
        if self.has_block_descendant(n) {
            self.walk_children(n, w, ctx);
            return;
        }
        let inner = self.inline_text(n, ctx);
        let inner = inner.trim();
        if inner.is_empty() {
            if self.dom.text_content(n).chars().any(char::is_whitespace) {
                w.text(" ");
            }
            return;
        }
        let already =
            inner.len() > 2 * marker.len() && inner.starts_with(marker) && inner.ends_with(marker);
        let s = if already {
            inner.to_string()
        } else {
            format!("{marker}{inner}{marker}")
        };
        w.inline(&self.with_edge_spaces(n, &s));
    }

    fn link_target(&self, href: &str) -> Option<String> {
        let href = href.trim();
        if href.is_empty() || href.starts_with('#') {
            return None;
        }
        let lower = href.to_ascii_lowercase();
        if lower.starts_with("javascript:")
            || lower.starts_with("data:")
            || lower.starts_with("vbscript:")
        {
            return None;
        }
        let u = self.base.join(href).ok()?;
        matches!(u.scheme(), "http" | "https" | "mailto" | "tel").then(|| escape_url(u.as_str()))
    }

    fn is_permalink(&self, n: NodeId) -> bool {
        let Some(el) = self.dom.element(n) else {
            return false;
        };
        let text = collapse_ws(&self.dom.text_content(n));
        if text.is_empty() && !self.dom.has_descendant_tag(n, &["img"]) {
            return true;
        }
        if PERMALINK_TEXTS.contains(&text.to_lowercase().as_str()) {
            return true;
        }
        let classy = el.classes().any(|c| {
            let c = c.to_ascii_lowercase();
            c.contains("headerlink") || c.contains("permalink") || c.contains("heading-anchor")
        });
        classy && text.chars().count() <= 3
    }

    fn link(&self, n: NodeId, w: &mut Writer, ctx: Ctx) {
        if ctx.in_heading && self.is_permalink(n) {
            return;
        }
        let href = self.dom.attr(n, "href").unwrap_or("");
        let target = if ctx.in_link || self.plain_links {
            None
        } else {
            self.link_target(href)
        };
        let inner_ctx = Ctx {
            in_link: true,
            ..ctx
        };
        if self.has_block_descendant(n) && !ctx.in_heading && !ctx.in_table {
            let blocks = self.render_blocks(n, inner_ctx);
            w.flush();
            let Some(url) = target else {
                for b in blocks {
                    w.block(b);
                }
                return;
            };
            // Link the first heading, else the first single-line text block.
            let pick = blocks
                .iter()
                .position(|b| is_heading_line(b).is_some())
                .or_else(|| {
                    blocks.iter().position(|b| {
                        !b.contains('\n') && !b.starts_with("![") && !b.starts_with('[')
                    })
                });
            for (i, b) in blocks.into_iter().enumerate() {
                if Some(i) == pick {
                    if let Some((hashes, text)) = is_heading_line(&b) {
                        w.block(format!("{hashes} [{text}]({url})"));
                    } else {
                        w.block(format!("[{b}]({url})"));
                    }
                } else {
                    w.block(b);
                }
            }
            return;
        }
        let label = self.inline_text(n, inner_ctx);
        let label = label.trim();
        if label.is_empty() {
            return;
        }
        let s = match target {
            Some(url) => format!("[{label}]({url})"),
            None => label.to_string(),
        };
        w.inline(&self.with_edge_spaces(n, &s));
    }

    fn image(&self, n: NodeId) -> Option<String> {
        let el = self.dom.element(n)?;
        let dim = |k: &str| {
            el.attr(k)
                .and_then(|v| v.trim().trim_end_matches("px").parse::<f64>().ok())
        };
        let (w, h) = (dim("width"), dim("height"));
        let tiny = matches!(w, Some(x) if x <= 0.0)
            || matches!(h, Some(x) if x <= 0.0)
            || (matches!(w, Some(x) if x <= 1.0) && matches!(h, Some(x) if x <= 1.0));
        if tiny {
            return None;
        }
        let candidates = [
            el.attr("src"),
            el.attr("data-src"),
            el.attr("data-lazy-src"),
            el.attr("data-original"),
            el.attr("srcset")
                .or_else(|| el.attr("data-srcset"))
                .and_then(|s| s.split(',').next())
                .and_then(|s| s.split_whitespace().next()),
        ];
        let src = candidates.into_iter().flatten().find(|s| {
            let s = s.trim();
            !s.is_empty() && !s.to_ascii_lowercase().starts_with("data:")
        })?;
        let u = self.base.join(src.trim()).ok()?;
        if !matches!(u.scheme(), "http" | "https") {
            return None;
        }
        let alt = escape_brackets(&collapse_ws(el.attr("alt").unwrap_or("")));
        Some(format!("![{alt}]({})", escape_url(u.as_str())))
    }

    fn inline_code(&self, n: NodeId) -> Option<String> {
        let text = collapse_ws(&self.dom.text_content(n));
        if text.is_empty() {
            return None;
        }
        let delim = "`".repeat(longest_backtick_run(&text) + 1);
        let pad = if text.starts_with('`') || text.ends_with('`') {
            " "
        } else {
            ""
        };
        Some(format!("{delim}{pad}{text}{pad}{delim}"))
    }

    fn code_lang(&self, pre: NodeId) -> Option<String> {
        let dom = self.dom;
        let mut candidates = vec![pre];
        if let Some(code) = dom
            .children(pre)
            .iter()
            .copied()
            .find(|&c| dom.is_tag(c, "code"))
        {
            candidates.insert(0, code);
        }
        if let Some(p) = dom.parent(pre) {
            candidates.push(p);
            if let Some(gp) = dom.parent(p) {
                candidates.push(gp);
            }
        }
        for c in candidates {
            let Some(el) = dom.element(c) else { continue };
            for attr in ["data-lang", "data-language"] {
                if let Some(l) = el.attr(attr).and_then(sanitize_lang) {
                    return Some(l);
                }
            }
            if let Some(l) = el.attr("class").and_then(lang_from_class) {
                return Some(l);
            }
        }
        None
    }

    fn pre_text(&self, pre: NodeId) -> String {
        enum Step {
            Open(NodeId),
            Close(NodeId),
        }
        let dom = self.dom;
        let mut out = String::new();
        let mut stack: Vec<Step> = dom
            .children(pre)
            .iter()
            .rev()
            .map(|&c| Step::Open(c))
            .collect();
        while let Some(step) = stack.pop() {
            match step {
                Step::Open(n) => match &dom.node(n).kind {
                    NodeKind::Text(t) => out.push_str(t),
                    NodeKind::Element(el) => {
                        let tag = el.name.as_str();
                        if el.classes().any(|c| GUTTER_CLASSES.contains(&c))
                            || matches!(tag, "button" | "script" | "style" | "template")
                        {
                            continue;
                        }
                        if tag == "br" {
                            out.push('\n');
                            continue;
                        }
                        stack.push(Step::Close(n));
                        for &c in dom.children(n).iter().rev() {
                            stack.push(Step::Open(c));
                        }
                    }
                    _ => {}
                },
                Step::Close(n) => {
                    if matches!(dom.tag(n), Some("div" | "p" | "tr" | "li"))
                        && !out.is_empty()
                        && !out.ends_with('\n')
                    {
                        out.push('\n');
                    }
                }
            }
        }
        out.replace("\r\n", "\n").replace('\u{a0}', " ")
    }

    fn code_block(&self, pre: NodeId) -> String {
        let text = self.pre_text(pre);
        let text = text.trim_start_matches(['\n', '\r']).trim_end();
        if text.is_empty() {
            return String::new();
        }
        let fence = "`".repeat((longest_backtick_run(text) + 1).max(3));
        let lang = self.code_lang(pre).unwrap_or_default();
        format!("{fence}{lang}\n{text}\n{fence}")
    }

    fn list(&self, n: NodeId, ctx: Ctx) -> String {
        let dom = self.dom;
        let ordered = dom.is_tag(n, "ol");
        let mut num: i64 = dom
            .attr(n, "start")
            .and_then(|s| s.trim().parse().ok())
            .unwrap_or(1);
        let mut lines: Vec<String> = Vec::new();
        for &c in dom.children(n) {
            match dom.tag(c) {
                Some("li") => {
                    let marker = if ordered {
                        format!("{num}. ")
                    } else {
                        "- ".to_string()
                    };
                    num += 1;
                    let inner = self.render_blocks(c, ctx).join("\n");
                    if inner.trim().is_empty() {
                        continue;
                    }
                    lines.push(prefix_item(&marker, &inner));
                }
                Some("ul" | "ol" | "menu") => {
                    let nested = self.list(c, ctx);
                    if !nested.is_empty() {
                        lines.push(prefix_item("  ", &nested));
                    }
                }
                Some(t) if SKIP_TAGS.contains(&t) => {}
                Some(_) => {
                    let inner = self.render_blocks_of(c, ctx).join("\n");
                    if !inner.trim().is_empty() {
                        lines.push(inner);
                    }
                }
                None => {
                    if let Some(t) = dom.text(c) {
                        let t = collapse_ws(t);
                        if !t.is_empty() {
                            lines.push(t);
                        }
                    }
                }
            }
        }
        let out = lines.join("\n");
        if ctx.in_table || ctx.in_heading {
            collapse_ws(&out)
        } else {
            out
        }
    }

    /// Renders a node itself (not just its children) as blocks.
    fn render_blocks_of(&self, n: NodeId, ctx: Ctx) -> Vec<String> {
        let mut w = Writer::default();
        self.walk(n, &mut w, ctx);
        w.finish()
    }

    fn definition_list(&self, n: NodeId, ctx: Ctx) -> String {
        let dom = self.dom;
        let mut lines = Vec::new();
        let mut stack: Vec<NodeId> = dom.children(n).iter().rev().copied().collect();
        while let Some(c) = stack.pop() {
            match dom.tag(c) {
                Some("dt") => {
                    let t = self.inline_text(c, ctx);
                    if !t.trim().is_empty() {
                        lines.push(format!("**{}**", t.trim()));
                    }
                }
                Some("dd") => {
                    let inner = self.render_blocks(c, ctx).join("\n");
                    if !inner.trim().is_empty() {
                        lines.push(prefix_item(": ", &inner));
                    }
                }
                Some("div") => {
                    for &g in dom.children(c).iter().rev() {
                        stack.push(g);
                    }
                }
                Some(_) => {
                    let inner = self.render_blocks_of(c, ctx).join("\n");
                    if !inner.trim().is_empty() {
                        lines.push(inner);
                    }
                }
                None => {}
            }
        }
        let out = lines.join("\n");
        if ctx.in_table || ctx.in_heading {
            collapse_ws(&out)
        } else {
            out
        }
    }

    /// Rows of a table (excluding nested tables), header-group rows first.
    fn table_rows(&self, table: NodeId) -> (Vec<NodeId>, bool) {
        let dom = self.dom;
        let mut head = Vec::new();
        let mut body = Vec::new();
        for &c in dom.children(table) {
            match dom.tag(c) {
                Some("thead") => head.extend(
                    dom.children(c)
                        .iter()
                        .copied()
                        .filter(|&r| dom.is_tag(r, "tr")),
                ),
                Some("tbody" | "tfoot") => body.extend(
                    dom.children(c)
                        .iter()
                        .copied()
                        .filter(|&r| dom.is_tag(r, "tr")),
                ),
                Some("tr") => body.push(c),
                _ => {}
            }
        }
        let has_head = !head.is_empty();
        head.extend(body);
        (head, has_head)
    }

    fn cells(&self, row: NodeId) -> Vec<NodeId> {
        self.dom
            .children(row)
            .iter()
            .copied()
            .filter(|&c| matches!(self.dom.tag(c), Some("td" | "th")))
            .collect()
    }

    fn span_attr(&self, cell: NodeId, name: &str, max: usize) -> usize {
        self.dom
            .attr(cell, name)
            .and_then(|v| v.trim().parse::<usize>().ok())
            .unwrap_or(1)
            .clamp(1, max)
    }

    fn is_layout_table(&self, table: NodeId, rows: &[NodeId]) -> bool {
        let dom = self.dom;
        if let Some(r) = dom.attr(table, "role")
            && matches!(
                r.trim().to_ascii_lowercase().as_str(),
                "presentation" | "none"
            )
        {
            return true;
        }
        if rows.is_empty() || dom.has_descendant_tag(table, &["table"]) {
            return true;
        }
        let max_cols = rows
            .iter()
            .map(|&r| {
                self.cells(r)
                    .iter()
                    .map(|&c| self.span_attr(c, "colspan", 50))
                    .sum::<usize>()
            })
            .max()
            .unwrap_or(0);
        if max_cols <= 1 {
            return true;
        }
        rows.iter().flat_map(|&r| self.cells(r)).any(|c| {
            dom.has_descendant_tag(
                c,
                &["pre", "h1", "h2", "h3", "h4", "h5", "h6", "blockquote"],
            ) || dom.text_len(c) > 1000
        })
    }

    fn table(&self, n: NodeId, w: &mut Writer, ctx: Ctx) {
        let dom = self.dom;
        let (rows, _has_head) = self.table_rows(n);
        let caption = dom
            .children(n)
            .iter()
            .copied()
            .find(|&c| dom.is_tag(c, "caption"))
            .map(|c| self.inline_text(c, ctx))
            .filter(|s| !s.trim().is_empty());

        if ctx.in_table || ctx.in_heading || self.is_layout_table(n, &rows) {
            if ctx.in_table || ctx.in_heading {
                let flat = self.inline_text(n, ctx);
                w.inline(&format!(" {flat} "));
                return;
            }
            w.flush();
            if let Some(c) = caption {
                w.block(c);
            }
            for r in rows {
                for c in self.cells(r) {
                    for b in self.render_blocks(c, ctx) {
                        w.block(b);
                    }
                }
            }
            return;
        }

        // Build a grid honoring colspan/rowspan.
        const MAX_COLS: usize = 100;
        let cell_ctx = Ctx {
            in_table: true,
            ..ctx
        };
        let mut grid: Vec<Vec<Option<String>>> = vec![Vec::new(); rows.len()];
        for (ri, &r) in rows.iter().enumerate() {
            let mut col = 0usize;
            for c in self.cells(r) {
                while grid[ri].get(col).is_some_and(Option::is_some) {
                    col += 1;
                }
                if col >= MAX_COLS {
                    break;
                }
                let colspan = self.span_attr(c, "colspan", MAX_COLS - col);
                let rowspan = self.span_attr(c, "rowspan", rows.len() - ri);
                let text = self
                    .inline_text(c, cell_ctx)
                    .replace(['\n', '\r'], " ")
                    .replace('|', "\\|");
                let text = collapse_ws(&text);
                for dr in 0..rowspan {
                    let row = &mut grid[ri + dr];
                    for dc in 0..colspan {
                        let idx = col + dc;
                        if row.len() <= idx {
                            row.resize(idx + 1, None);
                        }
                        if row[idx].is_none() {
                            row[idx] = Some(if dr == 0 && dc == 0 {
                                text.clone()
                            } else {
                                String::new()
                            });
                        }
                    }
                }
                col += colspan;
            }
        }
        let ncols = grid.iter().map(Vec::len).max().unwrap_or(0);
        if ncols == 0 {
            return;
        }
        let fmt_row = |row: &Vec<Option<String>>| {
            let mut s = String::from("|");
            for i in 0..ncols {
                let cell = row.get(i).cloned().flatten().unwrap_or_default();
                s.push(' ');
                s.push_str(&cell);
                s.push_str(" |");
            }
            s.replace("|  |", "|   |")
        };
        let mut out = Vec::new();
        out.push(fmt_row(&grid[0]));
        out.push(format!("|{}", " --- |".repeat(ncols)));
        for row in grid.iter().skip(1) {
            if row.iter().all(|c| c.as_deref().unwrap_or("").is_empty()) {
                continue;
            }
            out.push(fmt_row(row));
        }
        if grid
            .iter()
            .all(|r| r.iter().all(|c| c.as_deref().unwrap_or("").is_empty()))
        {
            return;
        }
        if let Some(c) = caption {
            w.block(c);
        }
        w.block(out.join("\n"));
    }
}

/// Whitespace and token hygiene: trims trailing whitespace on every line,
/// collapses runs of blank lines to one, trims leading/trailing blank lines.
/// Fenced code blocks are preserved verbatim.
pub fn finalize(md: &str) -> String {
    let mut out = String::with_capacity(md.len());
    let mut fence: Option<usize> = None;
    let mut blank_run = 0usize;
    for line in md.split('\n') {
        let start = line.trim_start();
        if let Some(n) = fence {
            out.push_str(line.trim_end_matches('\r'));
            out.push('\n');
            let t = start.trim_end();
            if t.len() >= n && t.chars().all(|c| c == '`') {
                fence = None;
            }
            continue;
        }
        if start.starts_with("```") {
            let n = start.chars().take_while(|&c| c == '`').count();
            fence = Some(n);
            blank_run = 0;
            out.push_str(line.trim_end());
            out.push('\n');
            continue;
        }
        let l = line.trim_end();
        if l.is_empty() {
            blank_run += 1;
            if blank_run >= 2 {
                continue;
            }
        } else {
            blank_run = 0;
        }
        out.push_str(l);
        out.push('\n');
    }
    out.trim_matches('\n').to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn md(html: &str) -> String {
        let dom = Dom::parse(html);
        let base = Url::parse("https://example.com/docs/page").unwrap();
        render_markdown(&dom, dom.content_root(), &base, false)
    }

    #[test]
    fn headings_paragraphs_emphasis() {
        let out = md(
            "<h1>Title</h1><p>Hello <b>bold</b> and <em>it</em> and <del>gone</del>.</p><h3>Sub <a class=headerlink href='#sub'>¶</a></h3>",
        );
        assert_eq!(
            out,
            "# Title\n\nHello **bold** and *it* and ~~gone~~.\n\n### Sub"
        );
    }

    #[test]
    fn whitespace_collapsing_and_boundaries() {
        let out = md("<p>  a\n\n   b<b> c </b>d<i></i>e</p><p></p><p>f<br>g</p>");
        assert_eq!(out, "a b **c** de\n\nf\ng");
    }

    #[test]
    fn code_blocks_keep_language_and_indentation() {
        let out = md(
            "<pre><code class=\"language-rust\">fn main() {\n    println!(\"hi\");\n}\n</code></pre>",
        );
        assert_eq!(out, "```rust\nfn main() {\n    println!(\"hi\");\n}\n```");
        let out = md("<div class=\"highlight-source-python\"><pre>x = 1\n\n\n\ny = 2</pre></div>");
        assert_eq!(out, "```python\nx = 1\n\n\n\ny = 2\n```");
        let out = md("<pre class=\"brush: js; gutter: false\">a()</pre>");
        assert_eq!(out, "```js\na()\n```");
        let out = md("<pre><code>has ``` fence</code></pre>");
        assert_eq!(out, "````\nhas ``` fence\n````");
        let out = md(
            "<pre><span class=\"line-number\">1</span>one\n<span class=\"line-number\">2</span>two</pre>",
        );
        assert_eq!(out, "```\none\ntwo\n```");
    }

    #[test]
    fn inline_code() {
        assert_eq!(md("<p>Use <code>a  b</code> now</p>"), "Use `a b` now");
        assert_eq!(md("<p><code>x`y</code></p>"), "``x`y``");
        assert_eq!(md("<p><kbd>`</kbd></p>"), "`` ` ``");
    }

    #[test]
    fn data_table_to_gfm() {
        let out = md(
            "<table><thead><tr><th>Name</th><th>Value</th></tr></thead><tbody><tr><td>a|b</td><td>line1<br>line2</td></tr><tr><td colspan=2>wide</td></tr></tbody></table>",
        );
        assert_eq!(
            out,
            "| Name | Value |\n| --- | --- |\n| a\\|b | line1 line2 |\n| wide |   |"
        );
    }

    #[test]
    fn layout_tables_unwrap() {
        let out = md("<table><tr><td><p>Only column</p></td></tr><tr><td>Second</td></tr></table>");
        assert_eq!(out, "Only column\n\nSecond");
        let out = md(
            "<table><tr><td><table><tr><td>a</td><td>b</td></tr></table></td><td>side</td></tr></table>",
        );
        // The outer layout table unwraps; the inner 2-column table is real data.
        assert_eq!(out, "| a | b |\n| --- | --- |\n\nside");
    }

    #[test]
    fn lists_nested_and_ordered() {
        let out = md(
            "<ul><li>One<ul><li>Nested</li></ul></li><li>Two</li></ul><ol start=3><li>c</li><li>d</li></ol>",
        );
        assert_eq!(out, "- One\n  - Nested\n- Two\n\n3. c\n4. d");
        let out = md("<dl><dt>Term</dt><dd>Def</dd></dl>");
        assert_eq!(out, "**Term**\n: Def");
    }

    #[test]
    fn plain_links_keep_text_and_drop_targets() {
        let plain = |html: &str| {
            let dom = Dom::parse(html);
            let base = Url::parse("https://example.com/docs/page").unwrap();
            render_markdown(&dom, dom.content_root(), &base, true)
        };
        assert_eq!(
            plain(
                "<p>See <a href='https://h/t/(v2)'>read (full) terms</a>, <a href='/b'>B</a>.</p>"
            ),
            "See read (full) terms, B."
        );
        assert_eq!(
            plain("<a href='/post'><h2>Card Title</h2><p>Excerpt text</p></a>"),
            "## Card Title\n\nExcerpt text"
        );
        // Images are kept: --exclude-tags img drops them.
        assert_eq!(
            plain("<p><a href='/x'><img src='/i.png' alt='Logo'></a></p>"),
            "![Logo](https://example.com/i.png)"
        );
    }

    #[test]
    fn links_and_images() {
        let out = md(
            "<p><a href='/a'>A  link</a> <a href='#x'>frag</a> <a href='javascript:x'>js</a> <img src='data:image/png;base64,AAAA' alt=x><img src='img.png' alt='Pic'><img src='t.gif' width=1 height=1></p>",
        );
        assert_eq!(
            out,
            "[A link](https://example.com/a) frag js ![Pic](https://example.com/docs/img.png)"
        );
        let out = md("<a href='/post'><h2>Card Title</h2><p>Excerpt text</p></a>");
        assert_eq!(
            out,
            "## [Card Title](https://example.com/post)\n\nExcerpt text"
        );
        let out = md("<p><a href='/x'><img src='/i.png' alt='Logo'></a></p>");
        assert_eq!(
            out,
            "[![Logo](https://example.com/i.png)](https://example.com/x)"
        );
    }

    #[test]
    fn blockquote_and_hr() {
        let out = md("<blockquote><p>Q1</p><p>Q2</p></blockquote><hr><p>after</p>");
        assert_eq!(out, "> Q1\n>\n> Q2\n\n---\n\nafter");
    }

    #[test]
    fn finalize_rules() {
        assert_eq!(finalize("\n\na  \n\n\n\nb\t\n\n"), "a\n\nb");
        assert_eq!(finalize("```\nx  \n\n\n\ny\n```"), "```\nx  \n\n\n\ny\n```");
    }

    #[test]
    fn deep_nesting_does_not_overflow() {
        let html = format!(
            "{}x{}",
            "<span><b>".repeat(3000),
            "</b></span>".repeat(3000)
        );
        let out = md(&html);
        assert!(out.contains('x'));
    }
}
