//! Charset-aware decoding of fetched bodies.
//!
//! Precedence: `charset=` in the HTTP `Content-Type` header, then a
//! `charset=` declaration sniffed from the first 4 KiB of the body
//! (`<meta charset>` / `<meta http-equiv="Content-Type">`), then UTF-8.
//! Malformed sequences are replaced rather than rejected.

use encoding_rs::{Encoding, UTF_8};
use regex::Regex;
use std::sync::LazyLock;

/// Number of leading body bytes inspected for a meta charset declaration.
pub const SNIFF_BYTES: usize = 4096;

static CHARSET_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)charset\s*=\s*["']?\s*([a-z0-9_\-:.]+)"#).expect("valid charset regex")
});

/// Extracts the `charset` parameter from a `Content-Type` header value.
pub fn charset_from_content_type(content_type: &str) -> Option<String> {
    for param in content_type.split(';').skip(1) {
        let mut kv = param.splitn(2, '=');
        let key = kv.next()?.trim();
        if key.eq_ignore_ascii_case("charset") {
            let v = kv
                .next()
                .unwrap_or("")
                .trim()
                .trim_matches(|c| c == '"' || c == '\'')
                .trim();
            if !v.is_empty() {
                return Some(v.to_string());
            }
        }
    }
    None
}

/// Finds a `charset=` declaration in the first [`SNIFF_BYTES`] of a body.
pub fn sniff_meta_charset(body: &[u8]) -> Option<String> {
    let head = &body[..body.len().min(SNIFF_BYTES)];
    let text = String::from_utf8_lossy(head);
    CHARSET_RE
        .captures(&text)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
}

/// Resolves the encoding to use for a body.
pub fn detect_encoding(content_type: Option<&str>, body: &[u8]) -> &'static Encoding {
    if let Some(label) = content_type.and_then(charset_from_content_type)
        && let Some(enc) = Encoding::for_label(label.as_bytes())
    {
        return enc;
    }
    if let Some(label) = sniff_meta_charset(body)
        && let Some(enc) = Encoding::for_label(label.as_bytes())
    {
        // Per the HTML standard a meta-declared UTF-16 means UTF-8.
        if enc == encoding_rs::UTF_16LE || enc == encoding_rs::UTF_16BE {
            return UTF_8;
        }
        return enc;
    }
    UTF_8
}

/// Decodes a body to a `String` using [`detect_encoding`]. A byte-order mark,
/// when present, takes precedence (WHATWG "decode" algorithm).
pub fn decode_body(content_type: Option<&str>, body: &[u8]) -> String {
    let enc = detect_encoding(content_type, body);
    let (text, _, _) = enc.decode(body);
    text.into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_charset_parsing() {
        assert_eq!(
            charset_from_content_type("text/html; charset=ISO-8859-1").as_deref(),
            Some("ISO-8859-1")
        );
        assert_eq!(
            charset_from_content_type("text/html;Charset=\"utf-8\"").as_deref(),
            Some("utf-8")
        );
        assert_eq!(charset_from_content_type("text/html"), None);
    }

    #[test]
    fn header_beats_meta() {
        // Body says windows-1251 via meta, header says latin1: header wins.
        let body = b"<html><head><meta charset=\"windows-1251\"></head><body>caf\xe9</body></html>";
        let text = decode_body(Some("text/html; charset=iso-8859-1"), body);
        assert!(text.contains("caf\u{e9}"), "{text}");
    }

    #[test]
    fn meta_charset_beats_default() {
        let body = b"<html><head><meta charset=\"iso-8859-1\"></head><body>caf\xe9</body></html>";
        let text = decode_body(Some("text/html"), body);
        assert!(text.contains("caf\u{e9}"), "{text}");

        let body2 = b"<html><head><meta http-equiv=\"Content-Type\" content=\"text/html; charset=windows-1252\"></head><body>\x93quoted\x94</body></html>";
        let text2 = decode_body(None, body2);
        assert!(text2.contains("\u{201c}quoted\u{201d}"), "{text2}");
    }

    #[test]
    fn default_is_utf8_with_lossy_replacement() {
        let text = decode_body(None, "h\u{e9}llo".as_bytes());
        assert_eq!(text, "h\u{e9}llo");
        let bad = decode_body(Some("text/plain"), b"ok \xff\xfe bad");
        assert!(bad.contains('\u{fffd}'));
        assert!(bad.starts_with("ok "));
    }

    #[test]
    fn meta_outside_sniff_window_is_ignored() {
        let mut body = vec![b' '; SNIFF_BYTES + 10];
        body.extend_from_slice(b"<meta charset=\"iso-8859-1\">caf\xe9");
        let text = decode_body(None, &body);
        assert!(text.contains('\u{fffd}'));
    }

    #[test]
    fn unknown_label_falls_back() {
        let text = decode_body(Some("text/html; charset=bogus-enc"), "ok".as_bytes());
        assert_eq!(text, "ok");
    }
}
