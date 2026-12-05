from __future__ import annotations

import importlib.metadata
import importlib.util
import logging
import os
import shutil
import subprocess
import tempfile
import threading
import time
from dataclasses import dataclass, field
from datetime import datetime
from pathlib import Path
from typing import Callable, Iterator

from .config import Settings
from .emailparse import IncomingEmail, RawAttachment, build_incoming_email, parse_eml_bytes
from .markdown import infer_content_type
from .utils import clean_text

logger = logging.getLogger(__name__)

ProgressCallback = Callable[[str, str | None], None]
CancelEvent = threading.Event


class PstBackendUnavailable(RuntimeError):
    pass


@dataclass(slots=True)
class FolderSummary:
    path: str
    message_count: int


@dataclass(slots=True)
class PreparedSource:
    backend: str
    folders: list[FolderSummary]
    total_messages: int
    issues: list["SourceIssue"] = field(default_factory=list)


@dataclass(slots=True)
class SourceIssue:
    folder: str
    error: str
    scope: str = "message"
    filename: str | None = None
    message_id: str | None = None


def _pypff_available() -> tuple[bool, str | None]:
    if importlib.util.find_spec("pypff") is None:
        return False, "libpff-python is not installed"
    try:
        version = importlib.metadata.version("libpff-python")
        return True, version
    except Exception:
        return True, None


def detect_pst_tools(settings: Settings) -> dict:
    pypff_ok, pypff_version = _pypff_available()
    readpst = settings.readpst_command()
    readpst_version = None
    if readpst:
        try:
            result = subprocess.run(
                [readpst, "-V"],
                capture_output=True,
                text=True,
                timeout=5,
                check=False,
            )
            output = (result.stdout or result.stderr or "").strip()
            readpst_version = output.splitlines()[0][:160] if output else None
        except Exception:
            readpst_version = None

    selected = None
    reason = None
    wanted = settings.backend
    if wanted == "pypff":
        selected = "pypff" if pypff_ok else None
        reason = None if pypff_ok else "pypff requested but libpff-python is not installed"
    elif wanted == "readpst":
        selected = "readpst" if readpst else None
        reason = None if readpst else "readpst requested but no executable was found"
    elif pypff_ok:
        selected = "pypff"
    elif readpst:
        selected = "readpst"
    else:
        reason = (
            "No PST parser found. Install libpff-python (`pip install libpff-python`) "
            "or install libpst/readpst and make it available on PATH."
        )
    return {
        "pypff": {
            "available": pypff_ok,
            "version": pypff_version,
            "package": "libpff-python",
        },
        "readpst": {
            "available": bool(readpst),
            "path": readpst,
            "version": readpst_version,
        },
        "selected": selected,
        "requested": wanted,
        "reason": reason,
        "pst_ingest_available": selected is not None,
    }


def choose_backend(settings: Settings) -> str:
    state = detect_pst_tools(settings)
    if not state["selected"]:
        raise PstBackendUnavailable(state["reason"] or "No PST parser available.")
    return state["selected"]


def open_source(settings: Settings, path: Path) -> "BasePstSource":
    backend = choose_backend(settings)
    if backend == "pypff":
        return PypffSource(path, settings)
    return ReadpstSource(path, settings)


class BasePstSource:
    backend = "base"

    def __init__(self, path: Path, settings: Settings) -> None:
        self.path = path
        self.settings = settings
        self.total_messages = 0
        self.folders: list[FolderSummary] = []

    def prepare(self, progress: ProgressCallback, cancel: CancelEvent) -> PreparedSource:
        raise NotImplementedError

    def iter_emails(self, cancel: CancelEvent, skip: int = 0) -> Iterator[IncomingEmail | SourceIssue]:
        raise NotImplementedError

    def close(self) -> None:
        pass


