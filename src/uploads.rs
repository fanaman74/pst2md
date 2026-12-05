use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::body::Body;
use futures_util::StreamExt;
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use thiserror::Error;
use tokio::io::AsyncWriteExt;
use tokio::sync::Mutex as AsyncMutex;

use crate::config::Settings;
use crate::db::{self, ImportRow, UploadRow};
use crate::utils::{format_bytes, now_iso, sanitize_filename};

#[derive(Debug, Error)]
#[error("{message}")]
pub struct UploadError {
    pub status: u16,
    pub message: String,
    pub details: Option<Value>,
}

impl UploadError {
    fn new(status: u16, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
            details: None,
        }
    }

    fn with_details(mut self, details: Value) -> Self {
        self.details = Some(details);
        self
    }
}

#[derive(Clone)]
pub struct UploadService {
    settings: Arc<Settings>,
    locks: Arc<AsyncMutex<HashMap<String, Arc<AsyncMutex<()>>>>>,
}

pub struct CompleteUpload {
    pub import: ImportRow,
    pub upload: UploadRow,
    pub already_completed: bool,
}

impl UploadService {
    pub fn new(settings: Arc<Settings>) -> Self {
        Self {
            settings,
            locks: Arc::new(AsyncMutex::new(HashMap::new())),
        }
    }

    async fn lock_for(&self, upload_id: &str) -> Arc<AsyncMutex<()>> {
        let mut locks = self.locks.lock().await;
        locks
            .entry(upload_id.to_string())
            .or_insert_with(|| Arc::new(AsyncMutex::new(())))
            .clone()
    }

    async fn release_lock_entry(&self, upload_id: &str, lock: &Arc<AsyncMutex<()>>) {
        let mut locks = self.locks.lock().await;
        if let Some(existing) = locks.get(upload_id) {
            if Arc::ptr_eq(existing, lock) && Arc::strong_count(existing) <= 2 {
                locks.remove(upload_id);
            }
        }
    }

