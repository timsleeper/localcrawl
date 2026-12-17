//! Offline tests; every fixture is generated in-process.

use std::io::{Cursor, Write};

use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use super::*;

const ALL_KINDS: [DocKind; 12] = [
    DocKind::Pdf,
    DocKind::Docx,
    DocKind::Doc,
    DocKind::Xlsx,
    DocKind::Xls,
    DocKind::Pptx,
    DocKind::Ppt,
    DocKind::Odt,
    DocKind::Ods,
    DocKind::Odp,
    DocKind::Rtf,
    DocKind::Epub,
];

/// Builds a ZIP archive; entries named `mimetype` are always stored.
fn make_zip(entries: &[(&str, &[u8])], method: CompressionMethod) -> Vec<u8> {
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, data) in entries {
        let m = if *name == "mimetype" {
            CompressionMethod::Stored
        } else {
            method
        };
        let options = SimpleFileOptions::default().compression_method(m);
        writer.start_file(*name, options).unwrap();
        writer.write_all(data).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

const CORE_XML: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>TITLE</dc:title></cp:coreProperties>"#;

// ---------------------------------------------------------------- DOCX

const DOCX_DOCUMENT: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006">
<w:body>
<w:p><w:pPr><w:pStyle w:val="Heading1"/><w:rPr><w:b/></w:rPr></w:pPr><w:r><w:t>Intro &amp; Overview</w:t></w:r></w:p>
<w:p><w:r><w:t xml:space="preserve">Plain </w:t></w:r><w:r><w:rPr><w:b/></w:rPr><w:t>bold</w:t></w:r><w:r><w:rPr><w:b/></w:rPr><w:t xml:space="preserve"> text</w:t></w:r><w:r><w:rPr><w:b w:val="0"/></w:rPr><w:t xml:space="preserve"> and </w:t></w:r><w:r><w:rPr><w:i/></w:rPr><w:t>italic</w:t></w:r><w:r><w:t>.</w:t></w:r></w:p>
<w:p><w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="1"/></w:numPr></w:pPr><w:r><w:t>First item</w:t></w:r></w:p>
<w:p><w:pPr><w:numPr><w:ilvl w:val="1"/><w:numId w:val="1"/></w:numPr></w:pPr><w:r><w:t>Nested item</w:t></w:r></w:p>
<w:p><w:r><w:t xml:space="preserve">Visit </w:t></w:r><w:hyperlink r:id="rId5"><w:r><w:t>our site</w:t></w:r></w:hyperlink><w:r><w:t xml:space="preserve"> now</w:t></w:r><w:hyperlink w:anchor="local"><w:r><w:t xml:space="preserve"> (internal)</w:t></w:r></w:hyperlink></w:p>
<w:tbl><w:tblPr/><w:tblGrid><w:gridCol/><w:gridCol/></w:tblGrid>
<w:tr><w:tc><w:p><w:r><w:t>Name</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>Value</w:t></w:r></w:p></w:tc></w:tr>
<w:tr><w:tc><w:p><w:r><w:t>a|b</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>1</w:t></w:r></w:p><w:p><w:r><w:t>2</w:t></w:r></w:p></w:tc></w:tr>
<w:tr><w:tc><w:tcPr><w:gridSpan w:val="2"/></w:tcPr><w:p><w:r><w:t>Spanned</w:t></w:r></w:p></w:tc></w:tr>
</w:tbl>
<w:p><w:del><w:r><w:delText>deleted</w:delText></w:r></w:del><w:ins><w:r><w:t>inserted</w:t></w:r></w:ins><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText>PAGE</w:instrText></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>
<w:p><w:pPr><w:pStyle w:val="MyHeading"/></w:pPr><w:r><w:t>Custom Heading</w:t></w:r></w:p>
<w:sdt><w:sdtPr><w:alias w:val="x"/></w:sdtPr><w:sdtContent><w:p><w:r><w:t>In content control</w:t></w:r><w:r><w:tab/><w:t>tabbed</w:t></w:r><w:r><w:br/><w:t>after break</w:t></w:r></w:p></w:sdtContent></w:sdt>
<w:p><w:r><mc:AlternateContent><mc:Choice Requires="wps"><w:drawing><w:txbxContent><w:p><w:r><w:t>Boxed text</w:t></w:r></w:p></w:txbxContent></w:drawing></mc:Choice><mc:Fallback><w:pict><w:txbxContent><w:p><w:r><w:t>Boxed text</w:t></w:r></w:p></w:txbxContent></w:pict></mc:Fallback></mc:AlternateContent></w:r></w:p>
<w:p><w:pPr><w:pStyle w:val="Title"/></w:pPr><w:r><w:rPr><w:i/></w:rPr><w:t>Styled Title</w:t></w:r></w:p>
<w:sectPr><w:pgSz w:w="12240"/></w:sectPr>
</w:body></w:document>"#;

const DOCX_STYLES: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
<w:style w:type="paragraph" w:styleId="Normal"><w:name w:val="Normal"/></w:style>
<w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/><w:basedOn w:val="Normal"/><w:pPr><w:outlineLvl w:val="0"/></w:pPr></w:style>
<w:style w:type="paragraph" w:styleId="Heading2"><w:name w:val="heading 2"/><w:basedOn w:val="Normal"/></w:style>
<w:style w:type="paragraph" w:styleId="MyHeading"><w:name w:val="My Heading"/><w:basedOn w:val="Heading2"/></w:style>
<w:style w:type="paragraph" w:styleId="Title"><w:name w:val="Title"/></w:style>
</w:styles>"#;

const DOCX_RELS: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>
<Relationship Id="rId5" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://example.com/page?a=1&amp;b=2" TargetMode="External"/>
</Relationships>"#;

const ROOT_RELS_DOCX: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;

fn docx_fixture() -> Vec<u8> {
    let core = CORE_XML.replace("TITLE", "DOCX Title");
    make_zip(
        &[
            ("[Content_Types].xml", b"<Types/>"),
            ("_rels/.rels", ROOT_RELS_DOCX.as_bytes()),
            ("word/document.xml", DOCX_DOCUMENT.as_bytes()),
            ("word/styles.xml", DOCX_STYLES.as_bytes()),
            ("word/_rels/document.xml.rels", DOCX_RELS.as_bytes()),
            ("docProps/core.xml", core.as_bytes()),
        ],
        CompressionMethod::Deflated,
    )
}

#[test]
fn docx_full_conversion() {
    let doc = parse_document(DocKind::Docx, &docx_fixture()).unwrap();
    let expected = "# Intro & Overview\n\n\
Plain **bold text** and *italic*.\n\n\
- First item\n  - Nested item\n\n\
Visit [our site](https://example.com/page?a=1&b=2) now (internal)\n\n\
| Name | Value |\n| --- | --- |\n| a\\|b | 1 2 |\n| Spanned | |\n\n\
inserted\n\n\
## Custom Heading\n\n\
In content control tabbed\nafter break\n\n\
Boxed text\n\n\
# Styled Title";
    assert_eq!(doc.markdown, expected);
    assert_eq!(doc.title.as_deref(), Some("DOCX Title"));
    assert_eq!(doc.num_pages, None);
    assert!(doc.warnings.is_empty(), "{:?}", doc.warnings);
}

#[test]
fn docx_without_styles_uses_style_id_fallback() {
    let document = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>
<w:p><w:pPr><w:pStyle w:val="Heading3"/></w:pPr><w:r><w:t>Third</w:t></w:r></w:p>
<w:p><w:pPr><w:outlineLvl w:val="1"/></w:pPr><w:r><w:t>Outlined</w:t></w:r></w:p>
<w:p><w:pPr><w:numPr><w:ilvl w:val="99999999999"/><w:numId w:val="0"/></w:numPr></w:pPr><w:r><w:t>Not a list</w:t></w:r></w:p>
</w:body></w:document>"#;
    let bytes = make_zip(
        &[("word/document.xml", document.as_bytes())],
        CompressionMethod::Stored,
    );
    let doc = parse_document(DocKind::Docx, &bytes).unwrap();
    assert_eq!(doc.markdown, "### Third\n\n## Outlined\n\nNot a list");
    assert_eq!(doc.title, None);
}

#[test]
fn docx_with_custom_namespace_prefix() {
    // Same namespace, unusual prefix: names are canonicalised by URI.
    let document = r#"<x:document xmlns:x="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><x:body>
<x:p><x:r><x:rPr><x:b/></x:rPr><x:t>Strong</x:t></x:r><x:r><x:t xml:space="preserve"> words &#233;</x:t></x:r></x:p>
</x:body></x:document>"#;
    let bytes = make_zip(
        &[("word/document.xml", document.as_bytes())],
        CompressionMethod::Stored,
    );
    let doc = parse_document(DocKind::Docx, &bytes).unwrap();
    assert_eq!(doc.markdown, "**Strong** words é");
}

#[test]
fn docx_missing_main_part_is_error() {
    let bytes = make_zip(&[("readme.txt", b"hello")], CompressionMethod::Stored);
    assert!(parse_document(DocKind::Docx, &bytes).is_err());
}

#[test]
fn docx_deep_nesting_does_not_overflow() {
    let depth = 50_000;
    let mut document = String::from(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>top</w:t></w:r></w:p>"#,
    );
    for _ in 0..depth {
        document.push_str("<w:sdt><w:sdtContent>");
    }
    document.push_str("<w:p><w:r><w:t>deep</w:t></w:r></w:p>");
    for _ in 0..depth {
        document.push_str("</w:sdtContent></w:sdt>");
    }
    document.push_str("</w:body></w:document>");
    let bytes = make_zip(
        &[("word/document.xml", document.as_bytes())],
        CompressionMethod::Deflated,
    );
    let doc = parse_document(DocKind::Docx, &bytes).unwrap();
    assert!(doc.markdown.starts_with("top"));
}

#[test]
fn oversized_zip_entry_is_rejected() {
    let big = vec![b' '; 64 * 1024 * 1024 + 16];
    let bytes = make_zip(&[("word/document.xml", &big)], CompressionMethod::Deflated);
    let err = parse_document(DocKind::Docx, &bytes).unwrap_err();
    assert!(err.contains("64 MiB"), "{err}");
}

// ---------------------------------------------------------------- PPTX

const PPTX_PRESENTATION: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:presentation xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
<p:sldIdLst><p:sldId id="256" r:id="rId3"/><p:sldId id="257" r:id="rId2"/></p:sldIdLst>
</p:presentation>"#;

const PPTX_PRES_RELS: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
<Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/slide1.xml"/>
<Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="/ppt/slides/slide2.xml"/>
</Relationships>"#;

fn pptx_slide(shapes: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:sld xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main"><p:cSld><p:spTree><p:nvGrpSpPr/><p:grpSpPr/>{shapes}</p:spTree></p:cSld></p:sld>"#
    )
}

