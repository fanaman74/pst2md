use std::collections::HashSet;
use std::convert::Infallible;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::{Path as AxumPath, Query, Request, State};
use axum::http::header::{
    CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_TYPE, HeaderValue,
};
use axum::http::{Method, StatusCode, Uri};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use rust_embed::Embed;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::broadcast;
use tokio_util::io::ReaderStream;

use crate::config::Settings;
use crate::db;
use crate::events::EventBroker;
use crate::jobs::{JobError, JobManager};
use crate::relocate;
use crate::search::{self, SearchError, SearchParams};
use crate::startup;
use crate::uploads::{UploadError, UploadService};
use crate::utils::{path_within, sanitize_filename};

#[derive(Clone)]
pub struct AppState {
    pub settings: Arc<Settings>,
    pub pool: db::ReadPool,
    pub broker: EventBroker,
    pub jobs: Arc<JobManager>,
    pub uploads: UploadService,
    pub started_at: Instant,
}

#[derive(Debug)]
pub struct ApiError {
    status: StatusCode,
    detail: Value,
}

impl ApiError {
    fn message(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            detail: Value::String(message.into()),
        }
    }

    fn bad_request(message: impl Into<String>) -> Self {
        Self::message(StatusCode::BAD_REQUEST, message)
    }

    fn not_found(message: impl Into<String>) -> Self {
        Self::message(StatusCode::NOT_FOUND, message)
    }

    fn conflict(message: impl Into<String>) -> Self {
        Self::message(StatusCode::CONFLICT, message)
    }

    fn internal(error: impl std::fmt::Display) -> Self {
        tracing::error!("API error: {error}");
        Self::message(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error.")
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(json!({ "detail": self.detail }))).into_response()
    }
}

impl From<SearchError> for ApiError {
    fn from(error: SearchError) -> Self {
        match error {
            SearchError::Query(message) => Self::message(StatusCode::UNPROCESSABLE_ENTITY, message),
            SearchError::BadRequest(message) => {
                Self::message(StatusCode::UNPROCESSABLE_ENTITY, message)
            }
            SearchError::Database(error) => {
                tracing::error!("search database error: {error}");
                Self::message(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("Search failed: {error}"),
                )
            }
            SearchError::Other(error) => {
                tracing::error!("search error: {error:#}");
                Self::message(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("Search failed: {error}"),
                )
            }
        }
    }
}

