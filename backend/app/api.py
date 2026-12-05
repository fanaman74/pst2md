from __future__ import annotations

import asyncio
import json
import logging
import os
import sqlite3
from datetime import datetime, timezone
from pathlib import Path
from typing import Annotated, Iterator

from fastapi import APIRouter, Depends, HTTPException, Query, Request, status
from fastapi.responses import FileResponse, JSONResponse, StreamingResponse
from pydantic import BaseModel, Field

from .config import Settings
from .db import connect, get_import
from .events import EventBroker
from .jobs import JobManager
from .presenters import public_import
from .search import (
    SearchQueryError,
    get_attachment_markdown,
    get_email_detail,
    get_facets,
    search_emails,
)
from .uploads import UploadError, UploadService
from .utils import iso_now, path_is_within, sanitize_filename

logger = logging.getLogger(__name__)
router = APIRouter(prefix="/api")


# ---------------------------------------------------------------------------
# Dependencies and schemas
# ---------------------------------------------------------------------------


def get_settings(request: Request) -> Settings:
    return request.app.state.settings


def get_db(request: Request) -> Iterator[sqlite3.Connection]:
    settings: Settings = request.app.state.settings
    conn = connect(settings)
    try:
        yield conn
    finally:
        conn.close()


def get_uploads(request: Request) -> UploadService:
    return request.app.state.upload_service


def get_jobs(request: Request) -> JobManager:
    return request.app.state.jobs


def get_broker(request: Request) -> EventBroker:
    return request.app.state.broker


SettingsDep = Annotated[Settings, Depends(get_settings)]
DbDep = Annotated[sqlite3.Connection, Depends(get_db)]
UploadsDep = Annotated[UploadService, Depends(get_uploads)]
JobsDep = Annotated[JobManager, Depends(get_jobs)]
BrokerDep = Annotated[EventBroker, Depends(get_broker)]


class LocalImportRequest(BaseModel):
    path: str = Field(min_length=1, max_length=4096)


class UploadInitRequest(BaseModel):
    filename: str = Field(min_length=1, max_length=512)
    total_size: int = Field(gt=0)


# ---------------------------------------------------------------------------
# Helpers
# ---------------------------------------------------------------------------


def _capabilities(settings: Settings) -> dict:
    from .pst import detect_pst_tools

    return detect_pst_tools(settings)


def _basic_stats(conn: sqlite3.Connection, settings: Settings) -> dict:
    row = conn.execute(
        """
        SELECT COUNT(*) AS emails,
               COALESCE(SUM(attachment_count), 0) AS attachments,
               COALESCE(SUM(has_attachments), 0) AS emails_with_attachments
        FROM emails
        """
    ).fetchone()
    converted = conn.execute(
        "SELECT COUNT(*) AS count FROM attachments WHERE conversion_status='converted'"
    ).fetchone()["count"]
    import_counts = {
        r["status"]: r["count"]
        for r in conn.execute("SELECT status, COUNT(*) AS count FROM imports GROUP BY status")
    }
    try:
        db_size = settings.database_path.stat().st_size
    except OSError:
        db_size = None
    return {
        "emails": row["emails"],
        "attachments": row["attachments"],
        "emails_with_attachments": row["emails_with_attachments"],
        "attachments_converted": converted,
        "imports": import_counts,
        "database_size": db_size,
    }


def _overview(conn: sqlite3.Connection, settings: Settings) -> dict:
    facets = get_facets(conn)
    imports = [public_import(row) for row in conn.execute("SELECT * FROM imports ORDER BY id DESC LIMIT 60")]
    error_count = conn.execute("SELECT COUNT(*) AS n FROM errors").fetchone()["n"]
    return {
        "facets": facets,
        "imports": imports,
        "stats": {
            **facets["stats"],
            **_basic_stats(conn, settings),
            "errors": error_count,
        },
        "capabilities": _capabilities(settings),
        "limits": {
            "max_pst_bytes": settings.max_pst_bytes,
            "chunk_size": settings.chunk_size,
            "max_attachment_bytes": settings.max_attachment_bytes,
        },
        "server_time": iso_now(),
    }


