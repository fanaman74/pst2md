from __future__ import annotations

import hashlib
import json
import re
from dataclasses import dataclass, field
from datetime import datetime, timezone
from email import policy
from email.header import decode_header, make_header
from email.message import Message
from email.parser import BytesParser
from email.utils import getaddresses, parsedate_to_datetime
from typing import Any

from .markdown import infer_content_type
from .utils import clean_text, sanitize_filename, to_iso_utc

_ADDRESS_INTERNAL = re.compile(r"^/?[OC]=|/CN=", re.I)
_WHITESPACE = re.compile(r"\s+")


@dataclass(slots=True)
class RawAttachment:
    filename: str
    content_type: str
    data: bytes
    is_inline: bool = False


@dataclass(slots=True)
class IncomingEmail:
    message_id: str | None
    subject: str
    sender_name: str
    sender_address: str
    recipients_to: list[str]
    recipients_cc: list[str]
    recipients_bcc: list[str]
    date_utc: str | None
    folder: str
    body_html: str | None
    body_text: str | None
    attachments: list[RawAttachment] = field(default_factory=list)
    raw_size: int = 0
    warnings: list[str] = field(default_factory=list)


def _safe_header(value: Any) -> str:
    if value is None:
        return ""
    try:
        raw = str(value)
    except Exception:
        return ""
    if any(ch in raw for ch in ("\r", "\n")):
        raw = _WHITESPACE.sub(" ", raw)
    try:
        return clean_text(str(make_header(decode_header(raw)))).strip()
    except Exception:
        return clean_text(raw).strip()


def parse_header_block(raw: str | bytes | None) -> tuple[Message, dict[str, list[str]]]:
    """Parse RFC-style transport headers, tolerating malformed PST headers."""
    if raw is None:
        return Message(), {}
    if isinstance(raw, str):
        raw_bytes = raw.encode("utf-8", errors="replace")
    else:
        raw_bytes = bytes(raw)
    # A blank line terminates the header block. If a broken header is present,
    # the stdlib parser treats the remainder as a body, which is still safe.
    try:
        message = BytesParser(policy=policy.default).parsebytes(raw_bytes.rstrip() + b"\r\n\r\n")
    except Exception:
        message = Message()
    header_values: dict[str, list[str]] = {}
    for key in message.keys():
        values = message.get_all(key, [])
        header_values.setdefault(key.lower(), []).extend(_safe_header(v) for v in values)
    return message, header_values


def _first(headers: dict[str, list[str]], *names: str) -> str:
    for name in names:
        values = headers.get(name)
        if values:
            for value in values:
                if value:
                    return value
    return ""


def _all(headers: dict[str, list[str]], *names: str) -> list[str]:
    result: list[str] = []
    for name in names:
        result.extend(value for value in headers.get(name, []) if value)
    return result


def _clean_address_text(value: str) -> str:
    return _WHITESPACE.sub(" ", clean_text(value)).strip().strip(";,")


def _parse_addresses(values: list[str]) -> list[str]:
    """Normalize address headers to an array of human-readable recipients.

    Exchange legacy DN addresses are common in PST transport headers. When the
    address is not a usable SMTP address we fall back to its display name rather
    than showing an opaque DN.
    """
    result: list[str] = []
    seen: set[str] = set()
    for raw_value in values:
        if not raw_value:
            continue
        try:
            pairs = getaddresses([raw_value])
        except Exception:
            pairs = []
        if not pairs:
            display = _clean_address_text(raw_value)
            if display and display.lower() not in seen:
                seen.add(display.lower())
                result.append(display)
            continue
        for name, address in pairs:
            name = _clean_address_text(name)
            address = _clean_address_text(address)
            if address and "@" in address and not _ADDRESS_INTERNAL.search(address):
                display = f"{name} <{address}>" if name else address
            elif name:
                display = name
            elif address:
                display = address
            else:
                display = _clean_address_text(raw_value)
            if display and display.lower() not in seen:
                seen.add(display.lower())
                result.append(display)
    return result


def _sender(values: list[str]) -> tuple[str, str, str]:
    raw = values[0] if values else ""
    if not raw:
        return "", "", ""
    display = _parse_addresses([raw])
    sender_name = ""
    sender_address = ""
    try:
        pairs = getaddresses([raw])
    except Exception:
        pairs = []
    for name, address in pairs:
        name = _clean_address_text(name)
        address = _clean_address_text(address)
        if address and "@" in address and not _ADDRESS_INTERNAL.search(address):
            sender_name = name
            sender_address = address
            break
        if name and not sender_name:
            sender_name = name
    display_value = display[0] if display else _clean_address_text(raw)
    if not sender_name and sender_address:
        sender_name = sender_address
    return display_value, sender_name, sender_address


