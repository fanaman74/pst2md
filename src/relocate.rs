//! Moving the SQLite database or file storage (attachments/exports/sources).
//!
//! The UI only records the request. The move itself runs at the next launch,
//! after the port is bound and before anything else has the database open, so
//! no write can land in the old files after they have been copied.
//!
//! Locations are kept in `<data-dir>/db-location.json`.
//! - An explicit `--db-path` / `PST2MD_DB_PATH` takes precedence and disables moving the database.
//! - An explicit `--storage-dir` / `PST2MD_STORAGE_DIR` takes precedence and disables moving file storage.
//! - The SQLite database must stay on a local drive; file storage (attachments, exports, sources)
//!   may live on another local drive or a network share / NAS.

use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Component, Path, PathBuf, Prefix};

use anyhow::{Context, Result, bail};
use rusqlite::Connection;
use rusqlite::backup::{Backup, StepResult};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::config::{Settings, normalize_path};

const STATE_FILE: &str = "db-location.json";
const STORAGE_SUBDIRS: &[&str] = &["attachments", "exports", "sources"];

#[derive(Debug, Default, Serialize, Deserialize)]
struct Location {
    /// Where the database lives, when not the default.
    #[serde(default)]
    db_path: Option<PathBuf>,
    /// A database move requested for the next launch.
    #[serde(default)]
    move_to: Option<PathBuf>,
    /// Why the last requested database move did not happen.
    #[serde(default)]
    last_error: Option<String>,
    /// Where attachments, exports, and sources live, when separate from `data_dir`.
    #[serde(default)]
    storage_dir: Option<PathBuf>,
    /// A file-storage move requested for the next launch.
    #[serde(default)]
    move_storage_to: Option<PathBuf>,
    /// Why the last requested file-storage move did not happen.
    #[serde(default)]
    storage_last_error: Option<String>,
}

impl Location {
    fn is_empty(&self) -> bool {
        self.db_path.is_none()
            && self.move_to.is_none()
            && self.last_error.is_none()
            && self.storage_dir.is_none()
            && self.move_storage_to.is_none()
            && self.storage_last_error.is_none()
    }
}

fn default_db_path(settings: &Settings) -> PathBuf {
    settings.data_dir.join("pst2md.db")
}

fn load(data_dir: &Path) -> Result<Location> {
    let path = data_dir.join(STATE_FILE);
    match fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .with_context(|| format!("{} is not valid", path.display())),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(Location::default()),
        Err(error) => Err(error).with_context(|| format!("could not read {}", path.display())),
    }
}

fn save(data_dir: &Path, location: &Location) -> Result<()> {
    let path = data_dir.join(STATE_FILE);
    if location.is_empty() {
        return match fs::remove_file(&path) {
            Err(error) if error.kind() != ErrorKind::NotFound => Err(error.into()),
            _ => Ok(()),
        };
    }
    fs::create_dir_all(data_dir)?;
    let mut file = tempfile::NamedTempFile::new_in(data_dir)?;
    file.write_all(&serde_json::to_vec_pretty(location)?)?;
    file.as_file().sync_all()?;
    file.persist(&path)
        .with_context(|| format!("could not write {}", path.display()))?;
    Ok(())
}

const NETWORK_REFUSED: &str =
    "SQLite is not safe on a network drive. Choose a folder on a local drive.";

struct MoveProgress {
    #[cfg(windows)]
    window: Option<crate::desktop::ProgressWindow>,
    headless: bool,
}

impl MoveProgress {
    fn open(headless: bool, title: &str, message: &str) -> Self {
        #[cfg(windows)]
        let window = if headless {
            None
        } else {
            crate::desktop::ProgressWindow::show(title, message)
        };
        if headless {
            tracing::info!("{title}: {message}");
        }
        Self {
            #[cfg(windows)]
            window,
            headless,
        }
    }

    fn update(&self, message: &str, percent: u32) {
        #[cfg(windows)]
        if let Some(window) = &self.window {
            window.update(message, percent);
        }
        if self.headless {
            tracing::info!("{message} ({percent}%)");
        }
    }
}