impl From<UploadError> for ApiError {
    fn from(error: UploadError) -> Self {
        let status = StatusCode::from_u16(error.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        let detail = if let Some(mut details) = error.details {
            if let Value::Object(ref mut map) = details {
                map.insert("message".to_string(), Value::String(error.message));
            }
            details
        } else {
            Value::String(error.message)
        };
        Self { status, detail }
    }
}

impl From<JobError> for ApiError {
    fn from(error: JobError) -> Self {
        match error {
            JobError::NotFound => Self::not_found("Import not found."),
            JobError::Conflict(message) => Self::conflict(message),
            JobError::Internal(message) => Self::internal(message),
        }
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(error: anyhow::Error) -> Self {
        Self::internal(format!("{error:#}"))
    }
}

impl From<rusqlite::Error> for ApiError {
    fn from(error: rusqlite::Error) -> Self {
        Self::internal(error)
    }
}

impl From<tokio::task::JoinError> for ApiError {
    fn from(error: tokio::task::JoinError) -> Self {
        Self::internal(error)
    }
}

pub fn router(state: AppState) -> Router {
    let api = Router::new()
        .route("/health", get(health))
        .route("/startup", get(startup_status))
        .route("/overview", get(overview))
        .route("/archives", get(list_archives))
        .route("/imports", get(list_imports))
        .route("/imports/local", post(create_local_import))
        .route("/imports/{import_id}", get(import_detail).delete(delete_import))
        .route("/imports/{import_id}/retry", post(retry_import))
        .route("/imports/{import_id}/cancel", post(cancel_import))
        .route("/uploads/init", post(init_upload))
        .route(
            "/uploads/{upload_id}",
            get(upload_status).delete(abandon_upload),
        )
        .route(
            "/uploads/{upload_id}/chunks/{index}",
            put(put_chunk).layer(axum::extract::DefaultBodyLimit::disable()),
        )
        .route("/uploads/{upload_id}/complete", post(complete_upload))
        .route("/search", get(search))
        .route("/emails/{email_id}", get(email_detail))
        .route("/emails/{email_id}/markdown", get(email_markdown))
        .route("/attachments/{attachment_id}/download", get(attachment_download))
        .route("/attachments/{attachment_id}/markdown", get(attachment_markdown))
        .route("/events", get(events))
        .route("/database", get(database_status))
        .route(
            "/database/move",
            post(request_database_move).delete(cancel_database_move),
        )
        .route(
            "/storage/move",
            post(request_storage_move).delete(cancel_storage_move),
        )
        .route("/dialogs/pick-archive", post(pick_archive_dialog))
        .route("/dialogs/pick-folder", post(pick_folder_dialog))
        .fallback(api_not_found)
        .with_state(state);

    Router::new()
        .nest("/api", api)
        .fallback(serve_ui)
        .layer(middleware::from_fn(security_headers))
}

async fn security_headers(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    headers.insert("x-frame-options", HeaderValue::from_static("DENY"));
    headers.insert(
        "referrer-policy",
        HeaderValue::from_static("strict-origin-when-cross-origin"),
    );
    headers.insert(
        "content-security-policy",
        HeaderValue::from_static(
            "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'self'; object-src 'none'; base-uri 'self'; frame-ancestors 'none'",
        ),
    );
    response
}

async fn api_not_found() -> impl IntoResponse {
    (
        StatusCode::NOT_FOUND,
        Json(json!({"detail": "API route not found."})),
    )
}

async fn health(State(state): State<AppState>) -> Json<Value> {
    let pool = state.pool.clone();
    let database_ok = tokio::task::spawn_blocking(move || -> bool {
        pool.get()
            .ok()
            .and_then(|conn| conn.query_row("SELECT 1", [], |_| Ok(())).ok())
            .is_some()
    })
    .await
    .unwrap_or(false);
    Json(json!({
        "ok": database_ok,
        "database": state.settings.db_path.to_string_lossy(),
        "capabilities": search::capabilities(&state.settings),
        "version": env!("CARGO_PKG_VERSION"),
        "engine": "rust",
        "mode": if state.settings.headless { "headless" } else { "desktop" },
        "uptime_seconds": state.started_at.elapsed().as_secs(),
    }))
}

async fn startup_status(State(state): State<AppState>) -> Json<Value> {
    let settings = state.settings.clone();
    match tokio::task::spawn_blocking(move || startup::report(&settings)).await {
        Ok(report) => Json(report),
        Err(error) => Json(json!({
            "ok": false,
            "version": env!("CARGO_PKG_VERSION"),
            "engine": "rust",
            "mode": if state.settings.headless { "headless" } else { "desktop" },
            "checks": [{
                "id": "service",
                "label": "Local service",
                "status": "error",
                "detail": format!("Startup check failed: {error}")
            }]
        })),
    }
}

async fn database_status(State(state): State<AppState>) -> Result<Json<Value>, ApiError> {
    let settings = state.settings.clone();
    let payload = tokio::task::spawn_blocking(move || relocate::status(&settings)).await??;
    Ok(Json(payload))
}

#[derive(Debug, Deserialize)]
struct DatabaseMoveBody {
    folder: String,
}

async fn request_database_move(
    State(state): State<AppState>,
    Json(body): Json<DatabaseMoveBody>,
) -> Result<Json<Value>, ApiError> {
    let settings = state.settings.clone();
    let payload = tokio::task::spawn_blocking(move || -> Result<Value, ApiError> {
        // These messages are written for the person choosing the folder.
        relocate::request_move(&settings, &body.folder)
            .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
        Ok(relocate::status(&settings)?)
    })
    .await??;
    Ok(Json(payload))
}

async fn cancel_database_move(State(state): State<AppState>) -> Result<Json<Value>, ApiError> {
    let settings = state.settings.clone();
    let payload = tokio::task::spawn_blocking(move || -> Result<Value, anyhow::Error> {
        relocate::cancel_move(&settings)?;
        relocate::status(&settings)
    })
    .await??;
    Ok(Json(payload))
}

async fn request_storage_move(
    State(state): State<AppState>,
    Json(body): Json<DatabaseMoveBody>,
) -> Result<Json<Value>, ApiError> {
    let settings = state.settings.clone();
    let payload = tokio::task::spawn_blocking(move || -> Result<Value, ApiError> {
        relocate::request_storage_move(&settings, &body.folder)
            .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
        Ok(relocate::status(&settings)?)
    })
    .await??;
    Ok(Json(payload))
}

async fn cancel_storage_move(State(state): State<AppState>) -> Result<Json<Value>, ApiError> {
    let settings = state.settings.clone();
    let payload = tokio::task::spawn_blocking(move || -> Result<Value, anyhow::Error> {
        relocate::cancel_storage_move(&settings)?;
        relocate::status(&settings)
    })
    .await??;
    Ok(Json(payload))
}

#[derive(Debug, Default, Deserialize)]
struct PickFolderBody {
    title: Option<String>,
}

async fn pick_archive_dialog(State(state): State<AppState>) -> Result<Json<Value>, ApiError> {
    if state.settings.headless {
        return Err(ApiError::message(
            StatusCode::NOT_IMPLEMENTED,
            "Native file picker is only available in the desktop window.",
        ));
    }
    #[cfg(windows)]
    {
        let selected = tokio::task::spawn_blocking(crate::desktop::pick_archive_file)
            .await??
            .map(|path| path.to_string_lossy().into_owned());
        Ok(Json(json!({ "path": selected })))
    }
    #[cfg(not(windows))]
    {
        Err(ApiError::message(
            StatusCode::NOT_IMPLEMENTED,
            "Native file picker is only available on Windows.",
        ))
    }
}

async fn pick_folder_dialog(
    State(state): State<AppState>,
    body: Option<Json<PickFolderBody>>,
) -> Result<Json<Value>, ApiError> {
    if state.settings.headless {
        return Err(ApiError::message(
            StatusCode::NOT_IMPLEMENTED,
            "Native folder picker is only available in the desktop window.",
        ));
    }
    #[cfg(windows)]
    {
        let title = body
            .and_then(|Json(b)| b.title)
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| "Choose a folder".to_string());
        let selected = tokio::task::spawn_blocking(move || crate::desktop::pick_folder(&title))
            .await??
            .map(|path| path.to_string_lossy().into_owned());
        Ok(Json(json!({ "path": selected })))
    }
    #[cfg(not(windows))]
    {
        let _ = body;
        Err(ApiError::message(
            StatusCode::NOT_IMPLEMENTED,
            "Native folder picker is only available on Windows.",
        ))
    }
}

async fn overview(State(state): State<AppState>) -> Result<Json<Value>, ApiError> {
    let settings = state.settings.clone();
    let pool = state.pool.clone();
    let payload = tokio::task::spawn_blocking(move || -> Result<Value, SearchError> {
        let conn = pool.get()?;
        search::overview(&conn, &settings)
    })
    .await??;
    Ok(Json(payload))
}

async fn list_archives(State(state): State<AppState>) -> Result<Json<Value>, ApiError> {
    let pool = state.pool.clone();
    let payload = tokio::task::spawn_blocking(move || -> Result<Value, SearchError> {
        let conn = pool.get()?;
        let archives = search::archive_summaries(&conn, 500)?;
        Ok(json!({ "archives": archives }))
    })
    .await??;
    Ok(Json(payload))
}

async fn list_imports(State(state): State<AppState>) -> Result<Json<Value>, ApiError> {
    let pool = state.pool.clone();
    let payload = tokio::task::spawn_blocking(move || -> Result<Value, anyhow::Error> {
        let conn = pool.get()?;
        let imports = db::list_imports(&conn, 500)?;
        Ok(json!({
            "imports": imports.iter().map(db::ImportRow::public_json).collect::<Vec<_>>()
        }))
    })
    .await??;
    Ok(Json(payload))
}

#[derive(Debug, Deserialize)]
struct LocalImportBody {
    path: String,
    #[serde(default)]
    tags: Vec<String>,
}

fn normalize_archive_tags(tags: Vec<String>) -> Result<Vec<String>, ApiError> {
    if tags.iter().map(|tag| tag.len() + 1).sum::<usize>() > 4096 {
        return Err(ApiError::bad_request("Archive tags are too long. Shorten the tags and try again."));
    }
    let mut seen = HashSet::new();
    Ok(tags.iter()
        .map(|tag| tag.trim())
        .filter(|tag| !tag.is_empty() && seen.insert(tag.to_lowercase()))
        .map(str::to_owned)
        .collect())
}

struct ValidatedSource {
    path: PathBuf,
    name: String,
    size: i64,
}

async fn create_local_import(
    State(state): State<AppState>,
    Json(body): Json<LocalImportBody>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    if body.path.chars().count() > 4096 {
        return Err(ApiError::bad_request("The file path is too long."));
    }
    let settings = state.settings.clone();
    let tags = normalize_archive_tags(body.tags)?;
    let raw_path = body.path;
    let row = tokio::task::spawn_blocking(move || -> Result<db::ImportRow, ApiError> {
        let source = validate_local_source(&raw_path, &settings)?;
        let conn = db::open_db(&settings.db_path)?;
        let active: Option<i64> = {
            use rusqlite::OptionalExtension;
            conn.query_row(
                "SELECT id FROM imports WHERE source_path=?1 AND status IN ('queued','processing','cancelling') LIMIT 1",
                rusqlite::params![source.path.to_string_lossy()],
                |row| row.get(0),
            )
            .optional()?
        };
        if let Some(id) = active {
            return Err(ApiError::conflict(format!(
                "This archive is already in the ingest queue (import #{id})."
            )));
        }
        let row = db::insert_import(
            &conn,
            &source.name,
            &source.path.to_string_lossy(),
            "local",
            Some(source.size),
            None,
            &tags,
        )?;
        Ok(row)
    })
    .await??;
    state.broker.publish("import", row.public_json());
    state.jobs.enqueue(row.id);
    Ok((
        StatusCode::CREATED,
        Json(json!({"import": row.public_json()})),
    ))
}

fn validate_local_source(raw_path: &str, settings: &Settings) -> Result<ValidatedSource, ApiError> {
    if raw_path.contains('\0') {
        return Err(ApiError::bad_request(
            "The file path contains an invalid character.",
        ));
    }
    let candidate = Path::new(raw_path);
    let resolved = candidate
        .canonicalize()
        .map_err(|_| ApiError::bad_request("That file path does not exist or is not readable."))?;
    if !resolved.is_file() {
        return Err(ApiError::bad_request(
            "The selected path is not a regular file.",
        ));
    }
    let extension = resolved
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if extension != "pst" && extension != "ost" {
        return Err(ApiError::bad_request(
            "Only .pst and .ost archives are supported.",
        ));
    }
    if !settings.allowed_source_dirs.is_empty()
        && !settings
            .allowed_source_dirs
            .iter()
            .filter_map(|root| root.canonicalize().ok())
            .any(|root| path_within(&resolved, &root))
    {
        return Err(ApiError::message(
            StatusCode::FORBIDDEN,
            "This path is outside PST2MD_ALLOWED_SOURCE_DIRS.",
        ));
    }
    let size = resolved
        .metadata()
        .map_err(|_| ApiError::bad_request("The selected archive could not be read."))?
        .len();
    if size == 0 {
        return Err(ApiError::bad_request("The selected archive is empty."));
    }
    if size > settings.max_pst_bytes {
        return Err(ApiError::message(
            StatusCode::PAYLOAD_TOO_LARGE,
            "The archive exceeds the configured size limit.",
        ));
    }
    if !crate::archive::has_archive_signature(&resolved)
        .map_err(|_| ApiError::bad_request("The selected archive could not be read."))?
    {
        return Err(ApiError::bad_request(
            "The selected file is not a PST or OST archive. Choose an Outlook data file.",
        ));
    }
    let name = resolved
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("archive.pst")
        .to_string();
    Ok(ValidatedSource {
        path: resolved,
        name,
        size: size as i64,
    })
}

async fn import_detail(
    State(state): State<AppState>,
    AxumPath(import_id): AxumPath<i64>,
) -> Result<Json<Value>, ApiError> {
    let pool = state.pool.clone();
    let payload = tokio::task::spawn_blocking(move || -> Result<Option<Value>, SearchError> {
        let conn = pool.get()?;
        search::import_detail(&conn, import_id)
    })
    .await??;
    match payload {
        Some(payload) => Ok(Json(payload)),
        None => Err(ApiError::not_found("Import not found.")),
    }
}

async fn delete_import(
    State(state): State<AppState>,
    AxumPath(import_id): AxumPath<i64>,
) -> Result<StatusCode, ApiError> {
    let jobs = state.jobs.clone();
    tokio::task::spawn_blocking(move || jobs.delete_import(import_id)).await??;
    Ok(StatusCode::NO_CONTENT)
}

async fn retry_import(
    State(state): State<AppState>,
    AxumPath(import_id): AxumPath<i64>,
) -> Result<Json<Value>, ApiError> {
    let jobs = state.jobs.clone();
    let row = tokio::task::spawn_blocking(move || jobs.retry(import_id)).await??;
    Ok(Json(json!({"import": row.public_json()})))
}

async fn cancel_import(
    State(state): State<AppState>,
    AxumPath(import_id): AxumPath<i64>,
) -> Result<Json<Value>, ApiError> {
    let jobs = state.jobs.clone();
    let row = tokio::task::spawn_blocking(move || jobs.cancel(import_id)).await??;
    Ok(Json(json!({"import": row.public_json()})))
}

#[derive(Debug, Deserialize)]
struct UploadInitBody {
    filename: String,
    total_size: i64,
    tags: Option<Vec<String>>,
}

async fn init_upload(
    State(state): State<AppState>,
    Json(body): Json<UploadInitBody>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    if body.filename.chars().count() > 512 {
        return Err(ApiError::bad_request("The filename is too long."));
    }
    let tags = body.tags.map(normalize_archive_tags).transpose()?;
    let uploads = state.uploads.clone();
    let payload = tokio::task::spawn_blocking(move || {
        uploads.init_upload(&body.filename, body.total_size, tags.as_deref())
    })
    .await??;
    Ok((StatusCode::CREATED, Json(payload)))
}

async fn upload_status(
    State(state): State<AppState>,
    AxumPath(upload_id): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    let uploads = state.uploads.clone();
    let payload = tokio::task::spawn_blocking(move || uploads.get_upload(&upload_id)).await??;
    Ok(Json(payload))
}

async fn put_chunk(
    State(state): State<AppState>,
    AxumPath((upload_id, index)): AxumPath<(String, i64)>,
    request: Request,
) -> Result<Json<Value>, ApiError> {
    let content_length = request
        .headers()
        .get(CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok());
    let declared_sha256 = request
        .headers()
        .get("x-chunk-sha256")
        .and_then(|value| value.to_str().ok())
        .map(ToString::to_string);
    let body = request.into_body();
    let payload = state
        .uploads
        .save_chunk(&upload_id, index, body, content_length, declared_sha256)
        .await?;
    Ok(Json(payload))
}

async fn complete_upload(
    State(state): State<AppState>,
    AxumPath(upload_id): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    let completed = state.uploads.complete(&upload_id).await?;
    let upload_json = state.uploads.public_upload(&completed.upload, false);
    let import_json = completed.import.public_json();
    if !completed.already_completed {
        state.broker.publish("import", import_json.clone());
        state.jobs.enqueue(completed.import.id);
    }
    Ok(Json(json!({
        "import": import_json,
        "upload": upload_json,
        "already_completed": completed.already_completed,
    })))
}

async fn abandon_upload(
    State(state): State<AppState>,
    AxumPath(upload_id): AxumPath<String>,
) -> Result<StatusCode, ApiError> {
    state.uploads.abandon(&upload_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Deserialize)]
struct SearchQuery {
    q: Option<String>,
    literal: Option<bool>,
    sender: Option<String>,
    folder: Option<String>,
    archive_id: Option<i64>,
    date_from: Option<String>,
    date_to: Option<String>,
    has_attachments: Option<bool>,
    page: Option<i64>,
    per_page: Option<i64>,
}

async fn search(
    State(state): State<AppState>,
    Query(query): Query<SearchQuery>,
) -> Result<Json<Value>, ApiError> {
    let q = query.q.unwrap_or_default();
    if q.chars().count() > 4096 {
        return Err(ApiError::bad_request("Search query is too long."));
    }
    if query.sender.as_deref().is_some_and(|value| value.chars().count() > 512) {
        return Err(ApiError::bad_request("Sender filter is too long."));
    }
    if query.folder.as_deref().is_some_and(|value| value.chars().count() > 4096) {
        return Err(ApiError::bad_request("Folder filter is too long."));
    }
    if query.date_from.as_deref().is_some_and(|value| value.chars().count() > 32)
        || query.date_to.as_deref().is_some_and(|value| value.chars().count() > 32)
    {
        return Err(ApiError::bad_request("Date filter is too long."));
    }
    if query.archive_id.is_some_and(|value| value <= 0) {
        return Err(ApiError::bad_request("archive_id must be a positive integer."));
    }
    let page = query.page.unwrap_or(1);
    let per_page = query.per_page.unwrap_or(25);
    if !(1..=100_000).contains(&page) {
        return Err(ApiError::bad_request("page must be between 1 and 100000."));
    }
    if !(1..=100).contains(&per_page) {
        return Err(ApiError::bad_request("per_page must be between 1 and 100."));
    }
    let params = SearchParams {
        query: Some(q).filter(|value| !value.trim().is_empty()),
        literal: query.literal.unwrap_or(false),
        sender: query.sender,
        folder: query.folder,
        archive_id: query.archive_id,
        date_from: query.date_from,
        date_to: query.date_to,
        has_attachments: query.has_attachments,
        page,
        per_page,
    };
    let pool = state.pool.clone();
    let payload = tokio::task::spawn_blocking(move || -> Result<Value, SearchError> {
        let conn = pool.get()?;
        search::search_emails(&conn, params)
    })
    .await??;
    Ok(Json(payload))
}

async fn email_detail(
    State(state): State<AppState>,
    AxumPath(email_id): AxumPath<i64>,
) -> Result<Json<Value>, ApiError> {
    let pool = state.pool.clone();
    let payload = tokio::task::spawn_blocking(move || -> Result<Option<Value>, SearchError> {
        let conn = pool.get()?;
        search::email_detail(&conn, email_id)
    })
    .await??;
    match payload {
        Some(payload) => Ok(Json(payload)),
        None => Err(ApiError::not_found("Email not found.")),
    }
}

async fn attachment_markdown(
    State(state): State<AppState>,
    AxumPath(attachment_id): AxumPath<i64>,
) -> Result<Json<Value>, ApiError> {
    let pool = state.pool.clone();
    let payload =
        tokio::task::spawn_blocking(move || -> Result<Option<Value>, SearchError> {
            let conn = pool.get()?;
            search::attachment_markdown(&conn, attachment_id)
        })
        .await??;
    match payload {
        Some(payload) => Ok(Json(payload)),
        None => Err(ApiError::not_found("Attachment not found.")),
    }
}

async fn email_markdown(
    State(state): State<AppState>,
    AxumPath(email_id): AxumPath<i64>,
) -> Result<Response, ApiError> {
    let pool = state.pool.clone();
    let record = tokio::task::spawn_blocking(move || -> Result<Option<(String, Option<String>)>, anyhow::Error> {
        let conn = pool.get()?;
        use rusqlite::OptionalExtension;
        Ok(conn
            .query_row(
                "SELECT subject, markdown_path FROM emails WHERE id=?1",
                rusqlite::params![email_id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)),
            )
            .optional()?)
    })
    .await??;
    let Some((subject, markdown_path)) = record else {
        return Err(ApiError::not_found("Email not found."));
    };
    let Some(markdown_path) = markdown_path else {
        return Err(ApiError::not_found(
            "No exported Markdown exists for this email.",
        ));
    };
    let Some(path) = search::resolve_safe_data_path(&state.settings, &markdown_path) else {
        return Err(ApiError::not_found("Exported Markdown file is missing."));
    };
    if !path.is_file() {
        return Err(ApiError::not_found("Exported Markdown file is missing."));
    }
    let filename = format!(
        "{}.md",
        sanitize_filename(&subject, "email", 100)
    );
    download_file(path, filename, "text/markdown; charset=utf-8").await
}

