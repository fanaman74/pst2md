//! Moving the SQLite database to another folder.
//!
//! The UI only records the request. The move itself runs at the next launch,
//! after the port is bound and before anything else has the database open, so
//! no write can land in the old file after it has been copied.
//!
//! The chosen location is kept in `<data-dir>/db-location.json`. An explicit
//! `--db-path` / `PST2MD_DB_PATH` takes precedence and disables moving.

use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Component, Path, PathBuf, Prefix};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use rusqlite::Connection;
use rusqlite::backup::Backup;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::config::{Settings, normalize_path};

const STATE_FILE: &str = "db-location.json";

#[derive(Debug, Default, Serialize, Deserialize)]
struct Location {
    /// Where the database lives, when not the default.
    db_path: Option<PathBuf>,
    /// A move requested for the next launch.
    move_to: Option<PathBuf>,
    /// Why the last requested move did not happen.
    last_error: Option<String>,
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
    if location.db_path.is_none() && location.move_to.is_none() && location.last_error.is_none() {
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

/// Point `settings` at the saved database location, performing a pending move
/// first. Must run before the database is opened.
pub fn prepare(settings: &mut Settings) -> Result<()> {
    if settings.db_path_pinned {
        return Ok(());
    }
    let mut location = load(&settings.data_dir)?;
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
    // Opening a library on a share hangs with no window, so say why instead.
    if is_network_path(&settings.db_path) {
        bail!(
            "the database {} is on a network drive, where SQLite does not work reliably.

             Copy the pst2md folder, including data, to a local drive and run it from there.",
            settings.db_path.display()
        );
    }
    let Some(target) = location.move_to.take() else {
        return Ok(());
    };

    let source = settings.db_path.clone();
    let copied = if is_network_path(&target) {
        Err(anyhow::anyhow!(NETWORK_REFUSED))
    } else {
        copy_database(&source, &target)
    };
    if let Err(error) = copied {
        tracing::error!("database move failed: {error:#}");
        location.last_error = Some(format!(
            "Could not move the database to {}: {error:#}",
            target.display()
        ));
        return save(&settings.data_dir, &location);
    }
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
                tracing::warn!("could not remove old database file {}: {error}", old.display());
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

fn copy_database(source: &Path, target: &Path) -> Result<()> {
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
            Backup::new(&from, &mut to)?.run_to_completion(4096, Duration::ZERO, None)?;
            let check: String = to.query_row("PRAGMA quick_check", [], |row| row.get(0))?;
            if check != "ok" {
                bail!("the copy failed its integrity check: {check}");
            }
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
    if folder.canonicalize().ok().is_some_and(|resolved| {
        settings
            .db_path
            .parent()
            .and_then(|parent| parent.canonicalize().ok())
            == Some(resolved)
    }) {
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

pub fn status(settings: &Settings) -> Result<Value> {
    let location = if settings.db_path_pinned {
        Location::default()
    } else {
        load(&settings.data_dir)?
    };
    Ok(json!({
        "path": settings.db_path.to_string_lossy(),
        "pinned": settings.db_path_pinned,
        "pending_path": location.move_to.map(|path| path.to_string_lossy().into_owned()),
        "last_error": location.last_error,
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
}
