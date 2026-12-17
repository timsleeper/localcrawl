//! A minimal, bounded XML DOM built on quick-xml.
//!
//! Element and attribute names are canonicalised through their namespace
//! URI: well-known namespaces are rewritten to their conventional prefix
//! (`w:p`, `a:t`, `text:p`, ...), whatever prefix the producer used. Names in
//! unknown namespaces keep their original qualified name; names without a
//! namespace are bare local names.
//!
//! The tree depth is capped at [`MAX_DEPTH`] (deeper elements are flattened
//! into their deepest kept ancestor, keeping their text), and the node count
//! at [`MAX_NODES`], so tree walkers can recurse safely.

use quick_xml::XmlVersion;
use quick_xml::escape::resolve_predefined_entity;
use quick_xml::events::{BytesStart, Event};
use quick_xml::reader::Reader;

/// Maximum element nesting kept in the tree.
pub(crate) const MAX_DEPTH: usize = 256;
/// Maximum number of nodes (elements + text runs) per parsed part.
pub(crate) const MAX_NODES: usize = 2_000_000;

/// Well-known namespace URIs and their canonical prefixes.
const KNOWN_NAMESPACES: &[(&str, &str)] = &[
    (
        "http://schemas.openxmlformats.org/wordprocessingml/2006/main",
        "w",
    ),
    ("http://purl.oclc.org/ooxml/wordprocessingml/main", "w"),
    (
        "http://schemas.openxmlformats.org/officeDocument/2006/relationships",
        "r",
    ),
    (
        "http://purl.oclc.org/ooxml/officeDocument/relationships",
        "r",
    ),
    ("http://schemas.openxmlformats.org/drawingml/2006/main", "a"),
    ("http://purl.oclc.org/ooxml/drawingml/main", "a"),
    (
        "http://schemas.openxmlformats.org/presentationml/2006/main",
        "p",
    ),
    ("http://purl.oclc.org/ooxml/presentationml/main", "p"),
    (
        "http://schemas.openxmlformats.org/officeDocument/2006/math",
        "m",
    ),
    ("http://purl.oclc.org/ooxml/officeDocument/math", "m"),
    (
        "http://schemas.openxmlformats.org/markup-compatibility/2006",
        "mc",
    ),
    (
        "http://schemas.openxmlformats.org/package/2006/relationships",
        "pr",
    ),
    (
        "http://schemas.openxmlformats.org/package/2006/metadata/core-properties",
        "cp",
    ),
    ("http://purl.org/dc/elements/1.1/", "dc"),
    ("http://purl.org/dc/terms/", "dcterms"),
    ("urn:oasis:names:tc:opendocument:xmlns:office:1.0", "office"),
    ("urn:oasis:names:tc:opendocument:xmlns:text:1.0", "text"),
    ("urn:oasis:names:tc:opendocument:xmlns:table:1.0", "table"),
    ("urn:oasis:names:tc:opendocument:xmlns:drawing:1.0", "draw"),
    (
        "urn:oasis:names:tc:opendocument:xmlns:presentation:1.0",
        "presentation",
    ),
    ("urn:oasis:names:tc:opendocument:xmlns:meta:1.0", "meta"),
    (
        "urn:oasis:names:tc:opendocument:xmlns:svg-compatible:1.0",
        "svg",
    ),
    ("http://www.w3.org/1999/xlink", "xlink"),
    ("http://www.idpf.org/2007/opf", "opf"),
    (
        "urn:oasis:names:tc:opendocument:xmlns:container",
        "container",
    ),
    ("http://www.w3.org/XML/1998/namespace", "xml"),
];

/// The implicit binding of the `xml` prefix.
const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";

/// An XML node: an element or a run of character data.
#[derive(Debug)]
pub(crate) enum Node {
    Element(Element),
    Text(String),
}

/// An XML element with canonicalised names.
#[derive(Debug, Default)]
pub(crate) struct Element {
    /// Canonical qualified name (e.g. `w:p`).
    pub(crate) name: String,
    /// Canonical attribute names and their unescaped values.
    pub(crate) attrs: Vec<(String, String)>,
    /// Child nodes in document order.
    pub(crate) children: Vec<Node>,
}

impl Element {
    /// The part of the name after the prefix.
    pub(crate) fn local_name(&self) -> &str {
        local_part(&self.name)
    }

