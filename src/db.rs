use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde_json::{Value, json};

use crate::utils::now_iso;

pub const ACTIVE_STATUSES: &[&str] = &["queued", "processing", "cancelling"];
pub const FINAL_STATUSES: &[&str] = &["completed", "failed", "cancelled"];

#[derive(Debug, Clone)]
pub struct ImportRow {
    pub id: i64,
    pub source_name: String,
    pub source_path: String,
    pub source_kind: String,
    pub source_size: Option<i64>,
    pub sha256: Option<String>,
    pub tags: Vec<String>,
    pub status: String,
    pub stage: String,
    pub current_folder: Option<String>,
    pub backend: Option<String>,
    pub total_messages: i64,
    pub processed_messages: i64,
    pub emails_created: i64,
    pub duplicates_skipped: i64,
    pub attachments_extracted: i64,
    pub attachments_converted: i64,
    pub errors_skipped: i64,
    pub eta_seconds: Option<i64>,
    pub attempts: i64,
    pub error: Option<String>,
    pub created_at: String,
    pub started_at: Option<String>,
    pub updated_at: String,
    pub finished_at: Option<String>,
}

impl ImportRow {
    pub fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get("id")?,
            source_name: row.get("source_name")?,
            source_path: row.get("source_path")?,
            source_kind: row.get("source_kind")?,
            source_size: row.get("source_size")?,
            sha256: row.get("sha256")?,
            tags: read_tags(row)?,
            status: row.get("status")?,
            stage: row.get("stage")?,
            current_folder: row.get("current_folder")?,
            backend: row.get("backend")?,
            total_messages: row.get("total_messages")?,
            processed_messages: row.get("processed_messages")?,
            emails_created: row.get("emails_created")?,
            duplicates_skipped: row.get("duplicates_skipped")?,
            attachments_extracted: row.get("attachments_extracted")?,
            attachments_converted: row.get("attachments_converted")?,
            errors_skipped: row.get("errors_skipped")?,
            eta_seconds: row.get("eta_seconds")?,
            attempts: row.get("attempts")?,
            error: row.get("error")?,
            created_at: row.get("created_at")?,
            started_at: row.get("started_at")?,
            updated_at: row.get("updated_at")?,
            finished_at: row.get("finished_at")?,
        })
    }

    pub fn percent(&self) -> f64 {
        if self.status == "completed" {
            return 100.0;
        }
        if self.total_messages <= 0 {
            return 0.0;
        }
        ((self.processed_messages as f64 / self.total_messages as f64) * 100.0).clamp(0.0, 100.0)
    }

    pub fn public_json(&self) -> Value {
        json!({
            "id": self.id,
            "source_name": self.source_name,
            "source_path": self.source_path,
            "source_kind": self.source_kind,
            "source_size": self.source_size,
            "sha256": self.sha256,
            "tags": self.tags,
            "status": self.status,
            "stage": self.stage,
            "current_folder": self.current_folder,
            "backend": self.backend,
            "total_messages": self.total_messages,
            "processed_messages": self.processed_messages,
            "emails_created": self.emails_created,
            "duplicates_skipped": self.duplicates_skipped,
            "attachments_extracted": self.attachments_extracted,
            "attachments_converted": self.attachments_converted,
            "errors_skipped": self.errors_skipped,
            "eta_seconds": self.eta_seconds,
            "attempts": self.attempts,
            "error": self.error,
            "percent": (self.percent() * 10.0).round() / 10.0,
            "created_at": self.created_at,
            "started_at": self.started_at,
            "finished_at": self.finished_at,
            "updated_at": self.updated_at,
        })
    }
}

#[derive(Debug, Clone)]
pub struct UploadRow {
    pub id: String,
    pub filename: String,
    pub total_size: i64,
    pub chunk_size: i64,
    pub tags: Vec<String>,
    pub status: String,
    pub import_id: Option<i64>,
    pub created_at: String,
    pub updated_at: String,
    pub completed_at: Option<String>,
}

impl UploadRow {
    pub fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get("id")?,
            filename: row.get("filename")?,
            total_size: row.get("total_size")?,
            chunk_size: row.get("chunk_size")?,
            tags: read_tags(row)?,
            status: row.get("status")?,
            import_id: row.get("import_id")?,
            created_at: row.get("created_at")?,
            updated_at: row.get("updated_at")?,
            completed_at: row.get("completed_at")?,
        })
    }
}

fn read_tags(row: &Row<'_>) -> rusqlite::Result<Vec<String>> {
    let column = row.as_ref().column_index("tags")?;
    let value: String = row.get(column)?;
    serde_json::from_str(&value).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(column, rusqlite::types::Type::Text, Box::new(error))
    })
}

