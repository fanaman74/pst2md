from __future__ import annotations

import csv
from pathlib import Path

import pytest
from pypdf import PdfWriter

from backend.app.markdown import (
    convert_attachment,
    email_body_to_markdown,
    html_to_markdown,
)


def test_html_strips_images_trackers_and_boilerplate() -> None:
    html = """
    <html><head><style>.bad{color:red}</style><meta name=viewport></head>
    <body>
      <script>alert('x')</script>
      <p>Hello <b>world</b>.</p>
      <img src="https://tracker.example/open.gif?u=1" width="1" height="1">
      <img src="data:image/png;base64,AAAA" alt="inline">
      <div style="display: none">super-secret-hidden</div>
      <p>Read <a href="https://example.com/report">the report</a>.</p>
      <!-- boilerplate comment -->
      <div></div>
    </body></html>
    """
    markdown = html_to_markdown(html)
    assert "Hello **world**." in markdown
    assert "the report" in markdown
    assert "tracker.example" not in markdown
    assert "data:image" not in markdown
    assert "secret-hidden" not in markdown
    assert "alert('x')" not in markdown
    assert "<script" not in markdown


def test_html_preferred_over_plaintext_and_truncation_safe() -> None:
    markdown = email_body_to_markdown(
        "<p>HTML body with <strong>rich</strong> content</p>",
        "plain fallback",
        max_bytes=10_000_000,
    )
    assert "**rich**" in markdown
    plain = email_body_to_markdown(None, "line one\r\n\r\n\r\nline two", max_bytes=10_000_000)
    assert plain == "line one\n\nline two"


def test_docx_conversion(tmp_path: Path) -> None:
    from docx import Document

    path = tmp_path / "notes.docx"
    document = Document()
    document.add_heading("Project Notes", level=1)
    document.add_paragraph("The forward curve moved higher.")
    table = document.add_table(rows=2, cols=2)
    table.cell(0, 0).text = "Desk"
    table.cell(0, 1).text = "P&L"
    table.cell(1, 0).text = "West"
    table.cell(1, 1).text = "$12m"
    document.save(path)

    result = convert_attachment(path, path.name, "application/vnd.openxmlformats-officedocument.wordprocessingml.document")
    assert result.status == "converted"
    assert "# Project Notes" in result.markdown
    assert "forward curve" in result.markdown
    assert "| West | $12m |" in result.markdown


def test_xlsx_conversion_and_caps(tmp_path: Path) -> None:
    from openpyxl import Workbook

    path = tmp_path / "positions.xlsx"
    workbook = Workbook()
    sheet = workbook.active
    sheet.title = "Positions"
    sheet.append(["Desk", "Volume", "Notes"])
    sheet.append(["West", 42, "blocky | pipe"])
    workbook.save(path)
    result = convert_attachment(path, path.name, None)
    assert result.status == "converted"
    assert "## Sheet: Positions" in result.markdown
    assert "| West | 42 | blocky \\| pipe |" in result.markdown


def test_pptx_conversion(tmp_path: Path) -> None:
    from pptx import Presentation

    path = tmp_path / "briefing.pptx"
    presentation = Presentation()
    slide = presentation.slides.add_slide(presentation.slide_layouts[5])
    slide.shapes.title.text = "Morning Briefing"
    slide.shapes.add_textbox(0, 0, 100, 100).text_frame.text = "Gas storage is tight."
    presentation.save(path)
    result = convert_attachment(path, path.name, None)
    assert result.status == "converted"
    assert "Slide 1" in result.markdown
    assert "Gas storage is tight." in result.markdown


def test_csv_txt_eml_and_unsupported(tmp_path: Path) -> None:
    csv_path = tmp_path / "table.csv"
    with csv_path.open("w", encoding="utf-8", newline="") as handle:
        writer = csv.writer(handle)
        writer.writerow(["Name", "Value"])
        writer.writerow(["Alpha", "1"])
    csv_result = convert_attachment(csv_path, csv_path.name, "text/csv")
    assert csv_result.status == "converted"
    assert "| Name | Value |" in csv_result.markdown

    txt_path = tmp_path / "notes.txt"
    txt_path.write_text("Plain text\n\nWith spacing", encoding="utf-8")
    txt_result = convert_attachment(txt_path, txt_path.name, "text/plain")
    assert txt_result.status == "converted"
    assert txt_result.markdown == "Plain text\n\nWith spacing"

    eml_path = tmp_path / "forwarded.eml"
    eml_path.write_bytes(
        b"From: sender@example.com\nTo: to@example.com\n"
        b"Subject: Forwarded note\nMessage-ID: <fx@example.com>\n"
        b"Content-Type: text/plain; charset=utf-8\n\nHello from an attached message.\n"
    )
    eml_result = convert_attachment(eml_path, eml_path.name, "message/rfc822")
    assert eml_result.status == "converted"
    assert "Hello from an attached message." in eml_result.markdown
    assert "# Forwarded note" in eml_result.markdown

    unsupported = convert_attachment(tmp_path / "binary.bin", "binary.bin", "application/octet-stream")
    assert unsupported.status == "unsupported"


def test_encrypted_pdf_returns_clean_error(tmp_path: Path) -> None:
    path = tmp_path / "protected.pdf"
    writer = PdfWriter()
    writer.add_blank_page(width=612, height=792)
    writer.encrypt("correct horse battery staple")
    with path.open("wb") as handle:
        writer.write(handle)
    result = convert_attachment(path, path.name, "application/pdf")
    assert result.status == "failed"
    assert result.error is not None
    assert "encrypted" in result.error.lower()


def test_pdf_blank_page_is_explicit_about_no_text(tmp_path: Path) -> None:
    path = tmp_path / "blank.pdf"
    writer = PdfWriter()
    writer.add_blank_page(width=612, height=792)
    with path.open("wb") as handle:
        writer.write(handle)
    result = convert_attachment(path, path.name, "application/pdf")
    assert result.status == "converted"
    assert "No extractable text" in result.markdown