    /// Value of the attribute with the given canonical name.
    pub(crate) fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    /// Child elements in document order.
    pub(crate) fn elements(&self) -> impl Iterator<Item = &Element> {
        self.children.iter().filter_map(|n| match n {
            Node::Element(e) => Some(e),
            Node::Text(_) => None,
        })
    }

    /// First child element with the given canonical name.
    pub(crate) fn child(&self, name: &str) -> Option<&Element> {
        self.elements().find(|e| e.name == name)
    }

    /// First descendant element (pre-order, excluding `self`) whose canonical
    /// name matches.
    pub(crate) fn find(&self, name: &str) -> Option<&Element> {
        self.find_by(|e| e.name == name)
    }

    /// First descendant element (pre-order, excluding `self`) satisfying `pred`.
    pub(crate) fn find_by(&self, pred: impl Fn(&Element) -> bool) -> Option<&Element> {
        let mut stack: Vec<&Element> = self.elements().collect();
        stack.reverse();
        while let Some(e) = stack.pop() {
            if pred(e) {
                return Some(e);
            }
            let before = stack.len();
            stack.extend(e.elements());
            if let Some(added) = stack.get_mut(before..) {
                added.reverse();
            }
        }
        None
    }

    /// All descendant elements (pre-order) whose canonical name matches.
    /// Matching elements are not searched further.
    pub(crate) fn find_all(&self, name: &str) -> Vec<&Element> {
        self.find_all_by(|e| e.name == name)
    }

    /// All descendant elements (pre-order) whose local name matches,
    /// ignoring namespaces. Matching elements are not searched further.
    pub(crate) fn find_all_local(&self, local: &str) -> Vec<&Element> {
        self.find_all_by(|e| e.local_name() == local)
    }

    /// All descendant elements (pre-order) satisfying `pred`. Matching
    /// elements are not searched further.
    pub(crate) fn find_all_by(&self, pred: impl Fn(&Element) -> bool) -> Vec<&Element> {
        let mut found = Vec::new();
        let mut stack: Vec<&Element> = self.elements().collect();
        stack.reverse();
        while let Some(e) = stack.pop() {
            if pred(e) {
                found.push(e);
                continue;
            }
            let before = stack.len();
            stack.extend(e.elements());
            if let Some(added) = stack.get_mut(before..) {
                added.reverse();
            }
        }
        found
    }

    /// Concatenated character data of all descendants.
    pub(crate) fn text_content(&self) -> String {
        let mut out = String::new();
        let mut stack: Vec<&Node> = self.children.iter().rev().collect();
        while let Some(node) = stack.pop() {
            match node {
                Node::Text(t) => out.push_str(t),
                Node::Element(e) => stack.extend(e.children.iter().rev()),
            }
        }
        out
    }
}

/// The part of a qualified name after the first `:`.
pub(crate) fn local_part(name: &str) -> &str {
    name.split_once(':').map_or(name, |(_, l)| l)
}

/// Result of parsing an XML document.
pub(crate) struct ParsedXml {
    /// A synthetic root (empty name) holding the top-level nodes.
    pub(crate) root: Element,
    /// Set when parsing stopped early (malformed XML or size limits); the
    /// tree then holds everything read up to that point.
    pub(crate) problem: Option<String>,
}

impl ParsedXml {
    /// The document element, if any.
    pub(crate) fn document_element(&self) -> Option<&Element> {
        self.root.elements().next()
    }
}

