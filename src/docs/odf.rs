//! OpenDocument text (ODT) and presentation (ODP) to Markdown.

use std::cell::Cell;

use super::ParsedDocument;
use super::blocks::{Block, MAX_LIST_LEVEL, render_blocks, tidy_table};
use super::text::{collapse_whitespace, is_web_link, markdown_link};
use super::xml::{self, Element, Node, ParsedXml};
use super::zipio::ZipDoc;

/// Cap on `text:c` (number of spaces in `text:s`).
const MAX_SPACES: usize = 100;
/// Cap on `table:number-columns-repeated` / `table:number-rows-repeated`.
const MAX_REPEAT: usize = 50;
/// Cap on table width.
const MAX_COLS: usize = 512;
/// Cap on table height.
const MAX_ROWS: usize = 10_000;
/// Cap on the total number of table cells per document.
const MAX_DOC_CELLS: usize = 1_000_000;

/// Converts an ODT document to Markdown.
pub(crate) fn parse_odt(bytes: &[u8]) -> Result<ParsedDocument, String> {
    let (mut zip, content) = open_content(bytes, "ODT")?;
    let body = office_body(&content, "office:text", "ODT")?;
    let ctx = &Ctx::new();
    let mut blocks = Vec::new();
    walk_blocks(ctx, body, &mut blocks);
    Ok(ParsedDocument {
        markdown: render_blocks(&blocks),
        title: meta_title(&mut zip),
        num_pages: None,
        warnings: ctx.warnings(&content),
    })
}

/// Converts an ODP presentation to Markdown, one `## Slide N` section per
/// `draw:page`.
pub(crate) fn parse_odp(bytes: &[u8]) -> Result<ParsedDocument, String> {
    let (mut zip, content) = open_content(bytes, "ODP")?;
    let body = office_body(&content, "office:presentation", "ODP")?;
    let ctx = &Ctx::new();
    let mut blocks = Vec::new();
    let mut pages = 0usize;
    for page in body.elements().filter(|e| e.name == "draw:page") {
        pages += 1;
        let mut title = page
            .attr("draw:name")
            .map(str::trim)
            .filter(|n| !n.is_empty() && !is_default_page_name(n))
            .map(str::to_string);
        let mut page_blocks = Vec::new();
        for child in page.elements() {
            if child.name == "presentation:notes" {
                continue;
            }
            if title.is_none() && child.attr("presentation:class") == Some("title") {
                let mut title_blocks = Vec::new();
                walk_blocks(ctx, child, &mut title_blocks);
                let text = plain_join(&title_blocks);
                if !text.is_empty() {
                    title = Some(text);
                    continue;
                }
            }
            block_element(ctx, child, &mut page_blocks);
        }
        let heading = match title {
            Some(t) => format!("Slide {pages}: {t}"),
            None => format!("Slide {pages}"),
        };
        blocks.push(Block::Heading(2, heading));
        blocks.extend(page_blocks);
    }
    Ok(ParsedDocument {
        markdown: render_blocks(&blocks),
        title: meta_title(&mut zip),
        num_pages: Some(pages),
        warnings: ctx.warnings(&content),
    })
}

/// Opens the package and parses `content.xml`.
fn open_content<'a>(bytes: &'a [u8], label: &str) -> Result<(ZipDoc<'a>, ParsedXml), String> {
    let mut zip = ZipDoc::open(bytes)?;
    let Some(text) = zip.read_text("content.xml")? else {
        return Err(format!("not an {label} document: content.xml is missing"));
    };
    Ok((zip, xml::parse(&text)))
}

/// Finds `office:body/<kind>` in a parsed `content.xml`.
fn office_body<'x>(content: &'x ParsedXml, kind: &str, label: &str) -> Result<&'x Element, String> {
    let root = content.document_element().ok_or_else(|| {
        format!(
            "invalid {label}: {}",
            content.problem.as_deref().unwrap_or("empty content.xml")
        )
    })?;
    root.child("office:body")
        .and_then(|b| b.child(kind))
        .ok_or_else(|| format!("invalid {label}: content.xml has no {kind} body"))
}

/// Per-document conversion state.
struct Ctx {
    /// Remaining table cells (repeat attributes can multiply cells far
    /// beyond the input size, so they are budgeted per document).
    cells_left: Cell<usize>,
}

impl Ctx {
    fn new() -> Self {
        Self {
            cells_left: Cell::new(MAX_DOC_CELLS),
        }
    }

    /// Consumes `n` cells from the budget; `false` once it is exhausted.
    fn take_cells(&self, n: usize) -> bool {
        let left = self.cells_left.get();
        if n > left {
            self.cells_left.set(0);
            return false;
        }
        self.cells_left.set(left - n);
        true
    }

