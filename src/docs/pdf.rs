//! PDF text extraction via lopdf.

use lopdf::{Document, LoadOptions, Object};

use super::ParsedDocument;

/// Bound on any single decompressed stream (load time and per page).
const MAX_DECOMPRESSED: usize = 64 * 1024 * 1024;
/// Bound on the total extracted text per document.
const MAX_TOTAL_TEXT: usize = 256 * 1024 * 1024;

/// Extracts the text of every page, joined by blank lines.
pub(crate) fn parse(bytes: &[u8]) -> Result<ParsedDocument, String> {
    let mut doc = Document::load_mem_with_options(
        bytes,
        LoadOptions::with_max_decompressed_size(MAX_DECOMPRESSED),
    )
    .map_err(|e| format!("invalid or unsupported PDF: {e}"))?;
    // lopdf tries the empty user password while loading; if the document is
    // still encrypted, try once more explicitly and give up otherwise.
    if doc.is_encrypted() && doc.decrypt("").is_err() {
        return Err("PDF is encrypted and requires a password".to_string());
    }

    let pages = doc.get_pages();
    let mut texts = Vec::with_capacity(pages.len());
    let mut scanned = 0usize;
    let mut failed = Vec::new();
    let mut total = 0usize;
    let mut truncated = false;
    for &number in pages.keys() {
        if total > MAX_TOTAL_TEXT {
            truncated = true;
            break;
        }
        match doc.extract_text_with_limit(&[number], MAX_DECOMPRESSED) {
            Ok(text) => {
                let cleaned: Vec<&str> = text.lines().map(str::trim_end).collect();
                let page = cleaned.join("\n");
                let page = page.trim_matches('\n');
                if page.trim().is_empty() {
                    scanned += 1;
                } else {
                    total = total.saturating_add(page.len());
                    texts.push(page.to_string());
                }
            }
            Err(e) => failed.push(format!("page {number}: text extraction failed: {e}")),
        }
    }

    let mut warnings = Vec::new();
    if scanned > 0 {
        warnings.push(format!(
            "{scanned} page(s) appear to be scanned images with no extractable text; local OCR is not enabled."
        ));
    }
    warnings.extend(failed);
    if truncated {
        warnings.push("extracted text exceeds 256 MiB; remaining pages were skipped".to_string());
    }

    Ok(ParsedDocument {
        markdown: texts.join("\n\n"),
        title: info_title(&doc),
        num_pages: Some(pages.len()),
        warnings,
    })
}

/// Reads `/Title` from the trailer's `/Info` dictionary.
fn info_title(doc: &Document) -> Option<String> {
    let info = doc.trailer.get(b"Info").ok()?;
    let (_, info) = doc.dereference(info).ok()?;
    let title = info.as_dict().ok()?.get(b"Title").ok()?;
    let (_, title) = doc.dereference(title).ok()?;
    let Object::String(raw, _) = title else {
        return None;
    };
    let decoded = decode_text_string(raw);
    let trimmed = decoded.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// Decodes a PDF text string: UTF-16BE with a BOM, UTF-8 with a BOM, or
/// PDFDocEncoding.
pub(crate) fn decode_text_string(raw: &[u8]) -> String {
    if let Some(rest) = raw.strip_prefix(&[0xFE, 0xFF]) {
        let units = rest
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&pair| u16::from_be_bytes(pair));
        return char::decode_utf16(units)
            .map(|r| r.unwrap_or(char::REPLACEMENT_CHARACTER))
            .filter(|c| !c.is_control() || c.is_whitespace())
            .collect();
    }
    if let Some(rest) = raw.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(rest).into_owned();
    }
    raw.iter().filter_map(|&b| pdf_doc_char(b)).collect()
}

/// Maps a PDFDocEncoding byte to a character (Latin-1 outside the ranges
/// where PDFDocEncoding differs). Undefined/control bytes map to `None`.
fn pdf_doc_char(b: u8) -> Option<char> {
    const HIGH: [char; 33] = [
        '\u{2022}', '\u{2020}', '\u{2021}', '\u{2026}', '\u{2014}', '\u{2013}', '\u{0192}',
        '\u{2044}', '\u{2039}', '\u{203A}', '\u{2212}', '\u{2030}', '\u{201E}', '\u{201C}',
        '\u{201D}', '\u{2018}', '\u{2019}', '\u{201A}', '\u{2122}', '\u{FB01}', '\u{FB02}',
        '\u{0141}', '\u{0152}', '\u{0160}', '\u{0178}', '\u{017D}', '\u{0131}', '\u{0142}',
        '\u{0153}', '\u{0161}', '\u{017E}', '\u{FFFD}', '\u{20AC}',
    ];
    const ACCENTS: [char; 8] = [
        '\u{02D8}', '\u{02C7}', '\u{02C6}', '\u{02D9}', '\u{02DD}', '\u{02DB}', '\u{02DA}',
        '\u{02DC}',
    ];
    match b {
        b'\t' | b'\n' | b'\r' => Some(' '),
        0x18..=0x1F => ACCENTS.get(usize::from(b - 0x18)).copied(),
        0x00..=0x1F | 0x7F => None,
        0x80..=0xA0 => HIGH.get(usize::from(b - 0x80)).copied(),
        _ => Some(char::from(b)),
    }
}