/// Point `settings` at the saved database and storage locations, performing
/// any pending moves first. Must run before the database is opened.
pub fn prepare(settings: &mut Settings) -> Result<()> {
    let mut location = load(&settings.data_dir)?;

    if !settings.db_path_pinned {
        if let Some(path) = &location.db_path {
            // Never fall through to `init_db`, which would create an empty library.
            if !path.is_file() {
                bail!(
                    "the database was not found at {}.\n\nReconnect that drive or put the file back. \
                     If you moved it yourself, edit {}.",
                    path.display(),
                    settings.data_dir.join(STATE_FILE).display()
                );
            }
            settings.db_path = path.clone();
        }
    }

    // Always refuse opening SQLite on a network share/mapped drive — even when
    // `--db-path` or `PST2MD_DB_PATH` is set — because it hangs with no window.
    if is_network_path(&settings.db_path) {
        bail!(
            "the database {} is on a network drive, where SQLite does not work reliably.\n\n\
             Copy the pst2md database to a local drive and run it from there. \
             (You can still store attachments and exports on a network drive via File storage.)",
            settings.db_path.display()
        );
    }

    if !settings.db_path_pinned {
        if let Some(target) = location.move_to.take() {
            let source = settings.db_path.clone();
            let copied = if is_network_path(&target) {
                Err(anyhow::anyhow!(NETWORK_REFUSED))
            } else {
                let progress = MoveProgress::open(
                    settings.headless,
                    "pst2md — Moving database",
                    &format!("Copying database to {}…", target.display()),
                );
                copy_database(&source, &target, &progress)
            };
            if let Err(error) = copied {
                tracing::error!("database move failed: {error:#}");
                location.last_error = Some(format!(
                    "Could not move the database to {}: {error:#}",
                    target.display()
                ));
                save(&settings.data_dir, &location)?;
            } else {
                location.db_path = (target != default_db_path(settings)).then(|| target.clone());
                location.last_error = None;
                if let Err(error) = save(&settings.data_dir, &location) {
                    let _ = fs::remove_file(&target);
                    return Err(error);
                }
                settings.db_path = target;

                // The new copy is verified and recorded; only now drop the original.
                for suffix in ["", "-wal", "-shm"] {
                    let old = with_suffix(&source, suffix);
                    if let Err(error) = fs::remove_file(&old) {
                        if error.kind() != ErrorKind::NotFound {
                            tracing::warn!(
                                "could not remove old database file {}: {error}",
                                old.display()
                            );
                        }
                    }
                }
            }
        }
    }

    if !settings.storage_dir_pinned {
        if let Some(storage) = &location.storage_dir {
            if !storage.is_dir() {
                bail!(
                    "the file storage folder was not found at {}.\n\n\
                     Reconnect that drive or network share. If you moved it yourself, edit {}.",
                    storage.display(),
                    settings.data_dir.join(STATE_FILE).display()
                );
            }
            settings.storage_dir = Some(storage.clone());
        }

        if let Some(target) = location.move_storage_to.take() {
            let source = settings.effective_storage_dir().to_path_buf();
            let progress = MoveProgress::open(
                settings.headless,
                "pst2md — Moving file storage",
                &format!("Copying attachments and exports to {}…", target.display()),
            );
            match copy_storage_dirs(&source, &target, &progress) {
                Ok(()) => {
                    let is_default = same_existing_dir(&target, &settings.data_dir)
                        || target == settings.data_dir;
                    location.storage_dir = (!is_default).then(|| target.clone());
                    location.storage_last_error = None;
                    if let Err(error) = save(&settings.data_dir, &location) {
                        return Err(error);
                    }
                    settings.storage_dir = (!is_default).then_some(target);
                    // Only remove old storage subdirs once the new copy is verified and recorded.
                    for sub in STORAGE_SUBDIRS {
                        let old_sub = source.join(sub);
                        if old_sub.is_dir() {
                            if let Err(error) = fs::remove_dir_all(&old_sub) {
                                tracing::warn!(
                                    "could not remove old storage folder {}: {error}",
                                    old_sub.display()
                                );
                            }
                        }
                    }
                }
                Err(error) => {
                    tracing::error!("storage move failed: {error:#}");
                    location.storage_last_error = Some(format!(
                        "Could not move file storage to {}: {error:#}",
                        target.display()
                    ));
                    save(&settings.data_dir, &location)?;
                }
            }
        }
    }

    Ok(())
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

fn copy_database(source: &Path, target: &Path, progress: &MoveProgress) -> Result<()> {
    if !source.is_file() {
        bail!("the current database {} does not exist", source.display());
    }
    ensure_free(target)?;
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let partial = with_suffix(target, ".partial");
    let _ = fs::remove_file(&partial);

    let result = (|| -> Result<()> {
        {
            let from = Connection::open(source)?;
            let mut to = Connection::open(&partial)?;
            let backup = Backup::new(&from, &mut to)?;
            loop {
                let step = backup.step(4096)?;
                let status = backup.progress();
                if status.pagecount > 0 {
                    let copied = status.pagecount.saturating_sub(status.remaining) as u64;
                    let pct = ((copied * 92) / status.pagecount as u64).min(92) as u32;
                    progress.update(
                        &format!("Copying database to {}… ({pct}%)", target.display()),
                        pct,
                    );
                }
                if matches!(step, StepResult::Done) {
                    break;
                }
            }
            drop(backup);
            progress.update("Verifying database integrity…", 95);
            let check: String = to.query_row("PRAGMA quick_check", [], |row| row.get(0))?;
            if check != "ok" {
                bail!("the copy failed its integrity check: {check}");
            }
            progress.update("Finalizing database move…", 100);
        }
        fs::rename(&partial, target)?;
        Ok(())
    })();
    if result.is_err() {
        for suffix in ["", "-wal", "-shm", "-journal"] {
            let _ = fs::remove_file(with_suffix(&partial, suffix));
        }
    }
    result
}

fn collect_files(root: &Path, out: &mut Vec<(PathBuf, PathBuf, u64)>, base: &Path) -> Result<()> {
    if !root.is_dir() {
        return Ok(());
    }
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let path = entry.path();
        let meta = entry.metadata()?;
        if meta.is_dir() {
            collect_files(&path, out, base)?;
        } else if meta.is_file() {
            let rel = path
                .strip_prefix(base)
                .with_context(|| format!("unexpected path {}", path.display()))?
                .to_path_buf();
            out.push((path, rel, meta.len()));
        }
    }
    Ok(())
}

