use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::Result;
use rusqlite::{Connection, params};
use sha2::{Digest, Sha256};

use crate::archive::{ArchiveMail, PstArchive};
use crate::config::Settings;
use crate::db;
use crate::events::EventBroker;
use crate::markdown::{
    self, ExportAttachment, ExportEmail, attachment_markdown_path, build_export_markdown,
    email_body_to_markdown, infer_content_type, markdown_export_path, write_bytes_atomic,
    write_markdown_atomic,
};
use crate::utils::{now_iso, sanitize_filename, truncate_text};

pub type CancelToken = Arc<AtomicBool>;

pub fn new_cancel_token() -> CancelToken {
    Arc::new(AtomicBool::new(false))
}

struct Runner {
    settings: Arc<Settings>,
    broker: EventBroker,
    cancel: CancelToken,
    conn: Connection,
    import_id: i64,
    state: db::ImportRow,
    last_committed: db::ImportRow,
    started_processing: Instant,
    last_emit: Instant,
}

impl Runner {
    fn new(
        settings: Arc<Settings>,
        broker: EventBroker,
        cancel: CancelToken,
        import_id: i64,
        row: db::ImportRow,
    ) -> Result<Self> {
        let conn = db::open_db(&settings.db_path)?;
        Ok(Self {
            settings,
            broker,
            cancel,
            conn,
            import_id,
            last_committed: row.clone(),
            state: row,
            started_processing: Instant::now(),
            last_emit: Instant::now() - Duration::from_secs(10),
        })
    }

    fn emit(&mut self, force: bool) {
        let interval = Duration::from_millis(800);
        if !force && self.last_emit.elapsed() < interval {
            return;
        }
        self.last_emit = Instant::now();
        self.broker.publish("import", self.state.public_json());
    }

    fn save_progress(&mut self) -> Result<()> {
        self.state.updated_at = now_iso();
        self.conn.execute(
            "UPDATE imports SET status=?1, stage=?2, current_folder=?3, backend=?4,
                 total_messages=?5, processed_messages=?6, emails_created=?7,
                 duplicates_skipped=?8, attachments_extracted=?9, attachments_converted=?10,
                 errors_skipped=?11, eta_seconds=?12, error=?13, started_at=?14,
                 finished_at=?15, updated_at=?16
             WHERE id=?17",
            params![
                self.state.status,
                self.state.stage,
                self.state.current_folder,
                self.state.backend,
                self.state.total_messages,
                self.state.processed_messages,
                self.state.emails_created,
                self.state.duplicates_skipped,
                self.state.attachments_extracted,
                self.state.attachments_converted,
                self.state.errors_skipped,
                self.state.eta_seconds,
                self.state.error,
                self.state.started_at,
                self.state.finished_at,
                self.state.updated_at,
                self.import_id
            ],
        )?;
        Ok(())
    }

    fn stage(&mut self, stage: &str, folder: Option<String>) -> Result<()> {
        self.state.stage = stage.to_string();
        if let Some(folder) = folder {
            self.state.current_folder = Some(folder);
        }
        self.save_progress()?;
        self.emit(true);
        Ok(())
    }

    fn calculate_eta(&self, processed_at_start: i64) -> Option<i64> {
        let total = self.state.total_messages;
        let processed = self.state.processed_messages;
        let remaining = total.saturating_sub(processed);
        if remaining <= 0 {
            return Some(0);
        }
        let elapsed = self.started_processing.elapsed().as_secs_f64().max(0.001);
        let delta = (processed - processed_at_start).max(0) as f64;
        if delta <= 0.0 {
            return None;
        }
        let rate = delta / elapsed;
        (rate > 0.0).then(|| ((remaining as f64 / rate).round() as i64).clamp(1, 86400 * 7))
    }

    fn fail(mut self, error: impl std::fmt::Display) {
        let message = truncate_text(&error.to_string(), 1500);
        let _ = self.conn.execute("ROLLBACK", []);
        // The last durable state is the only safe counter baseline after a
        // failed transaction.
        self.state = self.last_committed.clone();
        self.state.status = "failed".to_string();
        self.state.stage = "failed".to_string();
        self.state.eta_seconds = None;
        self.state.finished_at = Some(now_iso());
        self.state.error = Some(message.clone());
        let _ = self.save_progress();
        let _ = db::log_error(
            &self.conn,
            self.import_id,
            None,
            self.state.current_folder.as_deref(),
            "import",
            None,
            &message,
        );
        self.emit(true);
    }

