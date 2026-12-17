//! A small, mutable arena DOM built from html5ever's parse tree.
//!
//! The parse tree is converted iteratively and its depth is capped at
//! [`MAX_DEPTH`]: deeper nodes are re-parented onto the deepest allowed
//! ancestor. Every later pass (cleaning, rendering) can therefore recurse
//! without risking a stack overflow on hostile, deeply nested HTML.

use html5ever::tendril::TendrilSink;
use html5ever::{ParseOpts, parse_document};
use markup5ever_rcdom::{Handle, NodeData, RcDom};

/// Maximum element nesting depth kept in the arena.
pub const MAX_DEPTH: usize = 256;

pub type NodeId = usize;

#[derive(Debug, Clone)]
pub struct Element {
    /// Lowercase local name (e.g. `div`, `svg`).
    pub name: String,
    /// Attributes with lowercase names, in source order.
    pub attrs: Vec<(String, String)>,
}

impl Element {
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    pub fn has_class(&self, class: &str) -> bool {
        self.attr("class")
            .map(|c| c.split_ascii_whitespace().any(|t| t == class))
            .unwrap_or(false)
    }

    pub fn classes(&self) -> impl Iterator<Item = &str> {
        self.attr("class").unwrap_or("").split_ascii_whitespace()
    }
}

#[derive(Debug, Clone)]
pub enum NodeKind {
    Document,
    Doctype,
    Comment,
    Text(String),
    Element(Element),
}

#[derive(Debug, Clone)]
pub struct Node {
    pub parent: Option<NodeId>,
    pub children: Vec<NodeId>,
    pub kind: NodeKind,
}

/// Arena DOM. Detached nodes stay in the arena but are unreachable from the root.
#[derive(Debug, Clone)]
pub struct Dom {
    pub nodes: Vec<Node>,
    pub root: NodeId,
}

impl Dom {
    /// Parses an HTML document.
    pub fn parse(html: &str) -> Dom {
        let rc = parse_document(RcDom::default(), ParseOpts::default()).one(html);
        Dom::from_rcdom(&rc)
    }

    fn from_rcdom(rc: &RcDom) -> Dom {
        let mut dom = Dom {
            nodes: vec![Node {
                parent: None,
                children: Vec::new(),
                kind: NodeKind::Document,
            }],
            root: 0,
        };
        // (handle, arena parent, depth)
        let mut stack: Vec<(Handle, NodeId, usize)> = Vec::new();
        for child in rc.document.children.borrow().iter().rev() {
            stack.push((child.clone(), 0, 1));
        }
        while let Some((handle, parent, depth)) = stack.pop() {
            let kind = match &handle.data {
                NodeData::Document => continue,
                NodeData::Doctype { .. } => NodeKind::Doctype,
                NodeData::Comment { .. } => NodeKind::Comment,
                NodeData::ProcessingInstruction { .. } => continue,
                NodeData::Text { contents } => NodeKind::Text(contents.borrow().to_string()),
                NodeData::Element { name, attrs, .. } => NodeKind::Element(Element {
                    name: name.local.to_string().to_ascii_lowercase(),
                    attrs: attrs
                        .borrow()
                        .iter()
                        .map(|a| {
                            (
                                a.name.local.to_string().to_ascii_lowercase(),
                                a.value.to_string(),
                            )
                        })
                        .collect(),
                }),
            };
            let is_element = matches!(kind, NodeKind::Element(_));
            let id = dom.push(parent, kind);
            if is_element {
                // Past the depth cap, children attach to this node's parent chain
                // at the cap instead of nesting further.
                let (child_parent, child_depth) = if depth >= MAX_DEPTH {
                    (parent, depth)
                } else {
                    (id, depth + 1)
                };
                for child in handle.children.borrow().iter().rev() {
                    stack.push((child.clone(), child_parent, child_depth));
                }
            }
        }
        dom
    }

    fn push(&mut self, parent: NodeId, kind: NodeKind) -> NodeId {
        let id = self.nodes.len();
        self.nodes.push(Node {
            parent: Some(parent),
            children: Vec::new(),
            kind,
        });
        self.nodes[parent].children.push(id);
        id
    }