def parse_address_header(value: str) -> tuple[str, str]:
    display = _parse_addresses([value])
    text = display[0] if display else _clean_address_text(value)
    name, address = "", ""
    try:
        pairs = getaddresses([value])
    except Exception:
        pairs = []
    for pname, paddr in pairs:
        pname = _clean_address_text(pname)
        paddr = _clean_address_text(paddr)
        if paddr and "@" in paddr and not _ADDRESS_INTERNAL.search(paddr):
            name, address = pname, paddr
            break
    return name, address or text


def normalize_message_id(value: str | None) -> str | None:
    if not value:
        return None
    value = str(value).strip()
    if not value:
        return None
    match = re.search(r"<[^<>\s]{1,900}>", value)
    if match:
        return match.group(0)[:998]
    value = value.replace("\x00", "").strip()
    return value[:998] or None


def generate_synthetic_message_id(
    *,
    folder: str,
    date_utc: str | None,
    subject: str,
    sender: str,
    to: list[str],
    cc: list[str],
    body_markdown: str,
) -> str:
    fingerprint = "\x1f".join(
        [
            folder,
            date_utc or "",
            subject,
            sender,
            "\x1e".join(to),
            "\x1e".join(cc),
            body_markdown,
        ]
    )
    digest = hashlib.sha256(fingerprint.encode("utf-8", errors="replace")).hexdigest()
    return f"<{digest}@local.pst2md>"


def _decode_body_bytes(value: Any, charset: str | None = None) -> str | None:
    if value is None:
        return None
    if isinstance(value, str):
        return clean_text(value)
    if not isinstance(value, (bytes, bytearray)):
        return None
    data = bytes(value)
    if not data:
        return ""
    encodings = []
    if charset:
        encodings.append(charset)
    encodings.extend(["utf-8", "cp1252", "latin-1"])
    for encoding in encodings:
        try:
            return clean_text(data.decode(encoding))
        except (UnicodeDecodeError, LookupError):
            continue
    return clean_text(data.decode("utf-8", errors="replace"))


def _date_from_headers(values: list[str], fallback: datetime | None = None) -> str | None:
    for raw in values:
        if not raw:
            continue
        try:
            parsed = parsedate_to_datetime(raw)
        except (TypeError, ValueError, IndexError):
            parsed = None
        if parsed is not None:
            if parsed.tzinfo is None:
                parsed = parsed.replace(tzinfo=timezone.utc)
            return to_iso_utc(parsed)
    if fallback is not None:
        if fallback.tzinfo is None:
            fallback = fallback.replace(tzinfo=timezone.utc)
        return to_iso_utc(fallback)
    return None


def _content_charset(header_message: Message) -> str | None:
    try:
        return header_message.get_content_charset()
    except Exception:
        return None


def _clean_subject(subject: str, fallback: str = "") -> str:
    subject = _WHITESPACE.sub(" ", clean_text(subject)).strip()
    return subject or fallback


def build_incoming_email(
    *,
    folder: str,
    header_message: Message,
    headers: dict[str, list[str]],
    subject_fallback: str = "",
    sender_fallback: str = "",
    date_fallback: datetime | None = None,
    plain_body: Any = None,
    html_body: Any = None,
    attachments: list[RawAttachment] | None = None,
    raw_size: int = 0,
    warnings: list[str] | None = None,
) -> IncomingEmail:
    subject = _clean_subject(_first(headers, "subject"), subject_fallback)
    _from_display, sender_name, sender_address = _sender(headers.get("from", []))
    if not sender_name and sender_fallback:
        sender_name = sender_fallback
    if not sender_address:
        sender_address = ""
    to = _parse_addresses(_all(headers, "to"))
    cc = _parse_addresses(_all(headers, "cc"))
    bcc = _parse_addresses(_all(headers, "bcc"))
    date_utc = _date_from_headers(_all(headers, "date"), date_fallback)
    message_id = normalize_message_id(_first(headers, "message-id", "message_id"))
    charset = _content_charset(header_message)
    text = _decode_body_bytes(plain_body, charset)
    html = _decode_body_bytes(html_body, charset)
    return IncomingEmail(
        message_id=message_id,
        subject=subject,
        sender_name=sender_name,
        sender_address=sender_address,
        recipients_to=to,
        recipients_cc=cc,
        recipients_bcc=bcc,
        date_utc=date_utc,
        folder=folder,
        body_html=html,
        body_text=text,
        attachments=attachments or [],
        raw_size=raw_size,
        warnings=warnings or [],
    )


def _part_bytes(part: Message) -> bytes | None:
    try:
        payload = part.get_payload(decode=True)
    except Exception:
        payload = None
    if isinstance(payload, bytes):
        return payload
    if isinstance(payload, str):
        return payload.encode("utf-8", errors="replace")
    # message/rfc822 and multipart/attachment payloads
    try:
        payload = part.get_payload()
        if isinstance(payload, Message):
            return payload.as_bytes(policy=policy.default)
        if isinstance(payload, list) and payload and isinstance(payload[0], Message):
            return payload[0].as_bytes(policy=policy.default)
        if part.is_multipart():
            return part.as_bytes(policy=policy.default)
    except Exception:
        return None
    return None


