from __future__ import annotations

import json
import logging
import re
import sqlite3
import time
from datetime import date, datetime, timedelta, timezone
from pathlib import Path
from typing import Any

from .utils import parse_iso_datetime

logger = logging.getLogger(__name__)

MARK_START = "\x01"
MARK_END = "\x02"
SNIPPET_TOKENS = 36


class SearchQueryError(ValueError):
    pass


def _json_list(value: Any) -> list[str]:
    if isinstance(value, list):
        return [str(item) for item in value]
    if not value:
        return []
    try:
        parsed = json.loads(value)
        if isinstance(parsed, list):
            return [str(item) for item in parsed]
    except (json.JSONDecodeError, TypeError):
        pass
    return [str(value)]


def _clean_snippet(value: str | None) -> str:
    if not value:
        return ""
    # Preserve our private highlight markers, remove other C0 controls.
    value = value.replace("\x00", "")
    value = re.sub(r"[\x03-\x08\x0b\x0c\x0e-\x1f]", "", value)
    return re.sub(r"\s+", " ", value).strip()


def _contains_mark(value: str) -> bool:
    return MARK_START in value and MARK_END in value


def _markdown_excerpt(markdown: str, limit: int = 360) -> str:
    if not markdown:
        return ""
    text = markdown
    text = re.sub(r"```.*?```", " ", text, flags=re.S)
    text = re.sub(r"!\[[^\]]*\]\([^)]*\)", " ", text)
    text = re.sub(r"\[([^\]]+)\]\([^)]*\)", r"\1", text)
    text = re.sub(r"<[^>]+>", " ", text)
    text = re.sub(r"^[#>\-\*\s]+", "", text, flags=re.M)
    text = re.sub(r"[*_`~]", "", text)
    text = re.sub(r"\s+", " ", text).strip()
    if len(text) > limit:
        return text[:limit].rstrip() + "…"
    return text


def _filter_sql(
    *,
    sender: str | None,
    folder: str | None,
    date_from: str | None,
    date_to: str | None,
    has_attachments: bool | None,
) -> tuple[str, dict[str, Any]]:
    clauses = ["1 = 1"]
    params: dict[str, Any] = {}
    if sender:
        clauses.append(
            "(e.sender_address = :sender COLLATE NOCASE OR e.sender_name = :sender COLLATE NOCASE)"
        )
        params["sender"] = sender
    if folder:
        clauses.append("e.folder = :folder")
        params["folder"] = folder
    if date_from:
        clauses.append("e.date_utc >= :date_from")
        params["date_from"] = date_from
    if date_to:
        try:
            to_date = date.fromisoformat(date_to)
        except ValueError as exc:
            raise SearchQueryError("date_to must be an ISO date (YYYY-MM-DD).") from exc
        params["date_to_exclusive"] = (to_date + timedelta(days=1)).isoformat() + "T00:00:00Z"
        clauses.append("e.date_utc < :date_to_exclusive")
    if has_attachments is not None:
        clauses.append("e.has_attachments = :has_attachments")
        params["has_attachments"] = 1 if has_attachments else 0
    return " AND ".join(clauses), params


def _initials(name: str, address: str) -> str:
    source = name.strip() or address.strip()
    parts = [p for p in re.split(r"[\s@._-]+", source) if p]
    if not parts:
        return "?"
    if len(parts) == 1:
        return parts[0][:2].upper()
    return (parts[0][0] + parts[-1][0]).upper()


def serialize_email_row(row: sqlite3.Row | dict, *, include_body: bool = False) -> dict[str, Any]:
    data = dict(row)
    date_value = parse_iso_datetime(data.get("date_utc"))
    result = {
        "id": data["id"],
        "message_id": data.get("message_id"),
        "synthetic_message_id": bool(data.get("synthetic_message_id")),
        "subject": data.get("subject") or "(no subject)",
        "sender_name": data.get("sender_name") or "",
        "sender_address": data.get("sender_address") or "",
        "sender_initials": _initials(data.get("sender_name") or "", data.get("sender_address") or ""),
        "recipients_to": _json_list(data.get("recipients_to")),
        "recipients_cc": _json_list(data.get("recipients_cc")),
        "recipients_bcc": _json_list(data.get("recipients_bcc")),
        "date_utc": data.get("date_utc"),
        "date_display": date_value.isoformat().replace("+00:00", "Z") if date_value else None,
        "folder": data.get("folder") or "",
        "has_attachments": bool(data.get("has_attachments")),
        "attachment_count": data.get("attachment_count") or 0,
        "raw_size": data.get("raw_size") or 0,
        "import_id": data.get("import_id"),
        "markdown_path": data.get("markdown_path"),
    }
    if include_body:
        result["body_markdown"] = data.get("body_markdown") or ""
    return result


