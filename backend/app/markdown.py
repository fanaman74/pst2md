from __future__ import annotations

import csv
import io
import logging
import re
import zipfile
from dataclasses import dataclass
from datetime import date, datetime, time
from pathlib import Path
from typing import Any, Iterable
from urllib.parse import unquote

import yaml
from bs4 import BeautifulSoup, Comment
from charset_normalizer import from_bytes

from .utils import (
    atomic_write_bytes,
    clean_text,
    parse_iso_datetime,
    relative_posix,
    sanitize_filename,
    slugify,
)

logger = logging.getLogger(__name__)

SUPPORTED_EXTENSIONS = {
    ".pdf",
    ".docx",
    ".xlsx",
    ".xlsm",
    ".pptx",
    ".txt",
    ".csv",
    ".md",
    ".markdown",
    ".html",
    ".htm",
    ".eml",
    ".msg",
}
IMAGE_ATTACHMENT_EXTENSIONS = {".png", ".jpg", ".jpeg", ".gif", ".webp", ".bmp", ".tif", ".tiff"}
MAX_ZIP_UNCOMPRESSED = 512 * 1024 * 1024
MAX_ZIP_ENTRIES = 20_000

_RE_IMAGE_DATA = re.compile(r"data:image/[^\s)\"']{0,100};base64,[A-Za-z0-9+/=\s]{100,}", re.I)
_RE_ZERO_WIDTH = re.compile(r"[\u200b-\u200d\u2060\ufeff]")
_RE_MULTI_BLANK = re.compile(r"\n{3,}")
_RE_TRACKING_TOKEN = re.compile(
    r"(?:open\.pixel|tracking|track\.gif|beacon\.gif|spacer\.gif|1x1|pixel\.gif)", re.I
)


class AttachmentConversionError(Exception):
    """A user-safe conversion failure."""


@dataclass(slots=True)
class ConversionResult:
    status: str  # converted | unsupported | failed
    markdown: str = ""
    error: str | None = None


def _load_soup(html: str) -> BeautifulSoup:
    try:
        return BeautifulSoup(html, "lxml")
    except Exception:
        return BeautifulSoup(html, "html.parser")


def _is_hidden(element) -> bool:
    if element.has_attr("hidden"):
        return True
    if (element.get("aria-hidden") or "").lower() == "true":
        return True
    style = (element.get("style") or "").replace(" ", "").lower()
    return any(token in style for token in ("display:none", "visibility:hidden", "opacity:0"))


def clean_html(html: str) -> tuple[BeautifulSoup, dict[str, int]]:
    soup = _load_soup(html or "")
    stats = {"images_removed": 0, "hidden_removed": 0, "scripts_removed": 0}

    for comment in soup.find_all(string=lambda text: isinstance(text, Comment)):
        comment.extract()

    for tag in soup.find_all(["script", "style", "head", "meta", "link", "iframe", "object", "embed", "noscript", "svg", "canvas"]):
        tag.decompose()
        stats["scripts_removed"] += 1

    for element in soup.find_all(True):
        if not getattr(element, "attrs", None):
            continue
        if _is_hidden(element):
            stats["hidden_removed"] += 1
            element.decompose()

    # Remove every image. This includes tracking pixels, remote beacons and
    # base64 inline images; the file remains available as a raw attachment.
    for image in soup.find_all("img"):
        src = (image.get("src") or "").lower()
        if _RE_TRACKING_TOKEN.search(src) or (image.get("width") in {"1", "0"}) or (image.get("height") in {"1", "0"}):
            image.decompose()
        else:
            image.decompose()
        stats["images_removed"] += 1

    for tag in soup.find_all(["input", "button", "form"]):
        if tag.name == "form":
            tag.unwrap()
        else:
            tag.decompose()

    return soup, stats


