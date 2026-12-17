//! DOCX (WordprocessingML) to Markdown.

use std::cell::Cell;
use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;

use super::ParsedDocument;
use super::blocks::{Block, MAX_LIST_LEVEL, render_blocks, tidy_table};
use super::ooxml::{Relationships, core_title, main_part, read_rels, related_part};
use super::text::{emphasize, is_web_link, markdown_link};
use super::xml::{self, Element, Node};
use super::zipio::ZipDoc;

/// Cap on `w:gridSpan` expansion.
const MAX_SPAN: usize = 64;
/// Cap on table width.
const MAX_COLS: usize = 512;
/// Cap on the total number of table cells per document.
const MAX_DOC_CELLS: usize = 1_000_000;
/// Cap on `w:basedOn` chain walks.
const MAX_STYLE_CHAIN: usize = 16;

/// Matches built-in heading style names/ids such as `heading 1` or `Heading1`.
static HEADING_NAME: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?i)^heading\s*([1-9])$").ok());

/// Converts a DOCX package to Markdown.
pub(crate) fn parse(bytes: &[u8]) -> Result<ParsedDocument, String> {
    let mut zip = ZipDoc::open(bytes)?;
    let part = main_part(&mut zip, "word/document.xml");
    let Some(text) = zip.read_text(&part)? else {
        return Err(format!("not a DOCX document: {part} is missing"));
    };
    let rels = read_rels(&mut zip, &part);
    let styles = related_part(&rels, &part, "/styles")
        .and_then(|p| zip.read_text_optional(&p))
        .or_else(|| zip.read_text_optional("word/styles.xml"))
        .map(|t| Styles::parse(&t))
        .unwrap_or_default();

    let parsed = xml::parse(&text);
    let Some(document) = parsed.document_element() else {
        return Err(format!(
            "invalid DOCX: {}",
            parsed.problem.as_deref().unwrap_or("empty document part")
        ));
    };
    let mut warnings = Vec::new();
    if let Some(problem) = &parsed.problem {
        warnings.push(format!("{part}: {problem}"));
    }

    let ctx = Ctx {
        rels,
        styles,
        cells_left: Cell::new(MAX_DOC_CELLS),
    };
    let body = document.child("w:body").unwrap_or(document);
    let mut blocks = Vec::new();
    walk_blocks(body, &ctx, &mut blocks);
    if ctx.cells_left.get() == 0 {
        warnings.push(format!(
            "tables exceed {MAX_DOC_CELLS} cells; remaining table content was skipped"
        ));
    }

    Ok(ParsedDocument {
        markdown: render_blocks(&blocks),
        title: core_title(&mut zip),
        num_pages: None,
        warnings,
    })
}

/// Conversion context.
struct Ctx {
    rels: Relationships,
    styles: Styles,
    /// Remaining table cells for the document (`w:gridSpan` padding can
    /// multiply cells beyond the input size).
    cells_left: Cell<usize>,
}

impl Ctx {
    /// Consumes one cell from the budget; `false` once it is exhausted.
    fn take_cell(&self) -> bool {
        let left = self.cells_left.get();
        if left == 0 {
            return false;
        }
        self.cells_left.set(left - 1);
        true
    }
}

/// What we need to know about one style from `styles.xml`.
#[derive(Debug, Default)]
struct StyleInfo {
    /// Lower-cased style name.
    name: String,
    based_on: Option<String>,
    outline_level: Option<usize>,
    numbered: bool,
    bold: Option<bool>,
    italic: Option<bool>,
}

/// Styles keyed by style id.
#[derive(Debug, Default)]
struct Styles {
    map: HashMap<String, StyleInfo>,
}