def get_facets(conn: sqlite3.Connection) -> dict[str, Any]:
    folders = [
        {"value": row["folder"], "count": row["count"]}
        for row in conn.execute(
            "SELECT folder, COUNT(*) AS count FROM emails GROUP BY folder ORDER BY folder COLLATE NOCASE LIMIT 2000"
        )
        if row["folder"]
    ]
    senders = [
        {
            "value": row["value"],
            "name": row["display_name"] or row["value"],
            "count": row["count"],
        }
        for row in conn.execute(
            """
            SELECT
                COALESCE(NULLIF(sender_address, ''), sender_name) AS value,
                MAX(sender_name) AS display_name,
                COUNT(*) AS count
            FROM emails
            WHERE COALESCE(NULLIF(sender_address, ''), sender_name) != ''
            GROUP BY lower(COALESCE(NULLIF(sender_address, ''), sender_name))
            ORDER BY count DESC, value COLLATE NOCASE
            LIMIT 2000
            """
        )
    ]
    stats = conn.execute(
        """
        SELECT
            COUNT(*) AS email_count,
            COALESCE(SUM(attachment_count), 0) AS attachment_count,
            COALESCE(SUM(has_attachments), 0) AS emails_with_attachments,
            MIN(date_utc) AS earliest,
            MAX(date_utc) AS latest
        FROM emails
        """
    ).fetchone()
    converted = conn.execute(
        "SELECT COUNT(*) AS count FROM attachments WHERE conversion_status='converted'"
    ).fetchone()["count"]
    return {
        "folders": folders,
        "senders": senders,
        "stats": {
            "emails": stats["email_count"],
            "attachments": stats["attachment_count"],
            "emails_with_attachments": stats["emails_with_attachments"],
            "attachments_converted": converted,
            "earliest_date": stats["earliest"],
            "latest_date": stats["latest"],
        },
    }


def _email_snippets(conn: sqlite3.Connection, query: str, email_ids: list[int]) -> dict[int, dict[str, Any]]:
    if not email_ids:
        return {}
    placeholders = ",".join("?" for _ in email_ids)
    sql = f"""
        SELECT
            email_id,
            snippet(emails_fts, 1, char(1), char(2), ' … ', {SNIPPET_TOKENS}) AS subject_snip,
            snippet(emails_fts, 2, char(1), char(2), ' … ', {SNIPPET_TOKENS}) AS sender_snip,
            snippet(emails_fts, 3, char(1), char(2), ' … ', {SNIPPET_TOKENS}) AS recipients_snip,
            snippet(emails_fts, 4, char(1), char(2), ' … ', {SNIPPET_TOKENS}) AS folder_snip,
            snippet(emails_fts, 5, char(1), char(2), ' … ', {SNIPPET_TOKENS}) AS body_snip,
            bm25(emails_fts) AS score
        FROM emails_fts
        WHERE emails_fts MATCH ? AND email_id IN ({placeholders})
    """
    rows = conn.execute(sql, [query, *email_ids]).fetchall()
    result: dict[int, dict[str, Any]] = {}
    for row in rows:
        options = [
            (5, "Body", _clean_snippet(row["body_snip"])),
            (1, "Subject", _clean_snippet(row["subject_snip"])),
            (2, "Sender", _clean_snippet(row["sender_snip"])),
            (3, "Recipients", _clean_snippet(row["recipients_snip"])),
            (4, "Folder", _clean_snippet(row["folder_snip"])),
        ]
        chosen = next((option for option in options if _contains_mark(option[2])), options[0])
        result[int(row["email_id"])] = {
            "kind": "email",
            "location": chosen[1],
            "snippet": chosen[2],
            "score": float(row["score"]),
            "attachment_id": None,
            "attachment_filename": None,
        }
    return result