class PypffSource(BasePstSource):
    backend = "pypff"

    def __init__(self, path: Path, settings: Settings) -> None:
        super().__init__(path, settings)
        self._pst = None
        self._root = None
        self._prepared_issues: list[SourceIssue] = []

    def prepare(self, progress: ProgressCallback, cancel: CancelEvent) -> PreparedSource:
        import pypff

        progress("scanning", None)
        self._pst = pypff.file()
        try:
            self._pst.open(str(self.path))
        except Exception as exc:
            raise RuntimeError(
                "Could not open PST. It may be corrupted, encrypted, or in an unsupported format. "
                f"({exc})"
            ) from exc
        self._root = self._pst.get_root_folder()
        folders: list[FolderSummary] = []
        issues: list[SourceIssue] = []

        def visit(folder, parent_name: str, depth: int) -> None:
            if cancel.is_set():
                return
            if depth > 100:
                issues.append(SourceIssue(folder=parent_name, error="Folder nesting exceeded 100 levels."))
                return
            try:
                name = _folder_name(folder.get_name())
            except Exception as exc:
                issues.append(SourceIssue(folder=parent_name or "Root", error=f"Could not read folder name: {exc}"))
                return
            path = f"{parent_name}/{name}" if parent_name and name else (name or parent_name or "")
            try:
                count = int(folder.get_number_of_sub_messages() or 0)
            except Exception as exc:
                issues.append(SourceIssue(folder=path or "Root", error=f"Could not count folder messages: {exc}"))
                count = 0
            if count:
                folders.append(FolderSummary(path=path or "Root", message_count=count))
            try:
                subfolder_count = int(folder.get_number_of_sub_folders() or 0)
            except Exception as exc:
                issues.append(SourceIssue(folder=path, error=f"Could not enumerate folders: {exc}"))
                subfolder_count = 0
            for index in range(subfolder_count):
                if cancel.is_set():
                    return
                try:
                    subfolder = folder.get_sub_folder(index)
                except Exception as exc:
                    issues.append(SourceIssue(folder=path, error=f"Could not read subfolder #{index + 1}: {exc}"))
                    continue
                visit(subfolder, path, depth + 1)

        visit(self._root, "", 0)
        self.folders = folders
        self.total_messages = sum(folder.message_count for folder in folders)
        self._prepared_issues = issues
        progress("processing", folders[0].path if folders else None)
        return PreparedSource(
            backend=self.backend,
            folders=folders,
            total_messages=self.total_messages,
            issues=issues,
        )

    def iter_emails(self, cancel: CancelEvent, skip: int = 0) -> Iterator[IncomingEmail | SourceIssue]:
        if self._root is None:
            raise RuntimeError("PST source was not prepared")
        remaining_skip = [max(0, skip)]

        def walk(folder, parent_name: str, depth: int) -> Iterator[IncomingEmail | SourceIssue]:
            if cancel.is_set():
                return
            try:
                name = _folder_name(folder.get_name())
            except Exception:
                name = ""
            path = f"{parent_name}/{name}" if parent_name and name else (name or parent_name or "")
            try:
                message_count = int(folder.get_number_of_sub_messages() or 0)
            except Exception as exc:
                yield SourceIssue(folder=path, error=f"Could not enumerate messages: {exc}")
                message_count = 0
            for index in range(message_count):
                if cancel.is_set():
                    return
                if remaining_skip[0] > 0:
                    remaining_skip[0] -= 1
                    continue
                try:
                    message = folder.get_sub_message(index)
                except Exception as exc:
                    yield SourceIssue(folder=path, error=f"Could not open message #{index + 1}: {exc}")
                    continue
                try:
                    yield self._read_message(message, path or "Root")
                except Exception as exc:
                    yield SourceIssue(
                        folder=path,
                        error=f"Could not read message #{index + 1}: {exc}",
                    )
            try:
                subfolder_count = int(folder.get_number_of_sub_folders() or 0)
            except Exception as exc:
                yield SourceIssue(folder=path, error=f"Could not enumerate subfolders: {exc}")
                subfolder_count = 0
            for index in range(subfolder_count):
                if cancel.is_set():
                    return
                try:
                    subfolder = folder.get_sub_folder(index)
                except Exception as exc:
                    yield SourceIssue(folder=path, error=f"Could not open subfolder #{index + 1}: {exc}")
                    continue
                yield from walk(subfolder, path, depth + 1)

        yield from walk(self._root, "", 0)

    def _read_message(self, message, folder: str) -> IncomingEmail:
        warnings: list[str] = []
        headers_text = ""
        try:
            headers_text = message.get_transport_headers() or ""
        except Exception:
            headers_text = ""
        from .emailparse import parse_header_block

        header_message, headers = parse_header_block(headers_text)

        sender_fallback = ""
        try:
            sender_fallback = clean_text(message.get_sender_name() or "")
        except Exception:
            pass
        date_fallback = None
        try:
            date_fallback = message.get_client_submit_time()
            if not isinstance(date_fallback, datetime):
                date_fallback = None
        except Exception:
            date_fallback = None

        subject_fallback = ""
        try:
            subject_fallback = clean_text(message.get_subject() or "")
        except Exception:
            pass

        max_body = self.settings.max_body_bytes
        raw_plain = None
        raw_html = None
        try:
            raw_plain = message.get_plain_text_body()
            if len(raw_plain or b"") > max_body:
                raw_plain = (raw_plain or b"")[:max_body]
                warnings.append("Email text body exceeded the configured size limit and was truncated.")
        except Exception as exc:
            warnings.append(f"Could not read plain-text body: {exc}")
        try:
            raw_html = message.get_html_body()
            if len(raw_html or b"") > max_body:
                raw_html = (raw_html or b"")[:max_body]
                warnings.append("Email HTML body exceeded the configured size limit and was truncated.")
        except Exception as exc:
            warnings.append(f"Could not read HTML body: {exc}")
        if not raw_plain and not raw_html:
            try:
                rtf = message.get_rtf_body()
                if rtf:
                    warnings.append("Message contains only an RTF body; this format is not converted.")
            except Exception:
                pass

        attachments: list[RawAttachment] = []
        try:
            attachment_count = int(message.get_number_of_attachments() or 0)
        except Exception:
            attachment_count = 0
        for index in range(attachment_count):
            try:
                attachment = message.get_attachment(index)
                filename = ""
                try:
                    filename = clean_text(attachment.get_long_filename() or "")
                except Exception:
                    filename = ""
                filename = Path(filename.replace("\\", "/")).name if filename else ""
                size = 0
                try:
                    size = int(attachment.get_size() or 0)
                except Exception:
                    size = 0
                if not filename:
                    filename = f"attachment-{index + 1}.bin"
                if size > self.settings.max_attachment_bytes:
                    warnings.append(
                        f"Attachment {filename} is {size} bytes, larger than the "
                        f"{self.settings.max_attachment_bytes} byte limit; skipped."
                    )
                    continue
                data = attachment.read_buffer(size)
                if isinstance(data, str):
                    data = data.encode("utf-8", errors="replace")
                if not isinstance(data, (bytes, bytearray)):
                    warnings.append(f"Attachment {filename} had no readable data.")
                    continue
                attachments.append(
                    RawAttachment(
                        filename=filename,
                        content_type=infer_content_type(filename),
                        data=bytes(data),
                        is_inline=False,
                    )
                )
            except Exception as exc:
                warnings.append(f"Could not extract attachment #{index + 1}: {exc}")

        raw_size = len(headers_text.encode("utf-8", errors="ignore"))
        for attachment in attachments:
            raw_size += len(attachment.data)
        raw_size += len(raw_plain or b"") + len(raw_html or b"")
        return build_incoming_email(
            folder=folder,
            header_message=header_message,
            headers=headers,
            subject_fallback=subject_fallback,
            sender_fallback=sender_fallback,
            date_fallback=date_fallback,
            plain_body=raw_plain,
            html_body=raw_html,
            attachments=attachments,
            raw_size=raw_size,
            warnings=warnings,
        )

    def close(self) -> None:
        if self._pst is not None:
            try:
                self._pst.close()
            except Exception:
                pass
            self._pst = None