    pub fn node(&self, id: NodeId) -> &Node {
        &self.nodes[id]
    }

    pub fn children(&self, id: NodeId) -> &[NodeId] {
        &self.nodes[id].children
    }

    pub fn parent(&self, id: NodeId) -> Option<NodeId> {
        self.nodes[id].parent
    }

    pub fn element(&self, id: NodeId) -> Option<&Element> {
        match &self.nodes[id].kind {
            NodeKind::Element(e) => Some(e),
            _ => None,
        }
    }

    pub fn element_mut(&mut self, id: NodeId) -> Option<&mut Element> {
        match &mut self.nodes[id].kind {
            NodeKind::Element(e) => Some(e),
            _ => None,
        }
    }

    /// Lowercase tag name of an element node.
    pub fn tag(&self, id: NodeId) -> Option<&str> {
        self.element(id).map(|e| e.name.as_str())
    }

    pub fn is_tag(&self, id: NodeId, name: &str) -> bool {
        self.tag(id) == Some(name)
    }

    pub fn attr(&self, id: NodeId, name: &str) -> Option<&str> {
        self.element(id).and_then(|e| e.attr(name))
    }

    pub fn text(&self, id: NodeId) -> Option<&str> {
        match &self.nodes[id].kind {
            NodeKind::Text(t) => Some(t),
            _ => None,
        }
    }

    /// Whether the node is still reachable from the root.
    pub fn is_attached(&self, id: NodeId) -> bool {
        let mut cur = id;
        let mut guard = 0;
        while let Some(p) = self.nodes[cur].parent {
            cur = p;
            guard += 1;
            if guard > self.nodes.len() {
                return false;
            }
        }
        cur == self.root
    }

    /// Removes a node (and its subtree) from its parent.
    pub fn detach(&mut self, id: NodeId) {
        if let Some(p) = self.nodes[id].parent.take() {
            self.nodes[p].children.retain(|&c| c != id);
        }
    }

    /// Replaces a node with its children, in place.
    pub fn unwrap_node(&mut self, id: NodeId) {
        let Some(p) = self.nodes[id].parent else {
            return;
        };
        let kids = std::mem::take(&mut self.nodes[id].children);
        for &k in &kids {
            self.nodes[k].parent = Some(p);
        }
        let pos = self.nodes[p]
            .children
            .iter()
            .position(|&c| c == id)
            .unwrap_or(0);
        self.nodes[p].children.splice(pos..=pos, kids);
        self.nodes[id].parent = None;
    }

    /// Appends `child` (detaching it first) as the last child of `parent`.
    pub fn append_child(&mut self, parent: NodeId, child: NodeId) {
        self.detach(child);
        self.nodes[child].parent = Some(parent);
        self.nodes[parent].children.push(child);
    }

    /// Creates a new detached element.
    pub fn create_element(&mut self, name: &str) -> NodeId {
        let id = self.nodes.len();
        self.nodes.push(Node {
            parent: None,
            children: Vec::new(),
            kind: NodeKind::Element(Element {
                name: name.to_string(),
                attrs: Vec::new(),
            }),
        });
        id
    }

    /// All descendants of `id` (excluding `id`) in document order.
    pub fn descendants(&self, id: NodeId) -> Vec<NodeId> {
        let mut out = Vec::new();
        let mut stack: Vec<NodeId> = self.nodes[id].children.iter().rev().copied().collect();
        while let Some(n) = stack.pop() {
            out.push(n);
            for &c in self.nodes[n].children.iter().rev() {
                stack.push(c);
            }
        }
        out
    }

    /// Descendant elements of `id` in document order.
    pub fn descendant_elements(&self, id: NodeId) -> Vec<NodeId> {
        self.descendants(id)
            .into_iter()
            .filter(|&n| self.element(n).is_some())
            .collect()
    }

    /// Whether any descendant element of `id` has one of the given tags.
    pub fn has_descendant_tag(&self, id: NodeId, tags: &[&str]) -> bool {
        self.descendants(id)
            .into_iter()
            .any(|n| self.tag(n).is_some_and(|t| tags.contains(&t)))
    }

