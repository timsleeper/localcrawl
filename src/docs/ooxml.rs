//! Helpers shared by the OOXML (DOCX/PPTX) converters: package
//! relationships and core properties.

use std::collections::HashMap;

use super::xml;
use super::zipio::{ZipDoc, rels_path_for, resolve_path};

/// One package relationship.
#[derive(Debug, Clone)]
pub(crate) struct Relationship {
    /// The relationship type URI.
    pub(crate) rel_type: String,
    /// The raw target as written in the `.rels` part.
    pub(crate) target: String,
    /// True for `TargetMode="External"`.
    pub(crate) external: bool,
}

/// Relationships of a part, keyed by relationship id.
pub(crate) type Relationships = HashMap<String, Relationship>;

/// Reads and parses the relationships of `part`. A missing or unreadable
/// `.rels` part yields an empty map.
pub(crate) fn read_rels(zip: &mut ZipDoc<'_>, part: &str) -> Relationships {
    let Some(text) = zip.read_text_optional(&rels_path_for(part)) else {
        return Relationships::new();
    };
    parse_rels(&text)
}

/// Parses a `.rels` part.
pub(crate) fn parse_rels(text: &str) -> Relationships {
    let parsed = xml::parse(text);
    let mut rels = Relationships::new();
    for rel in parsed.root.find_all_local("Relationship") {
        let (Some(id), Some(target)) = (rel.attr("Id"), rel.attr("Target")) else {
            continue;
        };
        rels.insert(
            id.to_string(),
            Relationship {
                rel_type: rel.attr("Type").unwrap_or_default().to_string(),
                target: target.to_string(),
                external: rel
                    .attr("TargetMode")
                    .is_some_and(|m| m.eq_ignore_ascii_case("external")),
            },
        );
    }
    rels
}

/// Finds the main part of an OOXML package through the root relationships
/// (`officeDocument` type), falling back to `default`.
pub(crate) fn main_part(zip: &mut ZipDoc<'_>, default: &str) -> String {
    let rels = read_rels(zip, "");
    rels.values()
        .find(|r| !r.external && r.rel_type.ends_with("/officeDocument"))
        .map(|r| resolve_path("", &r.target))
        .filter(|p| zip.contains(p))
        .unwrap_or_else(|| default.to_string())
}

/// Finds the target part of the first internal relationship of `part`
/// whose type ends with `type_suffix`.
pub(crate) fn related_part(rels: &Relationships, part: &str, type_suffix: &str) -> Option<String> {
    rels.values()
        .find(|r| !r.external && r.rel_type.ends_with(type_suffix))
        .map(|r| resolve_path(part, &r.target))
}

/// Reads the `dc:title` from `docProps/core.xml`, if present and non-empty.
pub(crate) fn core_title(zip: &mut ZipDoc<'_>) -> Option<String> {
    let text = zip.read_text_optional("docProps/core.xml")?;
    let parsed = xml::parse(&text);
    let title = parsed
        .root
        .find_by(|e| e.name == "dc:title" || e.local_name() == "title")?
        .text_content();
    let title = title.trim();
    (!title.is_empty()).then(|| title.to_string())
}
