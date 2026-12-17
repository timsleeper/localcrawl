//! Main-content extraction and boilerplate cleaning.

use super::dom::{Dom, NodeId};
use super::select::Selector;

/// Non-content elements dropped in every mode.
pub const NON_CONTENT_TAGS: &[&str] = &[
    "script", "style", "noscript", "template", "svg", "head", "iframe", "canvas", "object",
    "embed", "link", "meta", "title", "audio", "video", "source", "track", "map", "area",
];

/// Semantic page chrome dropped when `onlyMainContent` is set.
const CHROME_TAGS: &[&str] = &["nav", "footer", "aside", "header"];
const CHROME_ROLES: &[&str] = &["navigation", "banner", "contentinfo", "complementary"];

/// Consent-management markers matched (as substrings) against id/class.
const CONSENT_MARKERS: &[&str] = &[
    "onetrust",
    "cookiebot",
    "cookie-banner",
    "cookie_banner",
    "cookiebanner",
    "cookie-consent",
    "cookie_consent",
    "cookieconsent",
    "cookie-notice",
    "cookie_notice",
    "cookienotice",
    "consent-banner",
    "consent_banner",
    "gdpr",
    "cookie-bar",
    "cookie_bar",
    "cookiebar",
    "cookielaw",
    "cookie-law",
    "cookie-policy-banner",
    "cookie-popup",
    "cookie-modal",
    "cookies-banner",
    "cookie-message",
    "cookie-wall",
    "cookiewall",
    "cc-window",
    "cc-banner",
    "truste",
    "qc-cmp",
    "didomi",
    "usercentrics",
    "cmp-container",
    "cmp-banner",
    "consent-manager",
    "privacy-banner",
    "osano",
];

/// Whole words (from class/id split on `-`/`_`) marking boilerplate widgets.
const BOILERPLATE_WORDS: &[&str] = &[
    "sidebar",
    "breadcrumb",
    "breadcrumbs",
    "share",
    "sharing",
    "sharebar",
    "social",
    "socials",
    "comments",
    "comment",
    "disqus",
    "advert",
    "advertisement",
    "advertising",
    "ads",
    "ad",
    "adsense",
    "adslot",
    "sponsored",
    "widget",
    "widgets",
    "promo",
];

/// Substrings marking boilerplate even inside compound class names.
const BOILERPLATE_SUBSTRINGS: &[&str] = &[
    "sidebar",
    "breadcrumb",
    "disqus",
    "adsbygoogle",
    "ad-slot",
    "adslot",
    "share-buttons",
    "social-share",
    "sharedaddy",
    "addthis",
    "sr-only",
    "screen-reader-text",
    "visually-hidden",
    "visuallyhidden",
    "skip-link",
    "skip-to-content",
];

/// Layout-modifier prefixes that describe a page, not a widget (`has-sidebar`).
const MODIFIER_PREFIXES: &[&str] = &["has-", "with-", "no-", "show-", "hide-", "is-"];

const PROTECTED_TAGS: &[&str] = &["html", "body", "main", "article"];

/// Options controlling cleaning.
#[derive(Debug, Clone, Copy)]
pub struct CleanOptions<'a> {
    pub only_main_content: bool,
    pub include: &'a [Selector],
    pub exclude: &'a [Selector],
}

/// Which rule set to apply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CleanMode {
    /// Full rule set (`onlyMainContent: true`).
    Aggressive,
    /// Semantic furniture only (prose-preservation safety net).
    Conservative,
    /// Keep page chrome (`onlyMainContent: false`).
    FullPage,
}

/// Total non-whitespace characters inside attached `<p>` elements.
pub fn prose_chars(dom: &Dom) -> usize {
    dom.find_all(dom.root, "p")
        .into_iter()
        .map(|p| dom.text_len(p))
        .sum()
}

/// Removes every element (not under an already-removed element) for which
/// `pred` holds. Returns the number of removed subtrees.
fn remove_where(dom: &mut Dom, root: NodeId, pred: impl Fn(&Dom, NodeId) -> bool) -> usize {
    let mut doomed = Vec::new();
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        for &c in dom.children(n).iter().rev() {
            if dom.element(c).is_some() && pred(dom, c) {
                doomed.push(c);
            } else {
                stack.push(c);
            }
        }
    }
    let count = doomed.len();
    for n in doomed {
        dom.detach(n);
    }
    count
}

fn is_protected(dom: &Dom, n: NodeId) -> bool {
    dom.tag(n).is_some_and(|t| PROTECTED_TAGS.contains(&t))
}