#[derive(Debug, Clone)]
pub struct AttachmentRow {
    pub id: i64,
    pub email_id: i64,
    pub filename: String,
    pub content_type: Option<String>,
    pub size_bytes: i64,
    pub raw_path: Option<String>,
    pub markdown_path: Option<String>,
    pub markdown_text: Option<String>,
    pub conversion_status: String,
    pub conversion_error: Option<String>,
    pub is_inline: i64,
    pub created_at: String,
}

impl AttachmentRow {
    pub fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get("id")?,
            email_id: row.get("email_id")?,
            filename: row.get("filename")?,
            content_type: row.get("content_type")?,
            size_bytes: row.get("size_bytes")?,
            raw_path: row.get("raw_path")?,
            markdown_path: row.get("markdown_path")?,
            markdown_text: row.get("markdown_text")?,
            conversion_status: row.get("conversion_status")?,
            conversion_error: row.get("conversion_error")?,
            is_inline: row.get("is_inline")?,
            created_at: row.get("created_at")?,
        })
    }

    pub fn public_json(&self) -> Value {
        json!({
            "id": self.id,
            "email_id": self.email_id,
            "filename": self.filename,
            "content_type": self.content_type,
            "size_bytes": self.size_bytes,
            "conversion_status": self.conversion_status,
            "conversion_error": self.conversion_error,
            "is_inline": self.is_inline,
            "created_at": self.created_at,
            "has_markdown": self.markdown_path.is_some() && self.conversion_status == "converted",
            "download_url": format!("/api/attachments/{}/download", self.id),
            "markdown_url": format!("/api/attachments/{}/markdown", self.id),
        })
    }
}

pub fn open_db(path: &Path) -> Result<Connection> {
    let conn = Connection::open(path)
        .with_context(|| format!("could not open SQLite database {}", path.display()))?;
    conn.busy_timeout(Duration::from_secs(30))?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "temp_store", "MEMORY")?;
    conn.pragma_update(None, "mmap_size", 268_435_456_i64)?;
    Ok(conn)
}

pub fn init_db(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut conn = open_db(path)?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    let schema = include_str!("schema.sql");
    conn.execute_batch(schema)
        .context("could not create the SQLite schema")?;
    let migration = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    for table in ["imports", "uploads"] {
        let has_tags: bool = migration.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?1) WHERE name = 'tags')",
            [table],
            |row| row.get(0),
        )?;
        if !has_tags {
            migration.execute(&format!("ALTER TABLE {table} ADD COLUMN tags TEXT NOT NULL DEFAULT '[]'"), [])?;
        }
    }
    let backfill = migration.execute(
        "INSERT INTO meta (key, value) VALUES ('email_archives_backfilled', '1')
         ON CONFLICT(key) DO NOTHING",
        [],
    )?;
    if backfill != 0 {
        migration.execute(
            "INSERT INTO email_archives (import_id, email_id) SELECT import_id, id FROM emails
             WHERE true ON CONFLICT(import_id, email_id) DO NOTHING",
            [],
        )?;
    }
    migration.commit()?;
    conn.execute(
        "INSERT INTO meta (key, value) VALUES ('engine', 'rust') ON CONFLICT(key) DO UPDATE SET value='rust'",
        [],
    )?;
    Ok(())
}

/// Rebase absolute attachment/export/source paths after the `data` folder is
/// moved to another folder, drive, or laptop. Paths that still exist are left
/// untouched. The data root is recorded in `meta` so this is a no-op on normal
/// launches once the library has settled in its current location.
pub fn reconcile_data_paths(db_path: &Path, data_dir: &Path) -> Result<()> {
    let conn = open_db(db_path)?;
    let data_root = data_dir.to_path_buf();
    let current_root = data_root.to_string_lossy().to_string();
    let stored_root: Option<String> = conn
        .query_row("SELECT value FROM meta WHERE key='data_root'", [], |row| row.get(0))
        .optional()?;
    if stored_root.as_deref() == Some(current_root.as_str()) {
        return Ok(());
    }

    let tx = conn.unchecked_transaction()?;
    rebase_column(&tx, "emails", "markdown_path", &data_root)?;
    rebase_column(&tx, "attachments", "raw_path", &data_root)?;
    rebase_column(&tx, "attachments", "markdown_path", &data_root)?;
    rebase_upload_sources(&tx, &data_root)?;
    tx.execute(
        "INSERT INTO meta (key, value) VALUES ('data_root', ?1)
         ON CONFLICT(key) DO UPDATE SET value=?1",
        params![current_root],
    )?;
    tx.commit()?;
    Ok(())
}

