//! Document parsing: converts office documents, PDFs, RTF and e-books into
//! LLM-ready Markdown.
//!
//! Every parser in this module treats its input as untrusted: indexing is
//! bounds-checked, recursion is depth-capped, and decompression is bounded
//! (64 MiB per archive entry, 256 MiB per document). As a final backstop the
//! public entry points convert a panic inside a third-party parser into an
//! `Err` (this only works when the binary is built with `panic = "unwind"`).

mod blocks;
mod doc;
mod docx;
mod epub;
mod odf;
mod ooxml;
mod pdf;
mod ppt;
mod pptx;
mod rtf;
mod sheets;
mod text;
mod xml;
mod zipio;

#[cfg(test)]
mod tests;

use std::panic::{AssertUnwindSafe, catch_unwind};

/// The document formats understood by [`parse_document`] / [`extract_epub`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocKind {
    /// Portable Document Format.
    Pdf,
    /// Word 2007+ (OOXML WordprocessingML).
    Docx,
    /// Word 97-2003 binary document.
    Doc,
    /// Excel 2007+ workbook.
    Xlsx,
    /// Excel 97-2003 binary workbook.
    Xls,
    /// PowerPoint 2007+ presentation.
    Pptx,
    /// PowerPoint 97-2003 binary presentation.
    Ppt,
    /// OpenDocument text.
    Odt,
    /// OpenDocument spreadsheet.
    Ods,
    /// OpenDocument presentation.
    Odp,
    /// Rich Text Format.
    Rtf,
    /// EPUB e-book (handled by [`extract_epub`]).
    Epub,
}

/// The result of converting a document to Markdown.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ParsedDocument {
    /// The document body as Markdown.
    pub markdown: String,
    /// The document title from its metadata, when present and non-empty.
    pub title: Option<String>,
    /// PDF page count; PPTX/ODP slide count; otherwise `None`.
    pub num_pages: Option<usize>,
    /// Non-fatal problems encountered while parsing.
    pub warnings: Vec<String>,
}

/// One spine item of an EPUB, in reading order.
#[derive(Debug, Clone, PartialEq)]
pub struct EpubChapter {
    /// The chapter's path inside the EPUB container.
    pub path: String,
    /// The chapter's raw (X)HTML source.
    pub html: String,
}

/// The reading-order content of an EPUB.
#[derive(Debug, Clone, PartialEq)]
pub struct EpubBook {
    /// The `dc:title` of the package, when present and non-empty.
    pub title: Option<String>,
    /// The XHTML/HTML spine items in reading order.
    pub chapters: Vec<EpubChapter>,
}

/// Maximum number of warnings kept per document; further ones are summarised.
const MAX_WARNINGS: usize = 20;

/// Parses a document of any kind except [`DocKind::Epub`] into Markdown.
///
/// Errors are human-readable strings. EPUB input returns
/// `Err("use extract_epub")`.
pub fn parse_document(kind: DocKind, bytes: &[u8]) -> Result<ParsedDocument, String> {
    guarded(|| dispatch(kind, bytes))
}

/// Parses without the panic backstop (tests call this directly so that a
/// panic in this crate's own code fails loudly instead of becoming `Err`).
fn dispatch(kind: DocKind, bytes: &[u8]) -> Result<ParsedDocument, String> {
    let doc = match kind {
        DocKind::Pdf => pdf::parse(bytes),
        DocKind::Docx => docx::parse(bytes),
        DocKind::Doc => doc::parse(bytes),
        DocKind::Xlsx | DocKind::Xls | DocKind::Ods => sheets::parse(kind, bytes),
        DocKind::Pptx => pptx::parse(bytes),
        DocKind::Ppt => ppt::parse(bytes),
        DocKind::Odt => odf::parse_odt(bytes),
        DocKind::Odp => odf::parse_odp(bytes),
        DocKind::Rtf => rtf::parse(bytes),
        DocKind::Epub => Err("use extract_epub".to_string()),
    }?;
    Ok(finish(doc))
}

/// Extracts the title and the XHTML chapters (in spine order) of an EPUB.
///
/// Reads `META-INF/container.xml`, then the OPF package it points to. Spine
/// items that are not XHTML/HTML, or that are missing from the archive, are
/// skipped. Chapter HTML is returned as-is (UTF-8, lossily decoded); the
/// caller converts it to Markdown.
pub fn extract_epub(bytes: &[u8]) -> Result<EpubBook, String> {
    guarded(|| epub::extract(bytes))
}

/// Identifies the real format of a ZIP-based document by inspecting its entries.
///
/// Returns `None` for anything that is not a recognised office or e-book
/// container (including plain `.zip` archives and non-ZIP input).
pub fn zip_kind(bytes: &[u8]) -> Option<DocKind> {
    catch_unwind(AssertUnwindSafe(|| zipio::detect_kind(bytes))).unwrap_or(None)
}

/// Renders rows as a GitHub-flavoured Markdown pipe table.
///
/// The first row is the header. `|` is escaped as `\|`, newlines and
/// whitespace runs inside cells collapse to a single space, ragged rows are
/// padded to the widest row, and empty cells render as a single space
/// (`| |`). Returns an empty string when there are no rows or no columns.
pub fn gfm_table(rows: &[Vec<String>]) -> String {
    text::gfm_table(rows)
}

/// Runs a parser, converting a panic into an error.
fn guarded<T>(f: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(result) => result,
        Err(_) => Err("internal error: the document parser panicked on this input".to_string()),
    }
}

/// Applies the shared Markdown hygiene pass and caps the warning list.
fn finish(mut doc: ParsedDocument) -> ParsedDocument {
    doc.markdown = text::normalize_markdown(&doc.markdown);
    doc.title = doc
        .title
        .map(|t| text::collapse_whitespace(&t))
        .filter(|t| !t.is_empty());
    if doc.warnings.len() > MAX_WARNINGS {
        let extra = doc.warnings.len() - MAX_WARNINGS;
        doc.warnings.truncate(MAX_WARNINGS);
        doc.warnings
            .push(format!("... and {extra} more warning(s)"));
    }
    doc
}
