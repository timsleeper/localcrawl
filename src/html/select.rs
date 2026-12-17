//! A small CSS selector engine for `includeTags` / `excludeTags`.
//!
//! Supported: type selectors and `*`, `#id`, `.class`, attribute selectors
//! (`[a]`, `[a=v]`, `[a~=v]`, `[a^=v]`, `[a$=v]`, `[a*=v]`, `[a|=v]`, with an
//! optional ` i` flag), the descendant (whitespace) and child (`>`)
//! combinators, and comma-separated selector lists. Pseudo-classes and
//! sibling combinators are rejected as unsupported.

use super::dom::{Dom, NodeId};

#[derive(Debug, Clone, PartialEq, Eq)]
enum AttrOp {
    Exists,
    Equals,
    Includes,
    Prefix,
    Suffix,
    Substring,
    DashMatch,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AttrSel {
    name: String,
    op: AttrOp,
    value: String,
    case_insensitive: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Compound {
    tag: Option<String>,
    ids: Vec<String>,
    classes: Vec<String>,
    attrs: Vec<AttrSel>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Combinator {
    Descendant,
    Child,
}

/// One complex selector: compounds joined by combinators (`combinators[i]`
/// sits between `compounds[i]` and `compounds[i + 1]`).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Complex {
    compounds: Vec<Compound>,
    combinators: Vec<Combinator>,
}

/// A parsed, comma-separated selector list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selector {
    alternatives: Vec<Complex>,
    source: String,
}

impl Selector {
    /// Parses a selector list.
    pub fn parse(input: &str) -> Result<Selector, String> {
        let source = input.trim().to_string();
        if source.is_empty() {
            return Err("empty selector".into());
        }
        let mut alternatives = Vec::new();
        for part in split_top_level_commas(&source) {
            alternatives.push(parse_complex(part.trim())?);
        }
        Ok(Selector {
            alternatives,
            source,
        })
    }

    pub fn source(&self) -> &str {
        &self.source
    }

    /// Whether an element matches any alternative.
    pub fn matches(&self, dom: &Dom, node: NodeId) -> bool {
        dom.element(node).is_some()
            && self
                .alternatives
                .iter()
                .any(|c| match_complex(dom, node, c, c.compounds.len() - 1))
    }
}

/// Parses a list of selector strings, returning the valid ones and the
/// rejected sources.
pub fn parse_all(inputs: &[String]) -> (Vec<Selector>, Vec<String>) {
    let mut ok = Vec::new();
    let mut bad = Vec::new();
    for s in inputs {
        if s.trim().is_empty() {
            continue;
        }
        match Selector::parse(s) {
            Ok(sel) => ok.push(sel),
            Err(_) => bad.push(s.clone()),
        }
    }
    (ok, bad)
}

fn split_top_level_commas(s: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut start = 0;
    for (i, ch) in s.char_indices() {
        match (quote, ch) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '"') | (None, '\'') => quote = Some(ch),
            (None, '[') => depth += 1,
            (None, ']') => depth -= 1,
            (None, ',') if depth == 0 => {
                parts.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&s[start..]);
    parts
}

fn is_ident_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '-' || c == '_' || !c.is_ascii()
}

struct Parser<'a> {
    chars: Vec<char>,
    pos: usize,
    _src: &'a str,
}

impl<'a> Parser<'a> {
    fn new(src: &'a str) -> Self {
        Parser {
            chars: src.chars().collect(),
            pos: 0,
            _src: src,
        }
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek();
        if c.is_some() {
            self.pos += 1;
        }
        c
    }

    fn skip_ws(&mut self) -> bool {
        let start = self.pos;
        while self.peek().is_some_and(char::is_whitespace) {
            self.pos += 1;
        }
        self.pos > start
    }

    fn ident(&mut self) -> Result<String, String> {
        let mut s = String::new();
        while let Some(c) = self.peek() {
            if c == '\\' {
                self.pos += 1;
                if let Some(e) = self.bump() {
                    s.push(e);
                }
            } else if is_ident_char(c) {
                s.push(c);
                self.pos += 1;
            } else {
                break;
            }
        }
        if s.is_empty() {
            Err(format!("expected identifier at position {}", self.pos))
        } else {
            Ok(s)
        }
    }

