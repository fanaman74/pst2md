from __future__ import annotations

import json
import logging
import sqlite3
import threading
import time
import traceback
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

from .config import Settings
from .db import connect, get_import
from .emailparse import (
    IncomingEmail,
    generate_synthetic_message_id,
    recipient_json,
)
from .events import EventBroker
from .markdown import (
    build_export_markdown,
    convert_attachment,
    email_body_to_markdown,
    infer_content_type,
    markdown_export_path,
    write_attachment_markdown,
)
from .pst import BasePstSource, PstBackendUnavailable, SourceIssue, open_source
from .presenters import public_import
from .utils import (
    atomic_write_bytes,
    clean_text,
    iso_now,
    sanitize_filename,
    sha256_bytes,
)

logger = logging.getLogger(__name__)

PROGRESS_COLUMNS = (
    "status",
    "stage",
    "current_folder",
    "backend",
    "total_messages",
    "processed_messages",
    "emails_created",
    "duplicates_skipped",
    "attachments_extracted",
    "attachments_converted",
    "errors_skipped",
    "eta_seconds",
    "error",
    "started_at",
    "finished_at",
    "updated_at",
)


class ImportCancelled(Exception):
    pass


def _safe_error(exc: BaseException) -> str:
    text = str(exc).strip() or exc.__class__.__name__
    return text[:1500]


def _write_state(conn: sqlite3.Connection, state: dict[str, Any]) -> None:
    state["updated_at"] = iso_now()
    assignments = ", ".join(f"{column} = :{column}" for column in PROGRESS_COLUMNS)
    values = {column: state.get(column) for column in PROGRESS_COLUMNS}
    values["id"] = state["id"]
    conn.execute(f"UPDATE imports SET {assignments} WHERE id = :id", values)


def _log_error(
    conn: sqlite3.Connection,
    import_id: int,
    error: str,
    *,
    scope: str = "message",
    message_id: str | None = None,
    folder: str | None = None,
    filename: str | None = None,
) -> None:
    conn.execute(
        """
        INSERT INTO errors (import_id, message_id, folder, scope, filename, error, created_at)
        VALUES (?, ?, ?, ?, ?, ?, ?)
        """,
        (
            import_id,
            (message_id or "")[:1000] or None,
            (folder or "")[:2000] or None,
            scope,
            (filename or "")[:500] or None,
            clean_text(error)[:4000],
            iso_now(),
        ),
    )


def _read_source_size(path: Path) -> int | None:
    try:
        return path.stat().st_size
    except OSError:
        return None


def _persist_attachment(
    *,
    settings: Settings,
    conn: sqlite3.Connection,
    import_id: int,
    email_id: int,
    index: int,
    attachment,
    folder: str,
    message_id: str,
    errors: list[str],
) -> dict[str, Any] | None:
    """Write an attachment raw file and converted Markdown; return its row data."""
    filename = Path(clean_text(attachment.filename or "").replace("\\", "/")).name or f"attachment-{index + 1}.bin"
    safe_name = sanitize_filename(filename, fallback=f"attachment-{index + 1}.bin")
    directory = settings.attachments_dir / str(email_id)
    directory.mkdir(parents=True, exist_ok=True)
    raw_path = directory / f"{index + 1:02d}-{safe_name}"
    try:
        atomic_write_bytes(raw_path, attachment.data)
    except OSError as exc:
        errors.append(f"Could not save attachment {filename}: {exc}")
        _log_error(
            conn,
            import_id,
            f"Could not save attachment: {exc}",
            scope="attachment",
            message_id=message_id,
            folder=folder,
            filename=filename,
        )
        return None

    content_type = infer_content_type(filename, attachment.content_type)
    result = convert_attachment(
        raw_path,
        filename,
        content_type,
        max_xlsx_rows=settings.max_xlsx_rows,
        max_spreadsheet_cols=settings.max_spreadsheet_cols,
        max_pdf_pages=settings.max_pdf_pages,
    )
    markdown_path: Path | None = None
    markdown_text: str | None = None
    conversion_error = result.error
    if result.status == "converted":
        markdown_text = result.markdown
        md_name = f"{index + 1:02d}-{Path(safe_name).stem or 'attachment'}.md"
        markdown_path = directory / md_name
        try:
            write_attachment_markdown(markdown_path, markdown_text)
        except OSError as exc:
            conversion_error = f"Converted text could not be written: {exc}"
            markdown_path = None
            result = type(result)(status="failed", markdown="", error=conversion_error)
    elif result.status == "failed":
        errors.append(f"{filename}: {conversion_error or 'conversion failed'}")

    created_at = iso_now()
    cursor = conn.execute(
        """
        INSERT INTO attachments
            (email_id, filename, content_type, size_bytes, sha256, raw_path, markdown_path,
             markdown_text, conversion_status, conversion_error, is_inline, created_at)
        VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
        """,
        (
            email_id,
            filename,
            content_type,
            len(attachment.data),
            sha256_bytes(attachment.data),
            str(raw_path),
            str(markdown_path) if markdown_path else None,
            markdown_text,
            result.status,
            (conversion_error or "")[:1000] or None,
            1 if attachment.is_inline else 0,
            created_at,
        ),
    )
    attachment_id = cursor.lastrowid
    conn.execute(
        """
        INSERT INTO attachments_fts (attachment_id, email_id, filename, content)
        VALUES (?, ?, ?, ?)
        """,
        (attachment_id, email_id, filename, markdown_text or ""),
    )
    if result.status == "failed":
        _log_error(
            conn,
            import_id,
            conversion_error or "Attachment conversion failed.",
            scope="attachment",
            message_id=message_id,
            folder=folder,
            filename=filename,
        )
    return {
        "id": attachment_id,
        "email_id": email_id,
        "filename": filename,
        "content_type": content_type,
        "size_bytes": len(attachment.data),
        "raw_path": str(raw_path),
        "markdown_path": str(markdown_path) if markdown_path else None,
        "markdown_text": markdown_text,
        "conversion_status": result.status,
        "conversion_error": conversion_error,
        "is_inline": bool(attachment.is_inline),
        "created_at": created_at,
    }