async fn attachment_download(
    State(state): State<AppState>,
    AxumPath(attachment_id): AxumPath<i64>,
) -> Result<Response, ApiError> {
    let pool = state.pool.clone();
    let record = tokio::task::spawn_blocking(
        move || -> Result<Option<(String, Option<String>, Option<String>)>, anyhow::Error> {
            let conn = pool.get()?;
            use rusqlite::OptionalExtension;
            Ok(conn
                .query_row(
                    "SELECT filename, raw_path, content_type FROM attachments WHERE id=?1",
                    rusqlite::params![attachment_id],
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, Option<String>>(1)?,
                            row.get::<_, Option<String>>(2)?,
                        ))
                    },
                )
                .optional()?)
        },
    )
    .await??;
    let Some((filename, raw_path, content_type)) = record else {
        return Err(ApiError::not_found("Attachment not found."));
    };
    let Some(raw_path) = raw_path else {
        return Err(ApiError::not_found("Attachment not found."));
    };
    let Some(path) = search::resolve_safe_data_path(&state.settings, &raw_path) else {
        return Err(ApiError::not_found("Attachment file is missing."));
    };
    if !path.is_file() {
        return Err(ApiError::not_found("Attachment file is missing."));
    }
    let media_type = content_type
        .as_deref()
        .filter(|value| !value.is_empty())
        .map(ToString::to_string)
        .or_else(|| {
            mime_guess::from_path(&filename)
                .first_raw()
                .map(ToString::to_string)
        })
        .unwrap_or_else(|| "application/octet-stream".to_string());
    download_file(path, filename, &media_type).await
}