impl Styles {
    /// Parses `word/styles.xml`.
    fn parse(text: &str) -> Self {
        let parsed = xml::parse(text);
        let mut map = HashMap::new();
        for style in parsed.root.find_all("w:style") {
            let Some(id) = style.attr("w:styleId") else {
                continue;
            };
            let val = |parent: Option<&Element>, name: &str| {
                parent
                    .and_then(|p| p.child(name))
                    .and_then(|e| e.attr("w:val"))
                    .map(str::to_string)
            };
            let ppr = style.child("w:pPr");
            let rpr = style.child("w:rPr");
            let info = StyleInfo {
                name: val(Some(style), "w:name")
                    .unwrap_or_default()
                    .to_lowercase(),
                based_on: val(Some(style), "w:basedOn"),
                outline_level: val(ppr, "w:outlineLvl").and_then(|v| v.trim().parse().ok()),
                numbered: ppr.and_then(|p| p.child("w:numPr")).is_some(),
                bold: toggle(rpr.and_then(|r| r.child("w:b"))),
                italic: toggle(rpr.and_then(|r| r.child("w:i"))),
            };
            map.insert(id.to_string(), info);
        }
        Self { map }
    }

    /// Iterates a style and its `basedOn` ancestors (bounded).
    fn chain<'s>(&'s self, id: &str) -> Vec<(&'s str, &'s StyleInfo)> {
        let mut out = Vec::new();
        let mut current = self.map.get_key_value(id);
        while let Some((key, info)) = current {
            if out.len() >= MAX_STYLE_CHAIN || out.iter().any(|(k, _)| *k == key.as_str()) {
                break;
            }
            out.push((key.as_str(), info));
            current = info
                .based_on
                .as_deref()
                .and_then(|b| self.map.get_key_value(b));
        }
        out
    }

    /// Heading level implied by a paragraph style, if any.
    fn heading_level(&self, id: &str) -> Option<usize> {
        for (_, info) in self.chain(id) {
            if let Some(level) = heading_from_name(&info.name) {
                return Some(level);
            }
            if let Some(level) = info.outline_level
                && level < 9
            {
                return Some(level + 1);
            }
        }
        heading_from_name(id)
    }

    /// True when a paragraph style carries list numbering.
    fn is_numbered(&self, id: &str) -> bool {
        self.chain(id).iter().any(|(_, info)| info.numbered)
    }

    /// Bold/italic contributed by a character style.
    fn run_format(&self, id: &str) -> (Option<bool>, Option<bool>) {
        let mut bold = None;
        let mut italic = None;
        for (_, info) in self.chain(id) {
            bold = bold.or(info.bold);
            italic = italic.or(info.italic);
        }
        (bold, italic)
    }
}

/// Heading level from a style name or id (`heading 2`, `Heading2`, `Title`).
fn heading_from_name(name: &str) -> Option<usize> {
    let name = name.trim();
    if name.eq_ignore_ascii_case("title") {
        return Some(1);
    }
    let re = HEADING_NAME.as_ref()?;
    re.captures(name)?.get(1)?.as_str().parse().ok()
}

/// Interprets an OOXML toggle property (`<w:b/>`, `<w:b w:val="0"/>`).
fn toggle(el: Option<&Element>) -> Option<bool> {
    el.map(|e| {
        !matches!(
            e.attr("w:val").map(str::to_ascii_lowercase).as_deref(),
            Some("0" | "false" | "off")
        )
    })
}

/// Picks the branch of an `mc:AlternateContent` to read: the first
/// `mc:Choice`, else the `mc:Fallback`. Only one is read, so content is
/// never duplicated.
pub(crate) fn alternate_branch(el: &Element) -> Option<&Element> {
    el.child("mc:Choice").or_else(|| el.child("mc:Fallback"))
}

/// Converts block-level content (body, cell, text box, content control).
fn walk_blocks(el: &Element, ctx: &Ctx, out: &mut Vec<Block>) {
    for child in el.elements() {
        match child.name.as_str() {
            "w:p" => paragraph(child, ctx, out),
            "w:tbl" => {
                if let Some(block) = table(child, ctx) {
                    out.push(block);
                }
            }
            "mc:AlternateContent" => {
                if let Some(branch) = alternate_branch(child) {
                    walk_blocks(branch, ctx, out);
                }
            }
            "w:del" | "w:moveFrom" | "w:sectPr" | "w:sdtPr" | "w:sdtEndPr" | "w:pPr" | "w:rPr"
            | "w:tblPr" | "w:tblGrid" | "w:trPr" | "w:tcPr" => {}
            _ => walk_blocks(child, ctx, out),
        }
    }
}