    fn cancel(mut self) {
        self.state.status = "cancelled".to_string();
        self.state.stage = "cancelled".to_string();
        self.state.eta_seconds = None;
        self.state.finished_at = Some(now_iso());
        self.state.error = None;
        let _ = self.save_progress();
        self.emit(true);
    }

    fn complete(mut self) -> Result<()> {
        self.stage("finalizing", None)?;
        let _ = self
            .conn
            .execute("INSERT INTO emails_fts(emails_fts) VALUES('optimize')", []);
        let _ = self
            .conn
            .execute("INSERT INTO attachments_fts(attachments_fts) VALUES('optimize')", []);
        let _ = self.conn.execute("PRAGMA optimize", []);
        self.state.status = "completed".to_string();
        self.state.stage = "completed".to_string();
        self.state.eta_seconds = Some(0);
        self.state.finished_at = Some(now_iso());
        self.state.current_folder = None;
        self.state.error = None;
        self.save_progress()?;
        self.emit(true);
        Ok(())
    }
}

pub fn run_import(
    import_id: i64,
    settings: Arc<Settings>,
    broker: EventBroker,
    cancel: CancelToken,
) {
    let result = (|| -> Result<()> {
        let conn = db::open_db(&settings.db_path)?;
        let Some(row) = db::get_import(&conn, import_id)? else {
            return Ok(());
        };
        drop(conn);
        if row.status == "completed" || row.status == "cancelled" {
            return Ok(());
        }
        let runner = Runner::new(settings.clone(), broker.clone(), cancel.clone(), import_id, row)?;
        process(runner)
    })();
    if let Err(error) = result {
        let message = format!("Import worker failed unexpectedly: {error:#}");
        tracing::error!("{message}");
        let conn = db::open_db(&settings.db_path).ok();
        if let Some(conn) = conn {
            let now = now_iso();
            let _ = conn.execute(
                "UPDATE imports SET status='failed', stage='failed', error=?1, eta_seconds=NULL,
                    finished_at=?2, updated_at=?2 WHERE id=?3",
                params![truncate_text(&message, 1500), now, import_id],
            );
            let _ = db::log_error(
                &conn,
                import_id,
                None,
                None,
                "import",
                None,
                &message,
            );
            if let Ok(Some(row)) = db::get_import(&conn, import_id) {
                broker.publish("import", row.public_json());
            }
        }
    }
}