def html_to_markdown(html: str, *, max_bytes: int = 20 * 1024 * 1024) -> str:
    if not html:
        return ""
    if len(html.encode("utf-8", errors="ignore")) > max_bytes:
        html = html[:max_bytes]
    soup, _stats = clean_html(html)
    cleaned_html = str(soup)

    import html2text

    converter = html2text.HTML2Text()
    converter.body_width = 0
    converter.ignore_images = True
    converter.ignore_emphasis = False
    converter.skip_internal_links = True
    converter.inline_links = True
    converter.protect_links = True
    converter.unicode_snob = True
    converter.single_line_break = False
    converter.emphasis_mark = "*"
    converter.strong_mark = "**"
    try:
        markdown = converter.handle(cleaned_html)
    except Exception:
        markdown = soup.get_text("\n", strip=True)

    markdown = _RE_IMAGE_DATA.sub("[inline image omitted]", markdown)
    markdown = _normalize_markdown(markdown)
    return markdown


def plain_text_to_markdown(text: str) -> str:
    if not text:
        return ""
    text = clean_text(text).replace("\r\n", "\n").replace("\r", "\n")
    text = _RE_ZERO_WIDTH.sub("", text).replace("\xa0", " ")
    text = "\n".join(line.rstrip() for line in text.split("\n"))
    return _RE_MULTI_BLANK.sub("\n\n", text).strip()


def _normalize_markdown(markdown: str) -> str:
    markdown = clean_text(markdown).replace("\r\n", "\n").replace("\r", "\n")
    markdown = _RE_ZERO_WIDTH.sub("", markdown).replace("\xa0", " ")
    markdown = _RE_IMAGE_DATA.sub("[inline image omitted]", markdown)
    lines = [line.rstrip() for line in markdown.splitlines()]
    markdown = "\n".join(lines)
    markdown = _RE_MULTI_BLANK.sub("\n\n", markdown)
    return markdown.strip()


def email_body_to_markdown(html: str | None, text: str | None, *, max_bytes: int) -> str:
    html_md = html_to_markdown(html, max_bytes=max_bytes) if html else ""
    if html_md:
        return html_md
    return plain_text_to_markdown(text or "")[:max_bytes]


# ---------------------------------------------------------------------------
# Attachment conversions
# ---------------------------------------------------------------------------


def decode_text_bytes(data: bytes) -> str:
    if not data:
        return ""
    try:
        if data.startswith(b"\xef\xbb\xbf"):
            return data.decode("utf-8-sig", errors="replace")
        if data.startswith((b"\xff\xfe", b"\xfe\xff")):
            return data.decode("utf-16", errors="replace")
        return data.decode("utf-8")
    except UnicodeDecodeError:
        pass
    try:
        match = from_bytes(data).best()
        if match is not None:
            return str(match)
    except Exception:
        pass
    for encoding in ("cp1252", "latin-1"):
        try:
            return data.decode(encoding, errors="replace")
        except Exception:
            continue
    return data.decode("utf-8", errors="replace")


def _read_text_file(path: Path) -> str:
    return decode_text_bytes(path.read_bytes())


def _check_zip_bomb(path: Path) -> None:
    try:
        with zipfile.ZipFile(path) as archive:
            infos = archive.infolist()
            if len(infos) > MAX_ZIP_ENTRIES:
                raise AttachmentConversionError("Office document contains too many files to convert safely.")
            total = 0
            for info in infos:
                total += max(0, info.file_size)
                if total > MAX_ZIP_UNCOMPRESSED:
                    raise AttachmentConversionError(
                        "Office document expands beyond the 512 MiB safety limit (possible zip bomb)."
                    )
    except zipfile.BadZipFile as exc:
        raise AttachmentConversionError("File is corrupt or not a valid Office Open XML document.") from exc


def _cell_text(value: Any) -> str:
    if value is None:
        return ""
    if isinstance(value, datetime):
        return value.isoformat(sep=" ")
    if isinstance(value, (date, time)):
        return value.isoformat()
    text = str(value)
    text = text.replace("\r", " ").replace("\n", "<br>").replace("|", "\\|")
    return text.strip()