fn pptx_shape(ph: Option<&str>, paragraphs: &[&str]) -> String {
    let ph = ph
        .map(|t| format!(r#"<p:ph type="{t}"/>"#))
        .unwrap_or_default();
    let paras: String = paragraphs
        .iter()
        .map(|p| format!("<a:p><a:r><a:rPr lang=\"en-US\"/><a:t>{p}</a:t></a:r></a:p>"))
        .collect();
    format!(
        "<p:sp><p:nvSpPr><p:cNvPr id=\"2\" name=\"s\"/><p:cNvSpPr/><p:nvPr>{ph}</p:nvPr></p:nvSpPr><p:spPr/><p:txBody><a:bodyPr/>{paras}</p:txBody></p:sp>"
    )
}

fn pptx_fixture() -> Vec<u8> {
    let table = r#"<p:graphicFrame><a:graphic><a:graphicData><a:tbl><a:tblGrid/><a:tr><a:tc><a:txBody><a:p><a:r><a:t>H1</a:t></a:r></a:p></a:txBody></a:tc><a:tc><a:txBody><a:p><a:r><a:t>H2</a:t></a:r></a:p></a:txBody></a:tc></a:tr><a:tr><a:tc><a:txBody><a:p><a:r><a:t>v1</a:t></a:r></a:p></a:txBody></a:tc><a:tc><a:txBody><a:p><a:r><a:t>v2</a:t></a:r></a:p></a:txBody></a:tc></a:tr></a:tbl></a:graphicData></a:graphic></p:graphicFrame>"#;
    let first = pptx_slide(&format!(
        "{}{}{}",
        pptx_shape(Some("ctrTitle"), &["Welcome"]),
        pptx_shape(Some("body"), &["Hello there", "", "Second line"]),
        table
    ));
    let second = pptx_slide(&format!(
        "{}{}{}",
        pptx_shape(Some("title"), &["Agenda"]),
        pptx_shape(None, &["Point A"]),
        pptx_shape(Some("sldNum"), &["2"])
    ));
    let core = CORE_XML.replace("TITLE", "Deck Title");
    make_zip(
        &[
            ("ppt/presentation.xml", PPTX_PRESENTATION.as_bytes()),
            ("ppt/_rels/presentation.xml.rels", PPTX_PRES_RELS.as_bytes()),
            ("ppt/slides/slide1.xml", second.as_bytes()),
            ("ppt/slides/slide2.xml", first.as_bytes()),
            ("docProps/core.xml", core.as_bytes()),
        ],
        CompressionMethod::Deflated,
    )
}

#[test]
fn pptx_slides_in_presentation_order() {
    let doc = parse_document(DocKind::Pptx, &pptx_fixture()).unwrap();
    let expected = "## Slide 1: Welcome\n\nHello there\n\nSecond line\n\n\
| H1 | H2 |\n| --- | --- |\n| v1 | v2 |\n\n\
## Slide 2: Agenda\n\nPoint A";
    assert_eq!(doc.markdown, expected);
    assert_eq!(doc.num_pages, Some(2));
    assert_eq!(doc.title.as_deref(), Some("Deck Title"));
}

#[test]
fn pptx_fallback_slide_order_is_numeric() {
    let s = |t: &str| pptx_slide(&pptx_shape(None, &[t]));
    let (s1, s2, s10) = (s("one"), s("two"), s("ten"));
    let bytes = make_zip(
        &[
            ("ppt/presentation.xml", b"<p:presentation xmlns:p=\"http://schemas.openxmlformats.org/presentationml/2006/main\"/>"),
            ("ppt/slides/slide10.xml", s10.as_bytes()),
            ("ppt/slides/slide2.xml", s2.as_bytes()),
            ("ppt/slides/slide1.xml", s1.as_bytes()),
        ],
        CompressionMethod::Stored,
    );
    let doc = parse_document(DocKind::Pptx, &bytes).unwrap();
    assert_eq!(
        doc.markdown,
        "## Slide 1\n\none\n\n## Slide 2\n\ntwo\n\n## Slide 3\n\nten"
    );
    assert_eq!(doc.num_pages, Some(3));
}

// ---------------------------------------------------------------- ODF

const ODF_NS: &str = r#"xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:draw="urn:oasis:names:tc:opendocument:xmlns:drawing:1.0" xmlns:presentation="urn:oasis:names:tc:opendocument:xmlns:presentation:1.0" xmlns:xlink="http://www.w3.org/1999/xlink" xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:meta="urn:oasis:names:tc:opendocument:xmlns:meta:1.0""#;

fn odf_meta(title: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><office:document-meta {ODF_NS}><office:meta><dc:title>{title}</dc:title></office:meta></office:document-meta>"#
    )
}

fn odt_fixture() -> Vec<u8> {
    let content = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<office:document-content {ODF_NS}><office:automatic-styles/><office:body><office:text>
<text:tracked-changes><text:changed-region text:id="c1"><text:deletion><text:p>Removed text</text:p></text:deletion></text:changed-region></text:tracked-changes>
<text:h text:outline-level="1">Chapter One</text:h>
<text:p>Some   <text:span>spanned</text:span> text<text:s text:c="2"/>here<text:tab/>tab<text:line-break/>new line and a <text:a xlink:type="simple" xlink:href="https://example.org/">link</text:a>.</text:p>
<text:h text:outline-level="2">Lists</text:h>
<text:list><text:list-item><text:p>Alpha</text:p><text:list><text:list-item><text:p>Alpha child</text:p></text:list-item></text:list></text:list-item><text:list-item><text:p>Beta</text:p></text:list-item></text:list>
<table:table table:name="T"><table:table-column table:number-columns-repeated="3"/>
<table:table-header-rows><table:table-row><table:table-cell><text:p>K</text:p></table:table-cell><table:table-cell><text:p>V</text:p></table:table-cell><table:table-cell table:number-columns-repeated="1000"/></table:table-row></table:table-header-rows>
<table:table-row><table:table-cell table:number-columns-spanned="2"><text:p>wide</text:p></table:table-cell><table:covered-table-cell/></table:table-row>
<table:table-row><table:table-cell table:number-columns-repeated="2"><text:p>x</text:p></table:table-cell></table:table-row>
<table:table-row table:number-rows-repeated="100000"><table:table-cell/></table:table-row>
</table:table>
<text:p><draw:frame><draw:text-box><text:p>Framed</text:p></draw:text-box></draw:frame></text:p>
</office:text></office:body></office:document-content>"#
    );
    make_zip(
        &[
            ("mimetype", b"application/vnd.oasis.opendocument.text"),
            ("content.xml", content.as_bytes()),
            ("meta.xml", odf_meta("ODT Title").as_bytes()),
        ],
        CompressionMethod::Deflated,
    )
}