fn process(mut runner: Runner) -> Result<()> {
    let source_path = PathBuf::from(&runner.state.source_path);
    if !source_path.is_file() {
        runner.fail(format!(
            "Source file is no longer available: {}",
            source_path.display()
        ));
        return Ok(());
    }
    if let Some(expected) = runner.state.source_size {
        let actual = std::fs::metadata(&source_path)
            .map(|metadata| metadata.len() as i64)
            .unwrap_or(-1);
        if actual != expected {
            runner.fail("The source file changed after this import was created. Start a new import.");
            return Ok(());
        }
    }
    if runner.cancel.load(Ordering::Relaxed) {
        runner.cancel();
        return Ok(());
    }

    runner.state.status = "processing".to_string();
    runner.state.stage = "opening".to_string();
    runner.state.started_at = runner.state.started_at.clone().or_else(|| Some(now_iso()));
    runner.state.finished_at = None;
    runner.state.error = None;
    runner.state.backend = Some("rust".to_string());
    runner.state.eta_seconds = None;
    runner.save_progress()?;
    runner.emit(true);

    let archive = match PstArchive::open(&source_path) {
        Ok(archive) => archive,
        Err(error) => {
            runner.fail(format!("Could not open the selected PST/OST archive. Check that the file is readable and intact. {error}"));
            return Ok(());
        }
    };
    runner.state.backend = Some(format!("rust/{}", archive.format().to_ascii_lowercase()));
    runner.stage("scanning", None)?;

    let total = archive.count_entries(&runner.cancel)?;
    if runner.cancel.load(Ordering::Relaxed) {
        runner.cancel();
        return Ok(());
    }
    if total == 0 {
        runner.state.total_messages = 0;
        runner.complete()?;
        return Ok(());
    }
    runner.state.total_messages = total as i64;

    let checkpoint = db::get_checkpoint(&runner.conn, runner.import_id)?;
    if checkpoint.is_none() && runner.state.processed_messages > 0 {
        // This import started in the previous Python engine. Re-scan safely:
        // unique Message-IDs prevent duplication. Existing search data remains
        // untouched while counters describe this pass.
        runner.state.processed_messages = 0;
        runner.state.emails_created = 0;
        runner.state.duplicates_skipped = 0;
        runner.state.attachments_extracted = 0;
        runner.state.attachments_converted = 0;
        runner.state.errors_skipped = 0;
        db::log_error(
            &runner.conn,
            runner.import_id,
            None,
            None,
            "import",
            None,
            "Rescanning a previous-engine checkpoint. Existing messages will be deduplicated by Message-ID.",
        )?;
    }
    let resume_cursor = checkpoint.as_ref().map(|(folder, entry, _)| (*folder, *entry));
    let processed_at_start = runner.state.processed_messages;
    runner.state.stage = "processing".to_string();
    runner.state.eta_seconds = runner.calculate_eta(processed_at_start);
    runner.save_progress()?;
    runner.emit(true);
    runner.started_processing = Instant::now();

    if processed_at_start >= total as i64 {
        runner.complete()?;
        return Ok(());
    }

    let mut found_resume = resume_cursor.is_none();
    let mut last_cursor: Option<(u32, u32)> = resume_cursor;
    let mut pending_batch: Vec<PreparedItem> = Vec::with_capacity(runner.settings.batch_size.min(512));
    let mut staged_text_bytes: usize = 0;
    let mut batch_started = Instant::now();
    const MAX_BATCH_TEXT_BYTES: usize = 16 * 1024 * 1024;

    for item in archive.entries() {
        if runner.cancel.load(Ordering::Relaxed) {
            break;
        }
        if !found_resume {
            // Skip archived entries until the saved checkpoint, including any
            // listing errors that occurred before it. Re-logging those would
            // inflate counters on every resume.
            if let Ok(entry) = &item {
                if Some((entry.folder_id, entry.id)) == resume_cursor {
                    found_resume = true;
                }
            }
            continue;
        }

        // Prepare each item (PST read + Markdown + slow PDF/Office attachment
        // conversions) completely outside any SQLite write transaction so UI
        // actions like cancel/upload/delete never block on busy_timeout.
        match item {
            Err(error) => {
                pending_batch.push(PreparedItem::ListingError {
                    folder: runner.state.current_folder.clone(),
                    message: format!("Could not list one archive item: {error}"),
                });
            }
            Ok(entry) => {
                let cursor = (entry.folder_id, entry.id);
                let folder = entry.folder.join("/");
                runner.state.current_folder = Some(folder.clone());
                match archive.read_mail(&entry) {
                    Err(error) => {
                        pending_batch.push(PreparedItem::ReadError {
                            cursor,
                            folder,
                            message: format!("Could not read message: {error:#}"),
                        });
                    }
                    Ok(mail) => {
                        let body_markdown = email_body_to_markdown(
                            mail.body_html.as_deref(),
                            mail.body_text.as_deref(),
                            runner.settings.max_body_bytes,
                        );
                        let (message_id, synthetic) = ensure_message_id(&mail, &body_markdown);
                        let already_exists: bool = runner
                            .conn
                            .query_row(
                                "SELECT EXISTS(SELECT 1 FROM emails WHERE message_id = ?1)",
                                params![message_id],
                                |row| row.get(0),
                            )
                            .unwrap_or(false);
                        if already_exists {
                            pending_batch.push(PreparedItem::Duplicate { cursor, message_id });
                        } else {
                            let prepared = prepare_new_message(
                                &runner.settings,
                                mail,
                                body_markdown,
                                message_id,
                                synthetic,
                            );
                            staged_text_bytes = staged_text_bytes
                                .saturating_add(prepared.body_markdown.len())
                                .saturating_add(
                                    prepared
                                        .attachments
                                        .iter()
                                        .map(|a| a.markdown_text.as_deref().map_or(0, str::len))
                                        .sum::<usize>(),
                                );
                            pending_batch.push(PreparedItem::New {
                                cursor,
                                message: Box::new(prepared),
                            });
                        }
                    }
                }
            }
        }

        if pending_batch.len() >= runner.settings.batch_size
            || batch_started.elapsed() >= Duration::from_secs(8)
            || staged_text_bytes >= MAX_BATCH_TEXT_BYTES
        {
            commit_batch(&mut runner, &mut pending_batch, &mut last_cursor, processed_at_start)?;
            staged_text_bytes = 0;
            batch_started = Instant::now();
        }
    }

    if runner.cancel.load(Ordering::Relaxed) {
        if !pending_batch.is_empty() {
            commit_batch(&mut runner, &mut pending_batch, &mut last_cursor, processed_at_start)?;
        }
        runner.cancel();
        return Ok(());
    }

    if !found_resume {
        cleanup_pending_batch(&mut pending_batch);
        runner.fail(
            "The archive no longer contains the saved resume point; it may have changed. Start a new import.",
        );
        return Ok(());
    }

    if !pending_batch.is_empty() {
        commit_batch(&mut runner, &mut pending_batch, &mut last_cursor, processed_at_start)?;
    }

    runner.complete()?;
    Ok(())
}