    /// Concatenated text of all descendant text nodes.
    pub fn text_content(&self, id: NodeId) -> String {
        if let Some(t) = self.text(id) {
            return t.to_string();
        }
        let mut s = String::new();
        for n in self.descendants(id) {
            if let Some(t) = self.text(n) {
                s.push_str(t);
            }
        }
        s
    }

    /// Number of non-whitespace characters in the subtree's text.
    pub fn text_len(&self, id: NodeId) -> usize {
        if let Some(t) = self.text(id) {
            return t.chars().filter(|c| !c.is_whitespace()).count();
        }
        self.descendants(id)
            .into_iter()
            .filter_map(|n| self.text(n))
            .map(|t| t.chars().filter(|c| !c.is_whitespace()).count())
            .sum()
    }

    /// First element with the given tag in document order.
    pub fn find_first(&self, tag: &str) -> Option<NodeId> {
        self.descendants(self.root)
            .into_iter()
            .find(|&n| self.is_tag(n, tag))
    }

    /// All attached elements with the given tag in document order.
    pub fn find_all(&self, root: NodeId, tag: &str) -> Vec<NodeId> {
        self.descendants(root)
            .into_iter()
            .filter(|&n| self.is_tag(n, tag))
            .collect()
    }

    pub fn html_element(&self) -> Option<NodeId> {
        self.children(self.root)
            .iter()
            .copied()
            .find(|&n| self.is_tag(n, "html"))
    }

    pub fn head(&self) -> Option<NodeId> {
        let html = self.html_element()?;
        self.children(html)
            .iter()
            .copied()
            .find(|&n| self.is_tag(n, "head"))
    }

    pub fn body(&self) -> Option<NodeId> {
        let html = self.html_element()?;
        self.children(html)
            .iter()
            .copied()
            .find(|&n| self.is_tag(n, "body"))
    }

    /// The node whose content should be rendered: `<body>` or the root.
    pub fn content_root(&self) -> NodeId {
        self.body().unwrap_or(self.root)
    }

    /// Nearest ancestor (excluding `id`) matching a predicate.
    pub fn ancestor_where(&self, id: NodeId, pred: impl Fn(NodeId) -> bool) -> Option<NodeId> {
        let mut cur = self.nodes[id].parent;
        while let Some(p) = cur {
            if pred(p) {
                return Some(p);
            }
            cur = self.nodes[p].parent;
        }
        None
    }

    /// Previous sibling element of `id` (skipping text/comments).
    pub fn prev_element_sibling(&self, id: NodeId) -> Option<NodeId> {
        let p = self.nodes[id].parent?;
        let sibs = &self.nodes[p].children;
        let pos = sibs.iter().position(|&c| c == id)?;
        sibs[..pos]
            .iter()
            .rev()
            .copied()
            .find(|&s| self.element(s).is_some())
    }

    /// Whether only whitespace text separates `id` from its previous element sibling.
    pub fn prev_sibling_is_adjacent_element(&self, id: NodeId) -> Option<NodeId> {
        let p = self.nodes[id].parent?;
        let sibs = &self.nodes[p].children;
        let pos = sibs.iter().position(|&c| c == id)?;
        for &s in sibs[..pos].iter().rev() {
            match &self.nodes[s].kind {
                NodeKind::Element(_) => return Some(s),
                NodeKind::Text(t) if t.trim().is_empty() => continue,
                NodeKind::Comment => continue,
                _ => return None,
            }
        }
        None
    }

    /// Serializes the children of `id` as HTML.
    pub fn inner_html(&self, id: NodeId) -> String {
        let mut out = String::new();
        for &c in self.children(id) {
            self.serialize_into(c, &mut out);
        }
        out
    }

    /// Serializes `id` (including itself) as HTML.
    pub fn outer_html(&self, id: NodeId) -> String {
        let mut out = String::new();
        self.serialize_into(id, &mut out);
        out
    }