#[test]
fn odt_headings_lists_tables() {
    let doc = parse_document(DocKind::Odt, &odt_fixture()).unwrap();
    let expected = "# Chapter One\n\n\
Some spanned text  here tab\nnew line and a [link](https://example.org/).\n\n\
## Lists\n\n\
- Alpha\n  - Alpha child\n- Beta\n\n\
| K | V |\n| --- | --- |\n| wide | |\n| x | x |\n\n\
Framed";
    assert_eq!(doc.markdown, expected);
    assert_eq!(doc.title.as_deref(), Some("ODT Title"));
    assert!(!doc.markdown.contains("Removed"));
}

fn odp_fixture() -> Vec<u8> {
    let content = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<office:document-content {ODF_NS}><office:body><office:presentation>
<draw:page draw:name="page1"><draw:frame presentation:class="title"><draw:text-box><text:p>Opening</text:p></draw:text-box></draw:frame><draw:frame presentation:class="outline"><draw:text-box><text:list><text:list-item><text:p>Body point</text:p></text:list-item></text:list></draw:text-box></draw:frame><presentation:notes><draw:frame><draw:text-box><text:p>Speaker notes</text:p></draw:text-box></draw:frame></presentation:notes></draw:page>
<draw:page draw:name="Summary"><draw:frame><draw:text-box><text:p>Done</text:p></draw:text-box></draw:frame></draw:page>
</office:presentation></office:body></office:document-content>"#
    );
    make_zip(
        &[
            (
                "mimetype",
                b"application/vnd.oasis.opendocument.presentation",
            ),
            ("content.xml", content.as_bytes()),
            ("meta.xml", odf_meta("ODP Title").as_bytes()),
        ],
        CompressionMethod::Deflated,
    )
}