def _attachment_snippets(
    conn: sqlite3.Connection, query: str, email_ids: list[int]
) -> dict[int, list[dict[str, Any]]]:
    if not email_ids:
        return {}
    placeholders = ",".join("?" for _ in email_ids)
    # FTS auxiliary functions such as snippet() cannot be evaluated inside a
    # CTE with window functions, so gather matching attachments directly and
    # cap matches per email in Python.
    sql = f"""
        SELECT
            a.id AS attachment_id,
            a.email_id AS email_id,
            a.filename AS filename,
            snippet(attachments_fts, 2, char(1), char(2), ' … ', {SNIPPET_TOKENS}) AS filename_snip,
            snippet(attachments_fts, 3, char(1), char(2), ' … ', {SNIPPET_TOKENS}) AS content_snip,
            bm25(attachments_fts) AS score
        FROM attachments_fts af
        JOIN attachments a ON a.id = af.attachment_id
        WHERE attachments_fts MATCH ? AND a.email_id IN ({placeholders})
        ORDER BY score ASC
        LIMIT 1000
    """
    rows = conn.execute(sql, [query, *email_ids]).fetchall()
    result: dict[int, list[dict[str, Any]]] = {}
    for row in rows:
        email_id = int(row["email_id"])
        if len(result.get(email_id, [])) >= 3:
            continue
        filename_snip = _clean_snippet(row["filename_snip"])
        content_snip = _clean_snippet(row["content_snip"])
        if _contains_mark(content_snip):
            snippet, location = content_snip, "Attachment text"
        elif _contains_mark(filename_snip):
            snippet, location = filename_snip, "Attachment name"
        else:
            snippet, location = (content_snip or filename_snip), "Attachment text"
        result.setdefault(email_id, []).append(
            {
                "kind": "attachment",
                "location": location,
                "snippet": snippet,
                "score": float(row["score"]),
                "attachment_id": int(row["attachment_id"]),
                "attachment_filename": row["filename"],
            }
        )
    for matches in result.values():
        matches.sort(key=lambda item: item["score"])
    return result


def _combine_matches(
    email_snip: dict[str, Any] | None,
    attachment_matches: list[dict[str, Any]],
) -> tuple[str, list[dict[str, Any]]]:
    matches = ([email_snip] if email_snip else []) + attachment_matches
    matches.sort(key=lambda item: item["score"])
    if not matches:
        return "", []
    return matches[0]["snippet"], matches