    fn validate_id(upload_id: &str) -> Result<(), UploadError> {
        if upload_id.len() == 32 && upload_id.bytes().all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()) {
            Ok(())
        } else {
            Err(UploadError::new(404, "Upload session not found."))
        }
    }

    fn directory(&self, upload_id: &str) -> PathBuf {
        self.settings.uploads_dir().join(upload_id)
    }

    fn chunks_dir(&self, upload_id: &str) -> PathBuf {
        self.directory(upload_id).join("chunks")
    }

    fn chunk_path(&self, upload_id: &str, index: u64) -> PathBuf {
        self.chunks_dir(upload_id)
            .join(format!("{index:08}.chunk"))
    }

    fn total_chunks(row: &UploadRow) -> u64 {
        let total = row.total_size.max(0) as u64;
        let chunk = row.chunk_size.max(1) as u64;
        total.div_ceil(chunk)
    }

    fn expected_chunk_size(row: &UploadRow, index: u64) -> u64 {
        let total = row.total_size.max(0) as u64;
        let chunk = row.chunk_size.max(1) as u64;
        let total_chunks = total.div_ceil(chunk);
        if index + 1 == total_chunks {
            total.saturating_sub(chunk.saturating_mul(total_chunks.saturating_sub(1)))
        } else {
            chunk
        }
    }

    fn received(&self, row: &UploadRow) -> Vec<u64> {
        let total_chunks = Self::total_chunks(row);
        let mut received = Vec::new();
        for index in 0..total_chunks {
            let path = self.chunk_path(&row.id, index);
            if let Ok(metadata) = std::fs::metadata(path) {
                if metadata.len() == Self::expected_chunk_size(row, index) {
                    received.push(index);
                }
            }
        }
        received
    }

    fn public(&self, row: &UploadRow, resumed: bool) -> Value {
        let total_chunks = Self::total_chunks(row);
        let (received, missing) = if row.status == "completed" {
            ((0..total_chunks).collect::<Vec<_>>(), Vec::new())
        } else {
            let received = self.received(row);
            let received_set: std::collections::HashSet<u64> = received.iter().copied().collect();
            let missing = (0..total_chunks)
                .filter(|index| !received_set.contains(index))
                .collect::<Vec<_>>();
            (received, missing)
        };
        let bytes_received = if row.status == "completed" {
            row.total_size.max(0) as u64
        } else {
            received
                .iter()
                .map(|index| Self::expected_chunk_size(row, *index))
                .sum()
        };
        json!({
            "upload_id": row.id,
            "filename": row.filename,
            "total_size": row.total_size,
            "chunk_size": row.chunk_size,
            "tags": row.tags,
            "total_chunks": total_chunks,
            "received_chunks": received,
            "missing_chunks": missing,
            "bytes_received": bytes_received,
            "next_missing": missing.first().copied(),
            "status": row.status,
            "import_id": row.import_id,
            "resumed": resumed,
        })
    }

    pub fn init_upload(
        &self,
        filename: &str,
        total_size: i64,
        tags: Option<&[String]>,
    ) -> Result<Value, UploadError> {
        let normalized_name = filename.replace('\\', "/");
        let raw_name = Path::new(&normalized_name)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("")
            .trim();
        let safe_name = sanitize_filename(raw_name, "archive.pst", 180);
        let suffix = Path::new(&safe_name)
            .extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if suffix != "pst" && suffix != "ost" {
            return Err(UploadError::new(
                400,
                "Only .pst and .ost archives are supported.",
            ));
        }
        if total_size <= 0 {
            return Err(UploadError::new(400, "The archive is empty."));
        }
        if total_size as u64 > self.settings.max_pst_bytes {
            return Err(UploadError::new(
                413,
                format!(
                    "Archive is larger than the {} limit.",
                    format_bytes(self.settings.max_pst_bytes)
                ),
            ));
        }
        if self.settings.chunk_size == 0 {
            return Err(UploadError::new(500, "Invalid server chunk configuration."));
        }
        let mut conn = db::open_db(&self.settings.db_path)
            .map_err(|error| UploadError::new(500, error.to_string()))?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|error| UploadError::new(500, error.to_string()))?;
        let existing = tx
            .query_row(
                "SELECT * FROM uploads WHERE status='pending' AND filename=?1 AND total_size=?2
                    AND chunk_size=?3 ORDER BY created_at DESC LIMIT 1",
                params![safe_name, total_size, self.settings.chunk_size as i64],
                UploadRow::from_row,
            )
            .optional()
            .map_err(|error| UploadError::new(500, error.to_string()))?;
        let (upload_id, resumed) = if let Some(row) = existing {
            if let Some(tags) = tags.filter(|tags| *tags != row.tags.as_slice()) {
                tx.execute(
                    "UPDATE uploads SET tags=?1, updated_at=?2 WHERE id=?3",
                    params![json!(tags).to_string(), now_iso(), row.id],
                )
                .map_err(|error| UploadError::new(500, error.to_string()))?;
            }
            (row.id, true)
        } else {
            let upload_id = uuid::Uuid::new_v4().simple().to_string();
            let now = now_iso();
            tx.execute(
                "INSERT INTO uploads (id, filename, total_size, chunk_size, tags, status, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'pending', ?6, ?6)",
                params![upload_id, safe_name, total_size, self.settings.chunk_size as i64,
                    json!(tags.unwrap_or_default()).to_string(), now],
            )
            .map_err(|error| UploadError::new(500, error.to_string()))?;
            (upload_id, false)
        };
        let row = db::get_upload(&tx, &upload_id)
            .map_err(|error| UploadError::new(500, error.to_string()))?
            .ok_or_else(|| UploadError::new(500, "Could not create the upload session."))?;
        tx.commit()
            .map_err(|error| UploadError::new(500, error.to_string()))?;
        std::fs::create_dir_all(self.chunks_dir(&upload_id))
            .map_err(|error| UploadError::new(500, format!("Could not create upload directory: {error}")))?;
        Ok(self.public(&row, resumed))
    }

    pub fn public_upload(&self, row: &UploadRow, resumed: bool) -> Value {
        self.public(row, resumed)
    }

    pub fn get_upload(&self, upload_id: &str) -> Result<Value, UploadError> {
        Self::validate_id(upload_id)?;
        let conn = db::open_db(&self.settings.db_path)
            .map_err(|error| UploadError::new(500, error.to_string()))?;
        let row = db::get_upload(&conn, upload_id)
            .map_err(|error| UploadError::new(500, error.to_string()))?
            .ok_or_else(|| UploadError::new(404, "Upload session not found."))?;
        Ok(self.public(&row, false))
    }

    pub async fn save_chunk(
        &self,
        upload_id: &str,
        index: i64,
        body: Body,
        content_length: Option<u64>,
        declared_sha256: Option<String>,
    ) -> Result<Value, UploadError> {
        Self::validate_id(upload_id)?;
        if index < 0 {
            return Err(UploadError::new(400, "Chunk index cannot be negative."));
        }
        let index = index as u64;
        let lock = self.lock_for(upload_id).await;
        let _guard = lock.lock().await;
        let db_path = self.settings.db_path.clone();
        let upload_id_owned = upload_id.to_string();
        let row = tokio::task::spawn_blocking(move || -> Result<UploadRow, UploadError> {
            let conn = db::open_db(&db_path)
                .map_err(|error| UploadError::new(500, error.to_string()))?;
            db::get_upload(&conn, &upload_id_owned)
                .map_err(|error| UploadError::new(500, error.to_string()))?
                .ok_or_else(|| UploadError::new(404, "Upload session not found."))
        })
        .await
        .map_err(|error| UploadError::new(500, format!("Could not read upload session: {error}")))??;
        if row.status != "pending" {
            return Err(UploadError::new(409, "This upload is already complete."));
        }
        let total_chunks = Self::total_chunks(&row);
        if index >= total_chunks {
            return Err(UploadError::new(
                400,
                format!("Chunk index must be between 0 and {}.", total_chunks.saturating_sub(1)),
            ));
        }
        let expected = Self::expected_chunk_size(&row, index);
        if let Some(declared) = content_length {
            if declared > expected {
                return Err(UploadError::new(
                    413,
                    format!("Chunk {index} exceeds the expected {expected} bytes."),
                ));
            }
            if declared != expected {
                return Err(UploadError::new(
                    400,
                    format!(
                        "Chunk {index} must be exactly {expected} bytes (received Content-Length {declared})."
                    ),
                ));
            }
        }
        let directory = self.chunks_dir(upload_id);
        tokio::fs::create_dir_all(&directory)
            .await
            .map_err(|error| UploadError::new(500, format!("Could not create chunk directory: {error}")))?;
        let final_path = self.chunk_path(upload_id, index);
        let temp_path = directory.join(format!(".{index:08}.{}.tmp", uuid::Uuid::new_v4().simple()));
        let write_result: Result<(), UploadError> = async {
            let mut file = tokio::fs::File::create(&temp_path)
                .await
                .map_err(|error| UploadError::new(500, format!("Could not write chunk: {error}")))?;
            let mut received = 0u64;
            let mut hasher = Sha256::new();
            let mut stream = body.into_data_stream();
            while let Some(piece) = stream.next().await {
                let piece = piece.map_err(|error| UploadError::new(400, format!("Chunk upload was interrupted: {error}")))?;
                if piece.is_empty() {
                    continue;
                }
                received = received.saturating_add(piece.len() as u64);
                if received > expected {
                    return Err(UploadError::new(
                        413,
                        format!("Chunk {index} exceeded the expected {expected} bytes."),
                    ));
                }
                hasher.update(&piece);
                file.write_all(&piece)
                    .await
                    .map_err(|error| UploadError::new(500, format!("Could not write chunk: {error}")))?;
            }
            file.flush()
                .await
                .map_err(|error| UploadError::new(500, format!("Could not flush chunk: {error}")))?;
            file.sync_all()
                .await
                .map_err(|error| UploadError::new(500, format!("Could not sync chunk: {error}")))?;
            drop(file);
            if received != expected {
                return Err(UploadError::new(
                    400,
                    format!("Chunk {index} was incomplete: expected {expected} bytes, got {received}."),
                ));
            }
            let actual = hex::encode(hasher.finalize());
            if let Some(declared) = declared_sha256 {
                if !declared.trim().is_empty() && !declared.eq_ignore_ascii_case(&actual) {
                    return Err(UploadError::new(
                        422,
                        "Chunk checksum did not match X-Chunk-SHA256.",
                    ));
                }
            }
            if tokio::fs::try_exists(&final_path).await.unwrap_or(false) {
                let _ = tokio::fs::remove_file(&final_path).await;
            }
            tokio::fs::rename(&temp_path, &final_path)
                .await
                .map_err(|error| UploadError::new(500, format!("Could not finalize chunk: {error}")))?;
            Ok(())
        }
        .await;
        if let Err(error) = write_result {
            let _ = tokio::fs::remove_file(&temp_path).await;
            return Err(error);
        }
        let service = self.clone();
        let upload_id_owned = upload_id.to_string();
        let mut payload = tokio::task::spawn_blocking(move || -> Result<Value, UploadError> {
            let conn = db::open_db(&service.settings.db_path)
                .map_err(|error| UploadError::new(500, error.to_string()))?;
            conn.execute(
                "UPDATE uploads SET updated_at=?1 WHERE id=?2",
                params![now_iso(), upload_id_owned],
            )
            .map_err(|error| UploadError::new(500, error.to_string()))?;
            Ok(service.public(&row, false))
        })
        .await
        .map_err(|error| UploadError::new(500, format!("Could not update upload progress: {error}")))??;
        payload["received_chunk"] = json!(index);
        Ok(payload)
    }

    pub async fn complete(&self, upload_id: &str) -> Result<CompleteUpload, UploadError> {
        Self::validate_id(upload_id)?;
        let lock = self.lock_for(upload_id).await;
        let result = {
            let _guard = lock.lock().await;
            let settings = self.settings.clone();
            let id = upload_id.to_string();
            tokio::task::spawn_blocking(move || complete_sync(settings, &id))
                .await
                .map_err(|error| UploadError::new(500, format!("Upload assembly failed: {error}")))?
        };
        if result.is_ok() {
            self.release_lock_entry(upload_id, &lock).await;
        }
        result
    }

    pub async fn abandon(&self, upload_id: &str) -> Result<(), UploadError> {
        Self::validate_id(upload_id)?;
        let lock = self.lock_for(upload_id).await;
        let result = {
            let _guard = lock.lock().await;
            let db_path = self.settings.db_path.clone();
            let directory = self.directory(upload_id);
            let id = upload_id.to_string();
            tokio::task::spawn_blocking(move || -> Result<(), UploadError> {
                let conn = db::open_db(&db_path)
                    .map_err(|error| UploadError::new(500, error.to_string()))?;
                let row = db::get_upload(&conn, &id)
                    .map_err(|error| UploadError::new(500, error.to_string()))?
                    .ok_or_else(|| UploadError::new(404, "Upload session not found."))?;
                if row.status == "completed" {
                    return Err(UploadError::new(409, "Completed uploads cannot be abandoned."));
                }
                conn.execute("DELETE FROM uploads WHERE id=?1", params![id])
                    .map_err(|error| UploadError::new(500, error.to_string()))?;
                let _ = std::fs::remove_dir_all(directory);
                Ok(())
            })
            .await
            .map_err(|error| UploadError::new(500, format!("Could not abandon upload: {error}")))?
        };
        if result.is_ok() {
            self.release_lock_entry(upload_id, &lock).await;
        }
        result
    }
}

