//! A small RTF reader that extracts plain text and the `\info` title.

use encoding_rs::{Encoding, WINDOWS_1252};

use super::ParsedDocument;

/// Maximum group nesting tracked; deeper groups are counted but share the
/// innermost tracked state.
const MAX_DEPTH: usize = 512;
/// Maximum control-word length (the RTF spec allows 32 letters).
const MAX_WORD_LEN: usize = 32;
/// Maximum digits in a control-word parameter.
const MAX_PARAM_DIGITS: usize = 10;

/// Destinations whose content is never part of the body text.
const SKIP_DESTINATIONS: &[&str] = &[
    "fonttbl",
    "colortbl",
    "stylesheet",
    "pict",
    "object",
    "header",
    "headerl",
    "headerr",
    "headerf",
    "footer",
    "footerl",
    "footerr",
    "footerf",
    "themedata",
    "datastore",
    "xmlnstbl",
    "listtable",
    "listoverridetable",
    "rsidtbl",
    "generator",
    "fldinst",
    "footnote",
    "annotation",
    "atnid",
    "atnauthor",
    "atndate",
    "atnref",
    "filetbl",
    "revtbl",
    "latentstyles",
    "colorschememapping",
    "pgdsctbl",
    "xe",
    "tc",
    "bkmkstart",
    "bkmkend",
    "nonshppict",
    "shppict",
    "sp",
    "sn",
    "sv",
    "template",
    "userprops",
    "docvar",
    "mmathPr",
    "ftnsep",
    "ftnsepc",
    "aftnsep",
    "aftnsepc",
    "ftncn",
    "aftncn",
    "pnseclvl",
    "pntxta",
    "pntxtb",
    "listpicture",
    "panose",
    "falt",
    "fname",
    "passwordhash",
    "protusertbl",
    "objdata",
    "blipuid",
    "wgrffmtfilter",
    "leveltext",
    "levelnumbers",
    "defchp",
    "defpap",
];

/// Converts an RTF document to Markdown (plain paragraphs).
pub(crate) fn parse(bytes: &[u8]) -> Result<ParsedDocument, String> {
    let start = bytes
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(bytes.len());
    let body = bytes.get(start..).unwrap_or_default();
    let body = body.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(body);
    if !body.starts_with(b"{\\rtf") {
        return Err("not an RTF document (missing {\\rtf header)".to_string());
    }
    let mut parser = Parser::new(body);
    parser.run();
    let title = super::text::collapse_whitespace(&parser.title);
    Ok(ParsedDocument {
        markdown: parser.body,
        title: (!title.is_empty()).then_some(title),
        num_pages: None,
        warnings: Vec::new(),
    })
}

/// Where text in the current group goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Dest {
    Body,
    Skip,
    Info,
    Title,
}

/// Group-scoped state.
#[derive(Debug, Clone, Copy)]
struct GroupState {
    dest: Dest,
    /// `\ucN`: fallback characters after each `\uN`.
    uc: usize,
}

/// RTF tokenizer/interpreter state.
struct Parser<'a> {
    data: &'a [u8],
    pos: usize,
    state: GroupState,
    stack: Vec<GroupState>,
    /// Groups opened beyond [`MAX_DEPTH`].
    overflow: usize,
    encoding: &'static Encoding,
    /// Undecoded 8-bit text for `pending_dest`.
    pending: Vec<u8>,
    pending_dest: Dest,
    /// Fallback characters still to skip after a `\uN`.
    skip_fallback: usize,
    /// A UTF-16 high surrogate waiting for its low half.
    high_surrogate: Option<u16>,
    /// Set by `\*`: the next control word starts an ignorable destination.
    star: bool,
    body: String,
    title: String,
}