/// Parses XML text into a bounded DOM. Never fails: problems are reported
/// in [`ParsedXml::problem`] with the partial tree.
pub(crate) fn parse(text: &str) -> ParsedXml {
    let mut reader = Reader::from_str(text);
    reader.config_mut().check_end_names = false;
    reader.config_mut().allow_unmatched_ends = true;
    reader.config_mut().allow_dangling_amp = true;

    let mut stack: Vec<Element> = vec![Element::default()];
    // Namespace declarations in scope, and the scope start for each open element.
    let mut ns: Vec<(String, String)> = Vec::new();
    let mut scopes: Vec<usize> = Vec::new();
    let mut skipped_depth = 0usize;
    let mut nodes = 0usize;
    let mut problem = None;

    loop {
        let event = match reader.read_event() {
            Ok(ev) => ev,
            Err(e) => {
                problem = Some(format!("malformed XML: {e}"));
                break;
            }
        };
        nodes += 1;
        if nodes > MAX_NODES {
            problem = Some("XML part is too large; content was truncated".to_string());
            break;
        }
        match event {
            Event::Start(start) => {
                if stack.len() > MAX_DEPTH || skipped_depth > 0 {
                    skipped_depth += 1;
                    continue;
                }
                scopes.push(ns.len());
                let element = build_element(&start, &mut ns);
                stack.push(element);
            }
            Event::Empty(start) => {
                if stack.len() > MAX_DEPTH || skipped_depth > 0 {
                    continue;
                }
                let mark = ns.len();
                let element = build_element(&start, &mut ns);
                ns.truncate(mark);
                if let Some(parent) = stack.last_mut() {
                    parent.children.push(Node::Element(element));
                }
            }
            Event::End(_) => {
                if skipped_depth > 0 {
                    skipped_depth -= 1;
                    continue;
                }
                if stack.len() > 1 {
                    close_top(&mut stack);
                    if let Some(mark) = scopes.pop() {
                        ns.truncate(mark);
                    }
                }
            }
            Event::Text(t) => push_text(&mut stack, &t.xml10_content()),
            Event::CData(t) => push_text(&mut stack, &t.into_inner()),
            Event::GeneralRef(r) => {
                if r.is_char_ref() {
                    if let Ok(Some(c)) = r.resolve_char_ref() {
                        push_text(&mut stack, c.encode_utf8(&mut [0u8; 4]));
                    }
                } else if let Some(s) = resolve_predefined_entity(&r) {
                    push_text(&mut stack, s);
                }
            }
            Event::Eof => break,
            Event::Comment(_) | Event::Decl(_) | Event::PI(_) | Event::DocType(_) => {}
        }
    }
    while stack.len() > 1 {
        close_top(&mut stack);
    }
    ParsedXml {
        root: stack.pop().unwrap_or_default(),
        problem,
    }
}

/// Pops the innermost open element and attaches it to its parent.
fn close_top(stack: &mut Vec<Element>) {
    if let Some(done) = stack.pop()
        && let Some(parent) = stack.last_mut()
    {
        parent.children.push(Node::Element(done));
    }
}

/// Appends character data to the innermost open element, merging with a
/// preceding text node.
fn push_text(stack: &mut [Element], text: &str) {
    if text.is_empty() {
        return;
    }
    if let Some(top) = stack.last_mut() {
        if let Some(Node::Text(prev)) = top.children.last_mut() {
            prev.push_str(text);
        } else {
            top.children.push(Node::Text(text.to_string()));
        }
    }
}

/// Builds an element from a start tag, registering its namespace
/// declarations in `ns` (the caller restores the scope).
fn build_element(start: &BytesStart<'_>, ns: &mut Vec<(String, String)>) -> Element {
    let mut raw_attrs: Vec<(String, String)> = Vec::new();
    for attr in start.attributes().with_checks(false).flatten() {
        let key = attr.key.into_inner().to_string();
        let value = match attr.normalized_value(XmlVersion::Implicit1_0) {
            Ok(v) => v.into_owned(),
            Err(_) => attr.value.clone().into_owned(),
        };
        if key == "xmlns" {
            ns.push((String::new(), value));
        } else if let Some(prefix) = key.strip_prefix("xmlns:") {
            ns.push((prefix.to_string(), value));
        } else {
            raw_attrs.push((key, value));
        }
    }
    let qname = start.name().into_inner();
    let name = canonical(qname, ns, true);
    let attrs = raw_attrs
        .into_iter()
        .map(|(k, v)| (canonical(&k, ns, false), v))
        .collect();
    Element {
        name,
        attrs,
        children: Vec::new(),
    }
}

/// Canonicalises a qualified name using the in-scope namespace bindings.
/// Unprefixed attributes have no namespace; unprefixed elements use the
/// default namespace.
fn canonical(qname: &str, ns: &[(String, String)], is_element: bool) -> String {
    let (prefix, local) = match qname.split_once(':') {
        Some((p, l)) => (p, l),
        None if is_element => ("", qname),
        None => return qname.to_string(),
    };
    let uri = if prefix == "xml" {
        Some(XML_NS)
    } else {
        ns.iter()
            .rev()
            .find(|(p, _)| p == prefix)
            .map(|(_, u)| u.as_str())
    };
    match uri {
        Some(u) if !u.is_empty() => match KNOWN_NAMESPACES.iter().find(|(known, _)| *known == u) {
            Some((_, short)) => format!("{short}:{local}"),
            None => qname.to_string(),
        },
        _ => qname.to_string(),
    }
}