    fn serialize_into(&self, id: NodeId, out: &mut String) {
        enum Step {
            Open(NodeId),
            Close(NodeId),
        }
        let mut stack = vec![Step::Open(id)];
        while let Some(step) = stack.pop() {
            match step {
                Step::Open(n) => match &self.nodes[n].kind {
                    NodeKind::Document => {
                        for &c in self.nodes[n].children.iter().rev() {
                            stack.push(Step::Open(c));
                        }
                    }
                    NodeKind::Doctype => out.push_str("<!DOCTYPE html>"),
                    NodeKind::Comment => {}
                    NodeKind::Text(t) => {
                        let raw = self
                            .parent(n)
                            .and_then(|p| self.tag(p))
                            .is_some_and(|t| matches!(t, "script" | "style"));
                        if raw {
                            out.push_str(t);
                        } else {
                            escape_text(t, out);
                        }
                    }
                    NodeKind::Element(e) => {
                        out.push('<');
                        out.push_str(&e.name);
                        for (k, v) in &e.attrs {
                            out.push(' ');
                            out.push_str(k);
                            out.push_str("=\"");
                            escape_attr(v, out);
                            out.push('"');
                        }
                        out.push('>');
                        if !is_void(&e.name) {
                            stack.push(Step::Close(n));
                            for &c in self.nodes[n].children.iter().rev() {
                                stack.push(Step::Open(c));
                            }
                        }
                    }
                },
                Step::Close(n) => {
                    if let Some(e) = self.element(n) {
                        out.push_str("</");
                        out.push_str(&e.name);
                        out.push('>');
                    }
                }
            }
        }
    }
}

/// HTML void elements (no closing tag).
pub fn is_void(tag: &str) -> bool {
    matches!(
        tag,
        "area"
            | "base"
            | "br"
            | "col"
            | "embed"
            | "hr"
            | "img"
            | "input"
            | "link"
            | "meta"
            | "source"
            | "track"
            | "wbr"
    )
}

fn escape_text(s: &str, out: &mut String) {
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\u{a0}' => out.push_str("&nbsp;"),
            c => out.push(c),
        }
    }
}

fn escape_attr(s: &str, out: &mut String) {
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '\u{a0}' => out.push_str("&nbsp;"),
            c => out.push(c),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_basic_structure() {
        let dom = Dom::parse(
            "<!doctype html><html lang=en><head><title>T</title></head><body><p class='a b'>Hi <b>there</b></p></body></html>",
        );
        let body = dom.body().unwrap();
        let p = dom.find_first("p").unwrap();
        assert_eq!(dom.parent(p), Some(body));
        assert!(dom.element(p).unwrap().has_class("b"));
        assert_eq!(dom.text_content(p), "Hi there");
        assert_eq!(dom.text_len(p), 7);
        assert_eq!(dom.attr(dom.html_element().unwrap(), "lang"), Some("en"));
    }

    #[test]
    fn detach_and_unwrap() {
        let mut dom = Dom::parse("<div id=x><span>a</span><em>b</em></div>");
        let div = dom.find_first("div").unwrap();
        let span = dom.find_first("span").unwrap();
        dom.unwrap_node(span);
        assert_eq!(dom.inner_html(div), "a<em>b</em>");
        let em = dom.find_first("em").unwrap();
        dom.detach(em);
        assert!(!dom.is_attached(em));
        assert_eq!(dom.inner_html(div), "a");
    }

    #[test]
    fn deep_nesting_is_capped() {
        let depth = 5000;
        let html = format!("{}deep{}", "<div>".repeat(depth), "</div>".repeat(depth));
        let dom = Dom::parse(&html);
        // Compute max depth iteratively.
        let mut max = 0;
        let mut stack = vec![(dom.root, 0usize)];
        while let Some((n, d)) = stack.pop() {
            max = max.max(d);
            for &c in dom.children(n) {
                stack.push((c, d + 1));
            }
        }
        assert!(max <= MAX_DEPTH + 2, "depth {max}");
        assert!(dom.text_content(dom.root).contains("deep"));
    }

    #[test]
    fn serializes_with_escaping() {
        let dom = Dom::parse("<p title='a\"b'>1 &lt; 2 &amp; <br>x</p>");
        let p = dom.find_first("p").unwrap();
        assert_eq!(
            dom.outer_html(p),
            "<p title=\"a&quot;b\">1 &lt; 2 &amp; <br>x</p>"
        );
    }
}
