from __future__ import annotations

import asyncio
import hashlib
import json
import logging
import math
import os
import re
import shutil
import sqlite3
import uuid
from pathlib import Path

from fastapi import Request

from .config import Settings
from .db import connect, get_import, transaction
from .utils import iso_now, sanitize_filename

logger = logging.getLogger(__name__)

ALLOWED_SUFFIXES = {".pst", ".ost"}
_UPLOAD_ID_RE = re.compile(r"^[0-9a-f]{32}$")


class UploadError(Exception):
    def __init__(self, message: str, status_code: int = 400, **details) -> None:
        super().__init__(message)
        self.message = message
        self.status_code = status_code
        self.details = details


class UploadService:
    """Resumable chunk uploads backed by the uploads table + chunk files."""

    def __init__(self, settings: Settings) -> None:
        self.settings = settings
        self._locks: dict[str, asyncio.Lock] = {}

    def _validate_id(self, upload_id: str) -> str:
        if not isinstance(upload_id, str) or not _UPLOAD_ID_RE.fullmatch(upload_id):
            raise UploadError("Upload session not found.", 404)
        return upload_id

    def _lock(self, upload_id: str) -> asyncio.Lock:
        return self._locks.setdefault(upload_id, asyncio.Lock())

    def _dir(self, upload_id: str) -> Path:
        return self.settings.uploads_dir / upload_id

    def _chunks_dir(self, upload_id: str) -> Path:
        return self._dir(upload_id) / "chunks"

    def _chunk_path(self, upload_id: str, index: int) -> Path:
        return self._chunks_dir(upload_id) / f"{index:08d}.chunk"

    @staticmethod
    def _expected_chunk_size(row: dict, index: int) -> int:
        total_chunks = math.ceil(row["total_size"] / row["chunk_size"])
        if index == total_chunks - 1:
            return row["total_size"] - row["chunk_size"] * (total_chunks - 1)
        return row["chunk_size"]

    def _received(self, row: dict) -> list[int]:
        chunks_dir = self._chunks_dir(row["id"])
        total_chunks = math.ceil(row["total_size"] / row["chunk_size"])
        received: list[int] = []
        for index in range(total_chunks):
            chunk = chunks_dir / f"{index:08d}.chunk"
            try:
                if chunk.is_file() and chunk.stat().st_size == self._expected_chunk_size(row, index):
                    received.append(index)
            except OSError:
                continue
        return received

    def _public(self, row: dict, *, resumed: bool = False) -> dict:
        total_chunks = math.ceil(row["total_size"] / row["chunk_size"])
        if row["status"] == "completed":
            received = list(range(total_chunks))
            missing: list[int] = []
        else:
            received = self._received(row)
            received_set = set(received)
            missing = [i for i in range(total_chunks) if i not in received_set]
        return {
            "upload_id": row["id"],
            "filename": row["filename"],
            "total_size": row["total_size"],
            "chunk_size": row["chunk_size"],
            "total_chunks": total_chunks,
            "received_chunks": received,
            "missing_chunks": missing,
            "bytes_received": sum(self._expected_chunk_size(row, i) for i in received),
            "next_missing": missing[0] if missing else None,
            "status": row["status"],
            "import_id": row.get("import_id"),
            "resumed": resumed,
        }

    def init_upload(self, filename: str, total_size: int) -> dict:
        if not filename:
            raise UploadError("A filename is required.")
        raw_name = Path(filename.replace("\\", "/")).name.strip()
        safe_name = sanitize_filename(raw_name, fallback="archive.pst", max_length=180)
        suffix = Path(safe_name).suffix.lower()
        if suffix not in ALLOWED_SUFFIXES:
            raise UploadError("Only .pst and .ost archives are supported.")
        if total_size <= 0:
            raise UploadError("The archive is empty.")
        if total_size > self.settings.max_pst_bytes:
            raise UploadError(
                f"Archive is larger than the {self.settings.max_pst_bytes // (1024**3)} GiB limit.",
                status_code=413,
            )
        if self.settings.chunk_size <= 0:
            raise UploadError("Invalid server chunk configuration.", 500)

        self.settings.uploads_dir.mkdir(parents=True, exist_ok=True)
        conn = connect(self.settings)
        try:
            existing = conn.execute(
                """
                SELECT * FROM uploads
                WHERE status='pending' AND filename=? AND total_size=? AND chunk_size=?
                ORDER BY created_at DESC LIMIT 1
                """,
                (safe_name, total_size, self.settings.chunk_size),
            ).fetchone()
            if existing is not None:
                row = dict(existing)
                self._chunks_dir(row["id"]).mkdir(parents=True, exist_ok=True)
                return self._public(row, resumed=True)
            upload_id = uuid.uuid4().hex
            now = iso_now()
            conn.execute(
                """
                INSERT INTO uploads (id, filename, total_size, chunk_size, status, created_at, updated_at)
                VALUES (?, ?, ?, ?, 'pending', ?, ?)
                """,
                (upload_id, safe_name, total_size, self.settings.chunk_size, now, now),
            )
            self._chunks_dir(upload_id).mkdir(parents=True, exist_ok=True)
            row = dict(conn.execute("SELECT * FROM uploads WHERE id=?", (upload_id,)).fetchone())
            return self._public(row)
        finally:
            conn.close()

    def get_upload(self, upload_id: str) -> dict:
        upload_id = self._validate_id(upload_id)
        conn = connect(self.settings)
        try:
            row = conn.execute("SELECT * FROM uploads WHERE id=?", (upload_id,)).fetchone()
        finally:
            conn.close()
        if row is None:
            raise UploadError("Upload session not found.", 404)
        return self._public(dict(row))

    async def save_chunk(self, upload_id: str, index: int, request: Request) -> dict:
        upload_id = self._validate_id(upload_id)
        lock = self._lock(upload_id)
        async with lock:
            conn = connect(self.settings)
            try:
                row = conn.execute("SELECT * FROM uploads WHERE id=?", (upload_id,)).fetchone()
            finally:
                conn.close()
            if row is None:
                raise UploadError("Upload session not found.", 404)
            row = dict(row)
            if row["status"] != "pending":
                raise UploadError("This upload is already complete.", 409)
            total_chunks = math.ceil(row["total_size"] / row["chunk_size"])
            if index < 0 or index >= total_chunks:
                raise UploadError(f"Chunk index must be between 0 and {total_chunks - 1}.", 400)
            expected = self._expected_chunk_size(row, index)
            declared = request.headers.get("content-length")
            if declared is not None:
                try:
                    declared_size = int(declared)
                except ValueError as exc:
                    raise UploadError("Invalid Content-Length header.", 400) from exc
                if declared_size > expected:
                    raise UploadError(
                        f"Chunk {index} exceeds the expected {expected} bytes.",
                        413,
                    )
                if declared_size != expected:
                    raise UploadError(
                        f"Chunk {index} must be exactly {expected} bytes (received Content-Length {declared}).",
                        400,
                    )

            directory = self._chunks_dir(upload_id)
            directory.mkdir(parents=True, exist_ok=True)
            final_path = directory / f"{index:08d}.chunk"
            temp_path = directory / f".{index:08d}.{uuid.uuid4().hex}.tmp"
            received = 0
            digest = hashlib.sha256()
            try:
                with temp_path.open("wb") as handle:
                    async for piece in request.stream():
                        if not piece:
                            continue
                        received += len(piece)
                        if received > expected:
                            raise UploadError(
                                f"Chunk {index} exceeded the expected {expected} bytes.",
                                413,
                            )
                        digest.update(piece)
                        handle.write(piece)
                    handle.flush()
                    os.fsync(handle.fileno())
                if received != expected:
                    raise UploadError(
                        f"Chunk {index} was incomplete: expected {expected} bytes, got {received}.",
                        400,
                    )
                declared_hash = request.headers.get("x-chunk-sha256")
                if declared_hash and declared_hash.lower() != digest.hexdigest().lower():
                    raise UploadError("Chunk checksum did not match X-Chunk-SHA256.", 422)
                os.replace(temp_path, final_path)
            except UploadError:
                try:
                    temp_path.unlink(missing_ok=True)
                except OSError:
                    pass
                raise
            except Exception as exc:
                try:
                    temp_path.unlink(missing_ok=True)
                except OSError:
                    pass
                logger.warning("Chunk upload failed: %s", exc)
                raise UploadError(f"Chunk upload was interrupted: {exc}", 400) from exc

            conn = connect(self.settings)
            try:
                conn.execute("UPDATE uploads SET updated_at=? WHERE id=?", (iso_now(), upload_id))
            finally:
                conn.close()

            return {**self._public(row | {"id": upload_id}), "received_chunk": index}

    def _next_missing(self, row: dict, upload_id: str) -> int | None:
        received = set(self._received(row | {"id": upload_id}))
        total_chunks = math.ceil(row["total_size"] / row["chunk_size"])
        return next((i for i in range(total_chunks) if i not in received), None)

    def _bytes_received(self, row: dict) -> int:
        return sum(self._expected_chunk_size(row, i) for i in self._received(row))

    async def complete(self, upload_id: str) -> dict:
        upload_id = self._validate_id(upload_id)
        lock = self._lock(upload_id)
        async with lock:
            return await asyncio.to_thread(self._complete_sync, upload_id)

    def _complete_sync(self, upload_id: str) -> dict:
        conn = connect(self.settings)
        try:
            row = conn.execute("SELECT * FROM uploads WHERE id=?", (upload_id,)).fetchone()
            if row is None:
                raise UploadError("Upload session not found.", 404)
            row = dict(row)
            if row["status"] == "completed":
                import_row = get_import(conn, row["import_id"]) if row.get("import_id") else None
                if import_row is None:
                    raise UploadError("Upload is marked complete but its import is missing.", 500)
                return {
                    "import": dict(import_row),
                    "upload": self._public(row),
                    "already_completed": True,
                }
            if row["status"] != "pending":
                raise UploadError("Upload is not in a completable state.", 409)

            total_chunks = math.ceil(row["total_size"] / row["chunk_size"])
            received = set(self._received(row))
            missing = [i for i in range(total_chunks) if i not in received]
            if missing:
                raise UploadError(
                    f"Upload is missing {len(missing)} chunk(s). Resume the upload and retry.",
                    409,
                    missing_chunks=missing,
                )

            self.settings.sources_dir.mkdir(parents=True, exist_ok=True)
            suffix = Path(row["filename"]).suffix.lower()
            final_path = self.settings.sources_dir / f"{upload_id}{suffix}"
            temp_path = final_path.with_suffix(final_path.suffix + ".assembling")
            digest = hashlib.sha256()
            written = 0
            try:
                with temp_path.open("wb") as output:
                    for index in range(total_chunks):
                        chunk_path = self._chunk_path(upload_id, index)
                        with chunk_path.open("rb") as chunk:
                            while True:
                                block = chunk.read(1024 * 1024)
                                if not block:
                                    break
                                output.write(block)
                                digest.update(block)
                                written += len(block)
                    output.flush()
                    os.fsync(output.fileno())
                if written != row["total_size"]:
                    raise UploadError("Assembled upload size did not match the declared size.", 500)
                os.replace(temp_path, final_path)
            except UploadError:
                temp_path.unlink(missing_ok=True)
                raise
            except OSError as exc:
                temp_path.unlink(missing_ok=True)
                logger.exception("Could not assemble upload")
                raise UploadError(f"Could not assemble the upload on disk: {exc}", 500) from exc

            now = iso_now()
            try:
                with transaction(conn):
                    cursor = conn.execute(
                        """
                        INSERT INTO imports
                            (source_name, source_path, source_kind, source_size, sha256, status,
                             stage, created_at, updated_at)
                        VALUES (?, ?, 'upload', ?, ?, 'queued', 'queued', ?, ?)
                        """,
                        (
                            row["filename"],
                            str(final_path),
                            row["total_size"],
                            digest.hexdigest(),
                            now,
                            now,
                        ),
                    )
                    import_id = cursor.lastrowid
                    conn.execute(
                        """
                        UPDATE uploads SET status='completed', import_id=?, completed_at=?, updated_at=?
                        WHERE id=?
                        """,
                        (import_id, now, now, upload_id),
                    )
            except sqlite3.Error:
                final_path.unlink(missing_ok=True)
                raise
            shutil.rmtree(self._chunks_dir(upload_id), ignore_errors=True)
            import_row = get_import(conn, import_id)
            completed_row = dict(conn.execute("SELECT * FROM uploads WHERE id=?", (upload_id,)).fetchone())
            assert import_row is not None
            return {
                "import": dict(import_row),
                "upload": self._public(completed_row),
                "already_completed": False,
            }
        finally:
            conn.close()

    async def abandon(self, upload_id: str) -> None:
        upload_id = self._validate_id(upload_id)
        async with self._lock(upload_id):
            conn = connect(self.settings)
            try:
                row = conn.execute("SELECT * FROM uploads WHERE id=?", (upload_id,)).fetchone()
                if row is None:
                    raise UploadError("Upload session not found.", 404)
                if row["status"] == "completed":
                    raise UploadError("Completed uploads cannot be abandoned.", 409)
                conn.execute("DELETE FROM uploads WHERE id=?", (upload_id,))
            finally:
                conn.close()
            shutil.rmtree(self._dir(upload_id), ignore_errors=True)
            self._locks.pop(upload_id, None)