#[test]
fn odp_slides() {
    let doc = parse_document(DocKind::Odp, &odp_fixture()).unwrap();
    assert_eq!(
        doc.markdown,
        "## Slide 1: Opening\n\n- Body point\n\n## Slide 2: Summary\n\nDone"
    );
    assert_eq!(doc.num_pages, Some(2));
    assert_eq!(doc.title.as_deref(), Some("ODP Title"));
}

// ---------------------------------------------------------------- XLSX

fn xlsx_fixture() -> Vec<u8> {
    let content_types = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
<Default Extension="xml" ContentType="application/xml"/>
<Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>
<Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>
<Override PartName="/xl/worksheets/sheet2.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>
<Override PartName="/xl/sharedStrings.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sharedStrings+xml"/>
</Types>"#;
    let root_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#;
    let workbook = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Data" sheetId="1" r:id="rId1"/><sheet name="Empty" sheetId="2" r:id="rId3"/></sheets></workbook>"#;
    let wb_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/>
<Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/sharedStrings" Target="sharedStrings.xml"/>
<Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet2.xml"/>
</Relationships>"#;
    let shared = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<sst xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" count="3" uniqueCount="3"><si><t>Name</t></si><si><t>Score</t></si><si><t>alice</t></si></sst>"#;
    let sheet1 = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>
<row r="1"><c r="B1" t="s"><v>0</v></c><c r="C1" t="s"><v>1</v></c></row>
<row r="2"><c r="B2" t="s"><v>2</v></c><c r="C2"><v>1</v></c></row>
<row r="3"><c r="B3" t="inlineStr"><is><t>bob|x</t></is></c><c r="C3"><v>2.5</v></c></row>
<row r="5"><c r="B5" t="b"><v>1</v></c><c r="C5" t="e"><v>#DIV/0!</v></c></row>
</sheetData></worksheet>"#;
    let sheet2 = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData/></worksheet>"#;
    make_zip(
        &[
            ("[Content_Types].xml", content_types.as_bytes()),
            ("_rels/.rels", root_rels.as_bytes()),
            ("xl/workbook.xml", workbook.as_bytes()),
            ("xl/_rels/workbook.xml.rels", wb_rels.as_bytes()),
            ("xl/sharedStrings.xml", shared.as_bytes()),
            ("xl/worksheets/sheet1.xml", sheet1.as_bytes()),
            ("xl/worksheets/sheet2.xml", sheet2.as_bytes()),
        ],
        CompressionMethod::Deflated,
    )
}

#[test]
fn xlsx_sheet_to_table() {
    let doc = parse_document(DocKind::Xlsx, &xlsx_fixture()).unwrap();
    let expected = "## Data\n\n| Name | Score |\n| --- | --- |\n| alice | 1 |\n| bob\\|x | 2.5 |\n| true | #ERR |";
    assert_eq!(doc.markdown, expected);
    assert_eq!(doc.title, None);
    assert_eq!(doc.num_pages, None);
}

// ---------------------------------------------------------------- PDF

fn pdf_fixture() -> Vec<u8> {
    use lopdf::content::{Content, Operation};
    use lopdf::{Document, Object, Stream, dictionary};

    let mut doc = Document::with_version("1.5");
    let pages_id = doc.new_object_id();
    let font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    });
    let resources_id = doc.add_object(dictionary! {
        "Font" => dictionary! { "F1" => font_id },
    });
    let content = Content {
        operations: vec![
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec!["F1".into(), 24.into()]),
            Operation::new("Td", vec![100.into(), 600.into()]),
            Operation::new("Tj", vec![Object::string_literal("Hello PDF World")]),
            Operation::new("ET", vec![]),
        ],
    };
    let content_id = doc.add_object(Stream::new(dictionary! {}, content.encode().unwrap()));
    let empty_id = doc.add_object(Stream::new(dictionary! {}, Vec::new()));
    let media_box: Vec<Object> = vec![0.into(), 0.into(), 595.into(), 842.into()];
    let page1 = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "Contents" => content_id,
        "Resources" => resources_id,
        "MediaBox" => media_box.clone(),
    });
    let page2 = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "Contents" => empty_id,
        "Resources" => resources_id,
        "MediaBox" => media_box,
    });
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![page1.into(), page2.into()],
            "Count" => 2,
        }),
    );
    let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", catalog_id);
    let info_id = doc.add_object(dictionary! { "Title" => Object::string_literal("My PDF Title") });
    doc.trailer.set("Info", info_id);
    let mut out = Vec::new();
    doc.save_to(&mut out).unwrap();
    out
}

#[test]
fn pdf_text_title_pages_and_scanned_warning() {
    let doc = parse_document(DocKind::Pdf, &pdf_fixture()).unwrap();
    assert_eq!(doc.markdown, "Hello PDF World");
    assert_eq!(doc.title.as_deref(), Some("My PDF Title"));
    assert_eq!(doc.num_pages, Some(2));
    assert_eq!(
        doc.warnings,
        vec!["1 page(s) appear to be scanned images with no extractable text; local OCR is not enabled.".to_string()]
    );
}