def _persist_email(
    *,
    settings: Settings,
    conn: sqlite3.Connection,
    import_id: int,
    email: IncomingEmail,
) -> dict[str, int]:
    """Insert one email and its attachments. Must be inside an open transaction."""
    body_markdown = ""
    body_warning: str | None = None
    try:
        body_markdown = email_body_to_markdown(
            email.body_html,
            email.body_text,
            max_bytes=settings.max_body_bytes,
        )
    except Exception as exc:
        body_warning = f"Body conversion failed: {_safe_error(exc)}"
        body_markdown = clean_text(email.body_text or "")[: settings.max_body_bytes]

    message_id = email.message_id
    synthetic = False
    if not message_id:
        message_id = generate_synthetic_message_id(
            folder=email.folder,
            date_utc=email.date_utc,
            subject=email.subject,
            sender=f"{email.sender_name} <{email.sender_address}>",
            to=email.recipients_to,
            cc=email.recipients_cc,
            body_markdown=body_markdown,
        )
        synthetic = True

    created_at = iso_now()
    recipients_all = " ".join(email.recipients_to + email.recipients_cc + email.recipients_bcc)
    cursor = conn.execute(
        """
        INSERT OR IGNORE INTO emails
            (import_id, message_id, synthetic_message_id, subject, sender_name, sender_address,
             recipients_to, recipients_cc, recipients_bcc, date_utc, folder, body_markdown,
             markdown_path, has_attachments, attachment_count, raw_size, created_at)
        VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, NULL, 0, 0, ?, ?)
        """,
        (
            import_id,
            message_id,
            int(synthetic),
            clean_text(email.subject),
            clean_text(email.sender_name),
            clean_text(email.sender_address),
            recipient_json(email.recipients_to),
            recipient_json(email.recipients_cc),
            recipient_json(email.recipients_bcc),
            email.date_utc,
            clean_text(email.folder),
            body_markdown,
            email.raw_size,
            created_at,
        ),
    )
    if cursor.rowcount == 0:
        return {"created": 0, "duplicates": 1, "extracted": 0, "converted": 0, "errors": 0}
    email_id = cursor.lastrowid

    conn.execute(
        """
        INSERT INTO emails_fts (email_id, subject, sender, recipients, folder, body)
        VALUES (?, ?, ?, ?, ?, ?)
        """,
        (
            email_id,
            clean_text(email.subject),
            " ".join(filter(None, [email.sender_name, email.sender_address])),
            recipients_all,
            clean_text(email.folder),
            body_markdown,
        ),
    )

    attachment_errors: list[str] = []
    attachment_records: list[dict[str, Any]] = []
    for index, attachment in enumerate(email.attachments):
        try:
            record = _persist_attachment(
                settings=settings,
                conn=conn,
                import_id=import_id,
                email_id=email_id,
                index=index,
                attachment=attachment,
                folder=email.folder,
                message_id=message_id,
                errors=attachment_errors,
            )
        except Exception as exc:
            logger.exception("Attachment persistence failed")
            attachment_errors.append(f"Attachment {attachment.filename}: {_safe_error(exc)}")
            record = None
        if record is not None:
            attachment_records.append(record)

    error_count = len(attachment_errors)
    for warning in [*email.warnings, *attachment_errors]:
        _log_error(
            conn,
            import_id,
            warning,
            scope="message",
            message_id=message_id,
            folder=email.folder,
        )
        error_count += 1
    if body_warning:
        _log_error(conn, import_id, body_warning, scope="message", message_id=message_id, folder=email.folder)
        error_count += 1

    markdown_path: Path | None = None
    export_error: str | None = None
    email_for_export = {
        "message_id": message_id,
        "subject": email.subject,
        "sender_name": email.sender_name,
        "sender_address": email.sender_address,
        "recipients_to": recipient_json(email.recipients_to),
        "recipients_cc": recipient_json(email.recipients_cc),
        "date_utc": email.date_utc,
        "folder": email.folder,
        "body_markdown": body_markdown,
    }
    try:
        markdown_path = markdown_export_path(
            settings.exports_dir,
            email.folder,
            email.date_utc,
            email.subject or "message",
            email_id,
        )
        export_text = build_export_markdown(email_for_export, attachment_records, markdown_path)
        atomic_write_bytes(markdown_path, export_text.encode("utf-8"))
    except Exception as exc:
        export_error = f"Markdown export failed: {_safe_error(exc)}"
        markdown_path = None
        error_count += 1
        _log_error(
            conn,
            import_id,
            export_error,
            scope="message",
            message_id=message_id,
            folder=email.folder,
        )

    converted_count = sum(1 for record in attachment_records if record["conversion_status"] == "converted")
    conn.execute(
        """
        UPDATE emails
        SET markdown_path = ?, has_attachments = ?, attachment_count = ?
        WHERE id = ?
        """,
        (
            str(markdown_path) if markdown_path else None,
            1 if attachment_records else 0,
            len(attachment_records),
            email_id,
        ),
    )
    return {
        "created": 1,
        "duplicates": 0,
        "extracted": len(attachment_records),
        "converted": converted_count,
        "errors": error_count,
    }