fn ensure_storage_target_free(target: &Path) -> Result<()> {
    for sub in STORAGE_SUBDIRS {
        let candidate = target.join(sub);
        if candidate.is_dir() && fs::read_dir(&candidate)?.next().is_some() {
            bail!(
                "{} already contains files. Choose an empty folder.",
                candidate.display()
            );
        }
    }
    Ok(())
}

fn copy_storage_dirs(source: &Path, target: &Path, progress: &MoveProgress) -> Result<()> {
    fs::create_dir_all(target)
        .with_context(|| format!("could not create {}", target.display()))?;
    ensure_storage_target_free(target)?;

    let mut files: Vec<(PathBuf, PathBuf, u64)> = Vec::new();
    for sub in STORAGE_SUBDIRS {
        collect_files(&source.join(sub), &mut files, source)?;
    }

    let total_bytes: u64 = files.iter().map(|(_, _, size)| *size).sum();
    let total_files = files.len();
    let mut copied_bytes = 0u64;
    let mut copied_paths: Vec<PathBuf> = Vec::with_capacity(total_files);

    let copy_result = (|| -> Result<()> {
        for sub in STORAGE_SUBDIRS {
            fs::create_dir_all(target.join(sub))?;
        }
        for (idx, (src, rel, expected_size)) in files.iter().enumerate() {
            let dst = target.join(rel);
            if let Some(parent) = dst.parent() {
                fs::create_dir_all(parent)?;
            }
            let written = fs::copy(src, &dst).with_context(|| {
                format!("could not copy {} to {}", src.display(), dst.display())
            })?;
            if written != *expected_size {
                bail!(
                    "copied file size mismatch for {} (expected {}, wrote {})",
                    rel.display(),
                    expected_size,
                    written
                );
            }
            copied_paths.push(dst);
            copied_bytes = copied_bytes.saturating_add(*expected_size);
            if idx % 16 == 0 || idx + 1 == total_files {
                let pct = if total_bytes > 0 {
                    ((copied_bytes * 100) / total_bytes).min(100) as u32
                } else if total_files > 0 {
                    (((idx + 1) * 100) / total_files).min(100) as u32
                } else {
                    100
                };
                progress.update(
                    &format!(
                        "Copying attachments and exports ({} / {} files)…",
                        idx + 1,
                        total_files
                    ),
                    pct,
                );
            }
        }
        Ok(())
    })();

    if copy_result.is_err() {
        for path in copied_paths {
            let _ = fs::remove_file(path);
        }
    }
    copy_result
}