#[test]
fn pdf_text_string_decoding() {
    let utf16 = [0xFE, 0xFF, 0x00, b'H', 0x00, 0xE9, 0x20, 0xAC];
    assert_eq!(pdf::decode_text_string(&utf16), "Hé€");
    assert_eq!(
        pdf::decode_text_string(b"Caf\xe9 \x80 \xa0"),
        "Café \u{2022} \u{20AC}"
    );
    let odd = [0xFE, 0xFF, 0x00, b'A', 0x00];
    assert_eq!(pdf::decode_text_string(&odd), "A");
}

#[test]
fn pdf_truncated_is_error() {
    let bytes = pdf_fixture();
    let truncated = &bytes[..bytes.len() / 3];
    // Lenient loading may recover something or fail, but must not panic.
    let _ = parse_document(DocKind::Pdf, truncated);
    assert!(parse_document(DocKind::Pdf, b"%PDF-1.7\n garbage").is_err());
}

// ---------------------------------------------------------------- RTF

#[test]
fn rtf_text_title_and_escapes() {
    let rtf = br#"{\rtf1\ansi\ansicpg1252\deff0{\fonttbl{\f0\fswiss Helvetica;}{\f1 Times New Roman;}}{\colortbl;\red0\green0\blue0;}{\stylesheet{\s0 Normal;}}
{\info{\title Test RTF Title}{\author Someone}}{\*\generator Riched20 10.0;}
\pard Caf\'e9 costs 5\u8364? today.\par
Second {\b bold} paragraph\line next line\par
{\*\bkmkstart x}Tab\tab here\~ok and \{braces\}\par
{\pict\pngblip 89504e470d0a}{\field{\*\fldinst HYPERLINK "http://x"}{\fldrslt link result}}\par
\uc2 two\u8212\'97\'97 fallback\par
\uc1\u-10179?\u-8704? emoji\par
}"#;
    let doc = parse_document(DocKind::Rtf, rtf).unwrap();
    let expected = "Café costs 5€ today.\n\n\
Second bold paragraph\nnext line\n\n\
Tab here ok and {braces}\n\n\
link result\n\n\
two\u{2014} fallback\n\n\
\u{1F600} emoji";
    assert_eq!(doc.markdown, expected);
    assert_eq!(doc.title.as_deref(), Some("Test RTF Title"));
    assert!(!doc.markdown.contains("Helvetica"));
}

#[test]
fn rtf_codepage_and_lists() {
    let rtf = br"{\rtf1\ansi\ansicpg1251{\pntext\'b7\tab}\'cf\'f0\'e8\'e2\'e5\'f2\par{\listtext \'b7\tab}Item\par}";
    let doc = parse_document(DocKind::Rtf, rtf).unwrap();
    assert_eq!(doc.markdown, "- Привет\n\n- Item");
}

#[test]
fn rtf_bin_and_deep_groups() {
    let mut rtf = b"{\\rtf1 before\\bin4 {}{} after ".to_vec();
    rtf.extend(std::iter::repeat_n(b'{', 100_000));
    rtf.extend_from_slice(b"deep");
    rtf.extend(std::iter::repeat_n(b'}', 100_001));
    let doc = parse_document(DocKind::Rtf, &rtf).unwrap();
    assert_eq!(doc.markdown, "before after deep");
}

// ---------------------------------------------------------------- EPUB

fn epub_fixture() -> Vec<u8> {
    let container = r#"<?xml version="1.0"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#;
    let opf = r#"<?xml version="1.0" encoding="UTF-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="id">
<metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>EPUB Title</dc:title></metadata>
<manifest>
<item id="c1" href="Text/chapter%201.xhtml" media-type="application/xhtml+xml"/>
<item id="c2" href="Text/ch2.xhtml#frag" media-type="application/xhtml+xml"/>
<item id="css" href="Styles/s.css" media-type="text/css"/>
<item id="gone" href="Text/missing.xhtml" media-type="application/xhtml+xml"/>
</manifest>
<spine><itemref idref="c2"/><itemref idref="css"/><itemref idref="gone"/><itemref idref="c1"/></spine>
</package>"#;
    make_zip(
        &[
            ("mimetype", b"application/epub+zip"),
            ("META-INF/container.xml", container.as_bytes()),
            ("OEBPS/content.opf", opf.as_bytes()),
            (
                "OEBPS/Text/chapter 1.xhtml",
                b"<html><body><p>First chapter</p></body></html>",
            ),
            (
                "OEBPS/Text/ch2.xhtml",
                b"\xEF\xBB\xBF<html><body><p>Second chapter</p></body></html>",
            ),
            ("OEBPS/Styles/s.css", b"p{}"),
        ],
        CompressionMethod::Deflated,
    )
}

#[test]
fn epub_title_and_spine_order() {
    let book = extract_epub(&epub_fixture()).unwrap();
    assert_eq!(book.title.as_deref(), Some("EPUB Title"));
    let paths: Vec<&str> = book.chapters.iter().map(|c| c.path.as_str()).collect();
    assert_eq!(
        paths,
        vec!["OEBPS/Text/ch2.xhtml", "OEBPS/Text/chapter 1.xhtml"]
    );
    assert!(book.chapters[0].html.starts_with("<html>"));
    assert!(book.chapters[0].html.contains("Second chapter"));
    assert!(book.chapters[1].html.contains("First chapter"));
}

#[test]
fn epub_via_parse_document_is_redirected() {
    assert_eq!(
        parse_document(DocKind::Epub, &epub_fixture()),
        Err("use extract_epub".to_string())
    );
    assert!(extract_epub(b"not a zip").is_err());
    let no_container = make_zip(
        &[("mimetype", b"application/epub+zip")],
        CompressionMethod::Stored,
    );
    assert!(extract_epub(&no_container).is_err());
}

// ---------------------------------------------------------------- zip_kind