def _folder_name(name: str | None) -> str:
    value = clean_text(name or "").strip()
    return value.replace("/", "⁄").replace("\\", "⁄")


class ReadpstSource(BasePstSource):
    backend = "readpst"

    def __init__(self, path: Path, settings: Settings) -> None:
        super().__init__(path, settings)
        self._temp_dir: Path | None = None
        self._files: list[tuple[Path, str]] = []
        self._prepare_issues: list[SourceIssue] = []

    def prepare(self, progress: ProgressCallback, cancel: CancelEvent) -> PreparedSource:
        readpst = self.settings.readpst_command()
        if not readpst:
            raise PstBackendUnavailable("readpst is not installed or not on PATH.")
        self.settings.temp_dir.mkdir(parents=True, exist_ok=True)
        self._temp_dir = Path(tempfile.mkdtemp(prefix="readpst-", dir=self.settings.temp_dir))
        log_path = self._temp_dir / "readpst.log"
        command = [
            readpst,
            "-D",
            "-M",
            "-8",
            "-j",
            "0",
            "-q",
            "-o",
            str(self._temp_dir),
            str(self.path),
        ]
        logger.info("Running readpst: %s", command)
        progress("extracting", None)
        with log_path.open("wb") as log_handle:
            try:
                process = subprocess.Popen(
                    command,
                    stdout=log_handle,
                    stderr=subprocess.STDOUT,
                    stdin=subprocess.DEVNULL,
                    creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0) if os.name == "nt" else 0,
                )
            except OSError as exc:
                self._cleanup_temp()
                raise RuntimeError(f"Could not start readpst: {exc}") from exc
            last_tick = 0.0
            while process.poll() is None:
                if cancel.is_set():
                    process.terminate()
                    try:
                        process.wait(timeout=5)
                    except subprocess.TimeoutExpired:
                        process.kill()
                    self._cleanup_temp()
                    return PreparedSource(backend=self.backend, folders=[], total_messages=0)
                now = time.monotonic()
                if now - last_tick > 2.0:
                    last_tick = now
                    count = _count_files(self._temp_dir)
                    progress("extracting", f"Converting PST — {count:,} messages written")
                time.sleep(0.25)
            return_code = process.returncode

        log_tail = _tail_text(log_path, 4000)
        if cancel.is_set():
            self._cleanup_temp()
            return PreparedSource(backend=self.backend, folders=[], total_messages=0)

        files: list[tuple[Path, str]] = []
        folder_counts: dict[str, int] = {}
        for file_path in sorted(self._iter_email_files(self._temp_dir)):
            folder = _readpst_folder(file_path, self._temp_dir)
            files.append((file_path, folder))
            folder_counts[folder] = folder_counts.get(folder, 0) + 1
        if not files:
            detail = f" readpst exited with code {return_code}." if return_code else ""
            tail = f" Details: {log_tail}" if log_tail else ""
            self._cleanup_temp()
            raise RuntimeError(f"readpst did not produce any readable messages.{detail}{tail}")

        if return_code != 0:
            self._prepare_issues.append(
                SourceIssue(
                    folder="",
                    scope="import",
                    error=(
                        "readpst reported errors but produced usable output; extraction continued. "
                        + (log_tail[:1000] if log_tail else "")
                    ),
                )
            )
        self._files = files
        self.folders = [
            FolderSummary(path=folder, message_count=count)
            for folder, count in sorted(folder_counts.items())
        ]
        self.total_messages = len(files)
        progress("processing", self.folders[0].path if self.folders else None)
        return PreparedSource(
            backend=self.backend,
            folders=self.folders,
            total_messages=self.total_messages,
            issues=self._prepare_issues,
        )

    @staticmethod
    def _iter_email_files(root: Path) -> Iterator[Path]:
        for current, dirs, files in os.walk(root):
            dirs[:] = sorted(d for d in dirs if not d.startswith("."))
            for filename in sorted(files):
                if filename == "readpst.log":
                    continue
                path = Path(current) / filename
                if path.is_file() and path.stat().st_size > 0:
                    yield path

    def iter_emails(self, cancel: CancelEvent, skip: int = 0) -> Iterator[IncomingEmail | SourceIssue]:
        for index, (path, folder) in enumerate(self._files):
            if cancel.is_set():
                return
            if index < skip:
                continue
            try:
                data = path.read_bytes()
                if not data.strip():
                    continue
                yield parse_eml_bytes(
                    data,
                    folder=folder,
                    max_attachment_bytes=self.settings.max_attachment_bytes,
                    max_body_bytes=self.settings.max_body_bytes,
                )
            except Exception as exc:
                yield SourceIssue(folder=folder, error=f"Could not parse message file {path.name}: {exc}")

    def close(self) -> None:
        self._cleanup_temp()

    def _cleanup_temp(self) -> None:
        if self._temp_dir is not None:
            shutil.rmtree(self._temp_dir, ignore_errors=True)
            self._temp_dir = None


def _count_files(root: Path) -> int:
    if not root.exists():
        return 0
    count = 0
    for _current, _dirs, files in os.walk(root):
        count += sum(1 for filename in files if filename != "readpst.log")
    return count


def _tail_text(path: Path, limit: int) -> str:
    try:
        data = path.read_bytes()
    except OSError:
        return ""
    return data[-limit:].decode("utf-8", errors="replace").strip()


def _readpst_folder(file_path: Path, root: Path) -> str:
    try:
        relative = file_path.relative_to(root)
    except ValueError:
        return "Root"
    parent = relative.parent.as_posix()
    if not parent or parent == ".":
        return "Root"
    return parent