    fn attr_value(&mut self) -> Result<String, String> {
        match self.peek() {
            Some(q @ ('"' | '\'')) => {
                self.pos += 1;
                let mut s = String::new();
                loop {
                    match self.bump() {
                        Some(c) if c == q => break,
                        Some('\\') => {
                            if let Some(e) = self.bump() {
                                s.push(e);
                            }
                        }
                        Some(c) => s.push(c),
                        None => return Err("unterminated string".into()),
                    }
                }
                Ok(s)
            }
            _ => self.ident(),
        }
    }

    fn attr(&mut self) -> Result<AttrSel, String> {
        // '[' already consumed
        self.skip_ws();
        let name = self.ident()?.to_ascii_lowercase();
        self.skip_ws();
        let op = match self.peek() {
            Some(']') => {
                self.pos += 1;
                return Ok(AttrSel {
                    name,
                    op: AttrOp::Exists,
                    value: String::new(),
                    case_insensitive: false,
                });
            }
            Some('=') => {
                self.pos += 1;
                AttrOp::Equals
            }
            Some(c @ ('~' | '^' | '$' | '*' | '|')) => {
                self.pos += 1;
                if self.bump() != Some('=') {
                    return Err("expected '=' in attribute selector".into());
                }
                match c {
                    '~' => AttrOp::Includes,
                    '^' => AttrOp::Prefix,
                    '$' => AttrOp::Suffix,
                    '*' => AttrOp::Substring,
                    _ => AttrOp::DashMatch,
                }
            }
            _ => return Err("invalid attribute selector".into()),
        };
        self.skip_ws();
        let value = self.attr_value()?;
        self.skip_ws();
        let mut case_insensitive = false;
        if matches!(self.peek(), Some('i' | 'I')) {
            case_insensitive = true;
            self.pos += 1;
            self.skip_ws();
        } else if matches!(self.peek(), Some('s' | 'S')) {
            self.pos += 1;
            self.skip_ws();
        }
        if self.bump() != Some(']') {
            return Err("expected ']'".into());
        }
        Ok(AttrSel {
            name,
            op,
            value,
            case_insensitive,
        })
    }

    fn compound(&mut self) -> Result<Compound, String> {
        let mut c = Compound::default();
        let mut any = false;
        if self.peek() == Some('*') {
            self.pos += 1;
            any = true;
        } else if self.peek().is_some_and(is_ident_char) {
            c.tag = Some(self.ident()?.to_ascii_lowercase());
            any = true;
        }
        loop {
            match self.peek() {
                Some('#') => {
                    self.pos += 1;
                    c.ids.push(self.ident()?);
                }
                Some('.') => {
                    self.pos += 1;
                    c.classes.push(self.ident()?);
                }
                Some('[') => {
                    self.pos += 1;
                    c.attrs.push(self.attr()?);
                }
                Some(':') => return Err("pseudo-classes are not supported".into()),
                _ => break,
            }
            any = true;
        }
        if any {
            Ok(c)
        } else {
            Err(format!("unexpected character at position {}", self.pos))
        }
    }
}

fn parse_complex(src: &str) -> Result<Complex, String> {
    if src.is_empty() {
        return Err("empty selector".into());
    }
    let mut p = Parser::new(src);
    let mut compounds = vec![p.compound()?];
    let mut combinators = Vec::new();
    loop {
        let had_ws = p.skip_ws();
        match p.peek() {
            None => break,
            Some('>') => {
                p.pos += 1;
                p.skip_ws();
                combinators.push(Combinator::Child);
            }
            Some('+') | Some('~') => return Err("sibling combinators are not supported".into()),
            Some(_) if had_ws => combinators.push(Combinator::Descendant),
            Some(c) => return Err(format!("unexpected '{c}'")),
        }
        compounds.push(p.compound()?);
    }
    Ok(Complex {
        compounds,
        combinators,
    })
}