#[test]
fn zip_kind_detection() {
    assert_eq!(zip_kind(&docx_fixture()), Some(DocKind::Docx));
    assert_eq!(zip_kind(&xlsx_fixture()), Some(DocKind::Xlsx));
    assert_eq!(zip_kind(&pptx_fixture()), Some(DocKind::Pptx));
    assert_eq!(zip_kind(&odt_fixture()), Some(DocKind::Odt));
    assert_eq!(zip_kind(&odp_fixture()), Some(DocKind::Odp));
    assert_eq!(zip_kind(&epub_fixture()), Some(DocKind::Epub));
    let ods = make_zip(
        &[(
            "mimetype",
            b"application/vnd.oasis.opendocument.spreadsheet",
        )],
        CompressionMethod::Stored,
    );
    assert_eq!(zip_kind(&ods), Some(DocKind::Ods));
    let plain = make_zip(
        &[("notes/readme.txt", b"just a file")],
        CompressionMethod::Deflated,
    );
    assert_eq!(zip_kind(&plain), None);
    assert_eq!(zip_kind(b"PK\x03\x04 broken"), None);
    assert_eq!(zip_kind(b""), None);
}

// ---------------------------------------------------------------- gfm_table

#[test]
fn gfm_table_escaping_and_padding() {
    let rows = vec![
        vec!["A".to_string(), "B|C".to_string()],
        vec!["multi\nline   cell".to_string()],
        vec![String::new(), "x".to_string(), "extra".to_string()],
    ];
    let expected = "| A | B\\|C | |\n| --- | --- | --- |\n| multi line cell | | |\n| | x | extra |";
    assert_eq!(gfm_table(&rows), expected);
    assert_eq!(gfm_table(&[]), "");
    assert_eq!(gfm_table(&[vec![]]), "");
}

// ---------------------------------------------------------------- DOC / PPT

/// Builds a compound file from named streams.
fn make_cfb(streams: &[(&str, &[u8])]) -> Vec<u8> {
    let mut comp = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
    for (name, data) in streams {
        let mut stream = comp.create_stream(name).unwrap();
        stream.write_all(data).unwrap();
    }
    comp.flush().unwrap();
    comp.into_inner().into_inner()
}

/// A minimal Word 97 document with one compressed and one UTF-16 piece.
fn doc_fixture() -> Vec<u8> {
    let piece1: Vec<u8> = b"Hello DOC\rCaf\xe9 \x13 PAGE \x141\x15\r".to_vec();
    let piece2: Vec<u16> = "A\u{7}B\u{7}\u{7}Ünicode €\r".encode_utf16().collect();
    let text1_off = 0x800usize;
    let text2_off = 0xA00usize;

    let mut word = vec![0u8; 0xC00];
    word[0..2].copy_from_slice(&0xA5ECu16.to_le_bytes());
    word[2..4].copy_from_slice(&0x00C1u16.to_le_bytes());
    word[0x0A..0x0C].copy_from_slice(&0x0200u16.to_le_bytes());
    word[32..34].copy_from_slice(&14u16.to_le_bytes());
    let rg_lw = 34 + 28;
    word[rg_lw..rg_lw + 2].copy_from_slice(&22u16.to_le_bytes());
    let ccp_text = (piece1.len() + piece2.len()) as u32;
    word[rg_lw + 2 + 12..rg_lw + 2 + 16].copy_from_slice(&ccp_text.to_le_bytes());
    let cb_pos = rg_lw + 2 + 88;
    word[cb_pos..cb_pos + 2].copy_from_slice(&93u16.to_le_bytes());
    let clx_pos = cb_pos + 2 + 33 * 8;
    assert_eq!(
        clx_pos, 0x01A2,
        "fcClx must sit at 0x01A2 in a standard FIB"
    );
    word[text1_off..text1_off + piece1.len()].copy_from_slice(&piece1);
    for (i, unit) in piece2.iter().enumerate() {
        word[text2_off + i * 2..text2_off + i * 2 + 2].copy_from_slice(&unit.to_le_bytes());
    }

    let mut clx = vec![0x01, 0x02, 0x00, 0xAA, 0xBB, 0x02];
    let n1 = piece1.len() as u32;
    let n2 = piece2.len() as u32;
    let mut plc = Vec::new();
    for cp in [0, n1, n1 + n2] {
        plc.extend_from_slice(&cp.to_le_bytes());
    }
    for fc in [((text1_off as u32) * 2) | 0x4000_0000, text2_off as u32] {
        plc.extend_from_slice(&0u16.to_le_bytes());
        plc.extend_from_slice(&fc.to_le_bytes());
        plc.extend_from_slice(&0u16.to_le_bytes());
    }
    clx.extend_from_slice(&(plc.len() as u32).to_le_bytes());
    clx.extend_from_slice(&plc);
    let mut table = vec![0u8; 16];
    let fc_clx = table.len() as u32;
    table.extend_from_slice(&clx);
    word[clx_pos..clx_pos + 4].copy_from_slice(&fc_clx.to_le_bytes());
    word[clx_pos + 4..clx_pos + 8].copy_from_slice(&(clx.len() as u32).to_le_bytes());

    make_cfb(&[("WordDocument", &word), ("1Table", &table)])
}

#[test]
fn doc_piece_table_text() {
    let doc = parse_document(DocKind::Doc, &doc_fixture()).unwrap();
    assert_eq!(doc.markdown, "Hello DOC\n\nCafé 1\n\nA | B\nÜnicode €");
    assert!(doc.warnings.is_empty(), "{:?}", doc.warnings);
}

#[test]
fn doc_fallback_scan_without_table_stream() {
    let mut word = vec![0u8; 0x400];
    let text: Vec<u16> = "Recovered paragraph text".encode_utf16().collect();
    for (i, unit) in text.iter().enumerate() {
        word[0x200 + i * 2..0x200 + i * 2 + 2].copy_from_slice(&unit.to_le_bytes());
    }
    let bytes = make_cfb(&[("WordDocument", &word)]);
    let doc = parse_document(DocKind::Doc, &bytes).unwrap();
    assert!(
        doc.markdown.contains("Recovered paragraph text"),
        "{:?}",
        doc.markdown
    );
    assert!(!doc.warnings.is_empty());
}

/// Encodes one PPT record.
fn ppt_record(ver: u16, rec_type: u16, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&ver.to_le_bytes());
    out.extend_from_slice(&rec_type.to_le_bytes());
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(body);
    out
}

