from __future__ import annotations

import asyncio
import logging
import sqlite3
import threading
from datetime import datetime
from pathlib import Path

from .config import Settings
from .db import connect, get_import
from .events import EventBroker
from .ingest import process_import
from .presenters import public_import
from .utils import iso_now

logger = logging.getLogger(__name__)

ACTIVE_STATUSES = {"queued", "processing", "cancelling"}
FINAL_STATUSES = {"completed", "failed", "cancelled"}


class JobManager:
    """Single background ingestion queue.

    One worker prevents competing SQLite writers and makes disk I/O
    predictable for very large PST archives.
    """

    def __init__(self, settings: Settings, broker: EventBroker) -> None:
        self.settings = settings
        self.broker = broker
        self.queue: asyncio.Queue[int] = asyncio.Queue()
        self.worker_task: asyncio.Task | None = None
        self.cancel_events: dict[int, threading.Event] = {}
        self._scheduled: set[int] = set()
        self._stopping = False

    async def start(self) -> None:
        self._recover()
        self.worker_task = asyncio.create_task(self._worker(), name="pst2md-ingest-worker")

    def _recover(self) -> None:
        conn = connect(self.settings)
        try:
            rows = conn.execute(
                "SELECT * FROM imports WHERE status IN ('queued', 'processing', 'cancelling') ORDER BY id"
            ).fetchall()
            if not rows:
                return
            for row in rows:
                conn.execute(
                    """
                    UPDATE imports
                    SET status = 'queued', stage = 'queued', error = NULL,
                        current_folder = NULL, updated_at = ?
                    WHERE id = ?
                    """,
                    (iso_now(), row["id"]),
                )
                row = get_import(conn, row["id"])
                if row is not None:
                    self.broker.publish("import", public_import(row))
                self._enqueue_nowait(row["id"])
            logger.info("Recovered %s interrupted import(s) into the queue", len(rows))
        finally:
            conn.close()

    def _enqueue_nowait(self, import_id: int) -> None:
        if import_id in self._scheduled:
            return
        self._scheduled.add(import_id)
        self.queue.put_nowait(import_id)

    async def enqueue(self, import_id: int) -> None:
        await asyncio.sleep(0)
        self._enqueue_nowait(import_id)

    async def retry(self, import_id: int) -> dict:
        conn = connect(self.settings)
        try:
            row = get_import(conn, import_id)
            if row is None:
                raise KeyError(import_id)
            if row["status"] not in {"failed", "cancelled"}:
                raise ValueError("Only failed or cancelled imports can be retried.")
            source = Path(row["source_path"])
            if not source.is_file():
                raise ValueError("The source archive is no longer available.")
            conn.execute(
                """
                UPDATE imports
                SET status = 'queued', stage = 'queued', error = NULL,
                    current_folder = NULL, eta_seconds = NULL, finished_at = NULL,
                    updated_at = ?
                WHERE id = ?
                """,
                (iso_now(), import_id),
            )
            updated = get_import(conn, import_id)
        finally:
            conn.close()
        await self.enqueue(import_id)
        assert updated is not None
        payload = public_import(updated)
        self.broker.publish("import", payload)
        return payload

    async def cancel(self, import_id: int) -> dict:
        conn = connect(self.settings)
        try:
            row = get_import(conn, import_id)
            if row is None:
                raise KeyError(import_id)
            if row["status"] not in ACTIVE_STATUSES:
                raise ValueError("This import is not running.")
            cancel_event = self.cancel_events.get(import_id)
            if cancel_event is not None:
                cancel_event.set()
            if import_id not in self.cancel_events:
                # Queued, not yet executing: finalize immediately. The worker
                # will skip it when the queue item surfaces.
                conn.execute(
                    """
                    UPDATE imports SET status='cancelled', stage='cancelled',
                        finished_at=?, updated_at=?, eta_seconds=NULL
                    WHERE id=?
                    """,
                    (iso_now(), iso_now(), import_id),
                )
            else:
                conn.execute(
                    "UPDATE imports SET status='cancelling', stage='cancelling', updated_at=? WHERE id=?",
                    (iso_now(), import_id),
                )
            updated = get_import(conn, import_id)
        finally:
            conn.close()
        assert updated is not None
        payload = public_import(updated)
        self.broker.publish("import", payload)
        return payload

    async def _worker(self) -> None:
        logger.info("Ingest worker started")
        while True:
            import_id = await self.queue.get()
            self._scheduled.discard(import_id)
            try:
                if self._stopping:
                    break
                await self._execute(import_id)
            except asyncio.CancelledError:
                raise
            except Exception:
                logger.exception("Unexpected job manager failure for import %s", import_id)
                self._mark_failed(import_id, "Unexpected worker failure. Check the server log.")
            finally:
                self.queue.task_done()

    async def _execute(self, import_id: int) -> None:
        conn = connect(self.settings)
        try:
            row = get_import(conn, import_id)
            if row is None:
                return
            if row["status"] != "queued":
                # Cancelled while waiting in the queue.
                return
            conn.execute(
                """
                UPDATE imports SET status='processing', stage='opening', attempts=attempts+1,
                    updated_at=? WHERE id=?
                """,
                (iso_now(), import_id),
            )
            row = get_import(conn, import_id)
            if row is not None:
                self.broker.publish("import", public_import(row))
        finally:
            conn.close()

        cancel_event = threading.Event()
        self.cancel_events[import_id] = cancel_event
        try:
            await asyncio.to_thread(process_import, import_id, self.settings, self.broker, cancel_event)
        finally:
            self.cancel_events.pop(import_id, None)

        conn = connect(self.settings)
        try:
            row = get_import(conn, import_id)
            if row is not None:
                self.broker.publish("import", public_import(row))
                self.broker.publish(
                    "stats",
                    {"imports_completed": 1, "import_id": import_id, "status": row["status"]},
                )
        finally:
            conn.close()

    def _mark_failed(self, import_id: int, error: str) -> None:
        conn = connect(self.settings)
        try:
            conn.execute(
                """
                UPDATE imports SET status='failed', stage='failed', error=?, finished_at=?,
                    updated_at=?, eta_seconds=NULL WHERE id=?
                """,
                (error, iso_now(), iso_now(), import_id),
            )
            row = get_import(conn, import_id)
            if row is not None:
                self.broker.publish("import", public_import(row))
        except sqlite3.Error:
            logger.exception("Could not mark import failed")
        finally:
            conn.close()

    async def stop(self) -> None:
        self._stopping = True
        for event in list(self.cancel_events.values()):
            event.set()
        if self.worker_task is not None:
            self.worker_task.cancel()
            try:
                await self.worker_task
            except (asyncio.CancelledError, Exception):
                pass
            self.worker_task = None
