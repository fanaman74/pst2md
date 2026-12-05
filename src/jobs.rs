use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use anyhow::Result;
use rusqlite::params;
use serde_json::json;
use thiserror::Error;
use tokio::sync::mpsc;

use crate::config::Settings;
use crate::db::{self, ImportRow};
use crate::events::EventBroker;
use crate::importer::{CancelToken, new_cancel_token, run_import};
use crate::utils::now_iso;

#[derive(Debug, Error)]
pub enum JobError {
    #[error("Import not found.")]
    NotFound,
    #[error("{0}")]
    Conflict(String),
    #[error("{0}")]
    Internal(String),
}

struct Inner {
    settings: Arc<Settings>,
    broker: EventBroker,
    tx: mpsc::UnboundedSender<i64>,
    cancel_flags: Mutex<HashMap<i64, CancelToken>>,
    scheduled: Mutex<HashSet<i64>>,
}

#[derive(Clone)]
pub struct JobManager {
    inner: Arc<Inner>,
}

impl JobManager {
    pub fn start(settings: Arc<Settings>, broker: EventBroker) -> Result<Arc<Self>> {
        let (tx, mut rx) = mpsc::unbounded_channel::<i64>();
        let manager = Arc::new(Self {
            inner: Arc::new(Inner {
                settings: settings.clone(),
                broker: broker.clone(),
                tx,
                cancel_flags: Mutex::new(HashMap::new()),
                scheduled: Mutex::new(HashSet::new()),
            }),
        });
        manager.recover()?;
        let worker = manager.clone();
        tokio::spawn(async move {
            while let Some(import_id) = rx.recv().await {
                worker
                    .inner
                    .scheduled
                    .lock()
                    .expect("scheduled lock")
                    .remove(&import_id);
                worker.clone().execute(import_id).await;
            }
        });
        Ok(manager)
    }

    /// Signal all currently running imports to stop cleanly and checkpoint
    /// before the process exits.
    pub fn shutdown(&self) {
        if let Ok(flags) = self.inner.cancel_flags.lock() {
            for flag in flags.values() {
                flag.store(true, Ordering::SeqCst);
            }
        }
    }

    /// Delete a finished, failed, or cancelled archive import. Shared emails
    /// that also belong to other archives are reassigned rather than deleted;
    /// exclusive emails, their FTS5 entries, exports, and attachments are removed.
    /// Uploaded PST copies in `sources/` are deleted; local PST files are never touched.
    pub fn delete_import(&self, import_id: i64) -> Result<(), JobError> {
        let mut conn = db::open_db(&self.inner.settings.db_path)
            .map_err(|error| JobError::Internal(error.to_string()))?;
        let Some(row) = db::get_import(&conn, import_id)
            .map_err(|error| JobError::Internal(error.to_string()))?
        else {
            return Err(JobError::NotFound);
        };
        if ["queued", "processing", "cancelling"].contains(&row.status.as_str()) {
            return Err(JobError::Conflict(
                "Cancel this import before removing it.".to_string(),
            ));
        }

        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|error| JobError::Internal(error.to_string()))?;