#[test]
fn ppt_text_atoms() {
    let chars: Vec<u8> = "Title one\rBody line"
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    let master_text: Vec<u8> = "Click to edit Master"
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    let mut slide_list = ppt_record(0x0000, 0x0F9F, &[0, 0, 0, 0]);
    slide_list.extend(ppt_record(0x0000, 0x0FA0, &chars));
    slide_list.extend(ppt_record(0x0000, 0x0FA8, b"Bytes text"));
    let mut document = ppt_record(0x000F, 0x0FF0, &slide_list);
    document.extend(ppt_record(
        0x000F,
        0x03F8,
        &ppt_record(0x0000, 0x0FA0, &master_text),
    ));
    let mut stream = ppt_record(0x000F, 0x03E8, &document);
    // A trailing record whose length overruns the buffer.
    stream.extend_from_slice(&[0x00, 0x00, 0xA0, 0x0F, 0xFF, 0xFF, 0xFF, 0x7F, b'Z', 0]);
    let bytes = make_cfb(&[("PowerPoint Document", &stream)]);
    let doc = parse_document(DocKind::Ppt, &bytes).unwrap();
    assert_eq!(doc.markdown, "Title one\n\nBody line\n\nBytes text\n\nZ");
}

// ---------------------------------------------------------------- robustness

/// Deterministic pseudo-random bytes (xorshift).
fn noise(len: usize, mut seed: u64) -> Vec<u8> {
    (0..len)
        .map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed & 0xFF) as u8
        })
        .collect()
}

#[test]
fn corrupt_input_is_error_for_every_kind() {
    let mut inputs: Vec<Vec<u8>> = vec![
        Vec::new(),
        b"this is not a document at all \x00\x01\x02".to_vec(),
        noise(4096, 0x9E37_79B9_7F4A_7C15),
        noise(100, 42),
    ];
    // A CFB signature followed by garbage, and a ZIP signature followed by garbage.
    let mut fake_cfb = vec![0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
    fake_cfb.extend(noise(2048, 7));
    inputs.push(fake_cfb);
    let mut fake_zip = b"PK\x03\x04".to_vec();
    fake_zip.extend(noise(2048, 11));
    inputs.push(fake_zip);

    for kind in ALL_KINDS {
        for input in &inputs {
            let result = dispatch(kind, input);
            assert!(result.is_err(), "{kind:?} accepted garbage: {result:?}");
        }
    }
    for input in &inputs {
        assert!(epub::extract(input).is_err());
    }
}

#[test]
fn truncated_and_mangled_fixtures_never_panic() {
    let fixtures: Vec<(DocKind, Vec<u8>)> = vec![
        (DocKind::Docx, docx_fixture()),
        (DocKind::Pptx, pptx_fixture()),
        (DocKind::Odt, odt_fixture()),
        (DocKind::Odp, odp_fixture()),
        (DocKind::Xlsx, xlsx_fixture()),
        (DocKind::Pdf, pdf_fixture()),
        (DocKind::Doc, doc_fixture()),
    ];
    for (kind, bytes) in fixtures {
        for cut in [
            1,
            10,
            bytes.len() / 4,
            bytes.len() / 2,
            bytes.len().saturating_sub(5),
        ] {
            let _ = dispatch(kind, bytes.get(..cut).unwrap_or_default());
        }
        for seed in 1..6u64 {
            let mut mangled = bytes.clone();
            let flips = noise(32, seed);
            for pair in flips.chunks(2) {
                let pos =
                    (usize::from(pair[0]) * 131 + usize::from(pair[1]) * 7919) % mangled.len();
                mangled[pos] ^= 0x5A;
            }
            let _ = dispatch(kind, &mangled);
        }
    }
}

#[test]
fn odf_repeat_amplification_is_budgeted() {
    let row = r#"<table:table-row table:number-rows-repeated="50"><table:table-cell table:number-columns-repeated="50"><text:p>x</text:p></table:table-cell><table:table-cell table:number-columns-repeated="50"><text:p>y</text:p></table:table-cell></table:table-row>"#;
    let table = format!("<table:table>{}</table:table>", row.repeat(4));
    let content = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><office:document-content {ODF_NS}><office:body><office:text>{}</office:text></office:body></office:document-content>"#,
        table.repeat(400)
    );
    let bytes = make_zip(
        &[("content.xml", content.as_bytes())],
        CompressionMethod::Deflated,
    );
    let doc = parse_document(DocKind::Odt, &bytes).unwrap();
    assert!(
        doc.warnings.iter().any(|w| w.contains("tables exceed")),
        "{:?}",
        doc.warnings
    );
    // 1,000,000 cells at most, each rendered as "| x " (4 bytes) plus separators.
    assert!(
        doc.markdown.len() < 8 * 1024 * 1024,
        "{}",
        doc.markdown.len()
    );
}

#[test]
fn docx_grid_span_amplification_is_budgeted() {
    let row = r#"<w:tr><w:tc><w:tcPr><w:gridSpan w:val="4000000000"/></w:tcPr><w:p><w:r><w:t>x</w:t></w:r></w:p></w:tc></w:tr>"#;
    let document = format!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:tbl>{}</w:tbl></w:body></w:document>"#,
        row.repeat(20_000)
    );
    let bytes = make_zip(
        &[("word/document.xml", document.as_bytes())],
        CompressionMethod::Deflated,
    );
    let doc = parse_document(DocKind::Docx, &bytes).unwrap();
    assert!(
        doc.warnings.iter().any(|w| w.contains("tables exceed")),
        "{:?}",
        doc.warnings
    );
}

#[test]
fn odf_heading_in_list_and_generated_slide_names() {
    let content = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><office:document-content {ODF_NS}><office:body><office:text>
<text:list><text:list-item><text:h text:outline-level="2">Numbered heading</text:h></text:list-item></text:list>
</office:text></office:body></office:document-content>"#
    );
    let bytes = make_zip(
        &[("content.xml", content.as_bytes())],
        CompressionMethod::Stored,
    );
    let doc = parse_document(DocKind::Odt, &bytes).unwrap();
    assert_eq!(doc.markdown, "## Numbered heading");

    let content = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><office:document-content {ODF_NS}><office:body><office:presentation>