/// Converts a `w:p` into a heading, list item or paragraph, followed by any
/// text-box content anchored in it.
fn paragraph(p: &Element, ctx: &Ctx, out: &mut Vec<Block>) {
    let ppr = p.child("w:pPr");
    let style_id = ppr
        .and_then(|x| x.child("w:pStyle"))
        .and_then(|s| s.attr("w:val"));
    let heading = style_id
        .and_then(|id| ctx.styles.heading_level(id))
        .or_else(|| {
            ppr.and_then(|x| x.child("w:outlineLvl"))
                .and_then(|o| o.attr("w:val"))
                .and_then(|v| v.trim().parse::<usize>().ok())
                .filter(|&l| l < 9)
                .map(|l| l + 1)
        });
    let list_level = match ppr.and_then(|x| x.child("w:numPr")) {
        Some(num) => {
            let num_id = num.child("w:numId").and_then(|n| n.attr("w:val"));
            if num_id.map(str::trim) == Some("0") {
                None
            } else {
                Some(
                    num.child("w:ilvl")
                        .and_then(|l| l.attr("w:val"))
                        .and_then(|v| v.trim().parse::<usize>().ok())
                        .unwrap_or(0)
                        .min(MAX_LIST_LEVEL),
                )
            }
        }
        None => style_id.filter(|id| ctx.styles.is_numbered(id)).map(|_| 0),
    };

    let mut inline = Inline::default();
    walk_inline(p, ctx, Format::default(), None, &mut inline);
    let extra = std::mem::take(&mut inline.extra);

    if let Some(level) = heading {
        let text = render_pieces(&inline.pieces, true);
        if !text.trim().is_empty() {
            out.push(Block::Heading(level, text));
        }
    } else {
        let text = render_pieces(&inline.pieces, false);
        let text = text.trim();
        if !text.is_empty() {
            out.push(match list_level {
                Some(level) => Block::ListItem(level, text.to_string()),
                None => Block::Para(text.to_string()),
            });
        }
    }
    out.extend(extra);
}

/// Converts a `w:tbl` into a table block (nested tables are flattened into
/// their cell's text).
fn table(tbl: &Element, ctx: &Ctx) -> Option<Block> {
    let mut rows = Vec::new();
    for tr in tbl.find_all("w:tr") {
        let deleted = tr
            .child("w:trPr")
            .is_some_and(|p| p.child("w:del").is_some());
        if deleted {
            continue;
        }
        let mut cells = Vec::new();
        for tc in tr.find_all("w:tc") {
            if cells.len() >= MAX_COLS || !ctx.take_cell() {
                break;
            }
            let mut blocks = Vec::new();
            walk_blocks(tc, ctx, &mut blocks);
            let text: Vec<String> = blocks
                .iter()
                .map(Block::plain_text)
                .filter(|t| !t.is_empty())
                .collect();
            cells.push(text.join(" "));
            let span = tc
                .child("w:tcPr")
                .and_then(|p| p.child("w:gridSpan"))
                .and_then(|g| g.attr("w:val"))
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(1)
                .clamp(1, MAX_SPAN);
            for _ in 1..span {
                if !ctx.take_cell() {
                    break;
                }
                cells.push(String::new());
            }
        }
        cells.truncate(MAX_COLS);
        rows.push(cells);
    }
    tidy_table(rows).map(Block::Table)
}

/// Run formatting.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Format {
    bold: bool,
    italic: bool,
}

/// A run of text with uniform formatting.
#[derive(Debug)]
struct Piece {
    text: String,
    format: Format,
    link: Option<String>,
}