def search_emails(
    conn: sqlite3.Connection,
    *,
    query: str | None = None,
    sender: str | None = None,
    folder: str | None = None,
    date_from: str | None = None,
    date_to: str | None = None,
    has_attachments: bool | None = None,
    page: int = 1,
    per_page: int = 25,
) -> dict[str, Any]:
    started = time.perf_counter()
    page = max(1, page)
    per_page = min(max(1, per_page), 100)
    offset = (page - 1) * per_page
    q = (query or "").strip()
    if date_from:
        try:
            date.fromisoformat(date_from)
        except ValueError as exc:
            raise SearchQueryError("date_from must be an ISO date (YYYY-MM-DD).") from exc
    filter_sql, params = _filter_sql(
        sender=sender,
        folder=folder,
        date_from=date_from,
        date_to=date_to,
        has_attachments=has_attachments,
    )

    if not q:
        count_sql = f"SELECT COUNT(*) AS n FROM emails e WHERE {filter_sql}"
        total = conn.execute(count_sql, params).fetchone()["n"]
        rows = conn.execute(
            f"""
            SELECT e.* FROM emails e
            WHERE {filter_sql}
            ORDER BY e.date_utc IS NULL, e.date_utc DESC, e.id DESC
            LIMIT :limit OFFSET :offset
            """,
            {**params, "limit": per_page, "offset": offset},
        ).fetchall()
        results = []
        for row in rows:
            item = serialize_email_row(row)
            item["snippet"] = _markdown_excerpt(row["body_markdown"] or "", 360)
            item["matches"] = []
            item["mode"] = "browse"
            results.append(item)
        took_ms = int((time.perf_counter() - started) * 1000)
        return {
            "query": q,
            "mode": "browse",
            "page": page,
            "per_page": per_page,
            "total": total,
            "total_pages": max(1, (total + per_page - 1) // per_page),
            "took_ms": took_ms,
            "results": results,
            "filters": {
                "sender": sender,
                "folder": folder,
                "date_from": date_from,
                "date_to": date_to,
                "has_attachments": has_attachments,
            },
        }

    hits_cte = f"""
        WITH hits AS (
            SELECT f.email_id AS email_id, bm25(emails_fts) AS score
            FROM emails_fts f
            JOIN emails e ON e.id = f.email_id
            WHERE emails_fts MATCH :q AND {filter_sql}
            UNION ALL
            SELECT a.email_id AS email_id, bm25(attachments_fts) + 0.25 AS score
            FROM attachments_fts af
            JOIN attachments a ON a.id = af.attachment_id
            JOIN emails e ON e.id = a.email_id
            WHERE attachments_fts MATCH :q AND {filter_sql}
        )
    """
    all_params = {**params, "q": q}
    try:
        total = conn.execute(
            hits_cte + " SELECT COUNT(*) AS n FROM (SELECT email_id FROM hits GROUP BY email_id)",
            all_params,
        ).fetchone()["n"]
        rows = conn.execute(
            hits_cte
            + """
            SELECT e.*, MIN(h.score) AS search_score
            FROM hits h
            JOIN emails e ON e.id = h.email_id
            GROUP BY h.email_id
            ORDER BY search_score ASC, e.date_utc IS NULL, e.date_utc DESC, e.id DESC
            LIMIT :limit OFFSET :offset
            """,
            {**all_params, "limit": per_page, "offset": offset},
        ).fetchall()
    except sqlite3.OperationalError as exc:
        message = str(exc)
        lowered = message.lower()
        query_error_markers = (
            "no such column",
            "fts5",
            "syntax",
            "unterminated",
            "unrecognized token",
            "unknown special query",
            "malformed match",
        )
        if any(marker in lowered for marker in query_error_markers):
            raise SearchQueryError(
                f"Full-text query syntax error: {message}. "
                'Use keywords, AND/OR/NOT, "exact phrases" or prefix*.'
            ) from exc
        logger.exception("Search failed")
        raise

    email_ids = [int(row["id"]) for row in rows]
    email_snips = _email_snippets(conn, q, email_ids)
    attachment_snips = _attachment_snippets(conn, q, email_ids)
    results = []
    for row in rows:
        email_id = int(row["id"])
        item = serialize_email_row(row)
        primary, matches = _combine_matches(email_snips.get(email_id), attachment_snips.get(email_id, []))
        item["snippet"] = primary
        item["matches"] = matches
        item["search_score"] = float(row["search_score"]) if row["search_score"] is not None else None
        item["mode"] = "search"
        results.append(item)
    took_ms = int((time.perf_counter() - started) * 1000)
    return {
        "query": q,
        "mode": "search",
        "page": page,
        "per_page": per_page,
        "total": total,
        "total_pages": max(1, (total + per_page - 1) // per_page),
        "took_ms": took_ms,
        "results": results,
        "filters": {
            "sender": sender,
            "folder": folder,
            "date_from": date_from,
            "date_to": date_to,
            "has_attachments": has_attachments,
        },
    }


def get_email_detail(conn: sqlite3.Connection, email_id: int) -> dict[str, Any] | None:
    row = conn.execute("SELECT * FROM emails WHERE id = ?", (email_id,)).fetchone()
    if row is None:
        return None
    email = serialize_email_row(row, include_body=True)
    attachments = []
    for attachment in conn.execute(
        "SELECT * FROM attachments WHERE email_id = ? ORDER BY id", (email_id,)
    ):
        item = dict(attachment)
        item["has_markdown"] = bool(item.get("markdown_text"))
        item["download_url"] = f"/api/attachments/{item['id']}/download"
        item["markdown_url"] = f"/api/attachments/{item['id']}/markdown"
        for private_key in ("markdown_text", "raw_path", "markdown_path", "sha256"):
            item.pop(private_key, None)
        attachments.append(item)
    email["attachments"] = attachments
    email["markdown_download_url"] = f"/api/emails/{email_id}/markdown"
    return email


def get_attachment_markdown(conn: sqlite3.Connection, attachment_id: int) -> dict[str, Any] | None:
    row = conn.execute("SELECT * FROM attachments WHERE id = ?", (attachment_id,)).fetchone()
    if row is None:
        return None
    return {
        "id": row["id"],
        "email_id": row["email_id"],
        "filename": row["filename"],
        "conversion_status": row["conversion_status"],
        "conversion_error": row["conversion_error"],
        "markdown": row["markdown_text"] or "",
        "raw_path": row["raw_path"],
        "markdown_path": row["markdown_path"],
    }


def get_import_summary(conn: sqlite3.Connection) -> dict[str, Any]:
    imports = conn.execute("SELECT * FROM imports ORDER BY id DESC LIMIT 50").fetchall()
    return {"imports": [dict(row) for row in imports]}