def _sse_snapshot(conn: sqlite3.Connection, settings: Settings) -> dict:
    imports = [public_import(row) for row in conn.execute("SELECT * FROM imports ORDER BY id DESC LIMIT 60")]
    return {
        "imports": imports,
        "stats": _basic_stats(conn, settings),
    }


def _safe_attachment_path(settings: Settings, raw_path: str) -> Path | None:
    path = Path(raw_path)
    try:
        resolved = path.resolve(strict=True)
    except (OSError, RuntimeError):
        return None
    if path_is_within(resolved, settings.attachments_dir) or path_is_within(resolved, settings.exports_dir):
        return resolved
    return None


def _validate_local_source(raw_path: str, settings: Settings) -> Path:
    if "\x00" in raw_path:
        raise HTTPException(status.HTTP_400_BAD_REQUEST, "The file path contains an invalid character.")
    candidate = Path(raw_path).expanduser()
    try:
        resolved = candidate.resolve(strict=True)
    except (OSError, RuntimeError) as exc:
        raise HTTPException(status.HTTP_400_BAD_REQUEST, "That file path does not exist or is not readable.") from exc
    if not resolved.is_file():
        raise HTTPException(status.HTTP_400_BAD_REQUEST, "The selected path is not a regular file.")
    if resolved.suffix.lower() not in {".pst", ".ost"}:
        raise HTTPException(status.HTTP_400_BAD_REQUEST, "Only .pst and .ost archives are supported.")
    allowed = settings.allowed_source_dir_list
    if allowed and not any(path_is_within(resolved, root) for root in allowed):
        raise HTTPException(
            status.HTTP_403_FORBIDDEN,
            "This path is outside PST2MD_ALLOWED_SOURCE_DIRS.",
        )
    try:
        size = resolved.stat().st_size
    except OSError as exc:
        raise HTTPException(status.HTTP_400_BAD_REQUEST, "The selected archive could not be read.") from exc
    if size <= 0:
        raise HTTPException(status.HTTP_400_BAD_REQUEST, "The selected archive is empty.")
    if size > settings.max_pst_bytes:
        raise HTTPException(status.HTTP_413_REQUEST_ENTITY_TOO_LARGE, "The archive exceeds the configured size limit.")
    return resolved


def _download(path: Path, filename: str, media_type: str | None = None) -> FileResponse:
    headers = {"Cache-Control": "private, max-age=0"}
    return FileResponse(
        path,
        filename=sanitize_filename(filename, fallback="download.bin", max_length=200),
        media_type=media_type or "application/octet-stream",
        headers=headers,
    )


# ---------------------------------------------------------------------------
# Health, overview, imports
# ---------------------------------------------------------------------------


@router.get("/health")
def health(settings: SettingsDep, db: DbDep) -> dict:
    try:
        db.execute("SELECT 1").fetchone()
        database_ok = True
    except sqlite3.Error:
        database_ok = False
    return {
        "ok": database_ok,
        "database": str(settings.database_path),
        "capabilities": _capabilities(settings),
        "version": "0.1.0",
    }


@router.get("/overview")
def overview(settings: SettingsDep, db: DbDep) -> dict:
    return _overview(db, settings)


@router.get("/imports")
def list_imports(db: DbDep) -> dict:
    rows = db.execute("SELECT * FROM imports ORDER BY id DESC").fetchall()
    return {"imports": [public_import(row) for row in rows]}


@router.get("/imports/{import_id}")
def import_detail(import_id: int, db: DbDep) -> dict:
    row = get_import(db, import_id)
    if row is None:
        raise HTTPException(404, "Import not found.")
    errors = db.execute(
        "SELECT * FROM errors WHERE import_id=? ORDER BY id DESC LIMIT 100", (import_id,)
    ).fetchall()
    return {
        "import": public_import(row),
        "errors": [dict(error) for error in errors],
    }