/// Inline content collected from a paragraph.
#[derive(Debug, Default)]
struct Inline {
    pieces: Vec<Piece>,
    /// Blocks found inside the paragraph (text boxes), emitted after it.
    extra: Vec<Block>,
}

impl Inline {
    /// Appends text, merging it into the previous piece when formatting and
    /// link target are identical.
    fn push(&mut self, text: &str, format: Format, link: Option<&str>) {
        if text.is_empty() {
            return;
        }
        if let Some(last) = self.pieces.last_mut()
            && last.format == format
            && last.link.as_deref() == link
        {
            last.text.push_str(text);
            return;
        }
        self.pieces.push(Piece {
            text: text.to_string(),
            format,
            link: link.map(str::to_string),
        });
    }
}

/// Collects inline content below `el`.
fn walk_inline(el: &Element, ctx: &Ctx, format: Format, link: Option<&str>, out: &mut Inline) {
    for node in &el.children {
        let Node::Element(child) = node else {
            continue;
        };
        match child.name.as_str() {
            "w:t" | "m:t" => out.push(&child.text_content(), format, link),
            "w:tab" | "w:ptab" => out.push(" ", format, link),
            "w:br" | "w:cr" => out.push("\n", format, link),
            "w:noBreakHyphen" => out.push("-", format, link),
            "w:r" => {
                let run_format = run_format(child, ctx, format);
                walk_inline(child, ctx, run_format, link, out);
            }
            "w:hyperlink" => {
                let target = child
                    .attr("r:id")
                    .and_then(|id| ctx.rels.get(id))
                    .filter(|r| r.external && is_web_link(&r.target))
                    .map(|r| r.target.trim().to_string());
                walk_inline(child, ctx, format, target.as_deref().or(link), out);
            }
            "w:txbxContent" => walk_blocks(child, ctx, &mut out.extra),
            "mc:AlternateContent" => {
                if let Some(branch) = alternate_branch(child) {
                    walk_inline(branch, ctx, format, link, out);
                }
            }
            "w:pPr"
            | "w:rPr"
            | "w:del"
            | "w:moveFrom"
            | "w:delText"
            | "w:instrText"
            | "w:sdtPr"
            | "w:sdtEndPr"
            | "w:footnoteReference"
            | "w:endnoteReference"
            | "w:commentReference" => {}
            _ => walk_inline(child, ctx, format, link, out),
        }
    }
}

/// Computes the formatting of a `w:r` from its character style and direct
/// properties.
fn run_format(run: &Element, ctx: &Ctx, inherited: Format) -> Format {
    let Some(rpr) = run.child("w:rPr") else {
        return inherited;
    };
    let (style_bold, style_italic) = rpr
        .child("w:rStyle")
        .and_then(|s| s.attr("w:val"))
        .map(|id| ctx.styles.run_format(id))
        .unwrap_or((None, None));
    Format {
        bold: toggle(rpr.child("w:b"))
            .or(style_bold)
            .unwrap_or(inherited.bold),
        italic: toggle(rpr.child("w:i"))
            .or(style_italic)
            .unwrap_or(inherited.italic),
    }
}

/// Renders collected pieces as inline Markdown. `plain` drops emphasis
/// (used for headings).
fn render_pieces(pieces: &[Piece], plain: bool) -> String {
    let mut out = String::new();
    let mut i = 0;
    while let Some(first) = pieces.get(i) {
        let mut group = String::new();
        let mut j = i;
        while let Some(p) = pieces.get(j)
            && p.link == first.link
        {
            if plain {
                group.push_str(&p.text);
            } else {
                group.push_str(&emphasize(&p.text, p.format.bold, p.format.italic));
            }
            j += 1;
        }
        match &first.link {
            Some(url) => out.push_str(&markdown_link(&group, url)),
            None => out.push_str(&group),
        }
        i = j.max(i + 1);
    }
    out
}