def _calculate_eta(state: dict[str, Any], started_monotonic: float | None) -> int | None:
    if started_monotonic is None or state.get("total_messages", 0) <= 0:
        return None
    processed = state.get("processed_messages", 0)
    remaining = max(0, state["total_messages"] - processed)
    if remaining <= 0:
        return 0
    elapsed = max(0.001, time.monotonic() - started_monotonic)
    # The starting processed count is already excluded from the elapsed rate.
    processed_during_run = processed - state.get("_resume_count", 0)
    if processed_during_run <= 0:
        return None
    rate = processed_during_run / elapsed
    if rate <= 0:
        return None
    return int(min(86400 * 7, remaining / rate))


class ImportRunner:
    """Owns one import attempt and all of its state/persistence concerns."""

    def __init__(
        self,
        import_id: int,
        settings: Settings,
        broker: EventBroker,
        cancel_event: threading.Event,
    ) -> None:
        self.import_id = import_id
        self.settings = settings
        self.broker = broker
        self.cancel_event = cancel_event
        self.conn = connect(settings)
        self.source: BasePstSource | None = None
        self.state: dict[str, Any] = {}
        self._last_publish = 0.0
        self._processing_started: float | None = None
        self._last_committed: dict[str, Any] | None = None

    # -- event helpers -----------------------------------------------------
    def _emit(self, force: bool = False) -> None:
        interval = max(0.1, self.settings.sse_interval_ms / 1000)
        now = time.monotonic()
        if not force and now - self._last_publish < interval:
            return
        self._last_publish = now
        try:
            self.broker.publish("import", public_import(self.state))
        except Exception:
            logger.exception("Could not publish import event")

    def _stage(self, stage: str, folder: str | None = None) -> None:
        self.state["stage"] = stage
        if folder is not None:
            self.state["current_folder"] = folder[:1000]
        if self.conn.in_transaction:
            return
        self.state["eta_seconds"] = _calculate_eta(self.state, self._processing_started)
        try:
            _write_state(self.conn, self.state)
        except sqlite3.Error:
            logger.exception("Could not persist stage")
        self._emit(force=True)

    def _progress_callback(self, stage: str, folder: str | None) -> None:
        self._stage(stage, folder)

    def _persist_batch(self, *, commit: bool) -> None:
        self.state["eta_seconds"] = _calculate_eta(self.state, self._processing_started)
        _write_state(self.conn, self.state)
        if commit:
            self.conn.execute("COMMIT")
            self._last_committed = dict(self.state)
        self._emit(force=True)

    def _rollback(self) -> None:
        try:
            if self.conn.in_transaction:
                self.conn.execute("ROLLBACK")
        except sqlite3.Error:
            logger.exception("Could not roll back import transaction")

    # -- entrypoint --------------------------------------------------------
    def run(self) -> None:
        try:
            self._run()
        except ImportCancelled:
            self._finalize_cancelled()
        except Exception as exc:
            logger.error("Import %s failed: %s\n%s", self.import_id, exc, traceback.format_exc())
            self._finalize_failed(exc)
        finally:
            if self.source is not None:
                self.source.close()
            self.conn.close()

    def _run(self) -> None:
        row = get_import(self.conn, self.import_id)
        if row is None:
            return
        self.state = dict(row)
        if self.state["status"] in {"cancelled"}:
            return
        if self.state["status"] == "completed":
            return
        self.state["_resume_count"] = int(self.state.get("processed_messages") or 0)
        source_path = Path(self.state["source_path"])
        if not source_path.is_file():
            raise RuntimeError(f"Source file is no longer available: {source_path}")
        current_size = _read_source_size(source_path)
        expected_size = self.state.get("source_size")
        if expected_size is not None and current_size is not None and current_size != expected_size:
            raise RuntimeError(
                "The source file changed size after this import was created. "
                "Start a new import for the updated archive."
            )
        if self.cancel_event.is_set():
            raise ImportCancelled()

        now = iso_now()
        self.state["status"] = "processing"
        self.state["stage"] = "opening"
        self.state["started_at"] = self.state.get("started_at") or now
        self.state["finished_at"] = None
        self.state["error"] = None
        self.state["eta_seconds"] = None
        _write_state(self.conn, self.state)
        self._emit(force=True)

        self.source = open_source(self.settings, source_path)
        prepared = self.source.prepare(self._progress_callback, self.cancel_event)
        if self.cancel_event.is_set():
            raise ImportCancelled()

        self.state["backend"] = prepared.backend
        self.state["total_messages"] = prepared.total_messages
        for issue in prepared.issues:
            self._record_source_issue(issue)
        resume_count = int(self.state.get("processed_messages") or 0)
        if resume_count > prepared.total_messages and prepared.total_messages >= 0:
            raise RuntimeError(
                "The source no longer matches the previous progress checkpoint. "
                "Start a fresh import for this archive."
            )
        self.state["_resume_count"] = resume_count
        self._stage("processing", prepared.folders[0].path if prepared.folders else None)
        self._last_committed = dict(self.state)
        self._processing_started = time.monotonic()
        logger.info(
            "Import %s: backend=%s folders=%s total=%s resume=%s",
            self.import_id,
            prepared.backend,
            len(prepared.folders),
            prepared.total_messages,
            resume_count,
        )

        if self.state["status"] == "cancelled" or self.cancel_event.is_set():
            raise ImportCancelled()

        if prepared.total_messages == 0:
            self._finalize_completed()
            return
        if resume_count == prepared.total_messages:
            self._finalize_completed()
            return

        batch_count = 0
        try:
            self.conn.execute("BEGIN IMMEDIATE")
            for item in self.source.iter_emails(self.cancel_event, skip=resume_count):
                if self.cancel_event.is_set():
                    break
                if isinstance(item, SourceIssue):
                    self._record_source_issue(item)
                    self.state["processed_messages"] += 1
                    self.state["errors_skipped"] += 1
                else:
                    self._process_item(item)
                    self.state["processed_messages"] += 1
                    self.state["current_folder"] = item.folder[:1000]
                batch_count += 1
                self.state["eta_seconds"] = _calculate_eta(self.state, self._processing_started)
                self._emit()
                if batch_count >= max(1, self.settings.batch_size):
                    self._persist_batch(commit=True)
                    self.conn.execute("BEGIN IMMEDIATE")
                    batch_count = 0
                if self.cancel_event.is_set():
                    break
        except BaseException:
            self._rollback()
            raise
        # Commit a final partial batch.
        if self.conn.in_transaction:
            self._persist_batch(commit=True)

        if self.cancel_event.is_set() or self.state.get("status") == "cancelled":
            raise ImportCancelled()
        self._finalize_completed()

    def _process_item(self, email: IncomingEmail) -> None:
        self.conn.execute("SAVEPOINT message_attempt")
        try:
            counts = _persist_email(
                settings=self.settings,
                conn=self.conn,
                import_id=self.import_id,
                email=email,
            )
        except Exception as exc:
            self.conn.execute("ROLLBACK TO message_attempt")
            self.conn.execute("RELEASE message_attempt")
            logger.warning("Message failed in import %s: %s", self.import_id, exc)
            _log_error(
                self.conn,
                self.import_id,
                f"Could not import message: {_safe_error(exc)}",
                scope="message",
                folder=email.folder,
            )
            self.state["errors_skipped"] += 1
        else:
            self.conn.execute("RELEASE message_attempt")
            self.state["emails_created"] += counts["created"]
            self.state["duplicates_skipped"] += counts["duplicates"]
            self.state["attachments_extracted"] += counts["extracted"]
            self.state["attachments_converted"] += counts["converted"]
            self.state["errors_skipped"] += counts["errors"]

    def _record_source_issue(self, issue: SourceIssue) -> None:
        _log_error(
            self.conn,
            self.import_id,
            issue.error,
            scope=issue.scope,
            message_id=issue.message_id,
            folder=issue.folder,
            filename=issue.filename,
        )
        if issue.scope != "import":
            self.state["errors_skipped"] = self.state.get("errors_skipped", 0) + 1
        else:
            self.state["errors_skipped"] = self.state.get("errors_skipped", 0) + 1
        self._emit(force=True)

    def _finalize_completed(self) -> None:
        self._stage("finalizing")
        try:
            self.conn.execute("INSERT INTO emails_fts(emails_fts) VALUES('optimize')")
            self.conn.execute("INSERT INTO attachments_fts(attachments_fts) VALUES('optimize')")
            self.conn.execute("PRAGMA optimize")
        except sqlite3.Error:
            logger.exception("FTS optimize failed; search remains available")
            _log_error(self.conn, self.import_id, "FTS optimize failed; index remains usable.", scope="import")
        if self.cancel_event.is_set():
            raise ImportCancelled()
        self.state["status"] = "completed"
        self.state["stage"] = "completed"
        self.state["eta_seconds"] = 0
        self.state["finished_at"] = iso_now()
        self.state["error"] = None
        self.state["current_folder"] = None
        _write_state(self.conn, self.state)
        self._emit(force=True)

    def _finalize_cancelled(self) -> None:
        self._rollback()
        try:
            if self._last_committed is not None:
                # Carry the last durable counters forward; uncommitted work is gone.
                for key in (
                    "processed_messages",
                    "emails_created",
                    "duplicates_skipped",
                    "attachments_extracted",
                    "attachments_converted",
                    "errors_skipped",
                ):
                    self.state[key] = self._last_committed.get(key, self.state.get(key, 0))
            self.state["status"] = "cancelled"
            self.state["stage"] = "cancelled"
            self.state["eta_seconds"] = None
            self.state["finished_at"] = iso_now()
            self.state["error"] = None
            if self.state:
                _write_state(self.conn, self.state)
                self._emit(force=True)
        except Exception:
            logger.exception("Could not persist cancelled state")

    def _finalize_failed(self, exc: BaseException) -> None:
        self._rollback()
        try:
            if not self.state:
                return
            if self._last_committed is not None:
                for key in (
                    "processed_messages",
                    "emails_created",
                    "duplicates_skipped",
                    "attachments_extracted",
                    "attachments_converted",
                    "errors_skipped",
                ):
                    self.state[key] = self._last_committed.get(key, self.state.get(key, 0))
            self.state["status"] = "failed"
            self.state["stage"] = "failed"
            self.state["eta_seconds"] = None
            self.state["finished_at"] = iso_now()
            self.state["error"] = _safe_error(exc)
            _write_state(self.conn, self.state)
            _log_error(self.conn, self.import_id, _safe_error(exc), scope="import")
            self._emit(force=True)
        except Exception:
            logger.exception("Could not persist failed state")


def process_import(
    import_id: int,
    settings: Settings,
    broker: EventBroker,
    cancel_event: threading.Event,
) -> None:
    ImportRunner(import_id, settings, broker, cancel_event).run()
