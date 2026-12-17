//! HTML cleaning & Markdown conversion acceptance tests.

use localcrawl::html::{HtmlOptions, process_html};
use url::Url;

fn base() -> Url {
    Url::parse("https://example.com/blog/post").unwrap()
}

fn main_md(html: &str) -> String {
    process_html(html, &base(), &HtmlOptions::default()).markdown
}

fn prose(seed: &str, words: usize) -> String {
    (0..words)
        .map(|i| format!("{seed}{i}"))
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
fn article_header_kept_site_header_stripped() {
    let html = r#"<html><body>
        <header><nav><a href="/">Home</a> <a href="/about">About</a></nav><div class="logo">SiteName</div></header>
        <main><article>
          <header><h1>Article Title</h1><p class="byline">By Jane Doe</p></header>
          <p>The body of the article is here.</p>
        </article></main>
        <footer>Footer stuff</footer>
    </body></html>"#;
    let md = main_md(html);
    assert!(md.starts_with("# Article Title"), "{md}");
    assert!(md.contains("By Jane Doe"), "{md}");
    assert!(md.contains("The body of the article"), "{md}");
    for gone in ["Home", "About", "SiteName", "Footer stuff"] {
        assert!(!md.contains(gone), "{gone} should be stripped: {md}");
    }
}

#[test]
fn header_with_nav_inside_article_is_not_preserved() {
    let html = r#"<article><header><h2>Section</h2><nav><a href="/a">A</a></nav></header><p>Text body.</p></article>"#;
    let md = main_md(html);
    assert!(!md.contains("Section"), "{md}");
    assert!(md.contains("Text body."));
}

#[test]
fn consent_banners_and_small_forms_stripped_but_real_content_kept() {
    let article = prose("word", 40);
    let html = format!(
        r#"<body>
        <div id="onetrust-consent-sdk">We use cookies to improve your experience. <button>Accept all</button></div>
        <div class="cookie-notice">Cookies help us. <a href="/privacy">Learn more</a></div>
        <form class="signup"><p>Subscribe to our newsletter</p><input type="email"><button>Sign up</button></form>
        <form id="aspnetForm"><article><h1>Form Wrapped Article</h1><p>{article}</p></article></form>
        <div class="gdpr-wrapper"><article><h1>Consent Wrapped Article</h1><p>{article}</p></article></div>
        </body>"#
    );
    let md = main_md(&html);
    assert!(!md.contains("We use cookies"), "{md}");
    assert!(!md.contains("Cookies help us"), "{md}");
    assert!(!md.contains("Subscribe to our newsletter"), "{md}");
    assert!(md.contains("# Form Wrapped Article"), "{md}");
    assert!(md.contains("# Consent Wrapped Article"), "{md}");
}

#[test]
fn prose_safety_net_recovers_misclassified_content() {
    // The real article lives in a `.widget` wrapper, which the aggressive
    // class rules strip; > 65% of prose would be lost.
    let paras: String = (0..6)
        .map(|i| format!("<p>{}</p>", prose(&format!("p{i}w"), 90)))
        .collect();
    let html = format!(
        r#"<body><nav><a href="/">Home</a></nav>
        <div class="widget"><h2>Misnamed Story</h2>{paras}</div>
        <p>Short intro outside.</p>
        <footer>footer</footer></body>"#
    );
    let out = process_html(&html, &base(), &HtmlOptions::default());
    assert!(out.used_safety_net);
    assert!(out.markdown.contains("Misnamed Story"), "{}", out.markdown);
    assert!(out.markdown.contains("p5w89"), "{}", out.markdown);
    // Conservative rules still strip semantic furniture.
    assert!(!out.markdown.contains("Home"));
    assert!(!out.markdown.contains("footer"));
}

#[test]
fn safety_net_not_used_when_prose_survives() {
    let paras: String = (0..6)
        .map(|i| format!("<p>{}</p>", prose(&format!("p{i}w"), 60)))
        .collect();
    let html = format!(
        r#"<body><div class="sidebar"><p>side note</p></div><article>{paras}</article></body>"#
    );
    let out = process_html(&html, &base(), &HtmlOptions::default());
    assert!(!out.used_safety_net);
    assert!(!out.markdown.contains("side note"));
}

fn edge_page() -> String {
    let p1 = prose("alpha", 30);
    let p2 = prose("beta", 30);
    let p3 = prose("gamma", 30);
    format!(
        r#"<body>
        <div class="topbar"><a href="/">Home</a> <a href="/docs">Docs</a> <a href="/blog">Blog</a> <a href="/about">About</a></div>
        <div class="content">
          <h1>Post Title</h1>
          <p>{p1}</p>
          <ul><li><a href="/x">In-article one</a></li><li><a href="/y">In-article two</a></li><li><a href="/z">In-article three</a></li></ul>
          <p>{p2}</p>
          <p>{p3}</p>
          <h2>See also</h2>
          <ul><li><a href="/a">Alpha</a></li><li><a href="/b">Beta</a></li><li><a href="/c">Gamma</a></li></ul>
          <div class="related-stories">
            <a href="/r1">Why the new compiler release changes everything for you</a>
            <a href="/r2">An in-depth look at memory allocators in practice</a>
            <a href="/r3">Ten things you did not know about async runtimes</a>
          </div>
        </div>
        <div class="bottom-links"><a href="/terms">Terms</a> | <a href="/privacy">Privacy</a> | <a href="/contact">Contact</a></div>
        <div class="legal">&copy; 2024 Example Corp. All rights reserved. <a href="/imprint">Imprint</a></div>
        </body>"#
    )
}

#[test]
fn edge_link_block_pruning() {
    let md = main_md(&edge_page());
    // Removed: top nav row, bottom link row, copyright line.
    for gone in [
        "[Home]",
        "[Docs]",
        "[Terms]",
        "[Privacy]",
        "All rights reserved",
        "Imprint",
    ] {
        assert!(!md.contains(gone), "{gone} should be pruned:\n{md}");
    }
    // Kept: in-article list, heading-led "See also" list, related headlines.
    for kept in [
        "In-article two",
        "## See also",
        "[Beta](https://example.com/b)",
        "Why the new compiler release",
        "# Post Title",
    ] {
        assert!(md.contains(kept), "{kept} should be kept:\n{md}");
    }
}

#[test]
fn link_hub_pages_are_untouched() {
    let links: String = (0..12)
        .map(|i| format!("<li><a href=\"/c/{i}\">Cat {i}</a></li>"))
        .collect();
    let html = format!(
        "<body><div class=\"top\"><a href=\"/\">Home</a> <a href=\"/a\">A</a> <a href=\"/b\">B</a></div><h1>Directory</h1><ul>{links}</ul></body>"
    );
    let md = main_md(&html);
    assert!(md.contains("[Home](https://example.com/)"), "{md}");
    assert!(md.contains("[Cat 11](https://example.com/c/11)"), "{md}");
}

#[test]
fn rich_conversion() {
    let html = r##"<html><head><title>Doc</title></head><body><main>
        <h2>Install <a class="headerlink" href="#install">¶</a></h2>
        <div class="highlight-python"><div class="highlight"><pre><span></span>def f():
    return 1
</pre></div></div>
        <table><thead><tr><th>Key</th><th>Value</th></tr></thead>
          <tbody><tr><td>a</td><td>1</td></tr><tr><td>b</td><td>2</td></tr></tbody></table>
        <table><tr><td>Layout cell only</td></tr></table>
        <p><img src="data:image/gif;base64,R0lGODlhAQABAAAAACw="> <img src="/img/x.png" alt="X"></p>
        <p><a href="../other">Other</a> and <a href="../other">again</a> and <a href="https://ext.example/">ext</a></p>
    </main></body></html>"##;
    let opts = HtmlOptions {
        want_links: true,
        want_html: true,
        ..Default::default()
    };
    let out = process_html(html, &base(), &opts);
    let md = &out.markdown;
    assert!(md.contains("## Install\n"), "{md}");
    assert!(
        md.contains("```python\ndef f():\n    return 1\n```"),
        "{md}"
    );
    assert!(
        md.contains("| Key | Value |\n| --- | --- |\n| a | 1 |\n| b | 2 |"),
        "{md}"
    );
    assert!(
        md.contains("Layout cell only") && !md.contains("| Layout"),
        "{md}"
    );
    assert!(!md.contains("data:image"), "{md}");
    assert!(md.contains("![X](https://example.com/img/x.png)"), "{md}");
    assert!(md.contains("[Other](https://example.com/other)"), "{md}");
    // Fragment-only permalinks are skipped; duplicates collapse.
    assert_eq!(
        out.links,
        vec![
            "https://example.com/other".to_string(),
            "https://ext.example/".to_string(),
        ]
    );
    assert_eq!(out.metadata.title.as_deref(), Some("Doc"));
    let cleaned = out.html.unwrap();
    assert!(
        cleaned.contains("<table>") && !cleaned.contains("<title>"),
        "{cleaned}"
    );
}

#[test]
fn include_and_exclude_tags() {
    let html = r#"<body><nav>Menu</nav><article><h1>Keep</h1><div class="ads">Buy now</div><p>Text</p></article><aside>Side</aside></body>"#;
    let opts = HtmlOptions {
        include_tags: vec!["article".into()],
        exclude_tags: vec![".ads".into()],
        ..Default::default()
    };
    let md = process_html(html, &base(), &opts).markdown;
    assert_eq!(md, "# Keep\n\nText");

    let opts = HtmlOptions {
        only_main_content: false,
        exclude_tags: vec!["aside".into(), "p:hover".into()],
        ..Default::default()
    };
    let out = process_html(html, &base(), &opts);
    assert!(out.markdown.contains("Menu") && !out.markdown.contains("Side"));
    assert_eq!(out.warnings.len(), 1, "{:?}", out.warnings);
}

#[test]
fn full_page_retains_navigation() {
    let html = "<body><header><nav><a href='/'>Home</a></nav></header><p>Body</p><footer>Foot</footer></body>";
    let opts = HtmlOptions {
        only_main_content: false,
        ..Default::default()
    };
    let md = process_html(html, &base(), &opts).markdown;
    assert!(
        md.contains("[Home](https://example.com/)") && md.contains("Foot"),
        "{md}"
    );
}

#[test]
fn malformed_html_never_panics() {
    for html in [
        "",
        "<",
        "<<<>>>",
        "<table><td><tr><th colspan=999999 rowspan=-5>x",
        "<ol start=-99999999999999999999><li>a",
        "<pre><code class='language-'>",
        "\u{0}\u{feff}<p>\u{fffd}</p>",
        "<a href='http://[::1'>bad url</a>",
        "<img src='http://%zz'>",
    ] {
        let _ = process_html(html, &base(), &HtmlOptions::default());
    }
}

/// `excludeTags: ["img"]` with plain links leaves only the link text
/// (issue #8 acceptance).
#[test]
fn excluded_images_and_plain_links_leave_only_text() {
    let html = r#"<html><body><main><p><img alt="alt [x]" src="a.png"><a href="https://h/t/(v2)">read (full) terms</a></p></main></body></html>"#;
    let opts = HtmlOptions {
        exclude_tags: vec!["img".into()],
        plain_links: true,
        ..HtmlOptions::default()
    };
    assert_eq!(
        process_html(html, &base(), &opts).markdown,
        "read (full) terms"
    );
    // Without the options, the image and the link target stay.
    let md = main_md(html);
    assert!(md.contains("![alt \\[x\\]]("), "{md}");
    assert!(md.contains("](https://h/t/"), "{md}");
}
