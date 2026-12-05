use std::fs::{self, File};
use std::io::Read;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{Context, Result, anyhow, bail};
use regex::Regex;
use serde::Serialize;

use crate::config::Settings;
use crate::utils::{
    escape_markdown_link_label, relative_posix, sanitize_filename, slugify, truncate_text,
};

pub const SUPPORTED_EXTENSIONS: &[&str] = &[
    "pdf", "docx", "xlsx", "xlsm", "xls", "pptx", "csv", "txt", "md", "markdown", "log", "html",
    "htm", "eml", "msg",
];

const MAX_ZIP_UNCOMPRESSED: u64 = 512 * 1024 * 1024;
const MAX_ZIP_ENTRIES: usize = 20_000;
const MAX_CONVERTED_CHARS: usize = 50_000_000;

#[derive(Debug, Clone)]
pub struct ConversionResult {
    pub status: &'static str,
    pub markdown: String,
    pub error: Option<String>,
}

impl ConversionResult {
    fn converted(markdown: String) -> Self {
        Self {
            status: "converted",
            markdown,
            error: None,
        }
    }

    fn unsupported(message: impl Into<String>) -> Self {
        Self {
            status: "unsupported",
            markdown: String::new(),
            error: Some(message.into()),
        }
    }

    fn failed(message: impl Into<String>) -> Self {
        Self {
            status: "failed",
            markdown: String::new(),
            error: Some(message.into()),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ExportEmail {
    pub message_id: String,
    pub subject: String,
    pub sender_name: String,
    pub sender_address: String,
    pub recipients_to: Vec<String>,
    pub recipients_cc: Vec<String>,
    pub date_utc: Option<String>,
    pub folder: String,
    pub body_markdown: String,
}

#[derive(Debug, Clone)]
pub struct ExportAttachment {
    pub filename: String,
    pub content_type: Option<String>,
    pub size_bytes: i64,
    pub raw_path: Option<PathBuf>,
    pub markdown_path: Option<PathBuf>,
    pub conversion_status: String,
}

fn data_uri_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(r#"data:image/[^\s)"']{0,100};base64,[A-Za-z0-9+/=\s]{100,}"#).expect("regex")
    })
}

fn markdown_image_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| Regex::new(r"!\[[^\]]*\]\([^)]*\)").expect("regex"))
}

fn cleanup_markdown(value: &str) -> String {
    let value = data_uri_regex().replace_all(value, "[inline image omitted]");
    let value = markdown_image_regex().replace_all(&value, "");
    let value = value
        .replace('\u{0000}', "")
        .replace('\u{00a0}', " ")
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let mut lines: Vec<String> = value
        .lines()
        .map(|line| line.trim_end().to_string())
        .collect();
    while lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop();
    }
    while lines.first().is_some_and(|line| line.is_empty()) {
        lines.remove(0);
    }
    let mut out = String::new();
    let mut blanks = 0usize;
    for line in lines {
        if line.trim().is_empty() {
            blanks += 1;
            if blanks <= 2 {
                out.push('\n');
            }
        } else {
            blanks = 0;
            out.push_str(&line);
            out.push('\n');
        }
    }
    out.trim().to_string()
}

fn truncate_input(value: &str, max_bytes: usize) -> &str {
    if value.len() <= max_bytes {
        return value;
    }
    let mut end = max_bytes;
    while end > 0 && !value.is_char_boundary(end) {
        end -= 1;
    }
    &value[..end]
}

fn html_converter() -> &'static htmd::HtmlToMarkdown {
    static CONVERTER: OnceLock<htmd::HtmlToMarkdown> = OnceLock::new();
    CONVERTER.get_or_init(|| {
        htmd::HtmlToMarkdown::builder()
            .skip_tags(vec![
                "script", "style", "head", "meta", "link", "iframe", "object", "embed", "noscript",
                "svg", "canvas", "img", "input", "button", "form", "template",
            ])
            .build()
    })
}

pub fn html_to_markdown(html: &str, max_bytes: usize) -> String {
    if html.trim().is_empty() {
        return String::new();
    }
    let html = truncate_input(html, max_bytes);
    let markdown = html_converter()
        .convert(html)
        .unwrap_or_else(|_| mail_markdown::html_to_text(html));
    cleanup_markdown(&markdown)
}

