//! HTML processing pipeline: one parse per page for metadata,
//! links, main-content cleaning and Markdown rendering.

pub mod clean;
pub mod dom;
pub mod markdown;
pub mod meta;
pub mod select;

use clean::{CleanMode, CleanOptions};
use dom::Dom;
pub use meta::PageMetadata;
use url::Url;

/// Minimum `<p>` prose (non-whitespace chars) before the safety net applies.
pub const SAFETY_NET_MIN_PROSE: usize = 2_000;
/// The safety net triggers when less than this fraction of prose survives.
pub const SAFETY_NET_MIN_RETAINED: f64 = 0.35;

/// Options for [`process_html`].
#[derive(Debug, Clone)]
pub struct HtmlOptions {
    pub only_main_content: bool,
    pub include_tags: Vec<String>,
    pub exclude_tags: Vec<String>,
    /// Produce the cleaned HTML (`html` format).
    pub want_html: bool,
    /// Extract `<a href>` links (`links` format or crawling).
    pub want_links: bool,
    /// Render Markdown links as their text, without the target.
    pub plain_links: bool,
}

impl Default for HtmlOptions {
    fn default() -> Self {
        HtmlOptions {
            only_main_content: true,
            include_tags: Vec::new(),
            exclude_tags: Vec::new(),
            want_html: false,
            want_links: false,
            plain_links: false,
        }
    }
}

/// Result of processing one HTML page.
#[derive(Debug, Clone, Default)]
pub struct HtmlOutput {
    pub markdown: String,
    /// With `plain_links`: the Markdown with its links, for the content
    /// heuristics, which count link text.
    pub linked_markdown: Option<String>,
    pub html: Option<String>,
    pub links: Vec<String>,
    pub metadata: PageMetadata,
    pub warnings: Vec<String>,
    /// Whether the prose-preservation safety net replaced the aggressive result.
    pub used_safety_net: bool,
}

/// Runs the full pipeline. CPU-bound: call from a blocking worker.
pub fn process_html(raw: &str, final_url: &Url, opts: &HtmlOptions) -> HtmlOutput {
    let mut warnings = Vec::new();
    let (include, bad_include) = select::parse_all(&opts.include_tags);
    let (exclude, bad_exclude) = select::parse_all(&opts.exclude_tags);
    let bad: Vec<String> = bad_include.into_iter().chain(bad_exclude).collect();
    if !bad.is_empty() {
        warnings.push(format!(
            "Ignored unsupported CSS selectors: {}.",
            bad.join(", ")
        ));
    }

    let mut dom = Dom::parse(raw);
    let base = meta::base_url(&dom, final_url);
    // Read-only extraction before any mutation.
    let metadata = meta::extract_metadata(&dom, &base);
    let links = if opts.want_links {
        meta::extract_links(&dom, &base)
    } else {
        Vec::new()
    };
    let prose_before = clean::prose_chars(&dom);

    let copts = CleanOptions {
        only_main_content: opts.only_main_content,
        include: &include,
        exclude: &exclude,
    };
    let mode = if opts.only_main_content {
        CleanMode::Aggressive
    } else {
        CleanMode::FullPage
    };
    clean::clean(&mut dom, mode, &copts);

    let main_rules = opts.only_main_content && include.is_empty();
    let mut used_safety_net = false;
    if main_rules && prose_before >= SAFETY_NET_MIN_PROSE {
        let prose_after = clean::prose_chars(&dom);
        if (prose_after as f64) < SAFETY_NET_MIN_RETAINED * prose_before as f64 {
            dom = Dom::parse(raw);
            clean::clean(&mut dom, CleanMode::Conservative, &copts);
            used_safety_net = true;
        }
    }
    if main_rules {
        clean::prune_edge_link_blocks(&mut dom);
    }

    let root = dom.content_root();
    let markdown = markdown::render_markdown(&dom, root, &base, false);
    let (markdown, linked_markdown) = if opts.plain_links {
        let plain = markdown::render_markdown(&dom, root, &base, true);
        (plain, Some(markdown))
    } else {
        (markdown, None)
    };
    let html = opts
        .want_html
        .then(|| dom.inner_html(root).trim().to_string());
    HtmlOutput {
        markdown,
        linked_markdown,
        html,
        links,
        metadata,
        warnings,
        used_safety_net,
    }
}

/// Converts an HTML fragment/document to Markdown with no main-content
/// heuristics (used for EPUB chapters).
pub fn html_to_markdown(raw: &str, base: &Url) -> String {
    let opts = HtmlOptions {
        only_main_content: false,
        ..Default::default()
    };
    process_html(raw, base, &opts).markdown
}
