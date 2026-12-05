from __future__ import annotations

from typing import Any

from .pst import detect_pst_tools


def public_import(row: Any) -> dict[str, Any]:
    """Serialize an imports row for the API and SSE stream."""
    d = dict(row)
    percent = 0.0
    if d.get("status") == "completed":
        percent = 100.0
    elif d.get("total_messages"):
        percent = min(100.0, max(0.0, (d.get("processed_messages") or 0) / d["total_messages"] * 100))
    return {
        "id": d["id"],
        "source_name": d["source_name"],
        "source_path": d["source_path"],
        "source_kind": d["source_kind"],
        "source_size": d.get("source_size"),
        "sha256": d.get("sha256"),
        "status": d.get("status") or "queued",
        "stage": d.get("stage") or "queued",
        "current_folder": d.get("current_folder"),
        "backend": d.get("backend"),
        "total_messages": d.get("total_messages") or 0,
        "processed_messages": d.get("processed_messages") or 0,
        "emails_created": d.get("emails_created") or 0,
        "duplicates_skipped": d.get("duplicates_skipped") or 0,
        "attachments_extracted": d.get("attachments_extracted") or 0,
        "attachments_converted": d.get("attachments_converted") or 0,
        "errors_skipped": d.get("errors_skipped") or 0,
        "eta_seconds": d.get("eta_seconds"),
        "attempts": d.get("attempts") or 0,
        "error": d.get("error"),
        "percent": round(percent, 1),
        "created_at": d.get("created_at"),
        "started_at": d.get("started_at"),
        "finished_at": d.get("finished_at"),
        "updated_at": d.get("updated_at"),
    }


def tool_state(settings) -> dict[str, Any]:
    return detect_pst_tools(settings)