pub fn plain_text_to_markdown(text: &str, max_bytes: usize) -> String {
    let text = truncate_input(text, max_bytes);
    cleanup_markdown(text)
}

pub fn email_body_to_markdown(
    html: Option<&str>,
    text: Option<&str>,
    max_bytes: usize,
) -> String {
    let from_html = html.map(|html| html_to_markdown(html, max_bytes)).unwrap_or_default();
    if !from_html.trim().is_empty() {
        return from_html;
    }
    text.map(|text| plain_text_to_markdown(text, max_bytes))
        .unwrap_or_default()
}

pub fn infer_content_type(filename: &str, supplied: Option<&str>) -> String {
    if let Some(value) = supplied {
        let trimmed = value.split(';').next().unwrap_or(value).trim();
        if !trimmed.is_empty() && trimmed != "application/octet-stream" {
            return trimmed.to_ascii_lowercase();
        }
    }
    mime_guess::from_path(filename)
        .first_raw()
        .unwrap_or("application/octet-stream")
        .to_ascii_lowercase()
}

pub fn conversion_extension(filename: &str, content_type: Option<&str>) -> String {
    let ext = Path::new(filename)
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if !ext.is_empty() {
        return ext;
    }
    match content_type.unwrap_or("").split(';').next().unwrap_or("").trim() {
        "application/pdf" => "pdf",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document" => "docx",
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" => "xlsx",
        "application/vnd.openxmlformats-officedocument.presentationml.presentation" => "pptx",
        "text/csv" => "csv",
        "text/html" => "html",
        "text/plain" => "txt",
        "message/rfc822" => "eml",
        "application/vnd.ms-outlook" => "msg",
        _ => "",
    }
    .to_string()
}

fn decode_text(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(&bytes[3..]).into_owned();
    }
    if bytes.starts_with(&[0xFF, 0xFE]) {
        let (text, _, _) = encoding_rs::UTF_16LE.decode(&bytes[2..]);
        return text.into_owned();
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        let (text, _, _) = encoding_rs::UTF_16BE.decode(&bytes[2..]);
        return text.into_owned();
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.to_string();
    }
    let mut detector = chardetng::EncodingDetector::new();
    detector.feed(bytes, true);
    let encoding = detector.guess(None, true);
    let (text, _, _) = encoding.decode(bytes);
    text.into_owned()
}

fn read_text_file(path: &Path) -> Result<String> {
    let bytes = fs::read(path).with_context(|| format!("read {}", path.display()))?;
    Ok(decode_text(&bytes))
}

fn escape_table_cell(value: &str) -> String {
    value
        .replace('\r', " ")
        .replace('\n', "<br>")
        .replace('|', "\\|")
        .trim()
        .to_string()
}

fn markdown_table(rows: &[Vec<String>], max_cols: usize) -> String {
    let mut cleaned: Vec<Vec<String>> = rows
        .iter()
        .map(|row| {
            row.iter()
                .take(max_cols)
                .map(|cell| escape_table_cell(cell))
                .collect::<Vec<_>>()
        })
        .filter(|row| row.iter().any(|cell| !cell.trim().is_empty()))
        .collect();
    if cleaned.is_empty() {
        return String::new();
    }
    cleaned.retain(|row| !row.iter().all(|cell| cell.trim().is_empty()));
    if cleaned.is_empty() {
        return String::new();
    }
    for row in &mut cleaned {
        while row.last().is_some_and(|cell| cell.trim().is_empty()) {
            row.pop();
        }
    }
    let width = cleaned
        .iter()
        .map(Vec::len)
        .max()
        .unwrap_or(1)
        .clamp(1, max_cols);
    for row in &mut cleaned {
        row.resize(width, String::new());
    }
    let mut out = String::new();
    out.push_str("| ");
    out.push_str(&cleaned[0].join(" | "));
    out.push_str(" |\n| ");
    out.push_str(&vec!["---"; width].join(" | "));
    out.push_str(" |\n");
    for row in cleaned.iter().skip(1) {
        out.push_str("| ");
        out.push_str(&row.join(" | "));
        out.push_str(" |\n");
    }
    out.trim_end().to_string()
}

fn xml_text(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    quick_xml::escape::unescape(&text)
        .map(|value| value.into_owned())
        .unwrap_or_else(|_| text.into_owned())
}