async fn download_file(path: PathBuf, filename: String, media_type: &str) -> Result<Response, ApiError> {
    let file = tokio::fs::File::open(&path)
        .await
        .map_err(|_| ApiError::not_found("File is missing."))?;
    let metadata = file
        .metadata()
        .await
        .map_err(|error| ApiError::internal(error))?;
    let length = metadata.len();
    let stream = ReaderStream::new(file);
    let body = Body::from_stream(stream);
    let disposition = content_disposition(&sanitize_filename(&filename, "download.bin", 200));
    let media_type = HeaderValue::from_str(media_type)
        .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream"));
    let disposition = HeaderValue::from_str(&disposition)
        .unwrap_or_else(|_| HeaderValue::from_static("attachment"));
    Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, media_type)
        .header(CONTENT_LENGTH, length)
        .header(CONTENT_DISPOSITION, disposition)
        .header(CACHE_CONTROL, "private, max-age=0")
        .body(body)
        .map_err(ApiError::internal)
}

fn content_disposition(filename: &str) -> String {
    let fallback: String = filename
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_' | ' ') {
                ch
            } else {
                '_'
            }
        })
        .collect();
    let mut encoded = String::new();
    for byte in filename.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_' | b'~') {
            encoded.push(*byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    format!("attachment; filename=\"{fallback}\"; filename*=UTF-8''{encoded}")
}

