use std::env;
use std::fs;
use std::net::IpAddr;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::Parser;

/// pst2md - single-executable, local-first Outlook archive reader.
#[derive(Debug, Parser)]
#[command(name = "pst2md", version, about)]
pub struct Cli {
    /// Directory holding pst2md.db, exports, attachments, uploads and sources.
    #[arg(long, env = "PST2MD_DATA_DIR")]
    pub data_dir: Option<PathBuf>,

    /// SQLite database file (defaults to <data-dir>/pst2md.db).
    #[arg(long, env = "PST2MD_DB_PATH")]
    pub db_path: Option<PathBuf>,

    /// Optional separate directory for attachments, exports, and uploaded sources
    /// (can be on a secondary or network drive while keeping pst2md.db local).
    #[arg(long, env = "PST2MD_STORAGE_DIR")]
    pub storage_dir: Option<PathBuf>,

    #[arg(long, env = "PST2MD_HOST", default_value = "127.0.0.1")]
    pub host: String,

    #[arg(long, env = "PST2MD_PORT", default_value_t = 8765)]
    pub port: u16,

    /// Chunk size used by the browser upload flow.
    #[arg(long, env = "PST2MD_CHUNK_SIZE", default_value_t = 50 * 1024 * 1024)]
    pub chunk_size: u64,

    /// Maximum accepted PST/OST size.
    #[arg(long, env = "PST2MD_MAX_PST_BYTES", default_value_t = 15 * 1024_u64.pow(3))]
    pub max_pst_bytes: u64,

    /// Largest attachment read from a PST or uploaded message.
    #[arg(long, env = "PST2MD_MAX_ATTACHMENT_BYTES", default_value_t = 250 * 1024 * 1024)]
    pub max_attachment_bytes: u64,

    /// Largest email body converted to Markdown.
    #[arg(long, env = "PST2MD_MAX_BODY_BYTES", default_value_t = 20 * 1024 * 1024)]
    pub max_body_bytes: usize,

    /// Messages committed to SQLite per transaction.
    #[arg(long, env = "PST2MD_BATCH_SIZE", default_value_t = 500)]
    pub batch_size: usize,

    #[arg(long, env = "PST2MD_MAX_XLSX_ROWS", default_value_t = 10_000)]
    pub max_xlsx_rows: usize,

    #[arg(long, env = "PST2MD_MAX_SPREADSHEET_COLS", default_value_t = 64)]
    pub max_spreadsheet_cols: usize,

    #[arg(long, env = "PST2MD_MAX_PDF_PAGES", default_value_t = 2000)]
    pub max_pdf_pages: usize,

    /// Run only the local HTTP service, without opening the desktop window.
    /// Intended for tests and development; the normal launch is a desktop app.
    #[arg(long, env = "PST2MD_HEADLESS", default_value_t = false)]
    pub headless: bool,