fn same_existing_dir(a: &Path, b: &Path) -> bool {
    a.canonicalize()
        .ok()
        .zip(b.canonicalize().ok())
        .is_some_and(|(left, right)| left == right)
}

/// Refuse to overwrite a database, including the sidecars of one.
fn ensure_free(target: &Path) -> Result<()> {
    for suffix in ["", "-wal", "-shm"] {
        let path = with_suffix(target, suffix);
        if path.exists() {
            bail!("{} already exists", path.display());
        }
    }
    Ok(())
}

/// True for UNC paths and for anything that resolves to one, such as a mapped
/// drive letter. The path itself does not need to exist yet.
fn is_network_path(path: &Path) -> bool {
    let resolved = path.ancestors().find_map(|part| part.canonicalize().ok());
    is_unc(path) || resolved.is_some_and(|real| is_unc(&real))
}

fn is_unc(path: &Path) -> bool {
    matches!(
        path.components().next(),
        Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), Prefix::UNC(..) | Prefix::VerbatimUNC(..))
    )
}

/// Record a move of the database into `folder` for the next launch.
pub fn request_move(settings: &Settings, folder: &str) -> Result<()> {
    if settings.db_path_pinned {
        bail!("The database location is set by --db-path or PST2MD_DB_PATH. Change it there.");
    }
    // Explorer's "Copy as path" wraps the value in quotes.
    let folder = folder.trim().trim_matches('"');
    if folder.is_empty() || !Path::new(folder).is_absolute() {
        bail!("Enter a full folder path, such as D:\\pst2md.");
    }
    let folder = normalize_path(Path::new(folder));
    if is_network_path(&folder) {
        bail!(NETWORK_REFUSED);
    }
    let name = settings
        .db_path
        .file_name()
        .context("The current database path has no file name.")?;
    let target = folder.join(name);
    if settings
        .db_path
        .parent()
        .is_some_and(|parent| same_existing_dir(&folder, parent))
    {
        bail!("The database is already in that folder.");
    }
    ensure_free(&target)?;
    fs::create_dir_all(&folder)
        .with_context(|| format!("Could not create {}", folder.display()))?;
    tempfile::tempfile_in(&folder)
        .with_context(|| format!("Cannot write to {}", folder.display()))?;

    let mut location = load(&settings.data_dir)?;
    location.move_to = Some(target);
    location.last_error = None;
    save(&settings.data_dir, &location)
}

pub fn cancel_move(settings: &Settings) -> Result<()> {
    let mut location = load(&settings.data_dir)?;
    location.move_to = None;
    location.last_error = None;
    save(&settings.data_dir, &location)
}