enum PreparedItem {
    ListingError {
        folder: Option<String>,
        message: String,
    },
    ReadError {
        cursor: (u32, u32),
        folder: String,
        message: String,
    },
    Duplicate {
        cursor: (u32, u32),
        message_id: String,
    },
    New {
        cursor: (u32, u32),
        message: Box<PreparedMessage>,
    },
}

struct PreparedAttachment {
    display_name: String,
    raw_file_name: String,
    markdown_file_name: Option<String>,
    content_type: String,
    size_bytes: i64,
    sha256: String,
    markdown_text: Option<String>,
    conversion_status: &'static str,
    conversion_error: Option<String>,
    is_inline: bool,
}

struct PreparedError {
    scope: &'static str,
    filename: Option<String>,
    message: String,
}

struct PreparedMessage {
    mail: ArchiveMail,
    body_markdown: String,
    message_id: String,
    synthetic: bool,
    staging_dir: Option<PathBuf>,
    attachments: Vec<PreparedAttachment>,
    errors: Vec<PreparedError>,
}

fn cleanup_pending_batch(batch: &mut Vec<PreparedItem>) {
    for item in batch.drain(..) {
        if let PreparedItem::New { message, .. } = item {
            if let Some(dir) = message.staging_dir {
                let _ = std::fs::remove_dir_all(dir);
            }
        }
    }
}