<draw:page draw:name="Slide 1"><draw:frame><draw:text-box><text:p>One</text:p></draw:text-box></draw:frame></draw:page>
</office:presentation></office:body></office:document-content>"#
    );
    let bytes = make_zip(
        &[("content.xml", content.as_bytes())],
        CompressionMethod::Stored,
    );
    let doc = parse_document(DocKind::Odp, &bytes).unwrap();
    assert_eq!(doc.markdown, "## Slide 1\n\nOne");
}

#[test]
fn xlsx_oversized_entry_is_rejected_before_calamine() {
    let mut original = xlsx_fixture();
    let mut archive = zip::ZipArchive::new(Cursor::new(&mut original)).unwrap();
    let mut entries: Vec<(String, Vec<u8>)> = Vec::new();
    for i in 0..archive.len() {
        let mut f = archive.by_index(i).unwrap();
        let name = f.name().unwrap().to_string();
        let mut data = Vec::new();
        std::io::Read::read_to_end(&mut f, &mut data).unwrap();
        entries.push((name, data));
    }
    // Calamine resolves sheet parts from relationship targets, so every
    // entry is pre-flighted, whatever its extension.
    entries.push((
        "xl/media/image1.png".to_string(),
        vec![0u8; 65 * 1024 * 1024],
    ));
    let refs: Vec<(&str, &[u8])> = entries
        .iter()
        .map(|(n, d)| (n.as_str(), d.as_slice()))
        .collect();
    let bytes = make_zip(&refs, CompressionMethod::Stored);
    let err = parse_document(DocKind::Xlsx, &bytes).unwrap_err();
    assert!(err.contains("64 MiB"), "{err}");
}

#[test]
fn ods_sheet_to_table() {
    let manifest = r#"<?xml version="1.0" encoding="UTF-8"?>
<manifest:manifest xmlns:manifest="urn:oasis:names:tc:opendocument:xmlns:manifest:1.0" manifest:version="1.2"><manifest:file-entry manifest:full-path="/" manifest:media-type="application/vnd.oasis.opendocument.spreadsheet"/><manifest:file-entry manifest:full-path="content.xml" manifest:media-type="text/xml"/></manifest:manifest>"#;
    let content = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<office:document-content {ODF_NS} office:version="1.2"><office:body><office:spreadsheet>
<table:table table:name="Stock">
<table:table-row><table:table-cell/><table:table-cell office:value-type="string"><text:p>Item</text:p></table:table-cell><table:table-cell office:value-type="string"><text:p>Qty</text:p></table:table-cell></table:table-row>
<table:table-row><table:table-cell/><table:table-cell office:value-type="string"><text:p>apple</text:p></table:table-cell><table:table-cell office:value-type="float" office:value="3"><text:p>3</text:p></table:table-cell></table:table-row>
<table:table-row table:number-rows-repeated="3"><table:table-cell table:number-columns-repeated="3"/></table:table-row>
<table:table-row><table:table-cell/><table:table-cell office:value-type="string"><text:p>pear</text:p></table:table-cell><table:table-cell office:value-type="float" office:value="2.5"><text:p>2.5</text:p></table:table-cell></table:table-row>
<table:table-row><table:table-cell/><table:table-cell office:value-type="boolean" office:boolean-value="true"><text:p>TRUE</text:p></table:table-cell></table:table-row>
</table:table>
<table:table table:name="Blank"><table:table-row><table:table-cell/></table:table-row></table:table>
</office:spreadsheet></office:body></office:document-content>"#
    );
    let bytes = make_zip(
        &[
            (
                "mimetype",
                b"application/vnd.oasis.opendocument.spreadsheet",
            ),
            ("META-INF/manifest.xml", manifest.as_bytes()),
            ("content.xml", content.as_bytes()),
        ],
        CompressionMethod::Deflated,
    );
    let doc = parse_document(DocKind::Ods, &bytes).unwrap();
    assert_eq!(
        doc.markdown,
        "## Stock\n\n| Item | Qty |\n| --- | --- |\n| apple | 3 |\n| pear | 2.5 |\n| true | |"
    );
    assert_eq!(zip_kind(&bytes), Some(DocKind::Ods));
}

#[test]
fn rtf_bytes_resembling_a_bom_are_not_sniffed() {
    let rtf = b"{\\rtf1\\ansi\\ansicpg1251 \\'e3\\'f3\\'eb{\\b \\'ff\\'fe}\\par}";
    let doc = parse_document(DocKind::Rtf, rtf).unwrap();
    assert_eq!(doc.markdown, "\u{0433}\u{0443}\u{043B}\u{044F}\u{044E}");
}

#[test]
fn doc_overlapping_pieces_are_bounded() {
    // 100,000 pieces that all map onto the same 2 KiB of text.
    let mut word = vec![b'a'; 0x1000];
    word[0..2].copy_from_slice(&0xA5ECu16.to_le_bytes());
    word[0x0A..0x0C].copy_from_slice(&0u16.to_le_bytes());
    word[32..34].copy_from_slice(&14u16.to_le_bytes());
    word[62..64].copy_from_slice(&22u16.to_le_bytes());
    word[76..80].copy_from_slice(&0u32.to_le_bytes());
    word[152..154].copy_from_slice(&93u16.to_le_bytes());
    let pieces = 100_000u32;
    let mut plc = Vec::new();
    for i in 0..=pieces {
        plc.extend_from_slice(&(i * 0x800).to_le_bytes());
    }
    for _ in 0..pieces {
        plc.extend_from_slice(&0u16.to_le_bytes());
        plc.extend_from_slice(&((0x800u32 * 2) | 0x4000_0000).to_le_bytes());
        plc.extend_from_slice(&0u16.to_le_bytes());
    }
    let mut table = vec![0x02];
    table.extend_from_slice(&(plc.len() as u32).to_le_bytes());
    table.extend_from_slice(&plc);
    word[0x1A2..0x1A6].copy_from_slice(&0u32.to_le_bytes());
    word[0x1A6..0x1AA].copy_from_slice(&(table.len() as u32).to_le_bytes());
    let bytes = make_cfb(&[("WordDocument", &word), ("0Table", &table)]);
    let doc = parse_document(DocKind::Doc, &bytes).unwrap();
    assert!(!doc.markdown.is_empty());
    assert!(
        doc.markdown.len() <= 2 * 1024 * 1024,
        "{}",
        doc.markdown.len()
    );
}
