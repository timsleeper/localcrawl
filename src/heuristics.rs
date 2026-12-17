//! Browser-fallback heuristics: visible-text measurement,
//! JavaScript-shell detection, navigation-only SSR shells and bot challenges.
//! All functions are pure so they can be unit-tested offline.

use regex::Regex;
use std::sync::LazyLock;

/// Raw HTML prefix inspected by the heuristics.
pub const HTML_SCAN_BYTES: usize = 200 * 1024;
/// Pages with at least this much visible text never count as JS shells.
pub const JS_SHELL_MAX_VISIBLE: usize = 1_500;
/// Minimum visible chars a challenge re-render must exceed.
pub const CHALLENGE_MIN_VISIBLE: usize = 200;
/// Browser results for JS shells must keep this fraction of plain content.
pub const RENDER_QUALITY_RATIO: f64 = 0.80;

static IMAGE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"!\[([^\]\n]*)\]\([^)\n]*\)").expect("valid image regex"));
static LINK_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\[([^\]\n]*)\]\([^)\n]*\)").expect("valid link regex"));

/// Visible-character statistics of rendered Markdown.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VisibleStats {
    /// Non-whitespace characters with link/image URLs removed.
    pub visible: usize,
    /// Non-whitespace characters inside link labels.
    pub link_label: usize,
}

fn non_ws(s: &str) -> usize {
    s.chars().filter(|c| !c.is_whitespace()).count()
}

/// Measures visible text: `[label](url)` counts only `label`, images only `alt`.
pub fn visible_stats(markdown: &str) -> VisibleStats {
    let no_images = IMAGE_RE.replace_all(markdown, "$1");
    let link_label = LINK_RE
        .captures_iter(&no_images)
        .map(|c| non_ws(&c[1]))
        .sum();
    let text = LINK_RE.replace_all(&no_images, "$1");
    VisibleStats {
        visible: non_ws(&text),
        link_label,
    }
}

/// Lowercased prefix of the raw HTML (on a char boundary).
pub fn html_prefix_lower(raw: &str) -> String {
    let mut end = raw.len().min(HTML_SCAN_BYTES);
    while !raw.is_char_boundary(end) {
        end -= 1;
    }
    raw[..end].to_ascii_lowercase()
}

const JS_REQUIRED_PHRASES: &[&str] = &[
    "enable javascript",
    "requires javascript",
    "javascript is disabled",
    "javascript is required",
    "need to enable javascript",
];

const SPA_MARKER_IDS: &[&str] = &[
    "root",
    "app",
    "__next",
    "__nuxt",
    "svelte",
    "___gatsby",
    "q-app",
    "elm",
];

const SPA_MARKER_TOKENS: &[&str] = &[
    "data-reactroot",
    "ng-app",
    "ng-view",
    "ng-version",
    "<app-root",
];

/// Whether lowercased HTML contains a common SPA/SSR framework mount marker.
pub fn has_spa_marker(lower_html: &str) -> bool {
    if SPA_MARKER_TOKENS.iter().any(|t| lower_html.contains(t)) {
        return true;
    }
    SPA_MARKER_IDS.iter().any(|id| {
        lower_html.contains(&format!("id=\"{id}\""))
            || lower_html.contains(&format!("id='{id}'"))
            || lower_html.contains(&format!("id={id}>"))
            || lower_html.contains(&format!("id={id} "))
    })
}

/// JavaScript-shell classification for a 2xx/3xx HTML response.
pub fn needs_javascript(status: u16, raw_html: &str, visible: usize) -> bool {
    if !(200..400).contains(&status) {
        return false;
    }
    let lower = html_prefix_lower(raw_html);
    if !lower.contains("<script") || visible >= JS_SHELL_MAX_VISIBLE {
        return false;
    }
    let raw_len = raw_html.len().max(1) as f64;
    let ratio = visible as f64 / raw_len;
    JS_REQUIRED_PHRASES.iter().any(|p| lower.contains(p))
        || has_spa_marker(&lower)
        || (raw_html.len() > 20_000 && ratio < 0.01)
        || (visible < 300 && (visible < 60 || ratio < 0.03))
}

/// Navigation-only SSR shell: framework marker, 1,500–12,000 visible chars
/// and more than 60% of them inside link labels.
pub fn is_nav_only_shell(raw_html: &str, stats: VisibleStats) -> bool {
    if !(JS_SHELL_MAX_VISIBLE..12_000).contains(&stats.visible) {
        return false;
    }
    if (stats.link_label as f64) <= 0.6 * stats.visible as f64 {
        return false;
    }
    has_spa_marker(&html_prefix_lower(raw_html))
}

const CHALLENGE_PHRASES: &[&str] = &[
    "just a moment...",
    "checking your browser",
    "verify you are human",
    "verifying you are human",
    "verify that you are human",
    "enable javascript and cookies to continue",
    "attention required! | cloudflare",
    "please verify you are a human",
    "ddos protection by",
    "checking if the site connection is secure",
    "press & hold to confirm you are",
    "please complete the security check",
    "are you a robot",
];

const CHALLENGE_HTML_MARKERS: &[&str] = &[
    "cf-browser-verification",
    "cf_chl_opt",
    "__cf_chl_",
    "cf-challenge-running",
    "captcha-delivery.com",
    "px-captcha",
    "_incapsula_resource",
];

