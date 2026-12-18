//! URL canonicalization and crawl scope rules.

use crate::error::{Error, Result};
use regex::Regex;
use url::Url;

/// File extensions never followed during link discovery.
pub const SKIPPED_EXTENSIONS: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "webp", "svg", "ico", "bmp", "tiff", "avif", "css", "js", "mjs",
    "map", "woff", "woff2", "ttf", "otf", "eot", "mp3", "mp4", "m4a", "mov", "avi", "webm", "wav",
    "ogg", "zip", "gz", "tar", "tgz", "bz2", "7z", "rar", "dmg", "exe", "msi", "pkg", "deb", "rpm",
    "apk", "iso", "bin", "pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "csv", "epub",
];

/// Canonical form: no fragment, lowercase scheme/host, no default port and
/// no trailing `/` on non-root paths.
pub fn canonicalize(url: &Url) -> Url {
    let mut u = url.clone();
    u.set_fragment(None);
    let path = u.path().to_string();
    if path.len() > 1 && path.ends_with('/') {
        let trimmed = path.trim_end_matches('/');
        u.set_path(if trimmed.is_empty() { "/" } else { trimmed });
    }
    u
}

/// Canonical string used as visited-set key.
pub fn canonical_key(url: &Url) -> String {
    canonicalize(url).to_string()
}

fn strip_www(host: &str) -> &str {
    host.strip_prefix("www.").unwrap_or(host)
}

/// Registrable domain via the Public Suffix List (falls back to the host).
pub fn registrable_domain(host: &str) -> String {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    psl::domain_str(&host).map(str::to_string).unwrap_or(host)
}

/// Whether `url` has a skipped asset extension.
pub fn is_skipped_asset(url: &Url) -> bool {
    crate::sniff::url_extension(url).is_some_and(|ext| SKIPPED_EXTENSIONS.contains(&ext.as_str()))
}

/// Host matching for crawl and map.
#[derive(Debug, Clone)]
pub struct SiteMatcher {
    host: String,
    domain: String,
    allow_subdomains: bool,
}

impl SiteMatcher {
    pub fn new(seed: &Url, allow_subdomains: bool) -> Self {
        let host = seed.host_str().unwrap_or("").to_ascii_lowercase();
        SiteMatcher {
            domain: registrable_domain(strip_www(&host)),
            host: strip_www(&host).to_string(),
            allow_subdomains,
        }
    }

    /// `www.`-insensitive host equality, or same registrable domain when
    /// subdomains are allowed.
    pub fn matches(&self, url: &Url) -> bool {
        let Some(host) = url.host_str() else {
            return false;
        };
        let host = host.to_ascii_lowercase();
        if strip_www(&host) == self.host {
            return true;
        }
        self.allow_subdomains && registrable_domain(&host) == self.domain
    }
}

/// Path prefix derived from the seed URL.
pub fn seed_prefix(seed: &Url) -> String {
    let path = seed.path();
    if path.is_empty() || path == "/" {
        return "/".into();
    }
    if path.ends_with('/') {
        return path.to_string();
    }
    let (parent, last) = path.rsplit_once('/').unwrap_or(("", path));
    if last.contains('.') {
        format!("{parent}/")
    } else {
        path.to_string()
    }
}

/// Whether `path` lies under `prefix` (see [`seed_prefix`]).
pub fn path_in_prefix(prefix: &str, path: &str) -> bool {
    if prefix == "/" {
        return true;
    }
    if let Some(dir) = prefix.strip_suffix('/') {
        // Directory prefix: the directory itself or anything inside it.
        path == dir || path.starts_with(prefix)
    } else {
        path == prefix || path.starts_with(&format!("{prefix}/"))
    }
}

/// Scope options of a crawl.
#[derive(Debug, Clone, Default)]
pub struct ScopeOptions {
    pub entire_domain: bool,
    pub allow_subdomains: bool,
    pub allow_external: bool,
    pub include_paths: Vec<String>,
    pub exclude_paths: Vec<String>,
}

/// Compiled crawl scope.
#[derive(Debug, Clone)]
pub struct Scope {
    site: SiteMatcher,
    prefix: String,
    entire_domain: bool,
    allow_external: bool,
    include: Vec<Regex>,
    exclude: Vec<Regex>,
}

fn compile(patterns: &[String], what: &str) -> Result<Vec<Regex>> {
    patterns
        .iter()
        .map(|p| {
            Regex::new(p)
                .map_err(|e| Error::bad_request(format!("invalid {what} regex '{p}': {e}")))
        })
        .collect()
}

impl Scope {
    /// Compiles the scope; invalid regexes fail with `BAD_REQUEST`.
    pub fn new(seed: &Url, opts: &ScopeOptions) -> Result<Scope> {
        Ok(Scope {
            site: SiteMatcher::new(seed, opts.allow_subdomains),
            prefix: seed_prefix(seed),
            entire_domain: opts.entire_domain,
            allow_external: opts.allow_external,
            include: compile(&opts.include_paths, "includePaths")?,
            exclude: compile(&opts.exclude_paths, "excludePaths")?,
        })
    }

    /// Whether `url` is on the crawled site: the seed's host (`www.`
    /// ignored), or one of its subdomains when they are allowed. Pages
    /// reached through `allow_external` are not.
    pub fn is_site(&self, url: &Url) -> bool {
        self.site.matches(url)
    }

