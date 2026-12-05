from __future__ import annotations

import os
import re
import threading
from pathlib import Path

import pytest

from backend.app.config import Settings
from backend.app.db import connect, get_import, init_db
from backend.app.ingest import process_import
from backend.app.search import search_emails
from backend.app.utils import iso_now

PST_FIXTURE = os.environ.get("PST2MD_TEST_PST")


class QuietBroker:
    def __init__(self) -> None:
        self.events: list[tuple[str, dict]] = []

    def publish(self, name: str, data: dict) -> None:
        self.events.append((name, data))


@pytest.mark.skipif(not PST_FIXTURE or not Path(PST_FIXTURE).is_file(), reason="PST2MD_TEST_PST not set")
def test_real_pst_ingest(tmp_path: Path) -> None:
    settings = Settings(
        data_dir=tmp_path / "library",
        batch_size=100,
    )
    init_db(settings)
    source = Path(PST_FIXTURE)
    conn = connect(settings)
    now = iso_now()
    cursor = conn.execute(
        """
        INSERT INTO imports
            (source_name, source_path, source_kind, source_size, status, stage, created_at, updated_at)
        VALUES (?, ?, 'local', ?, 'queued', 'queued', ?, ?)
        """,
        (source.name, str(source), source.stat().st_size, now, now),
    )
    import_id = int(cursor.lastrowid)
    conn.close()

    process_import(import_id, settings, QuietBroker(), threading.Event())  # type: ignore[arg-type]

    conn = connect(settings)
    try:
        row = get_import(conn, import_id)
        assert row is not None
        assert row["status"] == "completed", row["error"]
        assert row["processed_messages"] == row["total_messages"]
        assert row["total_messages"] > 0
        assert row["emails_created"] > 0
        assert conn.execute("SELECT COUNT(*) FROM emails").fetchone()[0] == row["emails_created"]
        assert conn.execute("SELECT COUNT(*) FROM emails_fts").fetchone()[0] == row["emails_created"]
        assert Path(row["source_path"]).is_file()

        first = conn.execute("SELECT subject, body_markdown FROM emails ORDER BY id LIMIT 1").fetchone()
        assert first is not None
        words = re.findall(r"[A-Za-z]{4,}", f"{first['subject'] or ''} {first['body_markdown'] or ''}")
        if words:
            result = search_emails(conn, query=words[0])
            assert result["total"] > 0
            assert result["took_ms"] < 5000
    finally:
        conn.close()
