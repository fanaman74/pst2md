from __future__ import annotations

import hashlib
import os
import re
import tempfile
from datetime import datetime, timezone
from pathlib import Path

_WINDOWS_RESERVED = {
    "CON",
    "PRN",
    "AUX",
    "NUL",
    *(f"COM{i}" for i in range(1, 10)),
    *(f"LPT{i}" for i in range(1, 10)),
}
_INVALID_FILENAME = re.compile(r'[<>:"/\\|?*\x00-\x1f\x7f]')
_WHITESPACE = re.compile(r"\s+")


def utc_now() -> datetime:
    return datetime.now(timezone.utc)


def iso_now() -> str:
    return utc_now().strftime("%Y-%m-%dT%H:%M:%SZ")


def to_iso_utc(value: datetime | None) -> str | None:
    if value is None:
        return None
    if value.tzinfo is None:
        value = value.replace(tzinfo=timezone.utc)
    return value.astimezone(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def parse_iso_datetime(value: str | None) -> datetime | None:
    if not value:
        return None
    try:
        parsed = datetime.fromisoformat(value.replace("Z", "+00:00"))
    except ValueError:
        return None
    if parsed.tzinfo is None:
        parsed = parsed.replace(tzinfo=timezone.utc)
    return parsed


def sanitize_filename(name: str | None, fallback: str = "attachment.bin", max_length: int = 140) -> str:
    raw = (name or "").replace("\\", "/").split("/")[-1]
    raw = _INVALID_FILENAME.sub("_", raw)
    raw = _WHITESPACE.sub(" ", raw).strip(" .")
    if not raw:
        raw = fallback
    # Keep an extension when truncating.
    stem, suffix = os.path.splitext(raw)
    if suffix and len(suffix) > max_length // 2:
        suffix = suffix[:16]
        stem = raw
    budget = max_length - len(suffix)
    stem = (stem or "file")[: max(1, budget)].rstrip(" .")
    candidate = f"{stem}{suffix}"
    if candidate.split(".")[0].upper() in _WINDOWS_RESERVED:
        candidate = f"_{candidate}"
    return candidate


def safe_folder_parts(folder: str, max_segments: int = 12) -> list[str]:
    normalized = (folder or "").replace("\\", "/")
    parts = [part.strip() for part in normalized.split("/") if part.strip()]
    result: list[str] = []
    for part in parts[:max_segments]:
        clean = sanitize_filename(part, fallback="folder", max_length=80)
        result.append(clean)
    return result or ["Unfiled"]


def slugify(value: str, fallback: str = "message", max_length: int = 72) -> str:
    value = value or ""
    value = re.sub(r"[^\w\s-]", "", value, flags=re.UNICODE)
    value = re.sub(r"[\s_-]+", "-", value).strip("-").lower()
    if not value:
        return fallback
    return value[:max_length].rstrip("-") or fallback


def relative_posix(path: Path, start: Path) -> str:
    try:
        return Path(os.path.relpath(path, start)).as_posix()
    except ValueError:
        return path.as_posix()


def path_is_within(path: Path, root: Path) -> bool:
    try:
        return path.resolve().is_relative_to(root.resolve())
    except (OSError, ValueError):
        return False


def atomic_write_bytes(path: Path, data: bytes) -> None:
    """Write bytes atomically in the destination directory."""
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, temp_name = tempfile.mkstemp(prefix=f".{path.name}.", suffix=".tmp", dir=path.parent)
    try:
        with os.fdopen(fd, "wb") as handle:
            handle.write(data)
            handle.flush()
            os.fsync(handle.fileno())
        os.replace(temp_name, path)
    except BaseException:
        try:
            os.unlink(temp_name)
        except OSError:
            pass
        raise


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path: Path, chunk_size: int = 1024 * 1024) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        while True:
            chunk = handle.read(chunk_size)
            if not chunk:
                break
            digest.update(chunk)
    return digest.hexdigest()


def clean_text(value: str | None) -> str:
    """Remove NULs/control bytes that can upset SQLite or Markdown consumers."""
    if not value:
        return ""
    value = value.replace("\x00", "")
    value = re.sub(r"[\x01-\x08\x0b\x0c\x0e-\x1f]", "", value)
    return value


def human_bytes(value: int | None) -> str:
    if value is None:
        return "—"
    size = float(value)
    for unit in ("B", "KB", "MB", "GB", "TB"):
        if size < 1024 or unit == "TB":
            return f"{size:.0f} {unit}" if unit == "B" else f"{size:.1f} {unit}"
        size /= 1024
    return f"{size:.1f} TB"