/// Whether a page looks like a browser-verification interstitial.
pub fn looks_like_bot_challenge(title: Option<&str>, markdown: &str, raw_html: &str) -> bool {
    let title = title.unwrap_or("").to_lowercase();
    let mut end = markdown.len().min(3_000);
    while !markdown.is_char_boundary(end) {
        end -= 1;
    }
    let md_head = markdown[..end].to_lowercase();
    if CHALLENGE_PHRASES
        .iter()
        .any(|p| title.contains(p) || md_head.contains(p))
    {
        return true;
    }
    if visible_stats(markdown).visible < JS_SHELL_MAX_VISIBLE {
        let lower = html_prefix_lower(raw_html);
        return CHALLENGE_HTML_MARKERS.iter().any(|m| lower.contains(m));
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filler(n: usize) -> String {
        "lorem ipsum dolor sit amet ".repeat(n / 27 + 1)[..n].to_string()
    }

    #[test]
    fn visible_stats_ignore_urls() {
        let s = visible_stats("Hi [ab](https://very.long/url) ![img](x.png) [![c](i)](h)");
        assert_eq!(s.visible, "Hiabimgc".len());
        assert_eq!(s.link_label, 3);
    }

    #[test]
    fn empty_framework_mounts_trigger_browser() {
        for html in [
            r#"<html><head><script src="/main.js"></script></head><body><div id="root"></div></body></html>"#,
            r#"<html><body><div id="__next"></div><script id="__NEXT_DATA__">{}</script></body></html>"#,
            r#"<html><body><div id="__nuxt"></div><script src=x.js></script></body></html>"#,
            r#"<html><body><app-root></app-root><script src="runtime.js"></script></body></html>"#,
            r#"<html><body><div id="svelte"></div><script type=module src=a.js></script></body></html>"#,
            r#"<html><body><div ng-app="x"></div><script></script></body></html>"#,
        ] {
            assert!(needs_javascript(200, html, 0), "{html}");
        }
    }

    #[test]
    fn javascript_required_message_triggers() {
        let html = "<html><body><noscript>You need to enable JavaScript to run this app.</noscript><script src=x></script><p>Loading application shell, please wait for the interactive experience to start properly here.</p></body></html>";
        assert!(needs_javascript(200, html, 120));
    }

    #[test]
    fn static_pages_do_not_trigger() {
        let text = filler(400);
        let html = format!("<html><body><h1>Static</h1><p>{text}</p></body></html>");
        assert!(!needs_javascript(200, &html, 340));
        let with_analytics = format!(
            "<html><head><script async src=\"https://analytics.example/a.js\"></script></head><body><h1>Static</h1><p>{text}</p></body></html>"
        );
        assert!(!needs_javascript(200, &with_analytics, 340));
        // Short but reasonably dense page with an analytics snippet.
        let short = "<html><head><script>window.dataLayer=[];</script></head><body><p>Contact us at the office, open from nine to five on weekdays; closed on public holidays.</p></body></html>";
        assert!(!needs_javascript(200, short, 75));
        // Errors are never JS shells.
        assert!(!needs_javascript(
            404,
            r#"<div id="root"></div><script></script>"#,
            0
        ));
        // Plenty of content is never a shell.
        assert!(!needs_javascript(
            200,
            r#"<div id="root"></div><script></script>"#,
            5_000
        ));
    }

    #[test]
    fn payload_heavy_pages_trigger() {
        let html = format!(
            "<html><body><script>window.__DATA__={}</script><p>tiny</p></body></html>",
            "x".repeat(30_000)
        );
        assert!(needs_javascript(200, &html, 100));
    }

    #[test]
    fn nav_only_ssr_shell() {
        let html = r#"<html><body><div id="__next"><nav>...</nav></div><script src=a.js></script></body></html>"#;
        let navvy = VisibleStats {
            visible: 3_000,
            link_label: 2_400,
        };
        assert!(is_nav_only_shell(html, navvy));
        let prosey = VisibleStats {
            visible: 3_000,
            link_label: 900,
        };
        assert!(!is_nav_only_shell(html, prosey));
        let no_marker = "<html><body><nav>...</nav></body></html>";
        assert!(!is_nav_only_shell(no_marker, navvy));
        let big = VisibleStats {
            visible: 20_000,
            link_label: 19_000,
        };
        assert!(!is_nav_only_shell(html, big));
    }

    #[test]
    fn bot_challenges() {
        assert!(looks_like_bot_challenge(
            Some("Just a moment..."),
            "",
            "<html></html>"
        ));
        assert!(looks_like_bot_challenge(
            None,
            "Checking your browser before accessing example.com",
            ""
        ));
        assert!(looks_like_bot_challenge(
            None,
            "",
            "<script>window._cf_chl_opt={}</script>"
        ));
        assert!(!looks_like_bot_challenge(
            Some("Welcome"),
            &filler(3000),
            "<script>window._cf_chl_opt={}</script>"
        ));
        assert!(!looks_like_bot_challenge(
            Some("Docs"),
            "Normal page",
            "<p>x</p>"
        ));
    }
}