def _markdown_table(rows: Iterable[list[Any]], max_cols: int) -> str:
    normalized: list[list[str]] = []
    width = 0
    for row in rows:
        cells = [_cell_text(cell) for cell in row[:max_cols]]
        if not any(cells):
            continue
        width = max(width, len(cells))
        normalized.append(cells)
    if not normalized:
        return ""
    width = max(1, width)
    padded = [row + [""] * (width - len(row)) for row in normalized]
    header = padded[0]
    body = padded[1:]
    lines = [
        "| " + " | ".join(header) + " |",
        "| " + " | ".join("---" for _ in range(width)) + " |",
    ]
    for row in body:
        lines.append("| " + " | ".join(row) + " |")
    return "\n".join(lines)


def _convert_pdf(path: Path, max_pages: int) -> ConversionResult:
    from pypdf import PdfReader

    reader = PdfReader(str(path), strict=False)
    if reader.is_encrypted:
        raise AttachmentConversionError("PDF is encrypted or password-protected; no password was supplied.")
    total = len(reader.pages)
    limit = max(1, max_pages)
    chunks: list[str] = []
    pages = min(total, limit)
    for index in range(pages):
        try:
            page = reader.pages[index]
            text = page.extract_text() or ""
        except Exception as exc:
            logger.warning("PDF page %s failed in %s: %s", index + 1, path.name, exc)
            continue
        text = plain_text_to_markdown(text)
        if text:
            chunks.append(f"## Page {index + 1}\n\n{text}")
    markdown = "\n\n".join(chunks).strip()
    if total > limit:
        markdown += f"\n\n_Converted the first {limit:,} of {total:,} pages._"
    if not markdown:
        markdown = "_No extractable text found in this PDF (it may be a scanned image)._"
    return ConversionResult(status="converted", markdown=markdown)


def _docx_paragraph(paragraph) -> str:
    text = paragraph.text.strip()
    if not text:
        return ""
    style = (paragraph.style.name or "").lower() if paragraph.style is not None else ""
    if style.startswith("heading"):
        match = re.search(r"(\d+)", style)
        level = min(6, max(1, int(match.group(1)) if match else 1))
        return f"{'#' * level} {text}"
    if "list" in style:
        return f"- {text}"
    if "quote" in style:
        return f"> {text}"
    return text


def _convert_docx(path: Path) -> ConversionResult:
    _check_zip_bomb(path)
    from docx import Document
    from docx.table import Table
    from docx.text.paragraph import Paragraph

    document = Document(str(path))
    blocks: list[str] = []
    body = document.element.body
    for child in body.iterchildren():
        tag = child.tag.rsplit("}", 1)[-1]
        if tag == "p":
            text = _docx_paragraph(Paragraph(child, document))
            if text:
                blocks.append(text)
        elif tag == "tbl":
            table = Table(child, document)
            rows = [[cell.text for cell in row.cells] for row in table.rows]
            md = _markdown_table(rows, 64)
            if md:
                blocks.append(md)
    markdown = "\n\n".join(blocks).strip()
    if not markdown:
        markdown = "_This document contains no extractable text._"
    return ConversionResult(status="converted", markdown=markdown)


def _convert_xlsx(path: Path, max_rows: int, max_cols: int) -> ConversionResult:
    _check_zip_bomb(path)
    from openpyxl import load_workbook

    workbook = load_workbook(str(path), read_only=True, data_only=True)
    try:
        sections: list[str] = []
        for sheet in workbook.worksheets:
            rows: list[list[Any]] = []
            truncated_rows = False
            truncated_cols = False
            for index, row in enumerate(sheet.iter_rows(values_only=True)):
                if index >= max_rows:
                    truncated_rows = True
                    break
                if len(row) > max_cols:
                    row = row[:max_cols]
                    truncated_cols = True
                rows.append(list(row))
            table = _markdown_table(rows, max_cols)
            if not table:
                continue
            section = f"## Sheet: {sheet.title}\n\n{table}"
            if truncated_rows:
                section += f"\n\n_Truncated after {max_rows:,} rows._"
            if truncated_cols:
                section += f"\n\n_Truncated after {max_cols:,} columns._"
            sections.append(section)
        markdown = "\n\n".join(sections).strip()
        if not markdown:
            markdown = "_This workbook contains no cell data._"
        return ConversionResult(status="converted", markdown=markdown)
    finally:
        workbook.close()