@router.post("/imports/local", status_code=201)
async def create_local_import(
    body: LocalImportRequest,
    settings: SettingsDep,
    db: DbDep,
    jobs: JobsDep,
    broker: BrokerDep,
) -> dict:
    source_path = _validate_local_source(body.path, settings)
    size = source_path.stat().st_size
    active = db.execute(
        "SELECT id FROM imports WHERE source_path=? AND status IN ('queued','processing','cancelling') LIMIT 1",
        (str(source_path),),
    ).fetchone()
    if active is not None:
        raise HTTPException(409, f"This archive is already in the ingest queue (import #{active['id']}).")
    now = iso_now()
    cursor = db.execute(
        """
        INSERT INTO imports
            (source_name, source_path, source_kind, source_size, sha256, status, stage, created_at, updated_at)
        VALUES (?, ?, 'local', ?, NULL, 'queued', 'queued', ?, ?)
        """,
        (source_path.name, str(source_path), size, now, now),
    )
    row = get_import(db, cursor.lastrowid)
    assert row is not None
    payload = public_import(row)
    broker.publish("import", payload)
    await jobs.enqueue(row["id"])
    return {"import": payload}


@router.post("/imports/{import_id}/retry")
async def retry_import(import_id: int, jobs: JobsDep) -> dict:
    try:
        payload = await jobs.retry(import_id)
    except KeyError as exc:
        raise HTTPException(404, "Import not found.") from exc
    except ValueError as exc:
        raise HTTPException(409, str(exc)) from exc
    return {"import": payload}


@router.post("/imports/{import_id}/cancel")
async def cancel_import(import_id: int, jobs: JobsDep) -> dict:
    try:
        payload = await jobs.cancel(import_id)
    except KeyError as exc:
        raise HTTPException(404, "Import not found.") from exc
    except ValueError as exc:
        raise HTTPException(409, str(exc)) from exc
    return {"import": payload}


# ---------------------------------------------------------------------------
# Resumable uploads
# ---------------------------------------------------------------------------


@router.post("/uploads/init", status_code=201)
async def init_upload(
    body: UploadInitRequest,
    settings: SettingsDep,
    uploads: UploadsDep,
) -> dict:
    try:
        return await asyncio.to_thread(uploads.init_upload, body.filename, body.total_size)
    except UploadError as exc:
        raise HTTPException(exc.status_code, exc.message) from exc


@router.get("/uploads/{upload_id}")
async def upload_status(upload_id: str, uploads: UploadsDep) -> dict:
    try:
        return await asyncio.to_thread(uploads.get_upload, upload_id)
    except UploadError as exc:
        raise HTTPException(exc.status_code, exc.message) from exc


@router.put("/uploads/{upload_id}/chunks/{index}")
async def put_upload_chunk(
    upload_id: str,
    index: int,
    request: Request,
    uploads: UploadsDep,
) -> dict:
    if index < 0:
        raise HTTPException(400, "Chunk index cannot be negative.")
    try:
        return await uploads.save_chunk(upload_id, index, request)
    except UploadError as exc:
        raise HTTPException(exc.status_code, detail={"message": exc.message, **exc.details}) from exc


@router.post("/uploads/{upload_id}/complete")
async def complete_upload(
    upload_id: str,
    uploads: UploadsDep,
    jobs: JobsDep,
    broker: BrokerDep,
) -> dict:
    try:
        result = await uploads.complete(upload_id)
    except UploadError as exc:
        raise HTTPException(exc.status_code, detail={"message": exc.message, **exc.details}) from exc
    import_row = result["import"]
    payload = public_import(import_row)
    await jobs.enqueue(import_row["id"])
    broker.publish("import", payload)
    return {"import": payload, "upload": result["upload"], "already_completed": result["already_completed"]}


@router.delete("/uploads/{upload_id}", status_code=204)
async def abandon_upload(upload_id: str, uploads: UploadsDep) -> None:
    try:
        await uploads.abandon(upload_id)
    except UploadError as exc:
        raise HTTPException(exc.status_code, exc.message) from exc


# ---------------------------------------------------------------------------
# Search and reader
# ---------------------------------------------------------------------------


