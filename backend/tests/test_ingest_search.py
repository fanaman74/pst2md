from __future__ import annotations

from pathlib import Path

import pytest

from backend.app.config import Settings
from backend.app.db import get_import, transaction
from backend.app.emailparse import IncomingEmail, RawAttachment
from backend.app.ingest import _persist_email
from backend.app.search import (
    SearchQueryError,
    get_email_detail,
    get_facets,
    search_emails,
)
from backend.app.utils import iso_now

BODY_HTML = """
<html><body>
<p>Natural gas <b>forward curve</b> moved higher on Tuesday.</p>
<img src="https://tracker.example/pixel.gif" width="1" height="1">
<p>Please review the attached <i>positions</i> sheet.</p>
</body></html>
"""


def make_import(conn, settings: Settings) -> int:
    now = iso_now()
    cursor = conn.execute(
        """
        INSERT INTO imports
            (source_name, source_path, source_kind, source_size, status, stage, created_at, updated_at)
        VALUES ('test.pst', ?, 'local', 12345, 'completed', 'completed', ?, ?)
        """,
        (str(settings.data_dir / "test.pst"), now, now),
    )
    return int(cursor.lastrowid)


def sample_email(message_id: str | None = "<forward-1@example.com>") -> IncomingEmail:
    return IncomingEmail(
        message_id=message_id,
        subject="Forward curve update",
        sender_name="Alice Trader",
        sender_address="alice@example.com",
        recipients_to=["Bob Risk <bob@example.com>", "Risk Desk <desk@example.com>"],
        recipients_cc=["Carol Compliance <carol@example.com>"],
        recipients_bcc=[],
        date_utc="2024-03-12T10:00:00Z",
        folder="Inbox/Trading/Desk",
        body_html=BODY_HTML,
        body_text="Natural gas forward curve moved higher on Tuesday.",
        attachments=[
            RawAttachment(
                filename="positions.csv",
                content_type="text/csv",
                data=b"Desk,Volume,Comment\nWest,42,blocky\nEast,18,firm\n",
            ),
            RawAttachment(
                filename="photo.png",
                content_type="image/png",
                data=b"\x89PNG\r\n\x1a\nnot-a-real-image",
            ),
        ],
        raw_size=4096,
    )


def test_idempotent_email_ingest_fts_and_export(settings: Settings, database) -> None:
    conn = database
    import_id = make_import(conn, settings)
    conn.execute("BEGIN IMMEDIATE")
    counts = _persist_email(settings=settings, conn=conn, import_id=import_id, email=sample_email())
    duplicates = _persist_email(settings=settings, conn=conn, import_id=import_id, email=sample_email())
    conn.execute("COMMIT")

    assert counts["created"] == 1
    assert counts["duplicates"] == 0
    assert counts["extracted"] == 2
    assert counts["converted"] == 1
    assert duplicates["duplicates"] == 1
    assert conn.execute("SELECT COUNT(*) FROM emails").fetchone()[0] == 1
    assert conn.execute("SELECT COUNT(*) FROM attachments").fetchone()[0] == 2
    assert conn.execute("SELECT COUNT(*) FROM attachments_fts").fetchone()[0] == 2

    row = conn.execute("SELECT * FROM emails").fetchone()
    assert row["subject"] == "Forward curve update"
    assert row["has_attachments"] == 1
    assert row["attachment_count"] == 2
    assert Path(row["markdown_path"]).is_file()

    exported = Path(row["markdown_path"]).read_text(encoding="utf-8")
    assert exported.startswith("---\n")
    assert "message_id: <forward-1@example.com>" in exported
    assert "subject: Forward curve update" in exported
    assert "folder: Inbox/Trading/Desk" in exported
    assert "positions.csv" in exported
    assert "## Attachments" in exported
    assert "tracker.example" not in exported

    body_result = search_emails(conn, query="forward")
    assert body_result["total"] == 1
    result = body_result["results"][0]
    assert result["id"] == row["id"]
    assert "\x01forward\x02" in result["snippet"]
    assert any(match["kind"] == "email" and match["location"] == "Body" for match in result["matches"])

    phrase_result = search_emails(conn, query='"forward curve"')
    assert phrase_result["total"] == 1

    prefix_result = search_emails(conn, query="forw*")
    assert prefix_result["total"] == 1

    or_result = search_emails(conn, query="forward OR blocky")
    assert or_result["total"] == 1
    not_result = search_emails(conn, query="forward NOT weather")
    assert not_result["total"] == 1
    excluded = search_emails(conn, query="forward NOT curve")
    assert excluded["total"] == 0

    csv_content_result = search_emails(conn, query="blocky")
    assert csv_content_result["total"] == 1
    match = csv_content_result["results"][0]["matches"][0]
    assert match["kind"] == "attachment"
    assert match["attachment_filename"] == "positions.csv"

    filename_result = search_emails(conn, query="photo")
    assert filename_result["total"] == 1
    assert any(
        item["attachment_filename"] == "photo.png"
        for item in filename_result["results"][0]["matches"]
    )

    filtered = search_emails(
        conn,
        query="forward",
        sender="alice@example.com",
        folder="Inbox/Trading/Desk",
        date_from="2024-03-12",
        date_to="2024-03-12",
        has_attachments=True,
    )
    assert filtered["total"] == 1
    wrong_sender = search_emails(conn, query="forward", sender="nobody@example.com")
    assert wrong_sender["total"] == 0
    wrong_date = search_emails(conn, query="forward", date_from="2024-03-13", date_to="2024-03-14")
    assert wrong_date["total"] == 0
    without_attachments = search_emails(conn, query="forward", has_attachments=False)
    assert without_attachments["total"] == 0

    browse = search_emails(conn, query=None)
    assert browse["mode"] == "browse"
    assert browse["total"] == 1
    assert "forward curve" in browse["results"][0]["snippet"].lower()

    detail = get_email_detail(conn, row["id"])
    assert detail is not None
    assert detail["sender_address"] == "alice@example.com"
    assert detail["recipients_to"] == ["Bob Risk <bob@example.com>", "Risk Desk <desk@example.com>"]
    assert len(detail["attachments"]) == 2
    assert all("raw_path" not in attachment for attachment in detail["attachments"])
    assert detail["attachments"][0]["has_markdown"] is True

    facets = get_facets(conn)
    assert facets["stats"]["emails"] == 1
    assert facets["folders"][0]["value"] == "Inbox/Trading/Desk"
    assert facets["senders"][0]["value"] == "alice@example.com"

    attachment = conn.execute(
        "SELECT * FROM attachments WHERE filename='positions.csv'"
    ).fetchone()
    assert Path(attachment["raw_path"]).is_file()
    assert Path(attachment["markdown_path"]).is_file()
    assert "blocky" in attachment["markdown_text"]

    with pytest.raises(SearchQueryError):
        search_emails(conn, query='"unterminated phrase')


