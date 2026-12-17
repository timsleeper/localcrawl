//! Content dispatch & document conversion through the engine: magic bytes
//! beat MIME, Office detection, plain ZIP rejection.

mod common;

use axum::Router;
use axum::http::{HeaderMap, Uri, header};
use axum::response::{IntoResponse, Response};
use common::{spawn_server, test_engine};
use localcrawl::ErrorCode;
use localcrawl::model::{Formats, ScrapeOptions};
use std::io::{Cursor, Write};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

fn make_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut w = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, data) in entries {
        let method = if *name == "mimetype" {
            CompressionMethod::Stored
        } else {
            CompressionMethod::Deflated
        };
        w.start_file(
            *name,
            SimpleFileOptions::default().compression_method(method),
        )
        .unwrap();
        w.write_all(data).unwrap();
    }
    w.finish().unwrap().into_inner()
}

fn docx_bytes() -> Vec<u8> {
    let rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>"#;
    let styles = r#"<?xml version="1.0" encoding="UTF-8"?><w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/></w:style></w:styles>"#;
    let doc_rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/></Relationships>"#;
    let body = r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>
<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Project Plan</w:t></w:r></w:p>
<w:p><w:r><w:t xml:space="preserve">Ship the </w:t></w:r><w:r><w:rPr><w:b/></w:rPr><w:t>first milestone</w:t></w:r><w:r><w:t> soon.</w:t></w:r></w:p>
<w:tbl><w:tr><w:tc><w:p><w:r><w:t>Task</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>Owner</w:t></w:r></w:p></w:tc></w:tr>
<w:tr><w:tc><w:p><w:r><w:t>Parser</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>Ana</w:t></w:r></w:p></w:tc></w:tr></w:tbl>
</w:body></w:document>"#;
    make_zip(&[
        ("[Content_Types].xml", b"<Types/>"),
        ("_rels/.rels", rels.as_bytes()),
        ("word/document.xml", body.as_bytes()),
        ("word/styles.xml", styles.as_bytes()),
        ("word/_rels/document.xml.rels", doc_rels.as_bytes()),
    ])
}

fn epub_bytes() -> Vec<u8> {
    let container = r#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#;
    let opf = r#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" version="3.0"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>Field Guide</dc:title></metadata>
<manifest><item id="a" href="one.xhtml" media-type="application/xhtml+xml"/><item id="b" href="two.xhtml" media-type="application/xhtml+xml"/></manifest>
<spine><itemref idref="a"/><itemref idref="b"/></spine></package>"#;
    make_zip(&[
        ("mimetype", b"application/epub+zip"),
        ("META-INF/container.xml", container.as_bytes()),
        ("OEBPS/content.opf", opf.as_bytes()),
        (
            "OEBPS/one.xhtml",
            b"<html><head><title>One</title></head><body><h1>Chapter One</h1><p>Read <a href=\"two.xhtml\">the next chapter</a> or <a href=\"https://example.com/x\">the site</a>.</p><img src=\"pic.png\" alt=\"pic\"/></body></html>",
        ),
        (
            "OEBPS/two.xhtml",
            b"<html><body><h1>Chapter Two</h1><p>The end.</p></body></html>",
        ),
    ])
}

