//! Shared text and Markdown helpers.

use std::sync::LazyLock;

use regex::Regex;

/// Matches three or more consecutive newlines.
static EXCESS_NEWLINES: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"\n{3,}").ok());

/// Normalises Markdown output: unifies line endings, drops control
/// characters, trims trailing whitespace on every line, collapses three or
/// more newlines to two, and trims leading/trailing blank lines.
pub(crate) fn normalize_markdown(input: &str) -> String {
    let unified = input.replace("\r\n", "\n").replace('\r', "\n");
    let mut out = String::with_capacity(unified.len());
    for (i, line) in unified.split('\n').enumerate() {
        if i > 0 {
            out.push('\n');
        }
        let cleaned: String = line.chars().filter(|&c| !is_stray_control(c)).collect();
        out.push_str(cleaned.trim_end());
    }
    let collapsed = match EXCESS_NEWLINES.as_ref() {
        Some(re) => re.replace_all(&out, "\n\n").into_owned(),
        None => out,
    };
    collapsed.trim_matches('\n').to_string()
}

/// True for control characters that should never reach the output
/// (everything in C0/C1 except tab and newline, plus BOM/ZWNBSP).
fn is_stray_control(c: char) -> bool {
    (c.is_control() && c != '\n' && c != '\t') || c == '\u{feff}'
}

/// Collapses every run of whitespace (including newlines) to a single space
/// and trims the result.
pub(crate) fn collapse_whitespace(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for word in s.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

/// Renders rows as a GFM pipe table (see [`super::gfm_table`]).
pub(crate) fn gfm_table(rows: &[Vec<String>]) -> String {
    let cols = rows.iter().map(Vec::len).max().unwrap_or(0);
    if rows.is_empty() || cols == 0 {
        return String::new();
    }
    let mut out = String::new();
    for (i, row) in rows.iter().enumerate() {
        out.push('|');
        for c in 0..cols {
            let cell = row.get(c).map(|s| clean_cell(s)).unwrap_or_default();
            if cell.is_empty() {
                out.push_str(" |");
            } else {
                out.push(' ');
                out.push_str(&cell);
                out.push_str(" |");
            }
        }
        out.push('\n');
        if i == 0 {
            out.push('|');
            for _ in 0..cols {
                out.push_str(" --- |");
            }
            out.push('\n');
        }
    }
    out.pop();
    out
}

/// Collapses whitespace inside a table cell and escapes pipes.
fn clean_cell(s: &str) -> String {
    collapse_whitespace(s).replace('|', "\\|")
}

/// True when `url` is an external link worth rendering (http, https, mailto).
pub(crate) fn is_web_link(url: &str) -> bool {
    let lower = url.trim_start().to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("mailto:")
}

/// Renders `[text](url)`, keeping surrounding whitespace of `text` outside
/// the brackets. Returns the plain text when it is blank.
pub(crate) fn markdown_link(text: &str, url: &str) -> String {
    let core = text.trim();
    if core.is_empty() {
        return text.to_string();
    }
    let (lead, trail) = surrounding_whitespace(text);
    let label = core.replace('[', "\\[").replace(']', "\\]");
    let target = url
        .trim()
        .replace(' ', "%20")
        .replace('(', "%28")
        .replace(')', "%29");
    format!("{lead}[{label}]({target}){trail}")
}

/// Wraps `text` in emphasis markers, keeping surrounding whitespace outside
/// the markers so the Markdown stays valid. Blank text is returned as-is.
pub(crate) fn emphasize(text: &str, bold: bool, italic: bool) -> String {
    let marker = match (bold, italic) {
        (true, true) => "***",
        (true, false) => "**",
        (false, true) => "*",
        (false, false) => return text.to_string(),
    };
    let core = text.trim();
    if core.is_empty() {
        return text.to_string();
    }
    let (lead, trail) = surrounding_whitespace(text);
    format!("{lead}{marker}{core}{marker}{trail}")
}

/// Returns the leading and trailing whitespace of `text`.
fn surrounding_whitespace(text: &str) -> (&str, &str) {
    let start = text.len() - text.trim_start().len();
    let end = text.trim_end().len();
    let lead = text.get(..start).unwrap_or("");
    let trail = if end >= start {
        text.get(end..).unwrap_or("")
    } else {
        ""
    };
    (lead, trail)
}

/// Decodes `%XX` escapes (as UTF-8, lossily). Invalid escapes are kept.
pub(crate) fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while let Some(&b) = bytes.get(i) {
        if b == b'%'
            && let (Some(h), Some(l)) = (bytes.get(i + 1), bytes.get(i + 2))
            && let (Some(h), Some(l)) = (hex_val(*h), hex_val(*l))
        {
            out.push(h * 16 + l);
            i += 3;
            continue;
        }
        out.push(b);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Value of an ASCII hex digit.
pub(crate) fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Decodes bytes that are expected to be text in a Unicode encoding:
/// honours UTF-8 / UTF-16 byte-order marks, otherwise decodes UTF-8 lossily.
pub(crate) fn decode_unicode_text(bytes: &[u8]) -> String {
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(rest).into_owned();
    }
    if bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]) {
        let (text, _, _) = encoding_rs::UTF_16LE.decode(bytes);
        return text.into_owned();
    }
    String::from_utf8_lossy(bytes).into_owned()
}

/// Truncates `s` to at most `max` bytes on a char boundary.
pub(crate) fn truncate_utf8(s: &mut String, max: usize) {
    if s.len() > max {
        let mut cut = max;
        while cut > 0 && !s.is_char_boundary(cut) {
            cut -= 1;
        }
        s.truncate(cut);
    }
}

/// Decodes little-endian UTF-16 bytes lossily (an odd trailing byte is ignored).
pub(crate) fn utf16le_lossy(bytes: &[u8]) -> String {
    let units = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&pair| u16::from_le_bytes(pair));
    char::decode_utf16(units)
        .map(|r| r.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect()
}

#[cfg(test)]
mod unit {
    use super::*;

    #[test]
    fn normalize_collapses_and_trims() {
        let s = "\n\n# T  \n\n\n\nbody\t \r\nline\x07\n\n\n";
        assert_eq!(normalize_markdown(s), "# T\n\nbody\nline");
    }

    #[test]
    fn emphasis_keeps_spaces_outside() {
        assert_eq!(emphasize(" bold ", true, false), " **bold** ");
        assert_eq!(emphasize("x", true, true), "***x***");
        assert_eq!(emphasize("  ", true, false), "  ");
    }

    #[test]
    fn link_rendering() {
        assert_eq!(
            markdown_link(" a ", "https://e.com/a b(1)"),
            " [a](https://e.com/a%20b%281%29) "
        );
        assert!(is_web_link("MAILTO:x@y"));
        assert!(!is_web_link("file:///etc/passwd"));
    }

    #[test]
    fn percent_decoding() {
        assert_eq!(percent_decode("a%20b%zz%4"), "a b%zz%4");
    }
}
