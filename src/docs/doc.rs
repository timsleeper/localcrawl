//! Word 97-2003 binary documents (MS-DOC): text via the FIB and the piece
//! table (Clx), with a heuristic fallback.

use std::io::{Cursor, Read};

use cfb::CompoundFile;

use super::ParsedDocument;
use super::text::utf16le_lossy;

/// Maximum size of a stream read from the compound file.
const MAX_STREAM_BYTES: u64 = 256 * 1024 * 1024;
/// Maximum text decoded through the piece table.
const MAX_TEXT_BYTES: usize = 256 * 1024 * 1024;
/// `wIdent` of a Word 97+ FIB.
const WORD_MAGIC: u16 = 0xA5EC;
/// `fWhichTblStm`: the table stream is `1Table` (else `0Table`).
const FLAG_WHICH_TABLE: u16 = 0x0200;
/// `fEncrypted`.
const FLAG_ENCRYPTED: u16 = 0x0100;
/// Index of the fcClx/lcbClx pair in FibRgFcLcb97.
const CLX_PAIR_INDEX: usize = 33;
/// Maximum nesting of fields tracked.
const MAX_FIELD_DEPTH: usize = 64;
/// Minimum run length (characters) kept by the heuristic scan.
const MIN_SCAN_RUN: usize = 8;

/// Converts a Word 97-2003 document to Markdown.
pub(crate) fn parse(bytes: &[u8]) -> Result<ParsedDocument, String> {
    let mut cfb = CompoundFile::open(Cursor::new(bytes))
        .map_err(|e| format!("not a Word 97-2003 document: {e}"))?;
    let word = read_stream(&mut cfb, "WordDocument")?
        .ok_or_else(|| "not a Word 97-2003 document: WordDocument stream is missing".to_string())?;

    let ident = read_u16(&word, 0);
    let flags = read_u16(&word, 0x0A).unwrap_or(0);
    if ident == Some(WORD_MAGIC) && flags & FLAG_ENCRYPTED != 0 {
        return Err("encrypted Word documents are not supported".to_string());
    }

    let mut warnings = Vec::new();
    let raw = if ident == Some(WORD_MAGIC) {
        let table_name = if flags & FLAG_WHICH_TABLE != 0 {
            "1Table"
        } else {
            "0Table"
        };
        let table = read_stream(&mut cfb, table_name)?;
        match table.as_deref().and_then(|t| piece_table_text(&word, t)) {
            Some(text) => text,
            None => {
                warnings.push(
                    "the piece table could not be parsed; text was recovered heuristically"
                        .to_string(),
                );
                scan_text(&word)
            }
        }
    } else {
        warnings
            .push("unrecognised Word file header; text was recovered heuristically".to_string());
        scan_text(&word)
    };

    Ok(ParsedDocument {
        markdown: convert_controls(&raw),
        title: None,
        num_pages: None,
        warnings,
    })
}

/// Reads a whole stream (bounded). `Ok(None)` when it does not exist.
fn read_stream<F: Read + std::io::Seek>(
    cfb: &mut CompoundFile<F>,
    name: &str,
) -> Result<Option<Vec<u8>>, String> {
    if !cfb.is_stream(name) {
        return Ok(None);
    }
    let stream = cfb
        .open_stream(name)
        .map_err(|e| format!("cannot open stream {name}: {e}"))?;
    let mut buf = Vec::new();
    stream
        .take(MAX_STREAM_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|e| format!("cannot read stream {name}: {e}"))?;
    if buf.len() as u64 > MAX_STREAM_BYTES {
        return Err(format!("stream {name} exceeds the 256 MiB limit"));
    }
    Ok(Some(buf))
}

/// Little-endian u16 at `off`.
pub(crate) fn read_u16(data: &[u8], off: usize) -> Option<u16> {
    let b = data.get(off..off.checked_add(2)?)?;
    Some(u16::from_le_bytes([*b.first()?, *b.get(1)?]))
}

