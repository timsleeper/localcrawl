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

/// `{index:04}-{slug}.md` (1-based index).
pub fn file_name(index: usize, url: &str) -> String {
    format!("{index:04}-{}.md", slug(url))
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

/// Front matter + Markdown body.
pub fn render_page(url: &str, title: &str, markdown: &str) -> String {
    format!(
        "---\nurl: {}\ntitle: {}\n---\n\n{}\n",
        yaml_string(url),
        yaml_string(title),
        markdown.trim_end()
    )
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
pub fn write_page(dir: &Path, index: usize, doc: &Document) -> io::Result<ExportedFile> {
    let url = doc.metadata.url.clone();
    let title = doc.metadata.page.title.clone().unwrap_or_default();
    let name = file_name(index, &url);
    let body = render_page(&url, &title, doc.markdown.as_deref().unwrap_or(""));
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
        assert_eq!(
            file_name(7, "https://example.com/a"),
            "0007-example.com_a.md"
        );
        assert_eq!(slug("https://ex.com/ünï"), "ex.com__n");
    }

    #[test]
    fn front_matter_cannot_be_injected() {
        let evil = "Docs: Setup & \"Quotes\"\n---\ninjected: true\t# comment";
        let page = render_page("https://example.com/x\ny: 1", evil, "# Body\n");
        let lines: Vec<&str> = page.lines().collect();
        assert_eq!(lines[0], "---");
        assert_eq!(lines[1], r#"url: "https://example.com/x y: 1""#);
        assert_eq!(
            lines[2],
            r#"title: "Docs: Setup & \"Quotes\" --- injected: true # comment""#
        );
        assert_eq!(lines[3], "---");
        assert_eq!(lines[4], "");
        assert_eq!(lines[5], "# Body");
        // Exactly two front-matter delimiters.
        assert_eq!(lines.iter().filter(|l| **l == "---").count(), 2);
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
