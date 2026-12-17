//! PPTX (PresentationML) to Markdown.

use std::sync::LazyLock;

use regex::Regex;

use super::ParsedDocument;
use super::blocks::{Block, render_blocks, tidy_table};
use super::docx::alternate_branch;
use super::ooxml::{core_title, main_part, read_rels};
use super::xml::{self, Element};
use super::zipio::{ZipDoc, resolve_path};

/// Matches slide parts for the fallback slide discovery.
static SLIDE_PART: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?i)^ppt/slides/slide(\d+)\.xml$").ok());

/// Cap on table width.
const MAX_COLS: usize = 512;

/// Converts a PPTX package to Markdown, one `## Slide N` section per slide.
pub(crate) fn parse(bytes: &[u8]) -> Result<ParsedDocument, String> {
    let mut zip = ZipDoc::open(bytes)?;
    let pres_part = main_part(&mut zip, "ppt/presentation.xml");
    let Some(pres_text) = zip.read_text(&pres_part)? else {
        return Err(format!("not a PPTX presentation: {pres_part} is missing"));
    };
    let rels = read_rels(&mut zip, &pres_part);
    let presentation = xml::parse(&pres_text);

    let mut slides: Vec<String> = Vec::new();
    if let Some(list) = presentation.root.find("p:sldIdLst") {
        for id in list.elements().filter(|e| e.name == "p:sldId") {
            let Some(rel) = id.attr("r:id").and_then(|rid| rels.get(rid)) else {
                continue;
            };
            if rel.external {
                continue;
            }
            let path = resolve_path(&pres_part, &rel.target);
            if !slides.contains(&path) {
                slides.push(path);
            }
        }
    }
    if slides.is_empty() {
        slides = fallback_slide_order(zip.names());
    }

    let mut warnings = Vec::new();
    let mut blocks = Vec::new();
    for (i, part) in slides.iter().enumerate() {
        let number = i + 1;
        let Some(text) = zip.read_text(part)? else {
            warnings.push(format!(
                "slide {number} ({part}) is missing from the package"
            ));
            blocks.push(Block::Heading(2, format!("Slide {number}")));
            continue;
        };
        let parsed = xml::parse(&text);
        if let Some(problem) = &parsed.problem {
            warnings.push(format!("slide {number}: {problem}"));
        }
        let mut title = None;
        let mut body = Vec::new();
        if let Some(sld) = parsed.document_element() {
            let tree = sld.find("p:spTree").unwrap_or(sld);
            walk_shapes(tree, &mut title, &mut body);
        }
        let heading = match title {
            Some(t) => format!("Slide {number}: {t}"),
            None => format!("Slide {number}"),
        };
        blocks.push(Block::Heading(2, heading));
        blocks.extend(body);
    }

    Ok(ParsedDocument {
        markdown: render_blocks(&blocks),
        title: core_title(&mut zip),
        num_pages: Some(slides.len()),
        warnings,
    })
}

/// Slide parts found by name (`ppt/slides/slideN.xml`), sorted by N.
fn fallback_slide_order(names: &[String]) -> Vec<String> {
    let Some(re) = SLIDE_PART.as_ref() else {
        return Vec::new();
    };
    let mut found: Vec<(u64, String)> = names
        .iter()
        .filter_map(|name| {
            let n = re.captures(name)?.get(1)?.as_str().parse().ok()?;
            Some((n, name.clone()))
        })
        .collect();
    found.sort();
    found.into_iter().map(|(_, name)| name).collect()
}

/// Walks a shape tree, collecting the slide title and body blocks.
fn walk_shapes(tree: &Element, title: &mut Option<String>, out: &mut Vec<Block>) {
    for shape in tree.elements() {
        match shape.name.as_str() {
            "p:sp" => {
                let placeholder = shape
                    .child("p:nvSpPr")
                    .and_then(|n| n.child("p:nvPr"))
                    .and_then(|n| n.child("p:ph"))
                    .map(|ph| ph.attr("type").unwrap_or("body"));
                if matches!(placeholder, Some("sldNum" | "dt" | "ftr")) {
                    continue;
                }
                let paragraphs: Vec<String> = shape
                    .child("p:txBody")
                    .map(|body| {
                        body.elements()
                            .filter(|e| e.name == "a:p")
                            .map(paragraph_text)
                            .filter(|t| !t.trim().is_empty())
                            .collect()
                    })
                    .unwrap_or_default();
                if title.is_none() && matches!(placeholder, Some("title" | "ctrTitle")) {
                    let joined = super::text::collapse_whitespace(&paragraphs.join(" "));
                    if !joined.is_empty() {
                        *title = Some(joined);
                        continue;
                    }
                }
                out.extend(
                    paragraphs
                        .into_iter()
                        .map(|p| Block::Para(p.trim().to_string())),
                );
            }
            "p:graphicFrame" => {
                if let Some(tbl) = shape.find("a:tbl")
                    && let Some(block) = table(tbl)
                {
                    out.push(block);
                }
            }
            "p:grpSp" => walk_shapes(shape, title, out),
            "mc:AlternateContent" => {
                if let Some(branch) = alternate_branch(shape) {
                    walk_shapes(branch, title, out);
                }
            }
            _ => {}
        }
    }
}

/// Text of a DrawingML paragraph (`a:p`): runs and fields, with `a:br` as a
/// line break.
fn paragraph_text(p: &Element) -> String {
    let mut out = String::new();
    for child in p.elements() {
        match child.name.as_str() {
            "a:r" | "a:fld" => {
                if let Some(t) = child.child("a:t") {
                    out.push_str(&t.text_content());
                }
            }
            "a:br" => out.push('\n'),
            _ => {}
        }
    }
    out
}

/// Converts a DrawingML table (`a:tbl`). Merged cells are present as empty
/// `a:tc` elements, so no span padding is needed.
fn table(tbl: &Element) -> Option<Block> {
    let mut rows = Vec::new();
    for tr in tbl.elements().filter(|e| e.name == "a:tr") {
        let cells: Vec<String> = tr
            .elements()
            .filter(|e| e.name == "a:tc")
            .take(MAX_COLS)
            .map(|tc| {
                let texts: Vec<String> = tc
                    .child("a:txBody")
                    .map(|b| {
                        b.elements()
                            .filter(|e| e.name == "a:p")
                            .map(paragraph_text)
                            .filter(|t| !t.trim().is_empty())
                            .collect()
                    })
                    .unwrap_or_default();
                texts.join(" ")
            })
            .collect();
        rows.push(cells);
    }
    tidy_table(rows).map(Block::Table)
}
