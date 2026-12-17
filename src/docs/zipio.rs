//! Bounded access to ZIP containers (OOXML, ODF, EPUB).

use std::collections::HashMap;
use std::io::{Cursor, Read};

use zip::ZipArchive;
use zip::result::ZipError;

use super::DocKind;

/// Maximum decompressed size of a single archive entry.
pub(crate) const MAX_ENTRY_BYTES: u64 = 64 * 1024 * 1024;
/// Maximum total decompressed bytes read from one document.
pub(crate) const MAX_TOTAL_BYTES: u64 = 256 * 1024 * 1024;

/// A ZIP archive opened from memory, with per-entry and per-document
/// decompression limits and case-insensitive entry lookup.
pub(crate) struct ZipDoc<'a> {
    archive: ZipArchive<Cursor<&'a [u8]>>,
    /// Entry names in archive order.
    names: Vec<String>,
    /// Lower-cased, slash-normalised name -> index.
    folded: HashMap<String, usize>,
    /// Remaining decompression budget for this document.
    budget: u64,
}

impl<'a> ZipDoc<'a> {
    /// Opens a ZIP archive held in memory.
    pub(crate) fn open(bytes: &'a [u8]) -> Result<Self, String> {
        let archive = ZipArchive::new(Cursor::new(bytes))
            .map_err(|e| format!("not a valid ZIP container: {e}"))?;
        let names: Vec<String> = archive
            .file_names_raw()
            .map(|raw| String::from_utf8_lossy(raw).into_owned())
            .collect();
        let mut folded = HashMap::with_capacity(names.len());
        for (i, name) in names.iter().enumerate() {
            folded.entry(fold_name(name)).or_insert(i);
        }
        Ok(Self {
            archive,
            names,
            folded,
            budget: MAX_TOTAL_BYTES,
        })
    }

    /// All entry names, in archive order.
    pub(crate) fn names(&self) -> &[String] {
        &self.names
    }

    /// Finds the index of an entry, first exactly, then case-insensitively.
    fn index_of(&self, name: &str) -> Option<usize> {
        let trimmed = name.trim_start_matches('/');
        self.archive
            .index_for_name(trimmed)
            .or_else(|| self.folded.get(&fold_name(trimmed)).copied())
    }

    /// True when the archive contains `name`.
    pub(crate) fn contains(&self, name: &str) -> bool {
        self.index_of(name).is_some()
    }

    /// Reads an entry fully. Returns `Ok(None)` when it does not exist and
    /// `Err` when it is corrupt or exceeds the decompression limits.
    pub(crate) fn read(&mut self, name: &str) -> Result<Option<Vec<u8>>, String> {
        let Some(index) = self.index_of(name) else {
            return Ok(None);
        };
        let file = match self.archive.by_index(index) {
            Ok(f) => f,
            Err(ZipError::FileNotFound) => return Ok(None),
            Err(e) => return Err(format!("cannot read archive entry {name}: {e}")),
        };
        let limit = MAX_ENTRY_BYTES.min(self.budget);
        let mut buf = Vec::with_capacity(file.size().min(1024 * 1024) as usize);
        file.take(limit + 1)
            .read_to_end(&mut buf)
            .map_err(|e| format!("cannot decompress archive entry {name}: {e}"))?;
        let len = buf.len() as u64;
        if len > MAX_ENTRY_BYTES {
            return Err(format!(
                "archive entry {name} exceeds the 64 MiB decompression limit"
            ));
        }
        if len > self.budget {
            return Err("document exceeds the 256 MiB total decompression limit".to_string());
        }
        self.budget -= len;
        Ok(Some(buf))
    }

    /// Reads an entry as text (BOM-aware, lossy UTF-8 otherwise).
    pub(crate) fn read_text(&mut self, name: &str) -> Result<Option<String>, String> {
        Ok(self
            .read(name)?
            .map(|b| super::text::decode_unicode_text(&b)))
    }