impl<'a> Parser<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            state: GroupState {
                dest: Dest::Body,
                uc: 1,
            },
            stack: Vec::new(),
            overflow: 0,
            encoding: WINDOWS_1252,
            pending: Vec::new(),
            pending_dest: Dest::Body,
            skip_fallback: 0,
            high_surrogate: None,
            star: false,
            body: String::new(),
            title: String::new(),
        }
    }

    /// Processes the whole input.
    fn run(&mut self) {
        while let Some(&b) = self.data.get(self.pos) {
            match b {
                b'{' => {
                    self.pos += 1;
                    self.flush();
                    self.skip_fallback = 0;
                    self.star = false;
                    if self.stack.len() >= MAX_DEPTH {
                        self.overflow += 1;
                    } else {
                        self.stack.push(self.state);
                    }
                }
                b'}' => {
                    self.pos += 1;
                    self.flush();
                    self.skip_fallback = 0;
                    self.star = false;
                    if self.overflow > 0 {
                        self.overflow -= 1;
                    } else if let Some(saved) = self.stack.pop() {
                        self.state = saved;
                    }
                    if self.stack.is_empty() && self.overflow == 0 {
                        break;
                    }
                }
                b'\\' => {
                    self.pos += 1;
                    self.control();
                }
                b'\r' | b'\n' => self.pos += 1,
                _ => {
                    self.pos += 1;
                    self.star = false;
                    if self.skip_fallback > 0 {
                        self.skip_fallback -= 1;
                    } else {
                        self.emit_byte(b);
                    }
                }
            }
        }
        self.flush();
    }

    /// Parses a control word or control symbol (the backslash is consumed).
    fn control(&mut self) {
        let Some(&first) = self.data.get(self.pos) else {
            return;
        };
        if !first.is_ascii_alphabetic() {
            self.pos += 1;
            self.symbol(first);
            return;
        }
        let start = self.pos;
        while self
            .data
            .get(self.pos)
            .is_some_and(|c| c.is_ascii_alphabetic())
            && self.pos - start < MAX_WORD_LEN
        {
            self.pos += 1;
        }
        let word = String::from_utf8_lossy(self.data.get(start..self.pos).unwrap_or_default())
            .into_owned();
        let mut negative = false;
        if self.data.get(self.pos) == Some(&b'-')
            && self.data.get(self.pos + 1).is_some_and(u8::is_ascii_digit)
        {
            negative = true;
            self.pos += 1;
        }
        let mut param: Option<i64> = None;
        let mut digits = 0;
        while let Some(&d) = self.data.get(self.pos)
            && d.is_ascii_digit()
            && digits < MAX_PARAM_DIGITS
        {
            param = Some(param.unwrap_or(0) * 10 + i64::from(d - b'0'));
            self.pos += 1;
            digits += 1;
        }
        if negative {
            param = param.map(|p| -p);
        }
        if self.data.get(self.pos) == Some(&b' ') {
            self.pos += 1;
        }
        self.word(&word, param);
    }

    /// Handles a control word.
    fn word(&mut self, word: &str, param: Option<i64>) {
        let star = std::mem::take(&mut self.star);
        if word == "bin" {
            // Binary data: skip exactly N raw bytes.
            let n = usize::try_from(param.unwrap_or(0).max(0)).unwrap_or(usize::MAX);
            self.pos = self.pos.saturating_add(n).min(self.data.len());
            return;
        }
        if self.skip_fallback > 0 {
            self.skip_fallback -= 1;
            return;
        }
        if star || SKIP_DESTINATIONS.contains(&word) {
            self.set_dest(Dest::Skip);
            return;
        }
        match word {
            "info" => self.set_dest(Dest::Info),
            "title" if self.state.dest == Dest::Info => self.set_dest(Dest::Title),
            "pntext" | "listtext" => {
                if self.state.dest == Dest::Body {
                    self.flush();
                    let line_start = self.body.rsplit('\n').next().unwrap_or("");
                    if line_start.trim().is_empty() {
                        self.body.push_str("- ");
                    }
                }
                self.set_dest(Dest::Skip);
            }
            "par" | "sect" | "page" => self.emit_str("\n\n"),
            "line" | "row" | "nestrow" => self.emit_str("\n"),
            "tab" | "emspace" | "enspace" | "qmspace" => self.emit_str(" "),
            "cell" | "nestcell" => self.emit_str(" | "),
            "emdash" => self.emit_str("\u{2014}"),
            "endash" => self.emit_str("\u{2013}"),
            "bullet" => self.emit_str("\u{2022}"),
            "lquote" => self.emit_str("\u{2018}"),
            "rquote" => self.emit_str("\u{2019}"),
            "ldblquote" => self.emit_str("\u{201C}"),
            "rdblquote" => self.emit_str("\u{201D}"),
            "uc" => {
                self.state.uc = usize::try_from(param.unwrap_or(1).clamp(0, 16)).unwrap_or(1);
            }
            "u" => {
                if let Some(n) = param {
                    self.unicode(n);
                    self.skip_fallback = self.state.uc;
                }
            }
            "ansicpg" => {
                if let Some(cp) = param {
                    self.flush();
                    self.encoding = codepage_encoding(cp);
                }
            }
            "mac" => {
                self.flush();
                self.encoding = codepage_encoding(10000);
            }
            _ => {}
        }
    }

    /// Handles a control symbol.
    fn symbol(&mut self, c: u8) {
        if c == b'*' {
            self.star = true;
            return;
        }
        self.star = false;
        if c == b'\'' {
            let hi = self
                .data
                .get(self.pos)
                .copied()
                .and_then(super::text::hex_val);
            let lo = self
                .data
                .get(self.pos + 1)
                .copied()
                .and_then(super::text::hex_val);
            if let (Some(hi), Some(lo)) = (hi, lo) {
                self.pos += 2;
                if self.skip_fallback > 0 {
                    self.skip_fallback -= 1;
                } else {
                    self.emit_byte(hi * 16 + lo);
                }
            }
            return;
        }
        if self.skip_fallback > 0 {
            self.skip_fallback -= 1;
            return;
        }
        match c {
            b'\\' | b'{' | b'}' => self.emit_byte(c),
            b'~' => self.emit_str(" "),
            b'_' => self.emit_str("-"),
            b'\r' | b'\n' => self.emit_str("\n\n"),
            _ => {}
        }
    }

    /// Emits a `\uN` character, pairing UTF-16 surrogates.
    fn unicode(&mut self, n: i64) {
        let n = if n < 0 { n + 65_536 } else { n };
        let Ok(unit) = u16::try_from(n) else {
            return;
        };
        match unit {
            0xD800..=0xDBFF => {
                self.high_surrogate = Some(unit);
                return;
            }
            0xDC00..=0xDFFF => {
                if let Some(high) = self.high_surrogate.take() {
                    let s: String = char::decode_utf16([high, unit])
                        .map(|r| r.unwrap_or(char::REPLACEMENT_CHARACTER))
                        .collect();
                    self.emit_str(&s);
                }
                return;
            }
            _ => {}
        }
        self.high_surrogate = None;
        if let Some(c) = char::from_u32(u32::from(unit)) {
            let mut buf = [0u8; 4];
            self.emit_str(c.encode_utf8(&mut buf));
        }
    }

    /// Changes the destination of the current group.
    fn set_dest(&mut self, dest: Dest) {
        if self.state.dest != Dest::Skip {
            self.flush();
            self.state.dest = dest;
        }
    }

    /// True when the current destination collects text.
    fn collecting(&self) -> bool {
        matches!(self.state.dest, Dest::Body | Dest::Title)
    }

    /// Queues one 8-bit text byte for codepage decoding.
    fn emit_byte(&mut self, b: u8) {
        if !self.collecting() {
            return;
        }
        if self.pending_dest != self.state.dest {
            self.flush();
            self.pending_dest = self.state.dest;
        }
        self.pending.push(b);
    }

    /// Emits already-decoded text.
    fn emit_str(&mut self, s: &str) {
        if !self.collecting() {
            return;
        }
        self.flush();
        match self.state.dest {
            Dest::Body => self.body.push_str(s),
            Dest::Title => self.title.push_str(s),
            Dest::Skip | Dest::Info => {}
        }
    }

    /// Decodes queued bytes into their destination.
    fn flush(&mut self) {
        if self.pending.is_empty() {
            return;
        }
        // No BOM sniffing: `\'ff\'fe` is ordinary text in 8-bit codepages.
        let (text, _) = self.encoding.decode_without_bom_handling(&self.pending);
        match self.pending_dest {
            Dest::Body => self.body.push_str(&text),
            Dest::Title => self.title.push_str(&text),
            Dest::Skip | Dest::Info => {}
        }
        self.pending.clear();
    }
}

/// Maps a Windows codepage number to an encoding (default windows-1252).
fn codepage_encoding(cp: i64) -> &'static Encoding {
    let label = match cp {
        874 => "windows-874".to_string(),
        1250..=1258 => format!("windows-{cp}"),
        932 => "shift_jis".to_string(),
        936 => "gbk".to_string(),
        949 => "euc-kr".to_string(),
        950 => "big5".to_string(),
        866 => "ibm866".to_string(),
        10000 => "macintosh".to_string(),
        20866 => "koi8-r".to_string(),
        21866 => "koi8-u".to_string(),
        20932 | 51932 => "euc-jp".to_string(),
        54936 => "gb18030".to_string(),
        28592..=28599 => format!("iso-8859-{}", cp - 28590),
        28603 => "iso-8859-13".to_string(),
        28605 => "iso-8859-15".to_string(),
        65001 => "utf-8".to_string(),
        _ => return WINDOWS_1252,
    };
    Encoding::for_label(label.as_bytes()).unwrap_or(WINDOWS_1252)
}