def test_synthetic_message_ids_are_stable(settings: Settings, database) -> None:
    conn = database
    import_id = make_import(conn, settings)
    conn.execute("BEGIN IMMEDIATE")
    counts = _persist_email(settings=settings, conn=conn, import_id=import_id, email=sample_email(None))
    conn.execute("COMMIT")
    assert counts["created"] == 1
    row = conn.execute("SELECT message_id, synthetic_message_id FROM emails").fetchone()
    assert row["synthetic_message_id"] == 1
    assert row["message_id"].startswith("<")
    assert row["message_id"].endswith("@local.pst2md>")

    conn.execute("BEGIN IMMEDIATE")
    duplicate = _persist_email(settings=settings, conn=conn, import_id=import_id, email=sample_email(None))
    conn.execute("COMMIT")
    assert duplicate["duplicates"] == 1
    assert conn.execute("SELECT COUNT(*) FROM emails").fetchone()[0] == 1


def test_batch_visibility_and_import_summary(settings: Settings, database) -> None:
    conn = database
    import_id = make_import(conn, settings)
    conn.execute("BEGIN IMMEDIATE")
    _persist_email(settings=settings, conn=conn, import_id=import_id, email=sample_email("<a@example.com>"))
    # Not yet committed: another connection in WAL mode should not see the row.
    from backend.app.db import connect

    other = connect(settings)
    try:
        assert other.execute("SELECT COUNT(*) FROM emails").fetchone()[0] == 0
    finally:
        other.close()
    conn.execute("COMMIT")
    other = connect(settings)
    try:
        assert other.execute("SELECT COUNT(*) FROM emails").fetchone()[0] == 1
        row = get_import(other, import_id)
        assert row["status"] == "completed"
    finally:
        other.close()


def test_attachment_conversion_error_does_not_roll_back_email(settings: Settings, database) -> None:
    conn = database
    import_id = make_import(conn, settings)
    email = sample_email("<bad-attachment@example.com>")
    email.attachments = [
        RawAttachment(
            filename="protected.pdf",
            content_type="application/pdf",
            data=b"looks like a pdf but is not really a pdf",
        )
    ]
    with transaction(conn):
        counts = _persist_email(settings=settings, conn=conn, import_id=import_id, email=email)
    assert counts["created"] == 1
    attachment = conn.execute("SELECT * FROM attachments").fetchone()
    assert attachment["conversion_status"] == "failed"
    assert attachment["conversion_error"]
    assert Path(attachment["raw_path"]).is_file()
    assert conn.execute("SELECT COUNT(*) FROM errors").fetchone()[0] >= 1
    assert search_emails(conn, query="protected")["total"] == 1