/// Little-endian u32 at `off`.
pub(crate) fn read_u32(data: &[u8], off: usize) -> Option<u32> {
    let b = data.get(off..off.checked_add(4)?)?;
    Some(u32::from_le_bytes([
        *b.first()?,
        *b.get(1)?,
        *b.get(2)?,
        *b.get(3)?,
    ]))
}

/// Locates fcClx/lcbClx and `ccpText` in the FIB, then decodes the main
/// document text through the piece table.
fn piece_table_text(word: &[u8], table: &[u8]) -> Option<String> {
    // FibBase is 32 bytes; then csw + FibRgW97, cslw + FibRgLw97,
    // cbRgFcLcb + FibRgFcLcb.
    let mut pos = 32usize;
    let csw = usize::from(read_u16(word, pos)?);
    pos = pos.checked_add(2 + csw * 2)?;
    let cslw = usize::from(read_u16(word, pos)?);
    let rg_lw = pos + 2;
    pos = rg_lw.checked_add(cslw * 4)?;
    let cb_rg_fc_lcb = usize::from(read_u16(word, pos)?);
    let rg_fc_lcb = pos + 2;
    if cb_rg_fc_lcb <= CLX_PAIR_INDEX {
        return None;
    }
    let clx_off = rg_fc_lcb + CLX_PAIR_INDEX * 8;
    let fc_clx = usize::try_from(read_u32(word, clx_off)?).ok()?;
    let lcb_clx = usize::try_from(read_u32(word, clx_off + 4)?).ok()?;
    // ccpText is the fourth field of FibRgLw97.
    let ccp_text = if cslw > 3 {
        read_u32(word, rg_lw + 12)
    } else {
        None
    };

    let clx = table.get(fc_clx..fc_clx.checked_add(lcb_clx)?)?;
    let pieces = parse_clx(clx)?;
    let limit = ccp_text.filter(|&n| n > 0).map(u64::from);

    // Overlapping pieces could otherwise re-read the stream many times; real
    // text never decodes to more than ~3 UTF-8 bytes per stream byte.
    let max_out = word.len().saturating_mul(3).clamp(1 << 20, MAX_TEXT_BYTES);
    let mut out = String::new();
    for piece in pieces {
        if out.len() > max_out {
            break;
        }
        let mut cp_end = u64::from(piece.cp_end);
        let cp_start = u64::from(piece.cp_start);
        if let Some(limit) = limit {
            if cp_start >= limit {
                break;
            }
            cp_end = cp_end.min(limit);
        }
        let count = usize::try_from(cp_end.saturating_sub(cp_start)).ok()?;
        if piece.compressed {
            let start = piece.fc / 2;
            let end = start.checked_add(count)?.min(word.len());
            let bytes = word.get(start.min(end)..end)?;
            // No BOM sniffing: these are raw 8-bit characters.
            let (text, _) = encoding_rs::WINDOWS_1252.decode_without_bom_handling(bytes);
            out.push_str(&text);
        } else {
            let start = piece.fc;
            let end = start.checked_add(count.checked_mul(2)?)?.min(word.len());
            let bytes = word.get(start.min(end)..end)?;
            out.push_str(&utf16le_lossy(bytes));
        }
    }
    Some(out)
}

/// One piece-table entry.
struct Piece {
    cp_start: u32,
    cp_end: u32,
    fc: usize,
    compressed: bool,
}

/// Parses a Clx: skips Prc entries (0x01), then reads the Pcdt (0x02).
fn parse_clx(clx: &[u8]) -> Option<Vec<Piece>> {
    let mut pos = 0usize;
    loop {
        match clx.get(pos)? {
            0x01 => {
                let cb = usize::from(read_u16(clx, pos + 1)?);
                pos = pos.checked_add(3 + cb)?;
            }
            0x02 => break,
            _ => return None,
        }
    }
    let lcb = usize::try_from(read_u32(clx, pos + 1)?).ok()?;
    let plc = clx.get(pos + 5..(pos + 5).checked_add(lcb)?)?;
    if plc.len() < 4 {
        return None;
    }
    let n = (plc.len() - 4) / 12;
    if n == 0 {
        return None;
    }
    let mut pieces = Vec::with_capacity(n);
    for i in 0..n {
        let cp_start = read_u32(plc, i * 4)?;
        let cp_end = read_u32(plc, (i + 1) * 4)?;
        let pcd = (n + 1) * 4 + i * 8;
        let fc_raw = read_u32(plc, pcd + 2)?;
        if cp_end < cp_start {
            return None;
        }
        pieces.push(Piece {
            cp_start,
            cp_end,
            fc: usize::try_from(fc_raw & 0x3FFF_FFFF).ok()?,
            compressed: fc_raw & 0x4000_0000 != 0,
        });
    }
    Some(pieces)
}