def parse_eml_bytes(
    data: bytes,
    *,
    folder: str,
    max_attachment_bytes: int = 250 * 1024**2,
    max_body_bytes: int = 20 * 1024**2,
) -> IncomingEmail:
    message = BytesParser(policy=policy.default).parsebytes(data)
    headers: dict[str, list[str]] = {}
    for key in message.keys():
        headers.setdefault(key.lower(), []).extend(_safe_header(v) for v in message.get_all(key, []))

    html_body: str | None = None
    text_body: str | None = None
    attachments: list[RawAttachment] = []
    warnings: list[str] = []
    attachment_index = 0

    def consider_body(part: Message) -> None:
        nonlocal html_body, text_body
        if part.get_content_disposition() == "attachment":
            return
        ctype = part.get_content_type()
        if ctype not in {"text/html", "text/plain"}:
            return
        try:
            content = part.get_content()
        except Exception:
            try:
                raw = part.get_payload(decode=True) or b""
                content = bytes(raw).decode("utf-8", errors="replace")
            except Exception:
                return
        if not isinstance(content, str):
            return
        if len(content.encode("utf-8", errors="ignore")) > max_body_bytes:
            content = content[:max_body_bytes]
            warnings.append("Body exceeded the size limit and was truncated.")
        if ctype == "text/html" and html_body is None:
            html_body = content
        elif ctype == "text/plain" and text_body is None:
            text_body = content

    if message.is_multipart():
        def walk_part(part: Message):
            filename = part.get_filename()
            disposition = (part.get_content_disposition() or "").lower()
            is_embedded_message = part.get_content_type() == "message/rfc822"
            # Treat an attachment-declared multipart as a leaf; do not also
            # surface its inner body as the outer email's body.
            if filename or disposition in {"attachment", "inline"} or is_embedded_message:
                yield part
                return
            if part.is_multipart():
                for child in part.get_payload():
                    if isinstance(child, Message):
                        yield from walk_part(child)
            else:
                yield part

        for part in walk_part(message):
            filename = part.get_filename()
            disposition = (part.get_content_disposition() or "").lower()
            is_embedded_message = part.get_content_type() == "message/rfc822"
            is_attachment_part = bool(filename) or disposition in {"attachment", "inline"} or is_embedded_message
            if is_attachment_part:
                attachment_index += 1
                filename = _safe_header(filename) if filename else ""
                if not filename:
                    if is_embedded_message:
                        embedded = part.get_payload()
                        subject = ""
                        if isinstance(embedded, list) and embedded:
                            embedded = embedded[0]
                        if isinstance(embedded, Message):
                            subject = _safe_header(embedded.get("Subject"))
                        filename = f"{sanitize_filename(subject or 'forwarded-message', 'forwarded-message', 80)}.eml"
                    else:
                        extension = _extension_for_content_type(part.get_content_type())
                        filename = f"inline-{attachment_index}{extension}"
                data_bytes = _part_bytes(part)
                if data_bytes is None:
                    warnings.append(f"Attachment {filename} had no readable payload.")
                    continue
                if len(data_bytes) > max_attachment_bytes:
                    warnings.append(
                        f"Attachment {filename} is larger than the configured "
                        f"{max_attachment_bytes // (1024**2)} MiB limit and was skipped."
                    )
                    continue
                attachments.append(
                    RawAttachment(
                        filename=filename,
                        content_type=part.get_content_type() or infer_content_type(filename),
                        data=data_bytes,
                        is_inline=disposition == "inline" or bool(part.get("Content-ID")),
                    )
                )
            else:
                consider_body(part)
    else:
        if message.get_content_disposition() == "attachment" or message.get_filename():
            filename = _safe_header(message.get_filename()) or "attachment.bin"
            data_bytes = _part_bytes(message) or b""
            if len(data_bytes) <= max_attachment_bytes:
                attachments.append(
                    RawAttachment(
                        filename=filename,
                        content_type=message.get_content_type() or infer_content_type(filename),
                        data=data_bytes,
                        is_inline=message.get_content_disposition() == "inline",
                    )
                )
        else:
            consider_body(message)

    # De-duplicate exact repeated MIME leaves (seen in some malformed exports).
    unique: list[RawAttachment] = []
    seen: set[tuple[str, int, bytes]] = set()
    for attachment in attachments:
        digest = hashlib.sha256(attachment.data).digest()
        key = (attachment.filename, len(attachment.data), digest)
        if key in seen:
            continue
        seen.add(key)
        unique.append(attachment)

    return build_incoming_email(
        folder=folder,
        header_message=message,
        headers=headers,
        plain_body=text_body,
        html_body=html_body,
        attachments=unique,
        raw_size=len(data),
        warnings=warnings,
    )


def _extension_for_content_type(content_type: str) -> str:
    import mimetypes

    extension = mimetypes.guess_extension(content_type or "") or ".bin"
    return ".jpg" if extension == ".jpe" else extension


def recipient_json(values: list[str]) -> str:
    return json.dumps(values, ensure_ascii=False)