fn complete_sync(settings: Arc<Settings>, upload_id: &str) -> Result<CompleteUpload, UploadError> {
    let conn = db::open_db(&settings.db_path)
        .map_err(|error| UploadError::new(500, error.to_string()))?;
    let row = db::get_upload(&conn, upload_id)
        .map_err(|error| UploadError::new(500, error.to_string()))?
        .ok_or_else(|| UploadError::new(404, "Upload session not found."))?;
    if row.status == "completed" {
        let import = row
            .import_id
            .and_then(|id| db::get_import(&conn, id).ok().flatten())
            .ok_or_else(|| UploadError::new(500, "Upload is marked complete but its import is missing."))?;
        return Ok(CompleteUpload {
            import,
            upload: row,
            already_completed: true,
        });
    }
    if row.status != "pending" {
        return Err(UploadError::new(409, "Upload is not in a completable state."));
    }
    let total_chunks = UploadService::total_chunks(&row);
    let chunks_dir = settings.uploads_dir().join(upload_id).join("chunks");
    let mut missing = Vec::new();
    for index in 0..total_chunks {
        let path = chunks_dir.join(format!("{index:08}.chunk"));
        let expected = UploadService::expected_chunk_size(&row, index);
        let actual = std::fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0);
        if actual != expected {
            missing.push(index);
        }
    }
    if !missing.is_empty() {
        return Err(UploadError::new(
            409,
            format!(
                "Upload is missing {} chunk(s). Resume the upload and retry.",
                missing.len()
            ),
        )
        .with_details(json!({"missing_chunks": missing})));
    }
    std::fs::create_dir_all(settings.sources_dir())
        .map_err(|error| UploadError::new(500, format!("Could not create sources directory: {error}")))?;
    let suffix = Path::new(&row.filename)
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or("pst")
        .to_ascii_lowercase();
    let final_path = settings.sources_dir().join(format!("{upload_id}.{suffix}"));
    let temp_path = settings
        .sources_dir()
        .join(format!("{upload_id}.{suffix}.assembling"));
    let assembly: Result<String, UploadError> = (|| {
        let mut output = std::fs::File::create(&temp_path)
            .map_err(|error| UploadError::new(500, format!("Could not assemble the upload: {error}")))?;
        let mut hasher = Sha256::new();
        let mut buffer = vec![0u8; 256 * 1024];
        let mut written = 0u64;
        for index in 0..total_chunks {
            let chunk_path = chunks_dir.join(format!("{index:08}.chunk"));
            let mut chunk = std::fs::File::open(&chunk_path)
                .map_err(|error| UploadError::new(500, format!("Could not read chunk {index}: {error}")))?;
            loop {
                let read = chunk
                    .read(&mut buffer)
                    .map_err(|error| UploadError::new(500, format!("Could not read chunk {index}: {error}")))?;
                if read == 0 {
                    break;
                }
                output
                    .write_all(&buffer[..read])
                    .map_err(|error| UploadError::new(500, format!("Could not assemble chunk {index}: {error}")))?;
                hasher.update(&buffer[..read]);
                written = written.saturating_add(read as u64);
            }
        }
        output
            .sync_all()
            .map_err(|error| UploadError::new(500, format!("Could not sync assembled upload: {error}")))?;
        drop(output);
        if written != row.total_size.max(0) as u64 {
            return Err(UploadError::new(
                500,
                "Assembled upload size did not match the declared size.",
            ));
        }
        if !crate::archive::has_archive_signature(&temp_path)
            .map_err(|error| UploadError::new(500, format!("Could not verify the assembled archive: {error}")))?
        {
            return Err(UploadError::new(
                422,
                "The uploaded file is not a PST or OST archive. Choose an Outlook data file.",
            ));
        }
        if final_path.exists() {
            std::fs::remove_file(&final_path)
                .map_err(|error| UploadError::new(500, format!("Could not replace the assembled archive: {error}")))?;
        }
        std::fs::rename(&temp_path, &final_path)
            .map_err(|error| UploadError::new(500, format!("Could not finalize the assembled archive: {error}")))?;
        Ok(hex::encode(hasher.finalize()))
    })();
    let sha256 = match assembly {
        Ok(sha256) => sha256,
        Err(error) => {
            let _ = std::fs::remove_file(&temp_path);
            return Err(error);
        }
    };
    let now = now_iso();
    let result: Result<(i64, UploadRow), UploadError> = (|| {
        let conn = db::open_db(&settings.db_path)
            .map_err(|error| UploadError::new(500, error.to_string()))?;
        let tx = conn
            .unchecked_transaction()
            .map_err(|error| UploadError::new(500, error.to_string()))?;
        tx.execute(
            "INSERT INTO imports (source_name, source_path, source_kind, source_size, sha256, tags,
                status, stage, created_at, updated_at)
             SELECT filename, ?1, 'upload', total_size, ?2, tags, 'queued', 'queued', ?3, ?3
             FROM uploads WHERE id=?4",
            params![
                final_path.to_string_lossy(),
                sha256,
                now,
                upload_id,
            ],
        )
        .map_err(|error| UploadError::new(500, error.to_string()))?;
        let import_id = tx.last_insert_rowid();
        tx.execute(
            "UPDATE uploads SET status='completed', import_id=?1, completed_at=?2, updated_at=?2
             WHERE id=?3",
            params![import_id, now, upload_id],
        )
        .map_err(|error| UploadError::new(500, error.to_string()))?;
        tx.commit()
            .map_err(|error| UploadError::new(500, error.to_string()))?;
        let import_id = import_id;
        let updated_upload = db::get_upload(&conn, upload_id)
            .map_err(|error| UploadError::new(500, error.to_string()))?
            .ok_or_else(|| UploadError::new(500, "Upload disappeared after completion."))?;
        Ok((import_id, updated_upload))
    })();
    let (import_id, updated_upload) = match result {
        Ok(result) => result,
        Err(error) => {
            let _ = std::fs::remove_file(&final_path);
            return Err(error);
        }
    };
    let _ = std::fs::remove_dir_all(settings.uploads_dir().join(upload_id).join("chunks"));
    let conn = db::open_db(&settings.db_path)
        .map_err(|error| UploadError::new(500, error.to_string()))?;
    let import = db::get_import(&conn, import_id)
        .map_err(|error| UploadError::new(500, error.to_string()))?
        .ok_or_else(|| UploadError::new(500, "Import disappeared after upload completion."))?;
    Ok(CompleteUpload {
        import,
        upload: updated_upload,
        already_completed: false,
    })
}