fn rebase_column(conn: &Connection, table: &str, column: &str, data_dir: &Path) -> Result<()> {
    let select = format!("SELECT id, {column} FROM {table} WHERE {column} IS NOT NULL");
    let mut statement = conn.prepare(&select)?;
    let rows = statement.query_map([], |row| {
        Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
    })?;
    let mut changes = Vec::new();
    for row in rows {
        let (id, old_path) = row?;
        if let Some(new_path) = rebase_path(&old_path, data_dir) {
            if new_path.to_string_lossy() != old_path {
                changes.push((id, new_path.to_string_lossy().to_string()));
            }
        }
    }
    drop(statement);
    let update = format!("UPDATE {table} SET {column}=?1 WHERE id=?2");
    for (id, path) in changes {
        conn.execute(&update, params![path, id])?;
    }
    Ok(())
}

fn rebase_upload_sources(conn: &Connection, data_dir: &Path) -> Result<()> {
    let mut statement =
        conn.prepare("SELECT id, source_path FROM imports WHERE source_kind='upload'")?;
    let rows = statement.query_map([], |row| {
        Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
    })?;
    let mut changes = Vec::new();
    for row in rows {
        let (id, old_path) = row?;
        if let Some(new_path) = rebase_path(&old_path, data_dir) {
            if new_path.to_string_lossy() != old_path {
                changes.push((id, new_path.to_string_lossy().to_string()));
            }
        }
    }
    drop(statement);
    for (id, path) in changes {
        conn.execute(
            "UPDATE imports SET source_path=?1 WHERE id=?2",
            params![path, id],
        )?;
    }
    Ok(())
}

fn rebase_path(value: &str, data_dir: &Path) -> Option<PathBuf> {
    let old_path = Path::new(value);
    if old_path.exists() {
        return None;
    }
    let components: Vec<Component<'_>> = old_path.components().collect();
    for root in ["attachments", "exports", "sources"] {
        let Some(index) = components.iter().rposition(|component| {
            matches!(
                component,
                Component::Normal(name) if name.to_string_lossy().eq_ignore_ascii_case(root)
            )
        }) else {
            continue;
        };
        let mut candidate = data_dir.to_path_buf();
        candidate.push(root);
        let mut valid = true;
        for component in &components[index + 1..] {
            match component {
                Component::Normal(name) => candidate.push(name),
                Component::CurDir => {}
                _ => {
                    valid = false;
                    break;
                }
            }
        }
        if valid {
            return Some(candidate);
        }
    }
    None
}

pub fn get_import(conn: &Connection, id: i64) -> Result<Option<ImportRow>> {
    conn.query_row("SELECT * FROM imports WHERE id = ?1", params![id], ImportRow::from_row)
        .optional()
        .map_err(Into::into)
}

pub fn list_imports(conn: &Connection, limit: i64) -> Result<Vec<ImportRow>> {
    let mut stmt = conn.prepare("SELECT * FROM imports ORDER BY id DESC LIMIT ?1")?;
    let rows = stmt.query_map(params![limit], ImportRow::from_row)?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

pub fn get_upload(conn: &Connection, id: &str) -> Result<Option<UploadRow>> {
    conn.query_row("SELECT * FROM uploads WHERE id = ?1", params![id], UploadRow::from_row)
        .optional()
        .map_err(Into::into)
}

pub fn insert_import(
    conn: &Connection,
    source_name: &str,
    source_path: &str,
    source_kind: &str,
    source_size: Option<i64>,
    sha256: Option<&str>,
    tags: &[String],
) -> Result<ImportRow> {
    let now = now_iso();
    conn.execute(
        "INSERT INTO imports (source_name, source_path, source_kind, source_size, sha256, tags,
                              status, stage, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'queued', 'queued', ?7, ?7)",
        params![source_name, source_path, source_kind, source_size, sha256, json!(tags).to_string(), now],
    )?;
    let id = conn.last_insert_rowid();
    get_import(conn, id)?.context("new import disappeared")
}

pub fn log_error(
    conn: &Connection,
    import_id: i64,
    message_id: Option<&str>,
    folder: Option<&str>,
    scope: &str,
    filename: Option<&str>,
    error: &str,
) -> Result<()> {
    conn.execute(
        "INSERT INTO errors (import_id, message_id, folder, scope, filename, error, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            import_id,
            message_id.map(|s| s.chars().take(1000).collect::<String>()),
            folder.map(|s| s.chars().take(2000).collect::<String>()),
            scope,
            filename.map(|s| s.chars().take(500).collect::<String>()),
            error.chars().take(4000).collect::<String>(),
            now_iso()
        ],
    )?;
    Ok(())
}