fn is_ole_document(path: &Path) -> bool {
    let mut header = [0u8; 8];
    File::open(path)
        .and_then(|mut file| file.read_exact(&mut header))
        .map(|_| header == [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1])
        .unwrap_or(false)
}

fn read_zip_member(path: &Path, member: &str, limit: u64) -> Result<String> {
    let file = File::open(path)?;
    let mut archive = zip::ZipArchive::new(file)
        .map_err(|error| anyhow!("could not read Office Open XML archive: {error}"))?;
    inspect_zip(&mut archive)?;
    let mut entry = archive
        .by_name(member)
        .map_err(|error| anyhow!("could not read {member}: {error}"))?;
    let mut bytes = Vec::new();
    entry
        .by_ref()
        .take(limit)
        .read_to_end(&mut bytes)
        .with_context(|| format!("could not inflate {member}"))?;
    String::from_utf8(bytes).map_err(|_| anyhow!("{member} is not valid UTF-8 XML"))
}

fn inspect_zip(archive: &mut zip::ZipArchive<File>) -> Result<()> {
    if archive.len() > MAX_ZIP_ENTRIES {
        bail!("Office document contains too many files to convert safely");
    }
    let mut total = 0u64;
    for index in 0..archive.len() {
        let entry = archive
            .by_index(index)
            .with_context(|| format!("could not inspect archive entry #{index}"))?;
        total = total.saturating_add(entry.size());
        if total > MAX_ZIP_UNCOMPRESSED {
            bail!("Office document expands beyond the 512 MiB safety limit");
        }
    }
    Ok(())
}

fn docx_markdown(path: &Path) -> Result<String> {
    if is_ole_document(path) {
        bail!("The document is password-protected or in a legacy binary Word format.");
    }
    let xml = read_zip_member(path, "word/document.xml", 256 * 1024 * 1024)?;
    let mut reader = quick_xml::Reader::from_str(&xml);
    reader.config_mut().trim_text(false);
    let mut blocks: Vec<String> = Vec::new();
    let mut paragraph = String::new();
    let mut in_text = false;
    let mut in_paragraph = false;
    let mut style = String::new();
    let mut bullet = false;
    loop {
        match reader.read_event() {
            Ok(quick_xml::events::Event::Start(event)) => {
                let name = event.local_name();
                match name.as_ref() {
                    b"p" => {
                        paragraph.clear();
                        in_paragraph = true;
                        style.clear();
                        bullet = false;
                    }
                    b"t" => in_text = true,
                    b"tab" => {
                        if in_paragraph {
                            paragraph.push(' ');
                        }
                    }
                    b"br" => {
                        if in_paragraph {
                            paragraph.push('\n');
                        }
                    }
                    b"pStyle" => {
                        for attr in event.attributes().flatten() {
                            if attr.key.local_name().as_ref() == b"val" {
                                style = attr
                                    .unescape_value()
                                    .map(|value| value.to_string())
                                    .unwrap_or_default();
                            }
                        }
                    }
                    b"numPr" => bullet = true,
                    _ => {}
                }
            }
            Ok(quick_xml::events::Event::Empty(event)) => {
                let name = event.local_name();
                match name.as_ref() {
                    b"tab" => {
                        if in_paragraph {
                            paragraph.push(' ');
                        }
                    }
                    b"br" => {
                        if in_paragraph {
                            paragraph.push('\n');
                        }
                    }
                    b"pStyle" => {
                        for attr in event.attributes().flatten() {
                            if attr.key.local_name().as_ref() == b"val" {
                                style = attr
                                    .unescape_value()
                                    .map(|value| value.to_string())
                                    .unwrap_or_default();
                            }
                        }
                    }
                    b"numPr" => bullet = true,
                    _ => {}
                }
            }
            Ok(quick_xml::events::Event::End(event)) => {
                let name = event.local_name();
                match name.as_ref() {
                    b"t" => in_text = false,
                    b"p" => {
                        if in_paragraph {
                            let text = paragraph.trim().to_string();
                            if !text.is_empty() {
                                let lower = style.to_ascii_lowercase();
                                if lower.starts_with("heading") || lower == "title" {
                                    let level = lower
                                        .chars()
                                        .filter(|ch| ch.is_ascii_digit())
                                        .collect::<String>()
                                        .parse::<usize>()
                                        .unwrap_or(1)
                                        .clamp(1, 6);
                                    blocks.push(format!("{} {}", "#".repeat(level), text));
                                } else if bullet || lower.contains("list") {
                                    blocks.push(format!("- {text}"));
                                } else {
                                    blocks.push(text);
                                }
                            }
                        }
                        in_paragraph = false;
                    }
                    _ => {}
                }
            }
            Ok(quick_xml::events::Event::Text(text)) => {
                if in_text {
                    paragraph.push_str(&xml_text(&text.into_inner()));
                }
            }
            Ok(quick_xml::events::Event::Eof) => break,
            Err(error) => bail!("Could not parse Word XML: {error}"),
            _ => {}
        }
    }
    if blocks.is_empty() {
        Ok("_This document contains no extractable text._".to_string())
    } else {
        Ok(blocks.join("\n\n"))
    }
}