    /// Warnings from a partially parsed `content.xml` and exhausted budgets.
    fn warnings(&self, content: &ParsedXml) -> Vec<String> {
        let mut out: Vec<String> = content
            .problem
            .iter()
            .map(|p| format!("content.xml: {p}"))
            .collect();
        if self.cells_left.get() == 0 {
            out.push(format!(
                "tables exceed {MAX_DOC_CELLS} cells; remaining table content was skipped"
            ));
        }
        out
    }
}

/// Reads `dc:title` from `meta.xml`.
fn meta_title(zip: &mut ZipDoc<'_>) -> Option<String> {
    let text = zip.read_text_optional("meta.xml")?;
    let parsed = xml::parse(&text);
    let title = parsed.root.find("dc:title")?.text_content();
    let title = title.trim();
    (!title.is_empty()).then(|| title.to_string())
}

/// True for generated slide names (`page1`, `Slide 2`, ...).
fn is_default_page_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let rest = lower
        .strip_prefix("page")
        .or_else(|| lower.strip_prefix("slide"))
        .map(str::trim_start);
    rest.is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// Joins the plain text of blocks with spaces.
fn plain_join(blocks: &[Block]) -> String {
    let parts: Vec<String> = blocks
        .iter()
        .map(Block::plain_text)
        .filter(|t| !t.is_empty())
        .collect();
    collapse_whitespace(&parts.join(" "))
}

/// Converts the block-level children of `el`.
fn walk_blocks(ctx: &Ctx, el: &Element, out: &mut Vec<Block>) {
    for child in el.elements() {
        block_element(ctx, child, out);
    }
}

/// Converts one block-level element.
fn block_element(ctx: &Ctx, el: &Element, out: &mut Vec<Block>) {
    match el.name.as_str() {
        "text:h" => {
            let level = el
                .attr("text:outline-level")
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(1)
                .clamp(1, 6);
            let (text, extra) = inline(ctx, el);
            if !text.is_empty() {
                out.push(Block::Heading(level, text));
            }
            out.extend(extra);
        }
        "text:p" => {
            let (text, extra) = inline(ctx, el);
            if !text.is_empty() {
                out.push(Block::Para(text));
            }
            out.extend(extra);
        }
        "text:list" => list(ctx, el, 0, out),
        "table:table" => {
            if let Some(block) = table(ctx, el) {
                out.push(block);
            }
        }
        "text:tracked-changes"
        | "office:forms"
        | "office:annotation"
        | "office:annotation-end"
        | "text:sequence-decls"
        | "text:variable-decls"
        | "text:user-field-decls"
        | "text:dde-connection-decls"
        | "table:table-columns"
        | "table:table-column"
        | "presentation:notes"
        | "svg:title"
        | "svg:desc"
        | "text:soft-page-break" => {}
        _ => walk_blocks(ctx, el, out),
    }
}

/// Converts a `text:list` at the given nesting level.
fn list(ctx: &Ctx, el: &Element, level: usize, out: &mut Vec<Block>) {
    let level = level.min(MAX_LIST_LEVEL);
    for item in el.elements() {
        if item.name != "text:list-item" && item.name != "text:list-header" {
            continue;
        }
        let mut text = String::new();
        let mut extra = Vec::new();
        for child in item.elements() {
            match child.name.as_str() {
                "text:h" => {
                    flush_item(&mut text, &mut extra, level, out);
                    block_element(ctx, child, out);
                }
                "text:p" => {
                    let (t, more) = inline(ctx, child);
                    if !t.is_empty() {
                        if !text.is_empty() {
                            text.push('\n');
                        }
                        text.push_str(&t);
                    }
                    extra.extend(more);
                }
                "text:list" => {
                    flush_item(&mut text, &mut extra, level, out);
                    list(ctx, child, level + 1, out);
                }
                "text:soft-page-break" | "text:number" => {}
                _ => {
                    flush_item(&mut text, &mut extra, level, out);
                    block_element(ctx, child, out);
                }
            }
        }
        flush_item(&mut text, &mut extra, level, out);
    }
}

/// Emits the pending list item text and any blocks anchored in it.
fn flush_item(text: &mut String, extra: &mut Vec<Block>, level: usize, out: &mut Vec<Block>) {
    if !text.trim().is_empty() {
        out.push(Block::ListItem(level, text.trim().to_string()));
    }
    text.clear();
    out.append(extra);
}

/// Converts a `table:table`.
fn table(ctx: &Ctx, el: &Element) -> Option<Block> {
    let mut rows = Vec::new();
    for child in el.elements() {
        match child.name.as_str() {
            "table:table-row" => add_row(ctx, child, &mut rows),
            "table:table-header-rows" | "table:table-rows" | "table:table-row-group" => {
                for row in child.find_all("table:table-row") {
                    add_row(ctx, row, &mut rows);
                }
            }
            _ => {}
        }
    }
    tidy_table(rows).map(Block::Table)
}

