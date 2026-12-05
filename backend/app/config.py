from __future__ import annotations

import os
import shutil
from functools import lru_cache
from pathlib import Path

from pydantic import Field, field_validator
from pydantic_settings import BaseSettings, SettingsConfigDict


class Settings(BaseSettings):
    """Runtime settings. All values have local-first defaults."""

    model_config = SettingsConfigDict(
        env_file=(".env",),
        env_file_encoding="utf-8",
        extra="ignore",
        case_sensitive=False,
        populate_by_name=True,
    )

    data_dir: Path = Field(default=Path("./data"), alias="PST2MD_DATA_DIR")
    db_path: Path | None = Field(default=None, alias="PST2MD_DB_PATH")

    host: str = Field(default="127.0.0.1", alias="PST2MD_HOST")
    port: int = Field(default=8765, alias="PST2MD_PORT")

    max_pst_bytes: int = Field(default=15 * 1024**3, alias="PST2MD_MAX_PST_BYTES")
    chunk_size: int = Field(default=50 * 1024**2, alias="PST2MD_CHUNK_SIZE")
    batch_size: int = Field(default=500, alias="PST2MD_BATCH_SIZE")
    max_attachment_bytes: int = Field(default=250 * 1024**2, alias="PST2MD_MAX_ATTACHMENT_BYTES")
    max_body_bytes: int = Field(default=20 * 1024**2, alias="PST2MD_MAX_BODY_BYTES")
    max_xlsx_rows: int = Field(default=10_000, alias="PST2MD_MAX_XLSX_ROWS")
    max_spreadsheet_cols: int = Field(default=64, alias="PST2MD_MAX_SPREADSHEET_COLS")
    max_pdf_pages: int = Field(default=2000, alias="PST2MD_MAX_PDF_PAGES")

    backend: str = Field(default="auto", alias="PST2MD_BACKEND")
    readpst_path: str | None = Field(default=None, alias="READPST_PATH")
    allowed_source_dirs: str = Field(default="", alias="PST2MD_ALLOWED_SOURCE_DIRS")

    cors_origins: str = Field(
        default="http://127.0.0.1:5173,http://localhost:5173",
        alias="PST2MD_CORS_ORIGINS",
    )
    sse_interval_ms: int = Field(default=800, alias="PST2MD_SSE_INTERVAL_MS")

    @field_validator("chunk_size")
    @classmethod
    def _sane_chunk_size(cls, value: int) -> int:
        if value < 1024 * 1024:
            raise ValueError("chunk size must be at least 1 MiB")
        if value > 512 * 1024**2:
            raise ValueError("chunk size must be at most 512 MiB")
        return value

    @field_validator("batch_size")
    @classmethod
    def _sane_batch(cls, value: int) -> int:
        if not 1 <= value <= 5000:
            raise ValueError("batch size must be between 1 and 5000")
        return value

    @field_validator("backend")
    @classmethod
    def _valid_backend(cls, value: str) -> str:
        value = value.lower().strip()
        if value not in {"auto", "pypff", "readpst"}:
            raise ValueError("PST2MD_BACKEND must be auto, pypff, or readpst")
        return value

    @field_validator("data_dir", mode="after")
    @classmethod
    def _absolute_data_dir(cls, value: Path) -> Path:
        return value.expanduser().resolve()

    @property
    def database_path(self) -> Path:
        return (self.db_path.expanduser().resolve() if self.db_path else self.data_dir / "pst2md.db")

    @property
    def uploads_dir(self) -> Path:
        return self.data_dir / "uploads"

    @property
    def sources_dir(self) -> Path:
        return self.data_dir / "sources"

    @property
    def exports_dir(self) -> Path:
        return self.data_dir / "exports"

    @property
    def attachments_dir(self) -> Path:
        return self.data_dir / "attachments"

    @property
    def temp_dir(self) -> Path:
        return self.data_dir / "tmp"

    @property
    def cors_origin_list(self) -> list[str]:
        return [item.strip() for item in self.cors_origins.split(",") if item.strip()]

    @property
    def allowed_source_dir_list(self) -> list[Path]:
        raw = self.allowed_source_dirs or os.environ.get("PST2MD_ALLOWED_SOURCE_DIRS", "")
        # Windows users commonly use semicolons; commas are accepted too.
        pieces = [p.strip().strip('"') for p in raw.replace(";", ",").split(",") if p.strip()]
        return [Path(p).expanduser().resolve() for p in pieces]

    def ensure_directories(self) -> None:
        for path in (
            self.data_dir,
            self.uploads_dir,
            self.sources_dir,
            self.exports_dir,
            self.attachments_dir,
            self.temp_dir,
            self.database_path.parent,
        ):
            path.mkdir(parents=True, exist_ok=True)

    def readpst_command(self) -> str | None:
        if self.readpst_path:
            candidate = Path(self.readpst_path).expanduser()
            if candidate.is_file():
                return str(candidate.resolve())
            found = shutil.which(self.readpst_path)
            return found
        return shutil.which("readpst")


@lru_cache(maxsize=1)
def get_settings() -> Settings:
    return Settings()


def reset_settings_cache() -> None:
    get_settings.cache_clear()