fn site() -> Router {
    async fn handler(uri: Uri, _h: HeaderMap) -> Response {
        let ct =
            |c: &'static str, body: Vec<u8>| ([(header::CONTENT_TYPE, c)], body).into_response();
        match uri.path() {
            "/report" => {
                let mut body = b"\xEF\xBB\xBF \r\n".to_vec();
                body.extend(common::pdf_fixture());
                ct("text/html; charset=utf-8", body)
            }
            "/files/plan.docx" => ct("application/octet-stream", docx_bytes()),
            "/download" => ct(
                "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
                docx_bytes(),
            ),
            "/archive.zip" => ct("application/zip", make_zip(&[("a.txt", b"hello")])),
            "/book.epub" => ct("application/epub+zip", epub_bytes()),
            "/broken.pdf" => ct("application/pdf", b"%PDF-1.7\nthis is not a pdf".to_vec()),
            "/data.json" => ct("application/json", br#"{"a":"<html>"}"#.to_vec()),
            "/image" => ct("image/png", b"\x89PNG\r\n\x1a\n\0\0\0\0".to_vec()),
            _ => ct("text/plain", b"missing".to_vec()),
        }
    }
    Router::new().fallback(handler)
}

fn opts() -> ScrapeOptions {
    ScrapeOptions {
        formats: Formats {
            markdown: true,
            links: true,
            ..Formats::default()
        },
        ..ScrapeOptions::default()
    }
}

fn engine_name(doc: &localcrawl::model::Document) -> String {
    serde_json::to_value(doc.metadata.engine)
        .unwrap()
        .as_str()
        .unwrap()
        .to_string()
}

#[tokio::test]
async fn pdf_magic_overrides_html_mime() {
    let addr = spawn_server(site()).await;
    let doc = test_engine()
        .scrape(&format!("http://127.0.0.1:{}/report", addr.port()), &opts())
        .await
        .unwrap();
    assert_eq!(engine_name(&doc), "local-pdf");
    assert_eq!(doc.markdown.as_deref(), Some("Quarterly results improved"));
    assert_eq!(doc.metadata.page.title.as_deref(), Some("Annual Report"));
    assert_eq!(doc.metadata.num_pages, Some(2));
    assert_eq!(doc.links, Some(vec![]));
    let w = doc.warning.unwrap();
    assert!(w.contains("1 page(s) appear to be scanned images"), "{w}");
    assert!(w.contains("OCR"), "{w}");
}

#[tokio::test]
async fn docx_by_extension_and_by_mime() {
    let addr = spawn_server(site()).await;
    let engine = test_engine();
    for path in ["/files/plan.docx", "/download"] {
        let doc = engine
            .scrape(&format!("http://127.0.0.1:{}{path}", addr.port()), &opts())
            .await
            .unwrap();
        assert_eq!(engine_name(&doc), "local-document", "{path}");
        let md = doc.markdown.unwrap();
        assert_eq!(
            md,
            "# Project Plan\n\nShip the **first milestone** soon.\n\n| Task | Owner |\n| --- | --- |\n| Parser | Ana |",
            "{path}"
        );
        assert!(doc.metadata.num_pages.is_none());
    }
}

#[tokio::test]
async fn epub_chapters_render_in_spine_order() {
    let addr = spawn_server(site()).await;
    let doc = test_engine()
        .scrape(
            &format!("http://127.0.0.1:{}/book.epub", addr.port()),
            &opts(),
        )
        .await
        .unwrap();
    assert_eq!(engine_name(&doc), "local-document");
    assert_eq!(doc.metadata.page.title.as_deref(), Some("Field Guide"));
    let md = doc.markdown.unwrap();
    assert_eq!(
        md,
        "# Chapter One\n\nRead the next chapter or [the site](https://example.com/x).\n\n# Chapter Two\n\nThe end."
    );
}

#[tokio::test]
async fn plain_zip_images_and_broken_documents() {
    let addr = spawn_server(site()).await;
    let engine = test_engine();
    let base = format!("http://127.0.0.1:{}", addr.port());
    let err = engine
        .scrape(&format!("{base}/archive.zip"), &opts())
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::UnsupportedContentType);
    let err = engine
        .scrape(&format!("{base}/image"), &opts())
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::UnsupportedContentType);
    let err = engine
        .scrape(&format!("{base}/broken.pdf"), &opts())
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::DocumentParseFailed);
    assert_eq!(err.code.http_status(), 422);
    let doc = engine
        .scrape(&format!("{base}/data.json"), &opts())
        .await
        .unwrap();
    assert_eq!(engine_name(&doc), "local-fetch");
    assert_eq!(doc.markdown.as_deref(), Some(r#"{"a":"<html>"}"#));
}