fn is_hidden(dom: &Dom, n: NodeId) -> bool {
    let Some(el) = dom.element(n) else {
        return false;
    };
    if matches!(el.name.as_str(), "html" | "body") {
        return false;
    }
    if el.attr("hidden").is_some() {
        return true;
    }
    if el
        .attr("aria-hidden")
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("true"))
    {
        return true;
    }
    if let Some(style) = el.attr("style") {
        let compact: String = style
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect::<String>()
            .to_ascii_lowercase();
        if compact.contains("display:none") || compact.contains("visibility:hidden") {
            return true;
        }
    }
    false
}

fn role(dom: &Dom, n: NodeId) -> Option<String> {
    dom.attr(n, "role").map(|r| r.trim().to_ascii_lowercase())
}

fn is_chrome(dom: &Dom, n: NodeId) -> bool {
    if matches!(dom.tag(n), Some("html" | "body")) {
        return false;
    }
    if dom.tag(n).is_some_and(|t| CHROME_TAGS.contains(&t)) {
        return true;
    }
    role(dom, n).is_some_and(|r| CHROME_ROLES.contains(&r.as_str()))
}

fn id_class_haystack(dom: &Dom, n: NodeId) -> String {
    let el = match dom.element(n) {
        Some(e) => e,
        None => return String::new(),
    };
    format!(
        "{} {}",
        el.attr("id").unwrap_or(""),
        el.attr("class").unwrap_or("")
    )
    .to_ascii_lowercase()
}

fn is_consent_banner(dom: &Dom, n: NodeId) -> bool {
    if is_protected(dom, n) {
        return false;
    }
    let hay = id_class_haystack(dom, n);
    if !CONSENT_MARKERS.iter().any(|m| hay.contains(m)) {
        return false;
    }
    dom.text_len(n) < 2_500
        && !dom.has_descendant_tag(n, &["h1", "article", "main", "table", "pre"])
}

fn is_small_form(dom: &Dom, n: NodeId) -> bool {
    if !dom.is_tag(n, "form") {
        return false;
    }
    if dom.text_len(n) >= 500 {
        return false;
    }
    if !dom.has_descendant_tag(n, &["input", "select", "textarea", "button"]) {
        return false;
    }
    if dom.has_descendant_tag(n, &["h1", "h2", "article", "main", "table", "pre"]) {
        return false;
    }
    dom.find_all(n, "p").len() < 3
}

fn token_is_boilerplate(token: &str) -> bool {
    let t = token.to_ascii_lowercase();
    if MODIFIER_PREFIXES.iter().any(|p| t.starts_with(p)) {
        return false;
    }
    if BOILERPLATE_SUBSTRINGS.iter().any(|s| t.contains(s)) {
        return true;
    }
    t.split(['-', '_']).any(|w| BOILERPLATE_WORDS.contains(&w))
}

fn is_boilerplate_widget(dom: &Dom, n: NodeId) -> bool {
    let Some(el) = dom.element(n) else {
        return false;
    };
    if PROTECTED_TAGS.contains(&el.name.as_str()) {
        return false;
    }
    let mut hit = el.classes().any(token_is_boilerplate);
    if !hit && let Some(id) = el.attr("id") {
        hit = token_is_boilerplate(id.trim());
    }
    if !hit {
        return false;
    }
    // Never discard something that obviously carries the main content.
    !dom.has_descendant_tag(n, &["main", "article", "h1"])
}

/// Unwraps `<header>` elements inside `article`/`main`/`[role=main]` that
/// carry a title (`h1`–`h3`) and no navigation, so titles survive chrome stripping.
fn preserve_content_headers(dom: &mut Dom, root: NodeId) {
    let headers = dom.find_all(root, "header");
    for h in headers {
        let in_content = dom
            .ancestor_where(h, |p| {
                matches!(dom.tag(p), Some("article" | "main"))
                    || role(dom, p).as_deref() == Some("main")
            })
            .is_some();
        if !in_content || !dom.has_descendant_tag(h, &["h1", "h2", "h3"]) {
            continue;
        }
        let has_nav = dom
            .descendants(h)
            .into_iter()
            .any(|d| dom.is_tag(d, "nav") || role(dom, d).as_deref() == Some("navigation"));
        if !has_nav {
            dom.unwrap_node(h);
        }
    }
}

/// Keeps only the top-most subtrees matching `include` inside the content root.
fn apply_include(dom: &mut Dom, include: &[Selector]) {
    let root = dom.content_root();
    let mut matched = Vec::new();
    let mut stack: Vec<NodeId> = dom.children(root).iter().rev().copied().collect();
    while let Some(n) = stack.pop() {
        if include.iter().any(|s| s.matches(dom, n)) {
            matched.push(n);
            continue;
        }
        for &c in dom.children(n).iter().rev() {
            stack.push(c);
        }
    }
    for c in dom.children(root).to_vec() {
        dom.detach(c);
    }
    for m in matched {
        dom.append_child(root, m);
    }
}

