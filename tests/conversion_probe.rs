use std::io::Write;
use std::sync::Arc;

use pst2md::config::Settings;
use pst2md::markdown::{
    ExportAttachment, ExportEmail, build_export_markdown, convert_attachment,
    email_body_to_markdown,
};

fn settings(temp: &tempfile::TempDir) -> Arc<Settings> {
    Arc::new(Settings {
        data_dir: temp.path().to_path_buf(),
        db_path: temp.path().join("pst2md.db"),
        db_path_pinned: false,
        host: "127.0.0.1".parse().unwrap(),
        port: 0,
        chunk_size: 50 * 1024 * 1024,
        max_pst_bytes: 15 * 1024_u64.pow(3),
        max_attachment_bytes: 250 * 1024 * 1024,
        max_body_bytes: 20 * 1024 * 1024,
        batch_size: 100,
        max_xlsx_rows: 1000,
        max_spreadsheet_cols: 32,
        max_pdf_pages: 100,
        headless: true,
        allowed_source_dirs: Vec::new(),
    })
}

#[test]
fn converts_docx_paragraphs_and_headings() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("sample.docx");
    let file = std::fs::File::create(&path).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    let options = zip::write::SimpleFileOptions::default();
    zip.start_file("word/document.xml", options).unwrap();
    let xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>
<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Heading One</w:t></w:r></w:p>
<w:p><w:r><w:t>Plain </w:t></w:r><w:r><w:t>paragraph</w:t></w:r></w:p>
<w:p><w:pPr><w:numPr/></w:pPr><w:r><w:t>List item</w:t></w:r></w:p>
</w:body></w:document>"#;
    zip.write_all(xml.as_bytes()).unwrap();
    zip.finish().unwrap();

    let result = convert_attachment(
        &path,
        "sample.docx",
        Some("application/vnd.openxmlformats-officedocument.wordprocessingml.document"),
        &settings(&temp),
    );
    println!("{}", result.markdown);
    assert_eq!(result.status, "converted");
    assert!(result.markdown.contains("# Heading One"));
    assert!(result.markdown.contains("Plain paragraph"));
    assert!(result.markdown.contains("- List item"));
}

#[test]
fn cleans_html_and_strips_tracking_images() {
    let html = r#"<html><head><style>p{color:red}</style></head><body>
        <h1>Title</h1><p>Hello <a href="https://example.com">link</a></p>
        <img src="https://tracker.example/pixel.png"><script>alert(1)</script>
        <p style="display:none">Hidden tracker text</p></body></html>"#;
    let markdown = email_body_to_markdown(Some(html), Some("fallback"), 1024 * 1024);
    println!("{markdown}");
    assert!(markdown.contains("# Title"));
    assert!(markdown.contains("[link](https://example.com)"));
    assert!(!markdown.contains("alert(1)"));
    assert!(!markdown.contains("tracker.example"));
    assert!(!markdown.contains("color:red"));
}

#[test]
fn writes_yaml_export_with_relative_attachment_links() {
    let temp = tempfile::tempdir().unwrap();
    let export = temp.path().join("exports").join("Inbox").join("2024").join("01");
    let attachment_dir = temp.path().join("attachments").join("7");
    std::fs::create_dir_all(&attachment_dir).unwrap();
    std::fs::write(attachment_dir.join("01-report.pdf"), b"pdf").unwrap();
    std::fs::write(attachment_dir.join("01-report.md"), b"# report").unwrap();
    let markdown_path = export.join("2024-01-01_test-7.md");
    let email = ExportEmail {
        message_id: "<test@example>".to_string(),
        subject: "Test message".to_string(),
        sender_name: "Alice".to_string(),
        sender_address: "alice@example.com".to_string(),
        recipients_to: vec!["Bob <bob@example.com>".to_string()],
        recipients_cc: Vec::new(),
        date_utc: Some("2024-01-01T10:00:00Z".to_string()),
        folder: "Inbox".to_string(),
        body_markdown: "Hello.".to_string(),
    };
    let attachments = vec![ExportAttachment {
        filename: "report.pdf".to_string(),
        content_type: Some("application/pdf".to_string()),
        size_bytes: 3,
        raw_path: Some(attachment_dir.join("01-report.pdf")),
        markdown_path: Some(attachment_dir.join("01-report.md")),
        conversion_status: "converted".to_string(),
    }];
    let text = build_export_markdown(&email, &attachments, &markdown_path).unwrap();
    println!("{text}");
    assert!(text.starts_with("---\nmessage_id: <test@example>"));
    assert!(text.contains("subject: Test message"));
    assert!(text.contains("raw: ../../../../attachments/7/01-report.pdf"));
    assert!(text.contains("# Test message"));
    assert!(text.contains("## Attachments"));
    assert!(text.contains("Hello."));
}

#[test]
fn keeps_markdown_links_and_bounds_markdown_tables() {
    let html = "<table><tr><th>A</th><th></th><th></th></tr><tr><td>1</td><td>2</td><td></td></tr></table>";
    let markdown = email_body_to_markdown(Some(html), None, 1024 * 1024);
    println!("{markdown}");
    assert!(markdown.contains("| A |"));
    assert!(markdown.contains("| 1 | 2 |"));
    assert!(!markdown.contains("|  |  |"));
}