    /// Optional allow-list of parent directories for direct path imports.
    #[arg(long, env = "PST2MD_ALLOWED_SOURCE_DIRS", value_delimiter = ';')]
    pub allowed_source_dirs: Vec<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct Settings {
    pub data_dir: PathBuf,
    pub db_path: PathBuf,
    /// `db_path` was given explicitly, so it cannot be moved from the UI.
    pub db_path_pinned: bool,
    /// Optional separate root for attachments, exports, and assembled sources.
    pub storage_dir: Option<PathBuf>,
    /// `storage_dir` was given explicitly, so it cannot be moved from the UI.
    pub storage_dir_pinned: bool,
    pub host: IpAddr,
    pub port: u16,
    pub chunk_size: u64,
    pub max_pst_bytes: u64,
    pub max_attachment_bytes: u64,
    pub max_body_bytes: usize,
    pub batch_size: usize,
    pub max_xlsx_rows: usize,
    pub max_spreadsheet_cols: usize,
    pub max_pdf_pages: usize,
    pub headless: bool,
    pub allowed_source_dirs: Vec<PathBuf>,
}

impl Settings {
    pub fn from_cli(cli: Cli) -> Result<Self> {
        if cli.chunk_size < 1024 * 1024 || cli.chunk_size > 512 * 1024 * 1024 {
            bail!("chunk size must be between 1 MiB and 512 MiB");
        }
        if cli.batch_size == 0 || cli.batch_size > 5000 {
            bail!("batch size must be between 1 and 5000");
        }
        if cli.max_pst_bytes == 0 {
            bail!("max PST size must be greater than zero")
        }
        let host: IpAddr = cli
            .host
            .parse()
            .with_context(|| format!("invalid bind address: {}", cli.host))?;
        let cwd = env::current_dir().context("could not determine the working directory")?;
        let exe_dir = env::current_exe()
            .ok()
            .and_then(|path| path.parent().map(Path::to_path_buf))
            .unwrap_or_else(|| cwd.clone());
        let default_data_dir = exe_dir.join("data");
        let data_dir = resolve_path(
            cwd.as_path(),
            cli.data_dir.unwrap_or(default_data_dir),
        );
        let db_path_pinned = cli.db_path.is_some();
        let db_path = resolve_path(
            cwd.as_path(),
            cli.db_path.unwrap_or_else(|| data_dir.join("pst2md.db")),
        );
        let storage_dir_pinned = cli.storage_dir.is_some();
        let storage_dir = cli
            .storage_dir
            .map(|path| resolve_path(cwd.as_path(), path));
        let allowed_source_dirs = cli
            .allowed_source_dirs
            .into_iter()
            .map(|path| resolve_path(cwd.as_path(), path))
            .collect();
        Ok(Self {
            data_dir,
            db_path,
            db_path_pinned,
            storage_dir,
            storage_dir_pinned,
            host,
            port: cli.port,
            chunk_size: cli.chunk_size,
            max_pst_bytes: cli.max_pst_bytes,
            max_attachment_bytes: cli.max_attachment_bytes,
            max_body_bytes: cli.max_body_bytes,
            batch_size: cli.batch_size,
            max_xlsx_rows: cli.max_xlsx_rows,
            max_spreadsheet_cols: cli.max_spreadsheet_cols,
            max_pdf_pages: cli.max_pdf_pages,
            headless: cli.headless,
            allowed_source_dirs,
        })
    }

    pub fn effective_storage_dir(&self) -> &Path {
        self.storage_dir.as_deref().unwrap_or(&self.data_dir)
    }

    pub fn uploads_dir(&self) -> PathBuf {
        self.data_dir.join("uploads")
    }

    pub fn webview_dir(&self) -> PathBuf {
        self.data_dir.join("webview")
    }

    pub fn sources_dir(&self) -> PathBuf {
        self.effective_storage_dir().join("sources")
    }

    pub fn exports_dir(&self) -> PathBuf {
        self.effective_storage_dir().join("exports")
    }

    pub fn attachments_dir(&self) -> PathBuf {
        self.effective_storage_dir().join("attachments")
    }

    pub fn tmp_dir(&self) -> PathBuf {
        self.data_dir.join("tmp")
    }

    pub fn ensure_directories(&self) -> Result<()> {
        for path in [
            &self.data_dir,
            &self.uploads_dir(),
            &self.sources_dir(),
            &self.exports_dir(),
            &self.attachments_dir(),
            &self.tmp_dir(),
            &self.webview_dir(),
        ] {
            fs::create_dir_all(path)
                .with_context(|| format!("could not create data directory {}", path.display()))?;
        }
        if let Some(parent) = self.db_path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("could not create database directory {}", parent.display()))?;
        }
        Ok(())
    }
}

pub fn load_dotenv() {
    let cwd = env::current_dir().ok();
    let exe_dir = env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(Path::to_path_buf));
    if let Some(dir) = cwd {
        let _ = dotenvy::from_path(dir.join(".env"));
    }
    if let Some(dir) = exe_dir {
        let _ = dotenvy::from_path(dir.join(".env"));
    }
}

fn resolve_path(cwd: &Path, path: PathBuf) -> PathBuf {
    let joined = if path.is_absolute() {
        path
    } else {
        cwd.join(path)
    };
    normalize_path(&joined)
}

pub fn normalize_path(path: &Path) -> PathBuf {
    let mut result = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::ParentDir => {
                result.pop();
            }
            std::path::Component::CurDir => {}
            other => result.push(other.as_os_str()),
        }
    }
    result
}