fn apply_exclude(dom: &mut Dom, exclude: &[Selector]) {
    if exclude.is_empty() {
        return;
    }
    let root = dom.root;
    remove_where(dom, root, |d, n| exclude.iter().any(|s| s.matches(d, n)));
}

/// Cleans the DOM in place according to `mode`.
pub fn clean(dom: &mut Dom, mode: CleanMode, opts: &CleanOptions<'_>) {
    let root = dom.root;
    remove_where(dom, root, |d, n| {
        d.tag(n).is_some_and(|t| NON_CONTENT_TAGS.contains(&t))
    });

    if !opts.include.is_empty() {
        apply_include(dom, opts.include);
        apply_exclude(dom, opts.exclude);
        return;
    }

    match mode {
        CleanMode::FullPage => {}
        CleanMode::Aggressive => {
            remove_where(dom, root, is_hidden);
            preserve_content_headers(dom, root);
            remove_where(dom, root, is_chrome);
            remove_where(dom, root, is_boilerplate_widget);
            remove_where(dom, root, is_consent_banner);
            remove_where(dom, root, is_small_form);
        }
        CleanMode::Conservative => {
            preserve_content_headers(dom, root);
            remove_where(dom, root, is_chrome);
            remove_where(dom, root, is_consent_banner);
            remove_where(dom, root, is_small_form);
        }
    }
    apply_exclude(dom, opts.exclude);
}

// ---------------------------------------------------------------------------
// Edge link-block pruning
// ---------------------------------------------------------------------------

const PROSE_ANCHOR_TAGS: &[&str] = &["p", "blockquote", "pre", "dd"];
const EDGE_BLOCK_TAGS: &[&str] = &[
    "div", "section", "ul", "ol", "dl", "p", "table", "tbody", "tr", "menu", "center", "nav",
    "header", "footer", "aside", "li", "small", "address",
];
const HEADING_TAGS: &[&str] = &["h1", "h2", "h3", "h4", "h5", "h6"];
const NAV_ROW_FORBIDDEN: &[&str] = &[
    "h1", "h2", "h3", "h4", "h5", "h6", "img", "picture", "video", "audio", "figure", "svg",
    "iframe", "pre", "code", "form", "input", "select", "textarea", "button",
];

/// Non-whitespace characters not inside `<a>` descendants.
fn non_link_chars(dom: &Dom, n: NodeId) -> usize {
    let mut count = 0;
    let mut stack = vec![n];
    while let Some(cur) = stack.pop() {
        if let Some(t) = dom.text(cur) {
            count += t.chars().filter(|c| !c.is_whitespace()).count();
            continue;
        }
        if cur != n && dom.is_tag(cur, "a") {
            continue;
        }
        stack.extend(dom.children(cur).iter().copied());
    }
    count
}

fn link_stats(dom: &Dom, n: NodeId) -> (usize, usize) {
    // The HTML parser never nests <a> inside <a>, so link texts don't overlap.
    let links = dom.find_all(n, "a");
    let chars = links.iter().map(|&a| dom.text_len(a)).sum();
    (links.len(), chars)
}

fn is_nav_row(dom: &Dom, n: NodeId) -> bool {
    let (links, link_chars) = link_stats(dom, n);
    if links < 3 {
        return false;
    }
    let total = dom.text_len(n);
    if total == 0 || total > 500 {
        return false;
    }
    if (link_chars as f64) < 0.8 * total as f64 {
        return false;
    }
    if link_chars / links > 30 {
        return false;
    }
    !dom.has_descendant_tag(n, NAV_ROW_FORBIDDEN)
}

fn is_copyright_footer(dom: &Dom, n: NodeId) -> bool {
    if dom.text_len(n) > 200 {
        return false;
    }
    let (links, _) = link_stats(dom, n);
    if links > 6 {
        return false;
    }
    let text = dom.text_content(n).to_lowercase();
    text.contains('\u{a9}') || text.contains("all rights reserved") || text.contains("(c) 20")
}

fn preceded_by_heading(dom: &Dom, n: NodeId) -> bool {
    dom.prev_sibling_is_adjacent_element(n)
        .and_then(|p| dom.tag(p))
        .is_some_and(|t| HEADING_TAGS.contains(&t))
}

