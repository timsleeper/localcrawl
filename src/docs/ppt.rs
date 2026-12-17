//! PowerPoint 97-2003 binary presentations (MS-PPT): text atoms from the
//! `PowerPoint Document` stream.

use std::io::{Cursor, Read};

use cfb::CompoundFile;

use super::ParsedDocument;
use super::doc::{read_u16, read_u32};
use super::text::utf16le_lossy;

/// Maximum size of the `PowerPoint Document` stream.
const MAX_STREAM_BYTES: u64 = 256 * 1024 * 1024;
/// Record header length.
const HEADER_LEN: usize = 8;
/// `recVer` value marking a container record.
const CONTAINER_VERSION: u16 = 0x000F;
/// TextCharsAtom (UTF-16LE text).
const RT_TEXT_CHARS: u16 = 0x0FA0;
/// TextBytesAtom (8-bit text).
const RT_TEXT_BYTES: u16 = 0x0FA8;
/// MainMaster container: master-slide placeholder text is skipped.
const RT_MAIN_MASTER: u16 = 0x03F8;

/// Converts a PowerPoint 97-2003 presentation to Markdown: one paragraph
/// per text paragraph found in TextCharsAtom/TextBytesAtom records.
pub(crate) fn parse(bytes: &[u8]) -> Result<ParsedDocument, String> {
    let mut cfb = CompoundFile::open(Cursor::new(bytes))
        .map_err(|e| format!("not a PowerPoint 97-2003 file: {e}"))?;
    let name = "PowerPoint Document";
    if !cfb.is_stream(name) {
        return Err(
            "not a PowerPoint 97-2003 file: PowerPoint Document stream is missing".to_string(),
        );
    }
    let stream = cfb
        .open_stream(name)
        .map_err(|e| format!("cannot open the PowerPoint Document stream: {e}"))?;
    let mut data = Vec::new();
    stream
        .take(MAX_STREAM_BYTES + 1)
        .read_to_end(&mut data)
        .map_err(|e| format!("cannot read the PowerPoint Document stream: {e}"))?;
    if data.len() as u64 > MAX_STREAM_BYTES {
        return Err("the PowerPoint Document stream exceeds the 256 MiB limit".to_string());
    }

    let paragraphs = text_paragraphs(&data);
    Ok(ParsedDocument {
        markdown: paragraphs.join("\n\n"),
        title: None,
        num_pages: None,
        warnings: Vec::new(),
    })
}

/// Walks the record stream iteratively. Containers are entered by stepping
/// over their 8-byte header (their children follow contiguously); atoms are
/// skipped whole. Every length is checked against the remaining buffer.
fn text_paragraphs(data: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while let (Some(ver_inst), Some(rec_type), Some(rec_len)) = (
        read_u16(data, pos),
        read_u16(data, pos + 2),
        read_u32(data, pos + 4),
    ) {
        let body_start = pos + HEADER_LEN;
        let remaining = data.len().saturating_sub(body_start);
        let len = usize::try_from(rec_len)
            .unwrap_or(usize::MAX)
            .min(remaining);
        let is_container = ver_inst & 0x000F == CONTAINER_VERSION;
        if is_container && rec_type != RT_MAIN_MASTER {
            pos = body_start;
            continue;
        }
        let body = data.get(body_start..body_start + len).unwrap_or_default();
        let text = match rec_type {
            RT_TEXT_CHARS if !is_container => Some(utf16le_lossy(body)),
            RT_TEXT_BYTES if !is_container => Some(body.iter().map(|&b| char::from(b)).collect()),
            _ => None,
        };
        if let Some(text) = text {
            for para in text.split(['\r', '\n']) {
                let cleaned: String = para
                    .chars()
                    .map(|c| if c == '\u{b}' { '\n' } else { c })
                    .filter(|c| *c == '\n' || !c.is_control())
                    .collect();
                if !cleaned.trim().is_empty() {
                    out.push(cleaned.trim().to_string());
                }
            }
        }
        pos = body_start + len;
    }
    out
}