/// Record a move of file storage (attachments, exports, sources) into `folder`
/// for the next launch. Unlike the database, this may be on a network share or NAS.
pub fn request_storage_move(settings: &Settings, folder: &str) -> Result<()> {
    if settings.storage_dir_pinned {
        bail!("The file storage location is set by --storage-dir or PST2MD_STORAGE_DIR. Change it there.");
    }
    let folder = folder.trim().trim_matches('"');
    if folder.is_empty() || !Path::new(folder).is_absolute() {
        bail!("Enter a full folder path, such as Z:\\pst2md-files or D:\\pst2md-files.");
    }
    let folder = normalize_path(Path::new(folder));
    if same_existing_dir(&folder, settings.effective_storage_dir()) {
        bail!("Attachments and exports are already in that folder.");
    }
    ensure_storage_target_free(&folder)?;
    fs::create_dir_all(&folder)
        .with_context(|| format!("Could not create {}", folder.display()))?;
    tempfile::tempfile_in(&folder)
        .with_context(|| format!("Cannot write to {}", folder.display()))?;

    let mut location = load(&settings.data_dir)?;
    location.move_storage_to = Some(folder);
    location.storage_last_error = None;
    save(&settings.data_dir, &location)
}

pub fn cancel_storage_move(settings: &Settings) -> Result<()> {
    let mut location = load(&settings.data_dir)?;
    location.move_storage_to = None;
    location.storage_last_error = None;
    save(&settings.data_dir, &location)
}