/// Appends a table row (honouring bounded repeat counts).
fn add_row(ctx: &Ctx, row: &Element, rows: &mut Vec<Vec<String>>) {
    let repeat = repeat_attr(row, "table:number-rows-repeated");
    let mut cells = Vec::new();
    for cell in row.elements() {
        let covered = match cell.name.as_str() {
            "table:table-cell" => false,
            "table:covered-table-cell" => true,
            _ => continue,
        };
        let text = if covered {
            String::new()
        } else {
            let mut blocks = Vec::new();
            walk_blocks(ctx, cell, &mut blocks);
            plain_join(&blocks)
        };
        for _ in 0..repeat_attr(cell, "table:number-columns-repeated") {
            if cells.len() >= MAX_COLS || !ctx.take_cells(1) {
                break;
            }
            cells.push(text.clone());
        }
    }
    let empty = cells.iter().all(|c| c.is_empty());
    let times = if empty { 1 } else { repeat };
    for i in 0..times {
        if rows.len() >= MAX_ROWS || (i > 0 && !ctx.take_cells(cells.len())) {
            return;
        }
        rows.push(cells.clone());
    }
}

/// Reads a bounded repeat-count attribute (default 1).
fn repeat_attr(el: &Element, name: &str) -> usize {
    el.attr(name)
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(1)
        .clamp(1, MAX_REPEAT)
}

/// Inline text collected from a paragraph, with ODF whitespace collapsing.
#[derive(Default)]
struct InlineBuf {
    text: String,
    /// True when the last emitted character was white space (initially
    /// true so leading white space is dropped).
    last_space: bool,
    /// Blocks anchored inside the paragraph (frames, text boxes).
    extra: Vec<Block>,
}

impl InlineBuf {
    fn new() -> Self {
        Self {
            last_space: true,
            ..Self::default()
        }
    }

    /// Appends character data, collapsing white space.
    fn push_collapsible(&mut self, s: &str) {
        for c in s.chars() {
            if matches!(c, ' ' | '\t' | '\n' | '\r') {
                if !self.last_space {
                    self.text.push(' ');
                    self.last_space = true;
                }
            } else {
                self.text.push(c);
                self.last_space = false;
            }
        }
    }

    /// Appends text verbatim (explicit spaces, line breaks, links).
    fn push_raw(&mut self, s: &str) {
        if s.is_empty() {
            return;
        }
        self.text.push_str(s);
        self.last_space = s.ends_with([' ', '\n']);
    }
}

/// Collects the inline content of a paragraph/heading.
fn inline(ctx: &Ctx, el: &Element) -> (String, Vec<Block>) {
    let mut buf = InlineBuf::new();
    walk_inline(ctx, el, &mut buf);
    (buf.text.trim().to_string(), buf.extra)
}

/// Walks inline content.
fn walk_inline(ctx: &Ctx, el: &Element, buf: &mut InlineBuf) {
    for node in &el.children {
        let child = match node {
            Node::Text(t) => {
                buf.push_collapsible(t);
                continue;
            }
            Node::Element(e) => e,
        };
        match child.name.as_str() {
            "text:s" => {
                let n = child
                    .attr("text:c")
                    .and_then(|v| v.trim().parse::<usize>().ok())
                    .unwrap_or(1)
                    .clamp(1, MAX_SPACES);
                buf.push_raw(&" ".repeat(n));
            }
            "text:tab" => buf.push_raw(" "),
            "text:line-break" => buf.push_raw("\n"),
            "text:a" => {
                let mut inner = InlineBuf {
                    last_space: buf.last_space,
                    ..InlineBuf::default()
                };
                walk_inline(ctx, child, &mut inner);
                buf.extra.append(&mut inner.extra);
                match child.attr("xlink:href").filter(|h| is_web_link(h)) {
                    Some(href) => buf.push_raw(&markdown_link(&inner.text, href)),
                    None => buf.push_raw(&inner.text),
                }
            }
            "text:note"
            | "office:annotation"
            | "office:annotation-end"
            | "text:bookmark"
            | "text:bookmark-start"
            | "text:bookmark-end"
            | "text:reference-mark"
            | "text:reference-mark-start"
            | "text:reference-mark-end"
            | "text:change"
            | "text:change-start"
            | "text:change-end"
            | "text:soft-page-break"
            | "svg:title"
            | "svg:desc" => {}
            name if name.starts_with("draw:") => walk_blocks(ctx, child, &mut buf.extra),
            _ => walk_inline(ctx, child, buf),
        }
    }
}