def _convert_pptx(path: Path) -> ConversionResult:
    _check_zip_bomb(path)
    from pptx import Presentation

    presentation = Presentation(str(path))
    sections: list[str] = []
    for index, slide in enumerate(presentation.slides, start=1):
        texts: list[str] = []
        title = ""
        for shape in slide.shapes:
            if not getattr(shape, "has_text_frame", False):
                if getattr(shape, "has_table", False):
                    rows = [[cell.text for cell in row.cells] for row in shape.table.rows]
                    table = _markdown_table(rows, 32)
                    if table:
                        texts.append(table)
                continue
            for paragraph in shape.text_frame.paragraphs:
                value = "".join(run.text for run in paragraph.runs).strip()
                if not value:
                    continue
                if not title and index and shape == slide.shapes.title:
                    title = value
                    continue
                level = paragraph.level or 0
                prefix = "  " * level + ("- " if level or value else "")
                texts.append(prefix + value)
        heading = f"## Slide {index}" + (f": {title}" if title else "")
        sections.append(heading + ("\n\n" + "\n".join(texts) if texts else ""))
    markdown = "\n\n".join(sections).strip() or "_This presentation contains no extractable text._"
    return ConversionResult(status="converted", markdown=markdown)


def _convert_csv(path: Path, max_rows: int, max_cols: int) -> ConversionResult:
    text = _read_text_file(path)
    sample = text[:8192]
    try:
        dialect = csv.Sniffer().sniff(sample, delimiters=",;\t|")
    except csv.Error:
        dialect = csv.excel
    reader = csv.reader(io.StringIO(text), dialect)
    rows: list[list[str]] = []
    truncated = False
    for index, row in enumerate(reader):
        if index >= max_rows:
            truncated = True
            break
        rows.append(row[:max_cols])
    markdown = _markdown_table(rows, max_cols)
    if not markdown:
        return ConversionResult(status="converted", markdown="_This CSV file is empty._")
    if truncated:
        markdown += f"\n\n_Truncated after {max_rows:,} rows._"
    return ConversionResult(status="converted", markdown=markdown)


def _convert_eml(path: Path) -> ConversionResult:
    from email import policy
    from email.parser import BytesParser

    message = BytesParser(policy=policy.default).parsebytes(path.read_bytes())
    subject = str(message.get("Subject") or "") or "(no subject)"
    sender = str(message.get("From") or "")
    date = str(message.get("Date") or "")
    html_part = None
    text_part = None
    attachment_names: list[str] = []
    if message.is_multipart():
        for part in message.walk():
            if part.is_multipart():
                continue
            disposition = (part.get_content_disposition() or "").lower()
            filename = part.get_filename()
            if filename:
                attachment_names.append(str(filename))
                continue
            content_type = part.get_content_type()
            if disposition == "attachment":
                continue
            try:
                content = part.get_content()
            except Exception:
                continue
            if content_type == "text/html" and html_part is None:
                html_part = content
            elif content_type == "text/plain" and text_part is None:
                text_part = content
    else:
        try:
            content = message.get_content()
        except Exception:
            content = ""
        if message.get_content_type() == "text/html":
            html_part = content
        else:
            text_part = content

    body = email_body_to_markdown(
        html_part if isinstance(html_part, str) else None,
        plain_text_to_markdown(text_part) if isinstance(text_part, str) else None,
        max_bytes=10 * 1024 * 1024,
    )
    lines = [f"# {subject}", ""]
    if sender:
        lines.append(f"**From:** {sender}")
    if date:
        lines.append(f"**Date:** {date}")
    if attachment_names:
        lines.append("**Attachments:** " + ", ".join(attachment_names))
    lines.extend(["", "---", "", body or "_No extractable body._"])
    return ConversionResult(status="converted", markdown="\n".join(lines))