    /// Include/exclude regex filters on the URL path.
    pub fn path_filters_allow(&self, path: &str) -> bool {
        if self.exclude.iter().any(|r| r.is_match(path)) {
            return false;
        }
        self.include.is_empty() || self.include.iter().any(|r| r.is_match(path))
    }

    /// Full scope check for a discovered link.
    pub fn allows(&self, url: &Url) -> bool {
        if !matches!(url.scheme(), "http" | "https") || is_skipped_asset(url) {
            return false;
        }
        let path = url.path();
        if self.site.matches(url) {
            if !self.entire_domain && !path_in_prefix(&self.prefix, path) {
                return false;
            }
        } else if !self.allow_external {
            return false;
        }
        self.path_filters_allow(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn canonicalization() {
        assert_eq!(
            canonical_key(&u("HTTPS://Example.COM:443/Docs/#x")),
            "https://example.com/Docs"
        );
        assert_eq!(
            canonical_key(&u("http://example.com:80/")),
            "http://example.com/"
        );
        assert_eq!(
            canonical_key(&u("http://example.com:8080/a//")),
            "http://example.com:8080/a"
        );
        assert_eq!(
            canonical_key(&u("https://example.com/a?q=1#frag")),
            "https://example.com/a?q=1"
        );
        assert_eq!(
            canonical_key(&u("https://example.com")),
            "https://example.com/"
        );
    }

    #[test]
    fn prefixes() {
        assert_eq!(seed_prefix(&u("https://x.test/docs/")), "/docs/");
        assert_eq!(seed_prefix(&u("https://x.test/docs/index.html")), "/docs/");
        assert_eq!(seed_prefix(&u("https://x.test/docs")), "/docs");
        assert_eq!(seed_prefix(&u("https://x.test/")), "/");

        assert!(path_in_prefix("/docs/", "/docs/"));
        assert!(path_in_prefix("/docs/", "/docs"));
        assert!(path_in_prefix("/docs/", "/docs/a/b"));
        assert!(!path_in_prefix("/docs/", "/blog"));
        assert!(path_in_prefix("/docs", "/docs"));
        assert!(path_in_prefix("/docs", "/docs/intro"));
        assert!(!path_in_prefix("/docs", "/docs-old"));
        assert!(!path_in_prefix("/docs", "/doc"));
        assert!(path_in_prefix("/", "/anything"));
    }

    #[test]
    fn scope_rules() {
        let seed = u("https://www.example.com/docs");
        let s = Scope::new(&seed, &ScopeOptions::default()).unwrap();
        assert!(s.allows(&u("https://example.com/docs/a")));
        assert!(s.allows(&u("https://www.example.com/docs")));
        assert!(!s.allows(&u("https://example.com/docs-old")));
        assert!(!s.allows(&u("https://example.com/blog")));
        assert!(!s.allows(&u("https://blog.example.com/docs/a")));
        assert!(!s.allows(&u("https://other.test/docs/a")));
        assert!(!s.allows(&u("https://example.com/docs/logo.png")));
        assert!(!s.allows(&u("https://example.com/docs/manual.PDF")));
        assert!(!s.allows(&u("mailto:a@example.com")));

        let entire = Scope::new(
            &seed,
            &ScopeOptions {
                entire_domain: true,
                ..ScopeOptions::default()
            },
        )
        .unwrap();
        assert!(entire.allows(&u("https://example.com/blog")));
        assert!(!entire.allows(&u("https://blog.example.com/")));

        let subs = Scope::new(
            &seed,
            &ScopeOptions {
                entire_domain: true,
                allow_subdomains: true,
                ..ScopeOptions::default()
            },
        )
        .unwrap();
        assert!(subs.allows(&u("https://blog.example.com/x")));
        assert!(subs.allows(&u("https://a.b.example.com/x")));
        assert!(!subs.allows(&u("https://example.org/x")));

        let ext = Scope::new(
            &seed,
            &ScopeOptions {
                allow_external: true,
                ..ScopeOptions::default()
            },
        )
        .unwrap();
        assert!(ext.allows(&u("https://other.test/anything")));
        assert!(!ext.allows(&u("https://example.com/blog")));
    }

    #[test]
    fn regex_filters() {
        let seed = u("https://example.com/");
        let s = Scope::new(
            &seed,
            &ScopeOptions {
                include_paths: vec!["^/docs/".into()],
                exclude_paths: vec!["^/docs/legacy".into()],
                ..ScopeOptions::default()
            },
        )
        .unwrap();
        assert!(s.allows(&u("https://example.com/docs/intro")));
        assert!(!s.allows(&u("https://example.com/docs/legacy/x")));
        assert!(!s.allows(&u("https://example.com/blog/x")));
        let err = Scope::new(
            &seed,
            &ScopeOptions {
                include_paths: vec!["(".into()],
                ..ScopeOptions::default()
            },
        )
        .unwrap_err();
        assert_eq!(err.code, crate::ErrorCode::BadRequest);
    }

    #[test]
    fn registrable_domains() {
        assert_eq!(registrable_domain("a.b.example.co.uk"), "example.co.uk");
        assert_eq!(registrable_domain("localhost"), "localhost");
        let m = SiteMatcher::new(&u("http://127.0.0.1:8080/"), true);
        assert!(m.matches(&u("http://127.0.0.1:9999/x")));
    }
}