pub fn status(settings: &Settings) -> Result<Value> {
    let location = if settings.db_path_pinned && settings.storage_dir_pinned {
        Location::default()
    } else {
        load(&settings.data_dir)?
    };
    Ok(json!({
        "path": settings.db_path.to_string_lossy(),
        "pinned": settings.db_path_pinned,
        "pending_path": if settings.db_path_pinned {
            None
        } else {
            location.move_to.map(|path| path.to_string_lossy().into_owned())
        },
        "last_error": if settings.db_path_pinned { None } else { location.last_error },
        "storage_path": settings.effective_storage_dir().to_string_lossy(),
        "storage_custom": settings.storage_dir.is_some(),
        "storage_pinned": settings.storage_dir_pinned,
        "pending_storage_path": if settings.storage_dir_pinned {
            None
        } else {
            location.move_storage_to.map(|path| path.to_string_lossy().into_owned())
        },
        "storage_last_error": if settings.storage_dir_pinned { None } else { location.storage_last_error },
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Cli;
    use clap::Parser;

    fn settings(data_dir: &Path) -> Settings {
        let mut settings = Settings::from_cli(Cli::parse_from(["pst2md"])).unwrap();
        settings.data_dir = data_dir.to_path_buf();
        settings.db_path = data_dir.join("pst2md.db");
        settings.db_path_pinned = false;
        settings.storage_dir = None;
        settings.storage_dir_pinned = false;
        settings.headless = true;
        settings
    }

    fn marker(path: &Path) -> String {
        Connection::open(path)
            .unwrap()
            .query_row("SELECT value FROM meta WHERE key='marker'", [], |row| row.get(0))
            .unwrap()
    }

    fn library(data_dir: &Path) -> Settings {
        let settings = settings(data_dir);
        crate::db::init_db(&settings.db_path).unwrap();
        crate::db::open_db(&settings.db_path)
            .unwrap()
            .execute("INSERT INTO meta (key, value) VALUES ('marker', 'mine')", [])
            .unwrap();
        settings
    }

    #[test]
    fn moves_on_next_launch_and_back_again() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("data");
        let elsewhere = temp.path().join("other drive");
        let current = library(&data);
        let original = current.db_path.clone();

        request_move(&current, &format!("\"{}\"", elsewhere.display())).unwrap();
        assert!(original.is_file(), "requesting must not move anything yet");

        let mut next = settings(&data);
        prepare(&mut next).unwrap();
        assert_eq!(next.db_path, elsewhere.join("pst2md.db"));
        assert_eq!(marker(&next.db_path), "mine");
        assert!(!original.exists());

        // The location sticks on later launches, and can return to the default.
        let mut later = settings(&data);
        prepare(&mut later).unwrap();
        assert_eq!(later.db_path, next.db_path);
        request_move(&later, data.to_str().unwrap()).unwrap();
        let mut back = settings(&data);
        prepare(&mut back).unwrap();
        assert_eq!(back.db_path, original);
        assert_eq!(marker(&original), "mine");
        assert!(!data.join(STATE_FILE).exists());
    }

    #[test]
    fn failed_move_keeps_the_original() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("data");
        let elsewhere = temp.path().join("elsewhere");
        let current = library(&data);
        request_move(&current, elsewhere.to_str().unwrap()).unwrap();
        fs::write(elsewhere.join("pst2md.db"), b"someone else's file").unwrap();

        let mut next = settings(&data);
        prepare(&mut next).unwrap();
        assert_eq!(next.db_path, current.db_path);
        assert_eq!(marker(&next.db_path), "mine");
        assert_eq!(fs::read(elsewhere.join("pst2md.db")).unwrap(), b"someone else's file");
        assert!(status(&next).unwrap()["last_error"].is_string());
    }

    #[test]
    fn missing_moved_database_is_an_error_not_an_empty_library() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("data");
        let elsewhere = temp.path().join("elsewhere");
        request_move(&library(&data), elsewhere.to_str().unwrap()).unwrap();
        prepare(&mut settings(&data)).unwrap();
        fs::remove_file(elsewhere.join("pst2md.db")).unwrap();

        assert!(prepare(&mut settings(&data)).is_err());
    }

    #[test]
    fn rejects_unusable_targets() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("data");
        let mut current = library(&data);
        assert!(request_move(&current, "relative\\folder").is_err());
        assert!(request_move(&current, data.to_str().unwrap()).is_err());
        if cfg!(windows) {
            assert!(request_move(&current, "\\\\server\\share").is_err());
        }
        current.db_path_pinned = true;
        assert!(request_move(&current, temp.path().to_str().unwrap()).is_err());
    }

    #[test]
    fn pinned_network_db_path_is_still_rejected() {
        if !cfg!(windows) {
            return;
        }
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("data");
        let mut pinned = settings(&data);
        pinned.db_path = PathBuf::from(r"\\server\share\pst2md.db");
        pinned.db_path_pinned = true;
        assert!(prepare(&mut pinned).is_err());
    }

    #[test]
    fn moves_file_storage_and_back_again() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("data");
        let nas = temp.path().join("nas-storage");
        let current = library(&data);
        current.ensure_directories().unwrap();

        let att_file = current.attachments_dir().join("1").join("note.txt");
        fs::create_dir_all(att_file.parent().unwrap()).unwrap();
        fs::write(&att_file, b"hello attachment").unwrap();
        let exp_file = current.exports_dir().join("Inbox").join("msg-1.md");
        fs::create_dir_all(exp_file.parent().unwrap()).unwrap();
        fs::write(&exp_file, b"# hello").unwrap();

        request_storage_move(&current, nas.to_str().unwrap()).unwrap();
        assert!(att_file.is_file(), "requesting must not move files yet");

        let mut next = settings(&data);
        prepare(&mut next).unwrap();
        assert_eq!(next.storage_dir.as_deref(), Some(nas.as_path()));
        assert_eq!(next.db_path, data.join("pst2md.db"));
        assert_eq!(
            fs::read(nas.join("attachments").join("1").join("note.txt")).unwrap(),
            b"hello attachment"
        );
        assert_eq!(
            fs::read(nas.join("exports").join("Inbox").join("msg-1.md")).unwrap(),
            b"# hello"
        );
        assert!(!data.join("attachments").exists());
        assert!(!data.join("exports").exists());
        assert_eq!(status(&next).unwrap()["storage_custom"], true);

        // Move back to default data dir.
        request_storage_move(&next, data.to_str().unwrap()).unwrap();
        let mut back = settings(&data);
        prepare(&mut back).unwrap();
        assert_eq!(back.storage_dir, None);
        assert_eq!(
            fs::read(data.join("attachments").join("1").join("note.txt")).unwrap(),
            b"hello attachment"
        );
        assert!(!data.join(STATE_FILE).exists());
    }
}