def _convert_msg(path: Path) -> ConversionResult:
    try:
        import extract_msg
    except ImportError as exc:
        raise AttachmentConversionError(
            "Outlook .msg conversion requires the extract-msg Python package."
        ) from exc

    msg = None
    try:
        msg = extract_msg.openMsg(str(path))
        subject = str(getattr(msg, "subject", "") or "(no subject)")
        sender = str(getattr(msg, "sender", "") or "")
        received = getattr(msg, "date", None)
        html = getattr(msg, "htmlBody", None)
        body = getattr(msg, "body", None) or ""
        html_text: str | None = None
        if isinstance(html, bytes):
            html_text = decode_text_bytes(html)
        elif isinstance(html, str):
            html_text = html
        attachment_names = []
        for attachment in getattr(msg, "attachments", []) or []:
            name = getattr(attachment, "longFilename", None) or getattr(attachment, "shortFilename", None)
            if name:
                attachment_names.append(str(name))
        markdown_body = email_body_to_markdown(html_text, str(body), max_bytes=10 * 1024 * 1024)
        lines = [f"# {subject}", ""]
        if sender:
            lines.append(f"**From:** {sender}")
        if received:
            lines.append(f"**Date:** {received}")
        if attachment_names:
            lines.append("**Attachments:** " + ", ".join(attachment_names))
        lines.extend(["", "---", "", markdown_body or "_No extractable body._"])
        return ConversionResult(status="converted", markdown="\n".join(lines))
    except AttachmentConversionError:
        raise
    except Exception as exc:
        message = str(exc).lower()
        if "password" in message or "encrypt" in message:
            raise AttachmentConversionError("Outlook .msg file is password-protected or encrypted.") from exc
        raise AttachmentConversionError(f"Could not read Outlook .msg attachment: {exc}") from exc
    finally:
        if msg is not None:
            try:
                msg.close()
            except Exception:
                pass


def infer_content_type(filename: str, supplied: str | None = None) -> str:
    import mimetypes

    if supplied and supplied != "application/octet-stream":
        return supplied
    guessed, _ = mimetypes.guess_type(filename)
    return guessed or supplied or "application/octet-stream"


def convert_attachment(
    path: Path,
    filename: str,
    content_type: str | None,
    *,
    max_xlsx_rows: int = 10_000,
    max_spreadsheet_cols: int = 64,
    max_pdf_pages: int = 2000,
) -> ConversionResult:
    extension = Path(filename).suffix.lower()
    try:
        if extension == ".pdf":
            return _convert_pdf(path, max_pdf_pages)
        if extension == ".docx":
            return _convert_docx(path)
        if extension in {".xlsx", ".xlsm"}:
            return _convert_xlsx(path, max_xlsx_rows, max_spreadsheet_cols)
        if extension == ".pptx":
            return _convert_pptx(path)
        if extension == ".csv":
            return _convert_csv(path, max_xlsx_rows, max_spreadsheet_cols)
        if extension in {".txt", ".md", ".markdown"}:
            markdown = plain_text_to_markdown(_read_text_file(path))
            return ConversionResult(status="converted", markdown=markdown or "_This file is empty._")
        if extension in {".html", ".htm"}:
            markdown = html_to_markdown(_read_text_file(path))
            return ConversionResult(status="converted", markdown=markdown or "_This HTML file is empty._")
        if extension == ".eml":
            return _convert_eml(path)
        if extension == ".msg":
            return _convert_msg(path)
        if extension in {".doc", ".xls", ".ppt"}:
            return ConversionResult(
                status="unsupported",
                error="Legacy binary Office format (.doc/.xls/.ppt) is not supported for text extraction. "
                "The original file is still available.",
            )
        return ConversionResult(
            status="unsupported",
            error=f"No text converter is available for {extension or 'this file type'}.",
        )
    except AttachmentConversionError as exc:
        return ConversionResult(status="failed", error=str(exc))
    except Exception as exc:
        message = str(exc).strip() or exc.__class__.__name__
        lowered = message.lower()
        if "password" in lowered or "encrypt" in lowered:
            message = "File is password-protected or encrypted."
        logger.info("Attachment conversion failed for %s: %s", filename, exc)
        return ConversionResult(status="failed", error=f"Could not convert attachment: {message[:500]}")


# ---------------------------------------------------------------------------
# Markdown export
# ---------------------------------------------------------------------------