/// Removes navigation link rows before the first / after the last prose
/// anchor and trailing copyright lines, leaving link-hub pages untouched.
pub fn prune_edge_link_blocks(dom: &mut Dom) {
    let root = dom.content_root();
    // Pre-order spans: span[n] = (enter index, last descendant index).
    let mut span = vec![(usize::MAX, usize::MAX); dom.nodes.len()];
    let mut order = Vec::new();
    {
        enum Step {
            Enter(NodeId),
            Exit(NodeId),
        }
        let mut stack = vec![Step::Enter(root)];
        let mut counter = 0usize;
        while let Some(s) = stack.pop() {
            match s {
                Step::Enter(n) => {
                    span[n].0 = counter;
                    counter += 1;
                    order.push(n);
                    stack.push(Step::Exit(n));
                    for &c in dom.children(n).iter().rev() {
                        stack.push(Step::Enter(c));
                    }
                }
                Step::Exit(n) => span[n].1 = counter.saturating_sub(1),
            }
        }
    }

    let anchors: Vec<(NodeId, usize)> = order
        .iter()
        .copied()
        .filter(|&n| dom.tag(n).is_some_and(|t| PROSE_ANCHOR_TAGS.contains(&t)))
        .map(|n| (n, non_link_chars(dom, n)))
        .filter(|&(_, c)| c >= 60)
        .collect();
    let total: usize = anchors.iter().map(|&(_, c)| c).sum();
    if anchors.len() < 2 || total < 500 {
        return;
    }
    let first_start = anchors.iter().map(|&(n, _)| span[n].0).min().unwrap_or(0);
    let last_end = anchors.iter().map(|&(n, _)| span[n].1).max().unwrap_or(0);

    let mut doomed = Vec::new();
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        for &c in dom.children(n) {
            if dom.element(c).is_none() {
                continue;
            }
            let (s, e) = span[c];
            let before = e < first_start;
            let after = s > last_end;
            if before || after {
                if preceded_by_heading(dom, c) {
                    continue;
                }
                let is_block = dom.tag(c).is_some_and(|t| EDGE_BLOCK_TAGS.contains(&t));
                if is_block && (is_nav_row(dom, c) || (after && is_copyright_footer(dom, c))) {
                    doomed.push(c);
                    continue;
                }
                if is_block {
                    stack.push(c);
                }
            } else if s < first_start || e > last_end {
                // Straddles an edge: look inside for edge blocks.
                stack.push(c);
            }
        }
    }
    for n in doomed {
        dom.detach(n);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cleaned(html: &str, mode: CleanMode) -> Dom {
        let mut dom = Dom::parse(html);
        clean(
            &mut dom,
            mode,
            &CleanOptions {
                only_main_content: mode != CleanMode::FullPage,
                include: &[],
                exclude: &[],
            },
        );
        dom
    }

    fn body_text(dom: &Dom) -> String {
        dom.text_content(dom.content_root())
    }

    #[test]
    fn boilerplate_tokens() {
        assert!(token_is_boilerplate("sidebar-left"));
        assert!(token_is_boilerplate("post-comments"));
        assert!(token_is_boilerplate("ad-slot"));
        assert!(token_is_boilerplate("share"));
        assert!(!token_is_boilerplate("has-sidebar"));
        assert!(!token_is_boilerplate("download"));
        assert!(!token_is_boilerplate("shadow"));
        assert!(!token_is_boilerplate("header"));
        assert!(!token_is_boilerplate("related-posts"));
    }

    #[test]
    fn hidden_and_non_content_removed() {
        let dom = cleaned(
            r#"<body><script>x()</script><div hidden>H1</div><div aria-hidden="true">H2</div>
            <div style="display: none">H3</div><p>Visible</p></body>"#,
            CleanMode::Aggressive,
        );
        assert_eq!(body_text(&dom).trim(), "Visible");
    }

    #[test]
    fn full_page_keeps_chrome() {
        let dom = cleaned(
            "<body><nav>Menu</nav><p>Body</p><footer>Foot</footer></body>",
            CleanMode::FullPage,
        );
        let t = body_text(&dom);
        assert!(t.contains("Menu") && t.contains("Foot"));
    }

    #[test]
    fn consent_rules_respect_content() {
        let dom = cleaned(
            r#"<body><div id="onetrust-banner">We use cookies <button>Accept</button></div>
            <div class="cookie-consent"><h1>Real Article</h1><p>Text</p></div></body>"#,
            CleanMode::Aggressive,
        );
        let t = body_text(&dom);
        assert!(!t.contains("We use cookies"));
        assert!(t.contains("Real Article"));
    }
}