@router.get("/search")
def search(
    db: DbDep,
    q: str | None = Query(default=None, max_length=4096),
    sender: str | None = Query(default=None, max_length=512),
    folder: str | None = Query(default=None, max_length=4096),
    date_from: str | None = Query(default=None, max_length=32),
    date_to: str | None = Query(default=None, max_length=32),
    has_attachments: bool | None = Query(default=None),
    page: int = Query(default=1, ge=1, le=100_000),
    per_page: int = Query(default=25, ge=1, le=100),
) -> dict:
    try:
        return search_emails(
            db,
            query=q,
            sender=sender,
            folder=folder,
            date_from=date_from,
            date_to=date_to,
            has_attachments=has_attachments,
            page=page,
            per_page=per_page,
        )
    except SearchQueryError as exc:
        raise HTTPException(422, str(exc)) from exc
    except sqlite3.OperationalError as exc:
        logger.exception("Search database error")
        raise HTTPException(500, f"Search failed: {exc}") from exc


@router.get("/emails/{email_id}")
def email_detail(email_id: int, db: DbDep) -> dict:
    detail = get_email_detail(db, email_id)
    if detail is None:
        raise HTTPException(404, "Email not found.")
    return detail


@router.get("/emails/{email_id}/markdown")
def download_email_markdown(email_id: int, settings: SettingsDep, db: DbDep) -> FileResponse:
    row = db.execute(
        "SELECT subject, markdown_path FROM emails WHERE id=?", (email_id,)
    ).fetchone()
    if row is None:
        raise HTTPException(404, "Email not found.")
    if not row["markdown_path"]:
        raise HTTPException(404, "No exported Markdown exists for this email.")
    path = _safe_attachment_path(settings, row["markdown_path"])
    if path is None or not path.is_file():
        raise HTTPException(404, "Exported Markdown file is missing.")
    filename = f"{sanitize_filename(row['subject'] or 'email', 'email', 100)}.md"
    return _download(path, filename, "text/markdown; charset=utf-8")


@router.get("/attachments/{attachment_id}/download")
def download_attachment(attachment_id: int, settings: SettingsDep, db: DbDep) -> FileResponse:
    row = db.execute(
        "SELECT filename, raw_path, content_type FROM attachments WHERE id=?", (attachment_id,)
    ).fetchone()
    if row is None or not row["raw_path"]:
        raise HTTPException(404, "Attachment not found.")
    path = _safe_attachment_path(settings, row["raw_path"])
    if path is None or not path.is_file():
        raise HTTPException(404, "Attachment file is missing.")
    return _download(path, row["filename"], row["content_type"])


@router.get("/attachments/{attachment_id}/markdown")
def attachment_markdown(attachment_id: int, db: DbDep) -> dict:
    data = get_attachment_markdown(db, attachment_id)
    if data is None:
        raise HTTPException(404, "Attachment not found.")
    data.pop("raw_path", None)
    data.pop("markdown_path", None)
    return data


# ---------------------------------------------------------------------------
# Server-sent events
# ---------------------------------------------------------------------------


@router.get("/events")
async def events(request: Request, settings: SettingsDep, broker: BrokerDep) -> StreamingResponse:
    queue = broker.subscribe()

    def initial() -> dict:
        conn = connect(settings)
        try:
            return _sse_snapshot(conn, settings)
        finally:
            conn.close()

    async def generator():
        try:
            try:
                snapshot = await asyncio.to_thread(initial)
                yield f"event: snapshot\ndata: {json.dumps(snapshot, ensure_ascii=False, default=str)}\n\n"
            except Exception:
                logger.exception("Could not build initial SSE snapshot")

            while True:
                if await request.is_disconnected():
                    break
                try:
                    event = await asyncio.wait_for(queue.get(), timeout=15.0)
                    yield broker.format(event)
                except asyncio.TimeoutError:
                    yield broker.format_heartbeat()
        finally:
            broker.unsubscribe(queue)

    return StreamingResponse(
        generator(),
        media_type="text/event-stream",
        headers={
            "Cache-Control": "no-cache, no-transform",
            "X-Accel-Buffering": "no",
            "Connection": "keep-alive",
        },
    )


@router.api_route("/{path:path}", methods=["GET", "POST", "PUT", "PATCH", "DELETE"], include_in_schema=False)
def api_not_found(path: str) -> JSONResponse:
    return JSONResponse({"detail": f"Unknown API endpoint: /api/{path}"}, status_code=404)