        // Re-check status inside the immediate transaction.
        let status: Option<String> = {
            use rusqlite::OptionalExtension;
            tx.query_row(
                "SELECT status FROM imports WHERE id = ?1",
                params![import_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| JobError::Internal(error.to_string()))?
        };
        let Some(status) = status else {
            return Err(JobError::NotFound);
        };
        if ["queued", "processing", "cancelling"].contains(&status.as_str()) {
            return Err(JobError::Conflict(
                "Cancel this import before removing it.".to_string(),
            ));
        }

        // Preserve any email that is also linked to another archive.
        tx.execute(
            "UPDATE emails
             SET import_id = (
                 SELECT MIN(ea.import_id)
                 FROM email_archives ea
                 WHERE ea.email_id = emails.id AND ea.import_id != ?1
             )
             WHERE import_id = ?1
               AND EXISTS (
                   SELECT 1 FROM email_archives ea
                   WHERE ea.email_id = emails.id AND ea.import_id != ?1
               )",
            params![import_id],
        )
        .map_err(|error| JobError::Internal(error.to_string()))?;

        // Collect emails exclusive to this import for FTS and file cleanup.
        let exclusive: Vec<(i64, Option<String>)> = {
            let mut stmt = tx
                .prepare("SELECT id, markdown_path FROM emails WHERE import_id = ?1")
                .map_err(|error| JobError::Internal(error.to_string()))?;
            let rows = stmt
                .query_map(params![import_id], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, Option<String>>(1)?))
                })
                .map_err(|error| JobError::Internal(error.to_string()))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(|error| JobError::Internal(error.to_string()))?
        };

        tx.execute(
            "DELETE FROM emails_fts WHERE email_id IN (SELECT id FROM emails WHERE import_id = ?1)",
            params![import_id],
        )
        .map_err(|error| JobError::Internal(error.to_string()))?;
        tx.execute(
            "DELETE FROM attachments_fts WHERE email_id IN (SELECT id FROM emails WHERE import_id = ?1)",
            params![import_id],
        )
        .map_err(|error| JobError::Internal(error.to_string()))?;
        tx.execute("DELETE FROM imports WHERE id = ?1", params![import_id])
            .map_err(|error| JobError::Internal(error.to_string()))?;
        tx.commit()
            .map_err(|error| JobError::Internal(error.to_string()))?;

        // Clean up exported Markdown files and extracted attachment directories.
        for (email_id, markdown_path) in exclusive {
            if let Some(md) = markdown_path {
                if let Some(safe) = crate::search::resolve_safe_data_path(&self.inner.settings, &md) {
                    let _ = std::fs::remove_file(safe);
                }
            }
            let att_dir = self.inner.settings.attachments_dir().join(email_id.to_string());
            if att_dir.is_dir() {
                let _ = std::fs::remove_dir_all(att_dir);
            }
        }
        // Only remove uploaded copies inside our own `sources/` directory.
        if row.source_kind == "upload" {
            let source = Path::new(&row.source_path);
            if crate::utils::path_within(source, &self.inner.settings.sources_dir()) {
                let _ = std::fs::remove_file(source);
            }
        }

        self.inner.broker.publish(
            "stats",
            json!({
                "import_deleted": import_id,
            }),
        );
        Ok(())
    }

    fn recover(&self) -> Result<()> {
        let conn = db::open_db(&self.inner.settings.db_path)?;
        let active = {
            let mut stmt = conn.prepare(
                "SELECT id FROM imports WHERE status IN ('queued','processing','cancelling') ORDER BY id",
            )?;
            let rows = stmt.query_map([], |row| row.get::<_, i64>(0))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        if active.is_empty() {
            return Ok(());
        }
        let now = now_iso();
        for id in &active {
            conn.execute(
                "UPDATE imports SET status='queued', stage='queued', error=NULL,
                    current_folder=NULL, updated_at=?1 WHERE id=?2",
                params![now, id],
            )?;
            if let Some(row) = db::get_import(&conn, *id)? {
                let payload = row.public_json();
                self.inner.broker.publish("import", payload);
            }
            self.enqueue(*id);
        }
        tracing::info!("recovered {} interrupted import(s)", active.len());
        Ok(())
    }

    pub fn enqueue(&self, import_id: i64) {
        let mut scheduled = self.inner.scheduled.lock().expect("scheduled lock");
        if scheduled.insert(import_id) {
            let _ = self.inner.tx.send(import_id);
        }
    }

    pub fn retry(&self, import_id: i64) -> Result<ImportRow, JobError> {
        let conn = db::open_db(&self.inner.settings.db_path)
            .map_err(|error| JobError::Internal(error.to_string()))?;
        let Some(row) = db::get_import(&conn, import_id)
            .map_err(|error| JobError::Internal(error.to_string()))?
        else {
            return Err(JobError::NotFound);
        };
        if row.status != "failed" && row.status != "cancelled" {
            return Err(JobError::Conflict(
                "Only failed or cancelled imports can be retried.".to_string(),
            ));
        }
        if !Path::new(&row.source_path).is_file() {
            return Err(JobError::Conflict(
                "The source archive is no longer available.".to_string(),
            ));
        }
        let now = now_iso();
        conn.execute(
            "UPDATE imports SET status='queued', stage='queued', error=NULL,
                current_folder=NULL, eta_seconds=NULL, finished_at=NULL, updated_at=?1
             WHERE id=?2",
            params![now, import_id],
        )
        .map_err(|error| JobError::Internal(error.to_string()))?;
        let updated = db::get_import(&conn, import_id)
            .map_err(|error| JobError::Internal(error.to_string()))?
            .ok_or(JobError::NotFound)?;
        self.inner.broker.publish("import", updated.public_json());
        self.enqueue(import_id);
        Ok(updated)
    }

    pub fn cancel(&self, import_id: i64) -> Result<ImportRow, JobError> {
        let conn = db::open_db(&self.inner.settings.db_path)
            .map_err(|error| JobError::Internal(error.to_string()))?;
        let Some(mut row) = db::get_import(&conn, import_id)
            .map_err(|error| JobError::Internal(error.to_string()))?
        else {
            return Err(JobError::NotFound);
        };
        if !["queued", "processing", "cancelling"].contains(&row.status.as_str()) {
            return Err(JobError::Conflict(
                "This import is not running.".to_string(),
            ));
        }
        let now = now_iso();
        if row.status == "queued" {
            // The worker has not claimed this import yet. Finish it now; the
            // worker's conditional "queued -> processing" transition will then
            // fail and it will skip the queue entry.
            conn.execute(
                "UPDATE imports SET status='cancelled', stage='cancelled', eta_seconds=NULL,
                    finished_at=?1, updated_at=?1 WHERE id=?2 AND status='queued'",
                params![now, import_id],
            )
            .map_err(|error| JobError::Internal(error.to_string()))?;
            row = db::get_import(&conn, import_id)
                .map_err(|error| JobError::Internal(error.to_string()))?
                .ok_or(JobError::NotFound)?;
        }
        if row.status == "processing" || row.status == "cancelling" {
            let mut flag = self
                .inner
                .cancel_flags
                .lock()
                .expect("cancel lock")
                .get(&import_id)
                .cloned();
            if flag.is_none() && row.status == "processing" {
                // `execute` installs the token before publishing "processing",
                // so this is only a very small scheduling window.
                std::thread::sleep(std::time::Duration::from_millis(25));
                flag = self
                    .inner
                    .cancel_flags
                    .lock()
                    .expect("cancel lock")
                    .get(&import_id)
                    .cloned();
            }
            if let Some(flag) = flag {
                flag.store(true, Ordering::SeqCst);
                // Never overwrite a final status the importer may have written
                // concurrently after observing the same token.
                conn.execute(
                    "UPDATE imports SET status='cancelling', stage='cancelling', updated_at=?1
                     WHERE id=?2 AND status='processing'",
                    params![now, import_id],
                )
                .map_err(|error| JobError::Internal(error.to_string()))?;
                row = db::get_import(&conn, import_id)
                    .map_err(|error| JobError::Internal(error.to_string()))?
                    .ok_or(JobError::NotFound)?;
            } else if row.status == "processing" {
                return Err(JobError::Conflict(
                    "The import worker is not accepting cancellation yet.".to_string(),
                ));
            }
        }
        self.inner.broker.publish("import", row.public_json());
        Ok(row)
    }

    async fn execute(self: Arc<Self>, import_id: i64) {
        let conn = match db::open_db(&self.inner.settings.db_path) {
            Ok(conn) => conn,
            Err(error) => {
                tracing::error!("worker could not open database: {error:#}");
                return;
            }
        };
        let row = match db::get_import(&conn, import_id) {
            Ok(Some(row)) => row,
            Ok(None) => return,
            Err(error) => {
                tracing::error!("worker could not read import {import_id}: {error:#}");
                return;
            }
        };
        if row.status != "queued" {
            return;
        }
        let cancel = new_cancel_token();
        self.inner
            .cancel_flags
            .lock()
            .expect("cancel lock")
            .insert(import_id, cancel.clone());
        let changed = match conn.execute(
            "UPDATE imports SET status='processing', stage='opening', attempts=attempts+1,
                error=NULL, updated_at=?1 WHERE id=?2 AND status='queued'",
            params![now_iso(), import_id],
        ) {
            Ok(changed) => changed,
            Err(error) => {
                tracing::error!("worker could not start import {import_id}: {error:#}");
                self.inner
                    .cancel_flags
                    .lock()
                    .expect("cancel lock")
                    .remove(&import_id);
                self.mark_failed(import_id, &format!("Could not start import: {error}"));
                return;
            }
        };
        if changed == 0 {
            self.inner
                .cancel_flags
                .lock()
                .expect("cancel lock")
                .remove(&import_id);
            return;
        }
        if let Ok(Some(row)) = db::get_import(&conn, import_id) {
            self.inner.broker.publish("import", row.public_json());
        }
        drop(conn);

        let settings = self.inner.settings.clone();
        let broker = self.inner.broker.clone();
        let flag = cancel.clone();
        let join = tokio::task::spawn_blocking(move || {
            run_import(import_id, settings, broker, flag);
        })
        .await;
        self.inner
            .cancel_flags
            .lock()
            .expect("cancel lock")
            .remove(&import_id);
        if let Err(error) = join {
            tracing::error!("import worker panicked: {error}");
            self.mark_failed(import_id, "The import worker crashed unexpectedly.");
            return;
        }
        match db::open_db(&self.inner.settings.db_path) {
            Ok(conn) => match db::get_import(&conn, import_id) {
                Ok(Some(row)) => {
                    self.inner.broker.publish("import", row.public_json());
                    self.inner.broker.publish(
                        "stats",
                        json!({
                            "imports_completed": 1,
                            "import_id": import_id,
                            "status": row.status,
                        }),
                    );
                }
                Ok(None) => {}
                Err(error) => tracing::error!("could not publish final import: {error:#}"),
            },
            Err(error) => tracing::error!("could not reopen database after import: {error:#}"),
        }
    }

    fn mark_failed(&self, import_id: i64, message: &str) {
        if let Ok(conn) = db::open_db(&self.inner.settings.db_path) {
            let now = now_iso();
            let _ = conn.execute(
                "UPDATE imports SET status='failed', stage='failed', error=?1,
                    finished_at=?2, updated_at=?2, eta_seconds=NULL WHERE id=?3",
                params![message, now, import_id],
            );
            if let Ok(Some(row)) = db::get_import(&conn, import_id) {
                self.inner.broker.publish("import", row.public_json());
            }
        }
    }
}