def _yaml_scalar(value: Any) -> Any:
    return value if value is not None else None


def _safe_markdown_link(label: str, relative_path: str) -> str:
    path = relative_path.replace("\\", "/").replace(">", "%3E")
    label = label.replace("[", "\\[").replace("]", "\\]")
    return f"[{label}](<{path}>)"


def build_export_markdown(
    email: dict[str, Any],
    attachments: list[dict[str, Any]],
    markdown_file: Path,
) -> str:
    import json

    date_value = parse_iso_datetime(email.get("date_utc"))
    date_display = date_value.isoformat().replace("+00:00", "Z") if date_value else None

    to_value = email.get("recipients_to")
    cc_value = email.get("recipients_cc")
    try:
        to_list = json.loads(to_value) if isinstance(to_value, str) else (to_value or [])
    except json.JSONDecodeError:
        to_list = [to_value] if to_value else []
    try:
        cc_list = json.loads(cc_value) if isinstance(cc_value, str) else (cc_value or [])
    except json.JSONDecodeError:
        cc_list = [cc_value] if cc_value else []

    attachment_yaml: list[dict[str, Any]] = []
    attachment_links: list[str] = []
    for attachment in attachments:
        filename = attachment["filename"]
        raw_path = Path(attachment["raw_path"]) if attachment.get("raw_path") else None
        markdown_path = Path(attachment["markdown_path"]) if attachment.get("markdown_path") else None
        raw_relative = relative_posix(raw_path, markdown_file.parent) if raw_path else None
        md_relative = relative_posix(markdown_path, markdown_file.parent) if markdown_path else None
        attachment_yaml.append(
            {
                "filename": filename,
                "content_type": attachment.get("content_type"),
                "size_bytes": attachment.get("size_bytes"),
                "conversion": attachment.get("conversion_status"),
                "raw": raw_relative,
                "markdown": md_relative,
            }
        )
        link = _safe_markdown_link(filename, raw_relative) if raw_relative else filename
        if md_relative:
            link += f" · [extracted Markdown](<{md_relative.replace('>', '%3E')}>)"
        attachment_links.append(f"- {link}")

    from_display = email.get("sender_address") or email.get("sender_name") or ""
    if email.get("sender_name") and email.get("sender_address"):
        from_display = f"{email['sender_name']} <{email['sender_address']}>"
    elif email.get("sender_name"):
        from_display = email["sender_name"]

    frontmatter = {
        "message_id": email.get("message_id"),
        "subject": email.get("subject") or "(no subject)",
        "from": _yaml_scalar(from_display),
        "to": to_list,
        "cc": cc_list,
        "date": date_display,
        "folder": email.get("folder") or "",
        "attachments": attachment_yaml,
    }
    yaml_text = yaml.safe_dump(
        frontmatter,
        allow_unicode=True,
        sort_keys=False,
        default_flow_style=False,
        width=1000,
    ).strip()

    subject = email.get("subject") or "(no subject)"
    body = email.get("body_markdown") or "_No message body was available._"
    parts = ["---", yaml_text, "---", "", f"# {subject}", "", body]
    if attachment_links:
        parts.extend(["", "## Attachments", "", *attachment_links])
    return "\n".join(parts).rstrip() + "\n"


def markdown_export_path(
    exports_root: Path,
    folder: str,
    date_utc: str | None,
    subject: str,
    email_id: int,
) -> Path:
    from .utils import safe_folder_parts

    date_value = parse_iso_datetime(date_utc)
    folder_parts = safe_folder_parts(folder)
    if date_value:
        year = f"{date_value.year:04d}"
        month = f"{date_value.month:02d}"
        day = date_value.strftime("%Y-%m-%d")
    else:
        year, month, day = "undated", "00", "undated"
    name = f"{day}_{slugify(subject, 'message')}-{email_id}.md"
    return exports_root.joinpath(*folder_parts, year, month, name)


def write_attachment_markdown(path: Path, markdown: str) -> None:
    atomic_write_bytes(path, (markdown.rstrip() + "\n").encode("utf-8"))