async fn events(State(state): State<AppState>) -> Response {
    let mut receiver = state.broker.subscribe();
    let settings = state.settings.clone();
    let pool = state.pool.clone();
    let snapshot = tokio::task::spawn_blocking(move || -> Result<Value, SearchError> {
        let conn = pool.get()?;
        search::sse_snapshot(&conn, &settings)
    })
    .await
    .ok()
    .and_then(Result::ok);
    let stream = async_stream::stream! {
        if let Some(snapshot) = snapshot {
            yield Ok::<Event, Infallible>(
                Event::default().event("snapshot").data(snapshot.to_string())
            );
        }
        loop {
            match receiver.recv().await {
                Ok(event) => {
                    yield Ok(Event::default().event(event.name).data(event.data.to_string()));
                }
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    tracing::warn!("SSE client lagged by {skipped} events");
                    continue;
                }
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    };
    let mut response = Sse::new(stream)
        .keep_alive(
            KeepAlive::new()
                .interval(Duration::from_secs(15))
                .text("keep-alive"),
        )
        .into_response();
    response.headers_mut().insert(
        CACHE_CONTROL,
        HeaderValue::from_static("no-cache, no-transform"),
    );
    response
}

#[derive(Embed)]
#[folder = "frontend/dist/"]
struct Assets;

async fn serve_ui(method: Method, uri: Uri) -> Response {
    if method != Method::GET && method != Method::HEAD {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    let requested = uri.path().trim_start_matches('/');
    if requested.contains('\0') || requested.contains('\\') || requested.split('/').any(|part| part == "..") {
        return StatusCode::NOT_FOUND.into_response();
    }
    let mut relative = if requested.is_empty() { "index.html" } else { requested };
    let mut asset = Assets::get(relative);
    if asset.is_none() {
        if requested.rsplit('/').next().is_some_and(|name| name.contains('.')) {
            return StatusCode::NOT_FOUND.into_response();
        }
        relative = "index.html";
        asset = Assets::get(relative);
    }
    let Some(asset) = asset else {
        return (StatusCode::INTERNAL_SERVER_ERROR, "frontend assets are missing").into_response();
    };
    let mime = mime_guess::from_path(relative)
        .first_or_octet_stream()
        .to_string();
    let cache = if relative == "index.html" {
        "no-cache"
    } else {
        "public, max-age=31536000, immutable"
    };
    let length = asset.data.len();
    let body = if method == Method::HEAD {
        Body::empty()
    } else {
        Body::from(asset.data.into_owned())
    };
    Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, mime)
        .header(CACHE_CONTROL, cache)
        .header(CONTENT_LENGTH, length)
        .body(body)
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}