/// Best-effort recovery: printable UTF-16LE runs, or failing that, printable
/// 8-bit runs, separated by paragraph breaks.
fn scan_text(data: &[u8]) -> String {
    let mut runs = Vec::new();
    let mut current = String::new();
    for pair in data.as_chunks::<2>().0 {
        let unit = u16::from_le_bytes(*pair);
        match char::from_u32(u32::from(unit)) {
            Some(c) if is_text_char(c) => current.push(c),
            _ => flush_run(&mut current, &mut runs),
        }
    }
    flush_run(&mut current, &mut runs);
    if runs.is_empty() {
        for &b in data {
            if b == b'\r' || b == b'\t' || (0x20..0x7F).contains(&b) {
                current.push(char::from(b));
            } else {
                flush_run(&mut current, &mut runs);
            }
        }
        flush_run(&mut current, &mut runs);
    }
    runs.join("\r")
}

/// Characters accepted by the heuristic scan.
fn is_text_char(c: char) -> bool {
    matches!(c, '\r' | '\t')
        || (!c.is_control() && c != '\u{FFFD}' && !('\u{E000}'..='\u{F8FF}').contains(&c))
}

/// Keeps a scanned run when it is long enough and mostly letters.
fn flush_run(current: &mut String, runs: &mut Vec<String>) {
    let len = current.chars().count();
    if len >= MIN_SCAN_RUN {
        let letters = current
            .chars()
            .filter(|c| c.is_alphabetic() || *c == ' ')
            .count();
        if letters * 2 >= len {
            runs.push(std::mem::take(current));
        }
    }
    current.clear();
}

/// Converts Word control characters: paragraph/cell/line/page marks become
/// Markdown breaks, field instructions are dropped (field results kept), and
/// other control characters are removed.
fn convert_controls(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    // One entry per open field: true while still in its instruction part.
    let mut fields: Vec<bool> = Vec::new();
    let mut overflow = 0usize;
    let mut prev_cell_mark = false;
    for c in raw.chars() {
        match c {
            '\u{13}' => {
                if fields.len() < MAX_FIELD_DEPTH {
                    fields.push(true);
                } else {
                    overflow += 1;
                }
                continue;
            }
            '\u{14}' => {
                if overflow == 0
                    && let Some(top) = fields.last_mut()
                {
                    *top = false;
                }
                continue;
            }
            '\u{15}' => {
                if overflow > 0 {
                    overflow -= 1;
                } else {
                    fields.pop();
                }
                continue;
            }
            _ => {}
        }
        if overflow > 0 || fields.iter().any(|&instr| instr) {
            continue;
        }
        let is_cell_mark = c == '\u{7}';
        match c {
            '\r' => out.push_str("\n\n"),
            '\u{7}' => {
                if prev_cell_mark {
                    // Two marks in a row: end of a table row.
                    trim_cell_separator(&mut out);
                    out.push('\n');
                } else {
                    out.push_str(" | ");
                }
            }
            '\u{b}' => out.push('\n'),
            '\u{c}' => out.push_str("\n\n"),
            '\t' | '\u{a0}' => out.push(' '),
            '\u{1e}' => out.push('-'),
            '\u{1f}' => {}
            c if c.is_control() => {}
            c => out.push(c),
        }
        prev_cell_mark = is_cell_mark;
    }
    out
}

/// Removes a trailing `" | "` cell separator.
fn trim_cell_separator(out: &mut String) {
    if out.ends_with(" | ") {
        out.truncate(out.len() - 3);
    }
}
