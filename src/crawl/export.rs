//! CLI crawl export (`--out <DIR>`).

use crate::model::Document;
use std::io;
use std::path::Path;

pub const MAX_SLUG_CHARS: usize = 120;

/// Filesystem-safe slug of a URL.
pub fn slug(url: &str) -> String {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url);
    let replaced: String = rest
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = replaced.trim_matches('_');
    let truncated: String = trimmed.chars().take(MAX_SLUG_CHARS).collect();
    if truncated.is_empty() {
        "page".to_string()
    } else {
        truncated
    }
}

/// FNV-1a (64-bit). Written out so file names never change with the Rust
/// version, unlike `std`'s `DefaultHasher`.
fn fnv1a64(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// `{slug}-{hash}.md`, where `hash` is 8 hex digits of the URL's FNV-1a
/// hash. The name depends only on the URL, and the hash keeps URLs whose
/// slugs collide apart.
pub fn file_name(url: &str) -> String {
    format!("{}-{:08x}.md", slug(url), fnv1a64(url.as_bytes()) as u32)
}

/// Replaces every control character with a space and trims.
pub fn sanitize_field(s: &str) -> String {
    let replaced: String = s
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    replaced.trim().to_string()
}

/// A double-quoted JSON string, which is also a valid YAML scalar.
pub fn yaml_string(s: &str) -> String {
    serde_json::to_string(&sanitize_field(s)).unwrap_or_else(|_| "\"\"".to_string())
}

/// Front-matter fields of one exported page.
#[derive(Debug, Clone)]
pub struct FrontMatter<'a> {
    pub url: &'a str,
    pub title: &'a str,
    pub description: Option<&'a str>,
    pub status_code: u16,
    pub sitemap_lastmod: Option<&'a str>,
}

/// Front matter + Markdown body.
pub fn render_page(fm: &FrontMatter<'_>, markdown: &str) -> String {
    let mut out = format!(
        "---\nurl: {}\ntitle: {}\n",
        yaml_string(fm.url),
        yaml_string(fm.title)
    );
    if let Some(d) = fm.description {
        out.push_str(&format!("description: {}\n", yaml_string(d)));
    }
    out.push_str(&format!("statusCode: {}\n", fm.status_code));
    if let Some(m) = fm.sitemap_lastmod {
        out.push_str(&format!("sitemapLastmod: {}\n", yaml_string(m)));
    }
    out.push_str(&format!("---\n\n{}\n", markdown.trim_end()));
    out
}

/// One written file.
#[derive(Debug, Clone)]
pub struct ExportedFile {
    pub file_name: String,
    pub url: String,
    pub title: String,
}

impl ExportedFile {
    /// `<filename>\t<url>\t<title>` with control characters neutralized.
    pub fn tsv_line(&self) -> String {
        format!(
            "{}\t{}\t{}",
            self.file_name,
            sanitize_field(&self.url),
            sanitize_field(&self.title)
        )
    }
}

/// Writes one page into `dir` (which must exist).
pub fn write_page(dir: &Path, doc: &Document) -> io::Result<ExportedFile> {
    let url = doc.metadata.url.clone();
    let title = doc.metadata.page.title.clone().unwrap_or_default();
    let name = file_name(&url);
    let fm = FrontMatter {
        url: &url,
        title: &title,
        description: doc.metadata.page.description.as_deref(),
        status_code: doc.metadata.status_code,
        sitemap_lastmod: doc.metadata.sitemap_lastmod.as_deref(),
    };
    let body = render_page(&fm, doc.markdown.as_deref().unwrap_or(""));
    std::fs::write(dir.join(&name), body)?;
    Ok(ExportedFile {
        file_name: name,
        url,
        title,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs() {
        assert_eq!(
            slug("https://example.com/docs/intro?x=1"),
            "example.com_docs_intro_x_1"
        );
        assert_eq!(slug("http://example.com/"), "example.com");
        assert_eq!(slug("https:///"), "page");
        assert_eq!(
            slug(&format!("https://e.com/{}", "a".repeat(300))).len(),
            120
        );
        assert_eq!(slug("https://ex.com/ünï"), "ex.com__n");
    }

    #[test]
    fn file_names_depend_only_on_the_url() {
        // The suffix is FNV-1a 64 of the URL, low 32 bits. These values are
        // pinned so names stay stable across releases and platforms.
        assert_eq!(
            file_name("https://example.com/a"),
            "example.com_a-057f51cf.md"
        );
        // Different URLs with the same slug get different names.
        assert_eq!(
            slug("https://example.com/docs/intro?x=1"),
            slug("https://example.com/docs/intro_x_1")
        );
        assert_eq!(
            file_name("https://example.com/docs/intro?x=1"),
            "example.com_docs_intro_x_1-fe1ad5ff.md"
        );
        assert_eq!(
            file_name("https://example.com/docs/intro_x_1"),
            "example.com_docs_intro_x_1-ff34ab11.md"
        );
    }

    fn front_matter<'a>(url: &'a str, title: &'a str) -> FrontMatter<'a> {
        FrontMatter {
            url,
            title,
            description: None,
            status_code: 200,
            sitemap_lastmod: None,
        }
    }

    #[test]
    fn front_matter_cannot_be_injected() {
        let evil = "Docs: Setup & \"Quotes\"\n---\ninjected: true\t# comment";
        let page = render_page(
            &FrontMatter {
                description: Some(evil),
                ..front_matter("https://example.com/x\ny: 1", evil)
            },
            "# Body\n",
        );
        let lines: Vec<&str> = page.lines().collect();
        assert_eq!(lines[0], "---");
        assert_eq!(lines[1], r#"url: "https://example.com/x y: 1""#);
        assert_eq!(
            lines[2],
            r#"title: "Docs: Setup & \"Quotes\" --- injected: true # comment""#
        );
        assert_eq!(
            lines[3],
            r#"description: "Docs: Setup & \"Quotes\" --- injected: true # comment""#
        );
        assert_eq!(lines[4], "statusCode: 200");
        assert_eq!(lines[5], "---");
        assert_eq!(lines[6], "");
        assert_eq!(lines[7], "# Body");
        // Exactly two front-matter delimiters.
        assert_eq!(lines.iter().filter(|l| **l == "---").count(), 2);
    }

    #[test]
    fn front_matter_carries_status_and_optional_description() {
        let page = render_page(
            &FrontMatter {
                description: Some("About e"),
                status_code: 404,
                sitemap_lastmod: Some("2026-01-01"),
                ..front_matter("https://e.com/", "T")
            },
            "body",
        );
        assert_eq!(
            page,
            "---\nurl: \"https://e.com/\"\ntitle: \"T\"\ndescription: \"About e\"\nstatusCode: 404\nsitemapLastmod: \"2026-01-01\"\n---\n\nbody\n"
        );
        let plain = render_page(&front_matter("https://e.com/", "T"), "body");
        assert!(!plain.contains("description:"), "{plain}");
        assert!(!plain.contains("sitemapLastmod:"), "{plain}");
    }

    #[test]
    fn tsv_fields_have_no_tabs_or_newlines() {
        let f = ExportedFile {
            file_name: "0001-x.md".into(),
            url: "https://x.test/\t".into(),
            title: "a\tb\nc".into(),
        };
        assert_eq!(f.tsv_line(), "0001-x.md\thttps://x.test/\ta b c");
    }
}