fn match_compound(dom: &Dom, node: NodeId, c: &Compound) -> bool {
    let Some(el) = dom.element(node) else {
        return false;
    };
    if let Some(t) = &c.tag
        && &el.name != t
    {
        return false;
    }
    for id in &c.ids {
        if el.attr("id") != Some(id.as_str()) {
            return false;
        }
    }
    for class in &c.classes {
        if !el.has_class(class) {
            return false;
        }
    }
    for a in &c.attrs {
        let Some(v) = el.attr(&a.name) else {
            return false;
        };
        let (v, want) = if a.case_insensitive {
            (v.to_lowercase(), a.value.to_lowercase())
        } else {
            (v.to_string(), a.value.clone())
        };
        let ok = match a.op {
            AttrOp::Exists => true,
            AttrOp::Equals => v == want,
            AttrOp::Includes => v.split_ascii_whitespace().any(|t| t == want),
            AttrOp::Prefix => !want.is_empty() && v.starts_with(&want),
            AttrOp::Suffix => !want.is_empty() && v.ends_with(&want),
            AttrOp::Substring => !want.is_empty() && v.contains(&want),
            AttrOp::DashMatch => v == want || v.starts_with(&format!("{want}-")),
        };
        if !ok {
            return false;
        }
    }
    true
}

fn match_complex(dom: &Dom, node: NodeId, c: &Complex, idx: usize) -> bool {
    if !match_compound(dom, node, &c.compounds[idx]) {
        return false;
    }
    if idx == 0 {
        return true;
    }
    match c.combinators[idx - 1] {
        Combinator::Child => dom
            .parent(node)
            .is_some_and(|p| match_complex(dom, p, c, idx - 1)),
        Combinator::Descendant => {
            let mut cur = dom.parent(node);
            while let Some(p) = cur {
                if match_complex(dom, p, c, idx - 1) {
                    return true;
                }
                cur = dom.parent(p);
            }
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn find(dom: &Dom, sel: &str) -> Vec<String> {
        let s = Selector::parse(sel).unwrap();
        dom.descendants(dom.root)
            .into_iter()
            .filter(|&n| s.matches(dom, n))
            .map(|n| dom.text_content(n))
            .collect()
    }

    const HTML: &str = r#"<div id="main" class="content wide">
        <article data-kind="news-item"><p class="lead">A</p><p>B</p></article>
        <aside class="ads"><p>C</p></aside>
        <section><div><p lang="en-US">D</p></div></section>
    </div>"#;

    #[test]
    fn simple_selectors() {
        let dom = Dom::parse(HTML);
        assert_eq!(find(&dom, "p.lead"), vec!["A"]);
        assert_eq!(find(&dom, ".ads p"), vec!["C"]);
        assert_eq!(find(&dom, "#main > article > p"), vec!["A", "B"]);
        assert_eq!(find(&dom, "section > p"), Vec::<String>::new());
        assert_eq!(find(&dom, "section p"), vec!["D"]);
        assert_eq!(find(&dom, "article, aside"), vec!["AB", "C"]);
        assert_eq!(find(&dom, "[data-kind^=news] p"), vec!["A", "B"]);
        assert_eq!(find(&dom, "p[lang|=en]"), vec!["D"]);
        assert_eq!(find(&dom, "div[class~=wide] aside"), vec!["C"]);
        assert_eq!(find(&dom, "[data-kind=\"NEWS-ITEM\" i]").len(), 1);
        assert_eq!(find(&dom, "ARTICLE").len(), 1);
    }

    #[test]
    fn rejects_unsupported() {
        assert!(Selector::parse("p:first-child").is_err());
        assert!(Selector::parse("h1 + p").is_err());
        assert!(Selector::parse("").is_err());
        assert!(Selector::parse("[unterminated").is_err());
        let (ok, bad) = parse_all(&["p".into(), "a:hover".into(), " ".into()]);
        assert_eq!(ok.len(), 1);
        assert_eq!(bad, vec!["a:hover".to_string()]);
    }
}