fn pptx_markdown(path: &Path) -> Result<String> {
    if is_ole_document(path) {
        bail!("The presentation is password-protected or in a legacy binary PowerPoint format.");
    }
    let file = File::open(path)?;
    let mut archive = zip::ZipArchive::new(file)
        .map_err(|error| anyhow!("could not read PowerPoint archive: {error}"))?;
    inspect_zip(&mut archive)?;
    let mut slide_names: Vec<String> = (0..archive.len())
        .filter_map(|index| {
            let name = archive.by_index(index).ok()?.name().to_string();
            (name.starts_with("ppt/slides/slide") && name.ends_with(".xml")
                && !name.contains("_rels"))
            .then_some(name)
        })
        .collect();
    slide_names.sort_by_key(|name| {
        name.trim_start_matches("ppt/slides/slide")
            .trim_end_matches(".xml")
            .parse::<usize>()
            .unwrap_or(usize::MAX)
    });
    let mut sections = Vec::new();
    for (index, name) in slide_names.iter().enumerate() {
        let mut xml = String::new();
        archive
            .by_name(name)
            .map_err(|error| anyhow!("could not read slide XML: {error}"))?
            .take(64 * 1024 * 1024)
            .read_to_string(&mut xml)?;
        let mut reader = quick_xml::Reader::from_str(&xml);
        reader.config_mut().trim_text(true);
        let mut paragraphs: Vec<String> = Vec::new();
        let mut paragraph = String::new();
        let mut in_text = false;
        loop {
            match reader.read_event() {
                Ok(quick_xml::events::Event::Start(event)) => match event.local_name().as_ref() {
                    b"p" => {
                        paragraph.clear();
                    }
                    b"t" => in_text = true,
                    _ => {}
                },
                Ok(quick_xml::events::Event::End(event)) => match event.local_name().as_ref() {
                    b"t" => in_text = false,
                    b"p" => {
                        let text = paragraph.trim().to_string();
                        if !text.is_empty() {
                            paragraphs.push(text);
                        }
                        paragraph.clear();
                    }
                    _ => {}
                },
                Ok(quick_xml::events::Event::Text(text)) => {
                    if in_text {
                        paragraph.push_str(&xml_text(&text.into_inner()));
                    }
                }
                Ok(quick_xml::events::Event::Eof) => break,
                Err(error) => bail!("Could not parse slide XML: {error}"),
                _ => {}
            }
        }
        let mut section = format!("## Slide {}", index + 1);
        if !paragraphs.is_empty() {
            section.push_str("\n\n");
            section.push_str(&paragraphs.join("\n\n"));
        }
        sections.push(section);
    }
    if sections.is_empty() {
        Ok("_This presentation contains no extractable text._".to_string())
    } else {
        Ok(sections.join("\n\n"))
    }
}