pub fn get_checkpoint(conn: &Connection, import_id: i64) -> Result<Option<(u32, u32, i64)>> {
    conn.query_row(
        "SELECT folder_id, entry_id, processed_messages FROM import_checkpoints WHERE import_id = ?1",
        params![import_id],
        |row| Ok((row.get::<_, i64>(0)? as u32, row.get::<_, i64>(1)? as u32, row.get(2)?)),
    )
    .optional()
    .map_err(Into::into)
}

pub fn set_checkpoint(
    conn: &Connection,
    import_id: i64,
    folder_id: u32,
    entry_id: u32,
    processed: i64,
) -> Result<()> {
    conn.execute(
        "INSERT INTO import_checkpoints (import_id, folder_id, entry_id, processed_messages, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(import_id) DO UPDATE SET
            folder_id=excluded.folder_id, entry_id=excluded.entry_id,
            processed_messages=excluded.processed_messages, updated_at=excluded.updated_at",
        params![import_id, folder_id as i64, entry_id as i64, processed, now_iso()],
    )?;
    Ok(())
}

pub fn total_error_count(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row("SELECT COUNT(*) FROM errors", [], |row| row.get(0))?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rebases_moved_data_paths_and_records_root() {
        let temp = tempfile::tempdir().unwrap();
        let db_path = temp.path().join("library").join("pst2md.db");
        init_db(&db_path).unwrap();
        let old_data = temp.path().join("old-laptop").join("data");
        let new_data = temp.path().join("new-laptop").join("portable").join("data");
        std::fs::create_dir_all(new_data.join("attachments")).unwrap();
        std::fs::create_dir_all(new_data.join("exports")).unwrap();
        std::fs::create_dir_all(new_data.join("sources")).unwrap();
        let old_export = old_data
            .join("exports")
            .join("2020")
            .join("letter-1.md")
            .to_string_lossy()
            .to_string();
        let old_raw = old_data
            .join("attachments")
            .join("1")
            .join("file.bin")
            .to_string_lossy()
            .to_string();
        let old_markdown = old_data
            .join("attachments")
            .join("1")
            .join("file.md")
            .to_string_lossy()
            .to_string();
        let old_source = old_data
            .join("sources")
            .join("upload.pst")
            .to_string_lossy()
            .to_string();

        let conn = open_db(&db_path).unwrap();
        let now = now_iso();
        conn.execute(
            "INSERT INTO imports (source_name, source_path, source_kind, status, stage, created_at, updated_at)
             VALUES ('upload.pst', ?1, 'upload', 'completed', 'completed', ?2, ?2)",
            params![old_source, now],
        )
        .unwrap();
        let import_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO emails (import_id, message_id, subject, markdown_path, created_at)
             VALUES (?1, 'message-1', 'Subject', ?2, ?3)",
            params![import_id, old_export, now],
        )
        .unwrap();
        let email_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO attachments (email_id, filename, raw_path, markdown_path, created_at)
             VALUES (?1, 'file.bin', ?2, ?3, ?4)",
            params![email_id, old_raw, old_markdown, now],
        )
        .unwrap();
        drop(conn);

        reconcile_data_paths(&db_path, &new_data).unwrap();

        let conn = open_db(&db_path).unwrap();
        let email_path: String = conn
            .query_row(
                "SELECT markdown_path FROM emails WHERE id=?1",
                params![email_id],
                |row| row.get(0),
            )
            .unwrap();
        let (raw_path, markdown_path): (String, String) = conn
            .query_row(
                "SELECT raw_path, markdown_path FROM attachments WHERE email_id=?1",
                params![email_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        let source_path: String = conn
            .query_row(
                "SELECT source_path FROM imports WHERE id=?1",
                params![import_id],
                |row| row.get(0),
            )
            .unwrap();
        let root: String = conn
            .query_row("SELECT value FROM meta WHERE key='data_root'", [], |row| row.get(0))
            .unwrap();
        assert_eq!(
            email_path,
            new_data.join("exports").join("2020").join("letter-1.md").to_string_lossy()
        );
        assert_eq!(
            raw_path,
            new_data.join("attachments").join("1").join("file.bin").to_string_lossy()
        );
        assert_eq!(
            markdown_path,
            new_data.join("attachments").join("1").join("file.md").to_string_lossy()
        );
        assert_eq!(
            source_path,
            new_data.join("sources").join("upload.pst").to_string_lossy()
        );
        assert_eq!(root, new_data.to_string_lossy());

        // The location marker makes a second normal launch a no-op.
        reconcile_data_paths(&db_path, &new_data).unwrap();
    }
}
