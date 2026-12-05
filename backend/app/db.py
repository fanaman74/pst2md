from __future__ import annotations

import sqlite3
from contextlib import contextmanager
from pathlib import Path
from typing import Iterator

from .config import Settings

SCHEMA_PATH = Path(__file__).resolve().parent.parent / "schema.sql"


def connect(settings: Settings) -> sqlite3.Connection:
    """Open a configured SQLite connection.

    Connections are deliberately short-lived / thread-owned. WAL is persistent,
    so applying it on every connect is unnecessary and can contend with writers.
    """
    conn = sqlite3.connect(
        str(settings.database_path),
        timeout=30.0,
        isolation_level=None,  # explicit transaction control for batch ingestion
        # FastAPI may enter/exit a sync dependency and run the endpoint on
        # different threadpool threads. Each connection is still used by one
        # request at a time; SQLite serialization is enabled in CPython.
        check_same_thread=False,
    )
    conn.row_factory = sqlite3.Row
    conn.execute("PRAGMA foreign_keys = ON")
    conn.execute("PRAGMA busy_timeout = 30000")
    conn.execute("PRAGMA synchronous = NORMAL")
    conn.execute("PRAGMA temp_store = MEMORY")
    conn.execute("PRAGMA mmap_size = 268435456")
    return conn


def init_db(settings: Settings) -> None:
    settings.ensure_directories()
    conn = connect(settings)
    try:
        conn.execute("PRAGMA journal_mode = WAL")
        schema = SCHEMA_PATH.read_text(encoding="utf-8")
        try:
            conn.executescript(schema)
        except sqlite3.OperationalError as exc:
            if "fts5" in str(exc).lower():
                raise RuntimeError(
                    "This Python's SQLite was built without FTS5. Install a Python "
                    "with FTS5 support (python.org builds include it)."
                ) from exc
            raise
        conn.execute("PRAGMA user_version = 1")
    finally:
        conn.close()


@contextmanager
def transaction(conn: sqlite3.Connection, immediate: bool = True) -> Iterator[sqlite3.Connection]:
    conn.execute("BEGIN IMMEDIATE" if immediate else "BEGIN")
    try:
        yield conn
    except BaseException:
        conn.execute("ROLLBACK")
        raise
    else:
        conn.execute("COMMIT")


def row_to_dict(row: sqlite3.Row | None) -> dict | None:
    return dict(row) if row is not None else None


def rows_to_dicts(rows: list[sqlite3.Row]) -> list[dict]:
    return [dict(row) for row in rows]


def get_import(conn: sqlite3.Connection, import_id: int) -> sqlite3.Row | None:
    return conn.execute("SELECT * FROM imports WHERE id = ?", (import_id,)).fetchone()