fn xlsx_markdown(path: &Path, max_rows: usize, max_cols: usize) -> Result<String> {
    use calamine::{Reader, open_workbook_auto};
    let mut workbook = open_workbook_auto(path)
        .map_err(|error| anyhow!("could not open spreadsheet: {error}"))?;
    let sheets = workbook.sheet_names().to_owned();
    let mut sections = Vec::new();
    for sheet in sheets {
        let Ok(range) = workbook.worksheet_range(&sheet) else {
            continue;
        };
        let mut rows: Vec<Vec<String>> = Vec::new();
        let mut truncated_rows = false;
        let mut truncated_cols = false;
        for (index, row) in range.rows().enumerate() {
            if index >= max_rows {
                truncated_rows = true;
                break;
            }
            let mut values = Vec::new();
            for (col, cell) in row.iter().enumerate() {
                if col >= max_cols {
                    truncated_cols = true;
                    break;
                }
                values.push(cell.to_string());
            }
            rows.push(values);
        }
        let table = markdown_table(&rows, max_cols);
        if table.is_empty() {
            continue;
        }
        let mut section = format!("## Sheet: {sheet}\n\n{table}");
        if truncated_rows {
            section.push_str(&format!("\n\n_Truncated after {max_rows} rows._"));
        }
        if truncated_cols {
            section.push_str(&format!("\n\n_Truncated after {max_cols} columns._"));
        }
        sections.push(section);
    }
    if sections.is_empty() {
        Ok("_This workbook contains no cell data._".to_string())
    } else {
        Ok(sections.join("\n\n"))
    }
}

fn csv_markdown(path: &Path, max_rows: usize, max_cols: usize) -> Result<String> {
    let text = read_text_file(path)?;
    let mut reader = csv::ReaderBuilder::new()
        .has_headers(false)
        .flexible(true)
        .from_reader(text.as_bytes());
    let mut rows = Vec::new();
    let mut truncated = false;
    for record in reader.records() {
        if rows.len() >= max_rows {
            truncated = true;
            break;
        }
        let record = record.context("could not parse CSV row")?;
        rows.push(
            record
                .iter()
                .take(max_cols)
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
        );
    }
    let mut markdown = markdown_table(&rows, max_cols);
    if markdown.is_empty() {
        return Ok("_This CSV file is empty._".to_string());
    }
    if truncated {
        markdown.push_str(&format!("\n\n_Truncated after {max_rows} rows._"));
    }
    Ok(markdown)
}

fn pdf_markdown(path: &Path, max_pages: usize, max_body_bytes: usize) -> ConversionResult {
    let result = catch_unwind(AssertUnwindSafe(|| {
        pdf_extract::extract_text_by_pages(path)
    }));
    let pages = match result {
        Ok(Ok(pages)) => pages,
        Ok(Err(error)) => {
            let message = error.to_string();
            let lower = message.to_ascii_lowercase();
            if lower.contains("encrypt") || lower.contains("password") {
                return ConversionResult::failed(
                    "PDF is encrypted or password-protected; no password was supplied.",
                );
            }
            return ConversionResult::failed(format!("Could not extract PDF text: {message}"));
        }
        Err(_) => return ConversionResult::failed("PDF extraction failed unexpectedly."),
    };
    let total = pages.len();
    let mut sections = Vec::new();
    for (index, page) in pages.into_iter().take(max_pages).enumerate() {
        let markdown = plain_text_to_markdown(&page, max_body_bytes);
        if !markdown.is_empty() {
            sections.push(format!("## Page {}\n\n{}", index + 1, markdown));
        }
    }
    let mut markdown = sections.join("\n\n");
    if total > max_pages {
        markdown.push_str(&format!(
            "\n\n_Converted the first {max_pages} of {total} pages._"
        ));
    }
    if markdown.trim().is_empty() {
        markdown = "_No extractable text found in this PDF (it may be a scanned image)._\n".to_string();
    }
    ConversionResult::converted(truncate_text(&markdown, MAX_CONVERTED_CHARS))
}

fn eml_markdown(path: &Path) -> Result<String> {
    let bytes = fs::read(path)?;
    let mail = mail_markdown::convert(&bytes)
        .map_err(|_| anyhow!("File is not a readable RFC 822 message."))?;
    Ok(mail.markdown)
}