fn prepare_new_message(
    settings: &Settings,
    mail: ArchiveMail,
    body_markdown: String,
    message_id: String,
    synthetic: bool,
) -> PreparedMessage {
    let mut errors: Vec<PreparedError> = mail
        .warnings
        .iter()
        .map(|warning| PreparedError {
            scope: "message",
            filename: None,
            message: warning.clone(),
        })
        .collect();
    let mut attachments: Vec<PreparedAttachment> = Vec::new();
    let mut staging_dir: Option<PathBuf> = None;

    for (index, attachment) in mail.attachments.iter().enumerate() {
        let display_name = sanitize_filename(&attachment.filename, "attachment.bin", 180);
        if attachment.data.len() as u64 > settings.max_attachment_bytes {
            errors.push(PreparedError {
                scope: "attachment",
                filename: Some(display_name.clone()),
                message: format!(
                    "Attachment {display_name} exceeds the configured size limit and was skipped."
                ),
            });
            continue;
        }
        let dir = match &staging_dir {
            Some(dir) => dir.clone(),
            None => {
                let candidate = settings
                    .attachments_dir()
                    .join(format!(".staging-{}", uuid::Uuid::new_v4().simple()));
                if let Err(error) = std::fs::create_dir_all(&candidate) {
                    errors.push(PreparedError {
                        scope: "attachment",
                        filename: Some(display_name),
                        message: format!("Could not create attachment staging directory: {error:#}"),
                    });
                    continue;
                }
                staging_dir = Some(candidate.clone());
                candidate
            }
        };
        let raw_file_name = format!("{:02}-{}", index + 1, display_name);
        let raw_path = dir.join(&raw_file_name);
        if let Err(error) = write_bytes_atomic(&raw_path, &attachment.data) {
            errors.push(PreparedError {
                scope: "attachment",
                filename: Some(display_name),
                message: format!("Could not save attachment: {error:#}"),
            });
            continue;
        }
        let content_type = infer_content_type(&display_name, attachment.content_type.as_deref());
        let conversion = catch_unwind(AssertUnwindSafe(|| {
            markdown::convert_attachment(&raw_path, &display_name, Some(&content_type), settings)
        }))
        .unwrap_or_else(|_| markdown::ConversionResult {
            status: "failed",
            markdown: String::new(),
            error: Some("Attachment conversion panicked.".to_string()),
        });
        let stem = raw_path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or(&display_name);
        let mut markdown_file_name = None;
        if conversion.status == "converted" {
            let md_path = attachment_markdown_path(&raw_path, &sanitize_filename(stem, "attachment", 120));
            match write_markdown_atomic(&md_path, &conversion.markdown) {
                Ok(()) => {
                    markdown_file_name = md_path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .map(ToString::to_string);
                }
                Err(error) => {
                    errors.push(PreparedError {
                        scope: "attachment",
                        filename: Some(display_name.clone()),
                        message: format!("Converted text could not be written: {error:#}"),
                    });
                }
            }
        } else if conversion.status == "failed" {
            errors.push(PreparedError {
                scope: "attachment",
                filename: Some(display_name.clone()),
                message: conversion
                    .error
                    .clone()
                    .unwrap_or_else(|| "Attachment conversion failed.".to_string()),
            });
        }
        let sha256 = {
            let mut hasher = Sha256::new();
            hasher.update(&attachment.data);
            hex::encode(hasher.finalize())
        };
        attachments.push(PreparedAttachment {
            display_name,
            raw_file_name,
            markdown_file_name,
            content_type,
            size_bytes: attachment.data.len() as i64,
            sha256,
            markdown_text: (conversion.status == "converted").then_some(conversion.markdown),
            conversion_status: conversion.status,
            conversion_error: conversion.error,
            is_inline: attachment.is_inline,
        });
    }

    if attachments.is_empty() {
        if let Some(dir) = staging_dir.take() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    PreparedMessage {
        mail,
        body_markdown,
        message_id,
        synthetic,
        staging_dir,
        attachments,
        errors,
    }
}

fn commit_batch(
    runner: &mut Runner,
    pending_batch: &mut Vec<PreparedItem>,
    last_cursor: &mut Option<(u32, u32)>,
    processed_at_start: i64,
) -> Result<()> {
    if pending_batch.is_empty() {
        return Ok(());
    }
    runner.conn.execute("BEGIN IMMEDIATE", [])?;
    let batch_result = (|| -> Result<()> {
        for item in pending_batch.drain(..) {
            match item {
                PreparedItem::ListingError { folder, message } => {
                    db::log_error(
                        &runner.conn,
                        runner.import_id,
                        None,
                        folder.as_deref(),
                        "message",
                        None,
                        &message,
                    )?;
                    runner.state.processed_messages += 1;
                    runner.state.errors_skipped += 1;
                }
                PreparedItem::ReadError { cursor, folder, message } => {
                    *last_cursor = Some(cursor);
                    runner.state.current_folder = Some(folder.clone());
                    db::log_error(
                        &runner.conn,
                        runner.import_id,
                        None,
                        Some(&folder),
                        "message",
                        None,
                        &message,
                    )?;
                    runner.state.processed_messages += 1;
                    runner.state.errors_skipped += 1;
                }
                PreparedItem::Duplicate { cursor, message_id } => {
                    *last_cursor = Some(cursor);
                    runner.conn.execute(
                        "INSERT INTO email_archives (import_id, email_id)
                         SELECT ?1, id FROM emails WHERE message_id = ?2
                         ON CONFLICT(import_id, email_id) DO NOTHING",
                        params![runner.import_id, message_id],
                    )?;
                    runner.state.duplicates_skipped += 1;
                    runner.state.processed_messages += 1;
                }
                PreparedItem::New { cursor, message } => {
                    *last_cursor = Some(cursor);
                    let folder = message.mail.folder.clone();
                    runner.state.current_folder = Some(folder.clone());
                    let before_created = runner.state.emails_created;
                    let before_duplicates = runner.state.duplicates_skipped;
                    let before_extracted = runner.state.attachments_extracted;
                    let before_converted = runner.state.attachments_converted;
                    let before_errors = runner.state.errors_skipped;

                    runner.conn.execute("SAVEPOINT message_attempt", [])?;
                    let outcome =
                        commit_prepared_message(&runner.conn, &runner.settings, runner.import_id, *message);
                    match outcome {
                        Ok(counts) => {
                            let _ = runner.conn.execute("RELEASE message_attempt", []);
                            runner.state.emails_created += counts.created;
                            runner.state.duplicates_skipped += counts.duplicates;
                            runner.state.attachments_extracted += counts.extracted;
                            runner.state.attachments_converted += counts.converted;
                            runner.state.errors_skipped += counts.errors;
                        }
                        Err(error) => {
                            let _ = runner.conn.execute("ROLLBACK TO message_attempt", []);
                            let _ = runner.conn.execute("RELEASE message_attempt", []);
                            let msg = format!("Could not import message: {error:#}");
                            db::log_error(
                                &runner.conn,
                                runner.import_id,
                                None,
                                Some(&folder),
                                "message",
                                None,
                                &msg,
                            )?;
                            runner.state.emails_created = before_created;
                            runner.state.duplicates_skipped = before_duplicates;
                            runner.state.attachments_extracted = before_extracted;
                            runner.state.attachments_converted = before_converted;
                            runner.state.errors_skipped = before_errors + 1;
                        }
                    }
                    runner.state.processed_messages += 1;
                }
            }
            runner.state.eta_seconds = runner.calculate_eta(processed_at_start);
        }

        runner.state.updated_at = now_iso();
        runner.save_progress()?;
        if let Some((folder, entry)) = *last_cursor {
            db::set_checkpoint(
                &runner.conn,
                runner.import_id,
                folder,
                entry,
                runner.state.processed_messages,
            )?;
        }
        runner.conn.execute("COMMIT", [])?;
        Ok(())
    })();

    if let Err(error) = batch_result {
        let _ = runner.conn.execute("ROLLBACK", []);
        cleanup_pending_batch(pending_batch);
        return Err(error);
    }

    runner.last_committed = runner.state.clone();
    runner.emit(true);
    Ok(())
}

fn move_staging_dir(staging: &PathBuf, target: &PathBuf) -> Result<()> {
    if target.exists() {
        let _ = std::fs::remove_dir_all(target);
    }
    if std::fs::rename(staging, target).is_ok() {
        return Ok(());
    }
    // Fallback if Windows antivirus temporarily holds a directory handle.
    std::fs::create_dir_all(target)?;
    for entry in std::fs::read_dir(staging)? {
        let entry = entry?;
        let dest = target.join(entry.file_name());
        std::fs::copy(entry.path(), &dest)?;
    }
    let _ = std::fs::remove_dir_all(staging);
    Ok(())
}

#[derive(Default)]
struct PersistCounts {
    created: i64,
    duplicates: i64,
    extracted: i64,
    converted: i64,
    errors: i64,
}

fn ensure_message_id(mail: &ArchiveMail, body_markdown: &str) -> (String, bool) {
    if let Some(raw) = &mail.message_id {
        if let Some(start) = raw.find('<') {
            if let Some(end) = raw[start..].find('>') {
                let id = &raw[start..start + end + 1];
                if !id.trim_matches(['<', '>']).is_empty() {
                    return (truncate_text(id, 998), false);
                }
            }
        }
        let cleaned = raw.trim();
        if !cleaned.is_empty() {
            return (truncate_text(cleaned, 998), false);
        }
    }
    let mut hasher = Sha256::new();
    hasher.update(mail.folder.as_bytes());
    hasher.update([0x1f]);
    hasher.update(mail.date_utc.as_deref().unwrap_or("").as_bytes());
    hasher.update([0x1f]);
    hasher.update(mail.subject.as_bytes());
    hasher.update([0x1f]);
    hasher.update(mail.sender_name.as_bytes());
    hasher.update([0x1f]);
    hasher.update(mail.sender_address.as_bytes());
    hasher.update([0x1f]);
    hasher.update(mail.recipients_to.join("\x1e").as_bytes());
    hasher.update([0x1f]);
    hasher.update(mail.recipients_cc.join("\x1e").as_bytes());
    hasher.update([0x1f]);
    hasher.update(body_markdown.as_bytes());
    (format!("<{}@local.pst2md>", hex::encode(hasher.finalize())), true)
}

#[cfg(test)]
fn persist_email(
    conn: &Connection,
    settings: &Settings,
    import_id: i64,
    mail: &ArchiveMail,
) -> Result<PersistCounts> {
    let body_markdown = email_body_to_markdown(
        mail.body_html.as_deref(),
        mail.body_text.as_deref(),
        settings.max_body_bytes,
    );
    let (message_id, synthetic) = ensure_message_id(mail, &body_markdown);
    let prepared = prepare_new_message(
        settings,
        ArchiveMail {
            node_id: mail.node_id,
            folder_id: mail.folder_id,
            folder: mail.folder.clone(),
            subject: mail.subject.clone(),
            sender_name: mail.sender_name.clone(),
            sender_address: mail.sender_address.clone(),
            recipients_to: mail.recipients_to.clone(),
            recipients_cc: mail.recipients_cc.clone(),
            date_utc: mail.date_utc.clone(),
            message_id: mail.message_id.clone(),
            body_html: mail.body_html.clone(),
            body_text: mail.body_text.clone(),
            attachments: mail.attachments.clone(),
            raw_size: mail.raw_size,
            warnings: mail.warnings.clone(),
        },
        body_markdown,
        message_id,
        synthetic,
    );
    commit_prepared_message(conn, settings, import_id, prepared)
}

fn commit_prepared_message(
    conn: &Connection,
    settings: &Settings,
    import_id: i64,
    prepared: PreparedMessage,
) -> Result<PersistCounts> {
    let mut counts = PersistCounts::default();
    let PreparedMessage {
        mail,
        body_markdown,
        message_id,
        synthetic,
        mut staging_dir,
        attachments,
        errors,
    } = prepared;

    let recipients_to = serde_json::to_string(&mail.recipients_to)?;
    let recipients_cc = serde_json::to_string(&mail.recipients_cc)?;
    let now = now_iso();
    let inserted = conn.execute(
        "INSERT OR IGNORE INTO emails
            (import_id, message_id, synthetic_message_id, subject, sender_name, sender_address,
             recipients_to, recipients_cc, recipients_bcc, date_utc, folder, body_markdown,
             markdown_path, has_attachments, attachment_count, raw_size, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, '[]', ?9, ?10, ?11, NULL, 0, 0, ?12, ?13)",
        params![
            import_id,
            message_id,
            synthetic as i64,
            mail.subject,
            mail.sender_name,
            mail.sender_address,
            recipients_to,
            recipients_cc,
            mail.date_utc,
            mail.folder,
            body_markdown,
            mail.raw_size,
            now
        ],
    )?;
    if inserted == 0 {
        if let Some(dir) = staging_dir.take() {
            let _ = std::fs::remove_dir_all(dir);
        }
        conn.execute(
            "INSERT INTO email_archives (import_id, email_id)
             SELECT ?1, id FROM emails WHERE message_id = ?2
             ON CONFLICT(import_id, email_id) DO NOTHING",
            params![import_id, message_id],
        )?;
        counts.duplicates = 1;
        return Ok(counts);
    }
    let email_id = conn.last_insert_rowid();
    counts.created = 1;

    let final_att_dir = settings.attachments_dir().join(email_id.to_string());
    let result = (|| -> Result<PersistCounts> {
        let recipients_all = [mail.recipients_to.join(" "), mail.recipients_cc.join(" ")].join(" ");
        conn.execute(
            "INSERT INTO emails_fts (email_id, subject, sender, recipients, folder, body)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                email_id,
                mail.subject,
                format!("{} {}", mail.sender_name, mail.sender_address),
                recipients_all,
                mail.folder,
                body_markdown
            ],
        )?;

        for err in &errors {
            db::log_error(
                conn,
                import_id,
                Some(&message_id),
                Some(&mail.folder),
                err.scope,
                err.filename.as_deref(),
                &err.message,
            )?;
            counts.errors += 1;
        }

        if let Some(dir) = staging_dir.take() {
            move_staging_dir(&dir, &final_att_dir)?;
        }

        let mut export_attachments: Vec<ExportAttachment> = Vec::new();
        for attachment in attachments {
            let raw_path = final_att_dir.join(&attachment.raw_file_name);
            let markdown_path = attachment
                .markdown_file_name
                .as_ref()
                .map(|name| final_att_dir.join(name));
            conn.execute(
                "INSERT INTO attachments
                    (email_id, filename, content_type, size_bytes, sha256, raw_path, markdown_path,
                     markdown_text, conversion_status, conversion_error, is_inline, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                params![
                    email_id,
                    attachment.display_name,
                    attachment.content_type,
                    attachment.size_bytes,
                    attachment.sha256,
                    raw_path.to_string_lossy(),
                    markdown_path.as_ref().map(|path| path.to_string_lossy().to_string()),
                    attachment.markdown_text,
                    attachment.conversion_status,
                    attachment.conversion_error,
                    attachment.is_inline as i64,
                    now_iso()
                ],
            )?;
            let attachment_id = conn.last_insert_rowid();
            conn.execute(
                "INSERT INTO attachments_fts (attachment_id, email_id, filename, content)
                 VALUES (?1, ?2, ?3, ?4)",
                params![
                    attachment_id,
                    email_id,
                    attachment.display_name,
                    attachment.markdown_text.as_deref().unwrap_or("")
                ],
            )?;
            counts.extracted += 1;
            if attachment.conversion_status == "converted" {
                counts.converted += 1;
            }
            export_attachments.push(ExportAttachment {
                filename: attachment.display_name,
                content_type: Some(attachment.content_type),
                size_bytes: attachment.size_bytes,
                raw_path: Some(raw_path),
                markdown_path,
                conversion_status: attachment.conversion_status.to_string(),
            });
        }

        let export_email = ExportEmail {
            message_id: message_id.clone(),
            subject: mail.subject.clone(),
            sender_name: mail.sender_name.clone(),
            sender_address: mail.sender_address.clone(),
            recipients_to: mail.recipients_to.clone(),
            recipients_cc: mail.recipients_cc.clone(),
            date_utc: mail.date_utc.clone(),
            folder: mail.folder.clone(),
            body_markdown: body_markdown.clone(),
        };
        let markdown_path = markdown_export_path(
            &settings.exports_dir(),
            &mail.folder,
            mail.date_utc.as_deref(),
            &mail.subject,
            email_id,
        );
        match build_export_markdown(&export_email, &export_attachments, &markdown_path)
            .and_then(|text| write_markdown_atomic(&markdown_path, &text).map(|_| text))
        {
            Ok(_) => {
                conn.execute(
                    "UPDATE emails SET markdown_path=?1 WHERE id=?2",
                    params![markdown_path.to_string_lossy(), email_id],
                )?;
            }
            Err(error) => {
                db::log_error(
                    conn,
                    import_id,
                    Some(&message_id),
                    Some(&mail.folder),
                    "message",
                    None,
                    &format!("Markdown export failed: {error:#}"),
                )?;
                counts.errors += 1;
            }
        }
        conn.execute(
            "UPDATE emails SET has_attachments=?1, attachment_count=?2 WHERE id=?3",
            params![
                (!export_attachments.is_empty()) as i64,
                export_attachments.len() as i64,
                email_id
            ],
        )?;
        Ok(counts)
    })();

    if result.is_err() {
        if let Some(dir) = staging_dir {
            let _ = std::fs::remove_dir_all(dir);
        }
        if final_att_dir.exists() {
            let _ = std::fs::remove_dir_all(&final_att_dir);
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Cli;
    use crate::search::{SearchError, SearchParams, archive_summaries, search_emails};
    use clap::Parser;

    #[test]
    fn duplicate_mail_is_searchable_in_every_source_archive() {
        let temp = tempfile::tempdir().unwrap();
        let database = temp.path().join("library.db");
        let cli = Cli::parse_from([
            "pst2md",
            "--data-dir",
            temp.path().to_str().unwrap(),
            "--db-path",
            database.to_str().unwrap(),
        ]);
        let settings = Settings::from_cli(cli).unwrap();
        settings.ensure_directories().unwrap();
        db::init_db(&database).unwrap();
        let conn = db::open_db(&database).unwrap();
        let first = db::insert_import(&conn, "first.pst", "first.pst", "local", None, None, &[]).unwrap();
        let second = db::insert_import(&conn, "second.pst", "second.pst", "local", None, None, &[]).unwrap();
        let mail = ArchiveMail {
            message_id: Some("<shared@example.test>".to_string()),
            subject: "C++ and well-being".to_string(),
            date_utc: Some("2026-01-03T23:59:59Z".to_string()),
            ..ArchiveMail::default()
        };
        assert_eq!(persist_email(&conn, &settings, first.id, &mail).unwrap().created, 1);
        for _ in 0..2 {
            assert_eq!(persist_email(&conn, &settings, second.id, &mail).unwrap().duplicates, 1);
        }

        let mut query = SearchParams {
            query: Some("C++ well-being".to_string()),
            literal: true,
            sender: None,
            folder: None,
            archive_id: None,
            date_from: Some("2026-01-03".to_string()),
            date_to: Some("2026-01-03".to_string()),
            has_attachments: None,
            page: 1,
            per_page: 25,
        };
        for archive in [None, Some(first.id), Some(second.id)] {
            query.archive_id = archive;
            let result = search_emails(&conn, query.clone()).unwrap();
            assert_eq!(result["total"], 1);
            assert!(!result["results"][0]["matches"].as_array().unwrap().is_empty());
        }
        for archive in archive_summaries(&conn, 10).unwrap() {
            assert_eq!(archive["email_count"], 1);
        }
        query.date_to = Some("2026-01-02".to_string());
        assert!(matches!(search_emails(&conn, query), Err(SearchError::BadRequest(_))));
    }
}
