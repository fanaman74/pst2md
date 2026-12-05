from __future__ import annotations

import sys
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[2]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from backend.app.config import Settings  # noqa: E402
from backend.app.db import connect, init_db  # noqa: E402


@pytest.fixture()
def settings(tmp_path: Path) -> Settings:
    return Settings(
        data_dir=tmp_path / "library",
        db_path=tmp_path / "library" / "pst2md.db",
        chunk_size=1024 * 1024,
        batch_size=50,
        max_pst_bytes=8 * 1024 * 1024,
        max_xlsx_rows=100,
        max_spreadsheet_cols=10,
        max_pdf_pages=10,
        backend="auto",
    )


@pytest.fixture()
def database(settings: Settings):
    init_db(settings)
    conn = connect(settings)
    try:
        yield conn
    finally:
        conn.close()