fn msg_markdown(path: &Path, max_body_bytes: usize) -> Result<String> {
    let outlook = msg_parser::Outlook::from_path(path)
        .map_err(|error| anyhow!("Could not read Outlook .msg file: {error}"))?;
    let subject = if outlook.subject.trim().is_empty() {
        "(no subject)".to_string()
    } else {
        outlook.subject.clone()
    };
    let body_markdown = if !outlook.html.trim().is_empty() {
        html_to_markdown(&outlook.html, max_body_bytes)
    } else {
        plain_text_to_markdown(&outlook.body, max_body_bytes)
    };
    let mut out = format!("# {subject}\n");
    if !outlook.sender.name.is_empty() || !outlook.sender.email.is_empty() {
        out.push_str(&format!(
            "\n**From:** {} <{}>",
            outlook.sender.name, outlook.sender.email
        ));
    }
    if !outlook.message_delivery_time.is_empty() {
        out.push_str(&format!("\n**Date:** {}", outlook.message_delivery_time));
    }
    if !outlook.attachments.is_empty() {
        let names = outlook
            .attachments
            .iter()
            .map(|attachment| {
                if attachment.long_file_name.is_empty() {
                    attachment.file_name.clone()
                } else {
                    attachment.long_file_name.clone()
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        out.push_str(&format!("\n**Attachments:** {names}"));
    }
    out.push_str("\n\n---\n\n");
    out.push_str(if body_markdown.trim().is_empty() {
        "_No extractable body._"
    } else {
        &body_markdown
    });
    Ok(out)
}

pub fn convert_attachment(
    path: &Path,
    filename: &str,
    content_type: Option<&str>,
    settings: &Settings,
) -> ConversionResult {
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) => return ConversionResult::failed(format!("Could not read attachment: {error}")),
    };
    if metadata.len() > settings.max_attachment_bytes {
        return ConversionResult::failed(format!(
            "Attachment is larger than the configured {} byte limit.",
            settings.max_attachment_bytes
        ));
    }
    let ext = conversion_extension(filename, content_type);
    let result = match ext.as_str() {
        "pdf" => pdf_markdown(path, settings.max_pdf_pages, settings.max_body_bytes),
        "docx" => result_to_conversion(docx_markdown(path)),
        "xlsx" | "xlsm" | "xls" => result_to_conversion(xlsx_markdown(
            path,
            settings.max_xlsx_rows,
            settings.max_spreadsheet_cols,
        )),
        "pptx" => result_to_conversion(pptx_markdown(path)),
        "csv" => result_to_conversion(csv_markdown(
            path,
            settings.max_xlsx_rows,
            settings.max_spreadsheet_cols,
        )),
        "txt" | "md" | "markdown" | "log" => result_to_conversion(
            read_text_file(path)
                .map(|text| plain_text_to_markdown(&text, settings.max_body_bytes)),
        ),
        "html" | "htm" => result_to_conversion(
            read_text_file(path).map(|text| html_to_markdown(&text, settings.max_body_bytes)),
        ),
        "eml" => result_to_conversion(eml_markdown(path)),
        "msg" => result_to_conversion(msg_markdown(path, settings.max_body_bytes)),
        "doc" | "ppt" => ConversionResult::unsupported(
            "Legacy binary Office format (.doc/.ppt) is not supported for text extraction. The original file is still available.",
        ),
        _ => {
            if content_type.is_some_and(|value| value.starts_with("text/")) {
                result_to_conversion(
                    read_text_file(path)
                        .map(|text| plain_text_to_markdown(&text, settings.max_body_bytes)),
                )
            } else {
                ConversionResult::unsupported(format!(
                    "No text converter is available for {}.",
                    if ext.is_empty() { "this file type" } else { ext.as_str() }
                ))
            }
        }
    };
    match result {
        ConversionResult { status: "converted", markdown, .. } if markdown.trim().is_empty() => {
            ConversionResult::converted("_No extractable text was found._".to_string())
        }
        other => other,
    }
}

fn result_to_conversion(result: Result<String>) -> ConversionResult {
    match result {
        Ok(markdown) => ConversionResult::converted(cleanup_markdown(&markdown)),
        Err(error) => ConversionResult::failed(format!("Could not convert attachment: {error}")),
    }
}

fn from_display(email: &ExportEmail) -> String {
    match (email.sender_name.trim(), email.sender_address.trim()) {
        ("", "") => String::new(),
        (name, "") => name.to_string(),
        ("", address) => address.to_string(),
        (name, address) if name.eq_ignore_ascii_case(address) => name.to_string(),
        (name, address) => format!("{name} <{address}>"),
    }
}

fn frontmatter_date(date_utc: Option<&str>) -> Option<String> {
    date_utc.map(|value| value.to_string())
}

#[derive(Serialize)]
struct AttachmentFrontmatter {
    filename: String,
    content_type: Option<String>,
    size_bytes: i64,
    conversion: String,
    raw: Option<String>,
    markdown: Option<String>,
}

#[derive(Serialize)]
struct Frontmatter {
    message_id: String,
    subject: String,
    #[serde(rename = "from")]
    from_display: String,
    to: Vec<String>,
    cc: Vec<String>,
    date: Option<String>,
    folder: String,
    attachments: Vec<AttachmentFrontmatter>,
}

fn escape_link_target(path: &str) -> String {
    path.replace('>', "%3E")
}

pub fn build_export_markdown(
    email: &ExportEmail,
    attachments: &[ExportAttachment],
    markdown_path: &Path,
) -> Result<String> {
    let base = markdown_path
        .parent()
        .context("markdown export path has no parent")?;
    let mut attachment_meta = Vec::new();
    let mut attachment_links = Vec::new();
    for attachment in attachments {
        let raw = attachment
            .raw_path
            .as_ref()
            .and_then(|path| relative_posix(path, base));
        let markdown = attachment
            .markdown_path
            .as_ref()
            .and_then(|path| relative_posix(path, base));
        attachment_meta.push(AttachmentFrontmatter {
            filename: attachment.filename.clone(),
            content_type: attachment.content_type.clone(),
            size_bytes: attachment.size_bytes,
            conversion: attachment.conversion_status.clone(),
            raw: raw.clone(),
            markdown: markdown.clone(),
        });
        if let Some(raw) = raw {
            let mut link = format!(
                "- [{}](<{}>)",
                escape_markdown_link_label(&attachment.filename),
                escape_link_target(&raw)
            );
            if let Some(markdown) = markdown {
                link.push_str(&format!(
                    " · [extracted Markdown](<{}>)",
                    escape_link_target(&markdown)
                ));
            }
            attachment_links.push(link);
        }
    }
    let frontmatter = Frontmatter {
        message_id: email.message_id.clone(),
        subject: if email.subject.trim().is_empty() {
            "(no subject)".to_string()
        } else {
            email.subject.clone()
        },
        from_display: from_display(email),
        to: email.recipients_to.clone(),
        cc: email.recipients_cc.clone(),
        date: frontmatter_date(email.date_utc.as_deref()),
        folder: email.folder.clone(),
        attachments: attachment_meta,
    };
    let yaml = serde_yaml::to_string(&frontmatter).context("could not serialize YAML frontmatter")?;
    let subject = if email.subject.trim().is_empty() {
        "(no subject)"
    } else {
        &email.subject
    };
    let body = if email.body_markdown.trim().is_empty() {
        "_No message body was available._"
    } else {
        &email.body_markdown
    };
    let mut out = format!("---\n{}---\n\n# {subject}\n\n{body}", yaml);
    if !attachment_links.is_empty() {
        out.push_str("\n\n## Attachments\n\n");
        out.push_str(&attachment_links.join("\n"));
    }
    out.push('\n');
    Ok(out)
}

pub fn markdown_export_path(
    exports_root: &Path,
    folder: &str,
    date_utc: Option<&str>,
    subject: &str,
    email_id: i64,
) -> PathBuf {
    let parts = crate::utils::safe_folder_parts(folder, 12);
    let (year, month, day) = match date_utc.and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok()) {
        Some(date) => (
            date.format("%Y").to_string(),
            date.format("%m").to_string(),
            date.format("%Y-%m-%d").to_string(),
        ),
        None => ("undated".to_string(), "00".to_string(), "undated".to_string()),
    };
    let filename = format!(
        "{day}_{}-{email_id}.md",
        slugify(subject, "message", 72)
    );
    exports_root.join(parts.join(std::path::MAIN_SEPARATOR_STR)).join(year).join(month).join(filename)
}

pub fn attachment_markdown_path(raw_path: &Path, stem: &str) -> PathBuf {
    let parent = raw_path.parent().unwrap_or_else(|| Path::new("."));
    parent.join(format!("{}.md", sanitize_filename(stem, "attachment", 120)))
}

pub fn write_markdown_atomic(path: &Path, contents: &str) -> Result<()> {
    write_bytes_atomic(path, contents.as_bytes())
}

pub fn write_bytes_atomic(path: &Path, contents: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temp = path.with_extension(format!("pst2md.{}.tmp", uuid::Uuid::new_v4().simple()));
    if let Err(error) = fs::write(&temp, contents) {
        let _ = fs::remove_file(&temp);
        return Err(error.into());
    }
    if let Err(error) = fs::rename(&temp, path) {
        let _ = fs::remove_file(&temp);
        return Err(error.into());
    }
    Ok(())
}