    /// Like [`ZipDoc::read_text`] but treats unreadable entries as absent;
    /// for optional parts such as metadata and styles.
    pub(crate) fn read_text_optional(&mut self, name: &str) -> Option<String> {
        self.read_text(name).ok().flatten()
    }

    /// Decompresses every entry (discarding the data) to verify that the
    /// archive respects the per-entry and total limits. Used before handing
    /// the archive to a third-party reader that does not bound its reads.
    /// Every entry is checked, because the reader resolves part names from
    /// relationship targets and may open any of them.
    pub(crate) fn check_limits(&mut self) -> Result<(), String> {
        for index in 0..self.names.len() {
            let file = self
                .archive
                .by_index(index)
                .map_err(|e| format!("corrupt archive entry: {e}"))?;
            let limit = MAX_ENTRY_BYTES.min(self.budget);
            let copied = std::io::copy(&mut file.take(limit + 1), &mut std::io::sink())
                .map_err(|e| format!("cannot decompress archive entry: {e}"))?;
            if copied > MAX_ENTRY_BYTES {
                return Err("an archive entry exceeds the 64 MiB decompression limit".to_string());
            }
            if copied > self.budget {
                return Err("document exceeds the 256 MiB total decompression limit".to_string());
            }
            self.budget -= copied;
        }
        self.budget = MAX_TOTAL_BYTES;
        Ok(())
    }
}

/// Normalises an entry name for case-insensitive lookup.
fn fold_name(name: &str) -> String {
    name.trim_start_matches('/')
        .replace('\\', "/")
        .to_lowercase()
}

/// Identifies office / e-book ZIP containers (see [`super::zip_kind`]).
pub(crate) fn detect_kind(bytes: &[u8]) -> Option<DocKind> {
    let mut zip = ZipDoc::open(bytes).ok()?;
    if zip.contains("mimetype")
        && let Ok(Some(raw)) = zip.read("mimetype")
    {
        let mime = String::from_utf8_lossy(&raw).trim().to_ascii_lowercase();
        match mime.as_str() {
            "application/vnd.oasis.opendocument.text" => return Some(DocKind::Odt),
            "application/vnd.oasis.opendocument.spreadsheet" => return Some(DocKind::Ods),
            "application/vnd.oasis.opendocument.presentation" => return Some(DocKind::Odp),
            "application/epub+zip" => return Some(DocKind::Epub),
            _ => {}
        }
    }
    if zip.contains("word/document.xml") {
        return Some(DocKind::Docx);
    }
    if zip.contains("xl/workbook.xml") {
        return Some(DocKind::Xlsx);
    }
    if zip.contains("ppt/presentation.xml") {
        return Some(DocKind::Pptx);
    }
    None
}

/// Resolves a relative reference (`target`) against the part that contains
/// it (`base_part`), producing a normalised archive path. Absolute targets
/// (`/x/y`) are taken from the archive root. Fragments are removed and
/// percent-escapes decoded.
pub(crate) fn resolve_path(base_part: &str, target: &str) -> String {
    let target = target.split('#').next().unwrap_or("");
    let target = super::text::percent_decode(target).replace('\\', "/");
    let mut segments: Vec<&str> = Vec::new();
    if !target.starts_with('/')
        && let Some((dir, _)) = base_part.rsplit_once('/')
    {
        segments.extend(dir.split('/').filter(|s| !s.is_empty()));
    }
    for seg in target.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                segments.pop();
            }
            s => segments.push(s),
        }
    }
    segments.join("/")
}

/// Returns the relationships part path for a part (`a/b.xml` -> `a/_rels/b.xml.rels`).
pub(crate) fn rels_path_for(part: &str) -> String {
    match part.rsplit_once('/') {
        Some((dir, file)) => format!("{dir}/_rels/{file}.rels"),
        None => format!("_rels/{part}.rels"),
    }
}
