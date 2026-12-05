use std::sync::Arc;
use std::time::Instant;

use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode};
use rusqlite::params;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tower::ServiceExt;

use pst2md::api::{self, AppState};
use pst2md::config::Settings;
use pst2md::db;
use pst2md::events::EventBroker;
use pst2md::jobs::JobManager;
use pst2md::uploads::UploadService;

fn test_app(temp: &tempfile::TempDir, chunk_size: u64) -> (axum::Router, Arc<Settings>, Arc<JobManager>) {
    let data_dir = temp.path().join("data");
    let settings = Arc::new(Settings {
        data_dir: data_dir.clone(),
        db_path: data_dir.join("pst2md.db"),
        db_path_pinned: false,
        storage_dir: None,
        storage_dir_pinned: false,
        host: "127.0.0.1".parse().unwrap(),
        port: 0,
        chunk_size,
        max_pst_bytes: 100 * 1024 * 1024,
        max_attachment_bytes: 10 * 1024 * 1024,
        max_body_bytes: 5 * 1024 * 1024,
        batch_size: 100,
        max_xlsx_rows: 1000,
        max_spreadsheet_cols: 32,
        max_pdf_pages: 100,
        headless: true,
        allowed_source_dirs: Vec::new(),
    });
    settings.ensure_directories().unwrap();
    db::init_db(&settings.db_path).unwrap();
    let pool = db::ReadPool::new(settings.db_path.clone(), 4);
    let broker = EventBroker::new();
    let jobs = JobManager::start(settings.clone(), broker.clone()).unwrap();
    let uploads = UploadService::new(settings.clone());
    let state = AppState {
        settings: settings.clone(),
        pool,
        broker,
        jobs: jobs.clone(),
        uploads,
        started_at: Instant::now(),
    };
    (api::router(state), settings, jobs)
}

async fn send_json(app: &axum::Router, req: Request<Body>) -> (StatusCode, Value) {
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 4 * 1024 * 1024).await.unwrap();
    let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, json)
}

#[tokio::test]
async fn spa_fallback_sets_html_mime_and_no_cache() {
    let temp = tempfile::tempdir().unwrap();
    let (app, _, _) = test_app(&temp, 1024 * 1024);

    let resp = app
        .clone()
        .oneshot(Request::builder().uri("/inbox").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers().get("content-type").unwrap().to_str().unwrap(),
        "text/html"
    );
    assert_eq!(
        resp.headers().get("cache-control").unwrap().to_str().unwrap(),
        "no-cache"
    );

    let missing = app
        .clone()
        .oneshot(Request::builder().uri("/assets/does-not-exist.js").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn search_browse_literal_quotes_sender_and_delete_archive() {
    let temp = tempfile::tempdir().unwrap();
    let (app, settings, _jobs) = test_app(&temp, 1024 * 1024);

    // Seed two completed imports:
    // - email 1 is shared between import 1 and import 2
    // - email 2 is exclusive to import 1 (with export + attachment on disk)
    let local_pst = temp.path().join("original.pst");
    std::fs::write(&local_pst, b"!BDNdummy").unwrap();

    let (imp1_id, imp2_id, shared_id, exclusive_id, export_path, att_dir) = {
        let conn = db::open_db(&settings.db_path).unwrap();
        let imp1 = db::insert_import(
            &conn,
            "first.pst",
            &local_pst.to_string_lossy(),
            "local",
            Some(9),
            None,
            &["Finance".to_string()],
        )
        .unwrap();
        let imp2 = db::insert_import(
            &conn,
            "second.pst",
            &local_pst.to_string_lossy(),
            "local",
            Some(9),
            None,
            &[],
        )
        .unwrap();
        conn.execute(
            "UPDATE imports SET status='completed', stage='completed' WHERE id IN (?1, ?2)",
            params![imp1.id, imp2.id],
        )
        .unwrap();

        conn.execute(
            "INSERT INTO emails (import_id, message_id, subject, sender_name, sender_address, date_utc, folder, body_markdown, created_at)
             VALUES (?1, '<shared@test>', 'Quarterly Budget', 'Alice Smith', 'alice@example.com', '2026-02-01T10:00:00Z', 'Inbox', 'Shared quarterly budget review.', '2026-02-01T10:00:00Z')",
            params![imp1.id],
        )
        .unwrap();
        let shared_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO emails_fts (email_id, subject, sender, recipients, folder, body)
             VALUES (?1, 'Quarterly Budget', 'Alice Smith alice@example.com', '', 'Inbox', 'Shared quarterly budget review.')",
            params![shared_id],
        )
        .unwrap();
        // Link shared email to import 2 as well.
        conn.execute(
            "INSERT INTO email_archives (import_id, email_id) VALUES (?1, ?2)",
            params![imp2.id, shared_id],
        )
        .unwrap();

        let export_path = settings.exports_dir().join("Inbox").join("exclusive.md");
        std::fs::create_dir_all(export_path.parent().unwrap()).unwrap();
        std::fs::write(&export_path, "# Exclusive").unwrap();

        conn.execute(
            "INSERT INTO emails (import_id, message_id, subject, sender_name, sender_address, date_utc, folder, body_markdown, markdown_path, has_attachments, attachment_count, created_at)
             VALUES (?1, '<only1@test>', 'Private Memo', 'Bob Jones', 'bob@example.com', '2026-02-02T10:00:00Z', 'Inbox', 'Exclusive to first archive.', ?2, 1, 1, '2026-02-02T10:00:00Z')",
            params![imp1.id, export_path.to_string_lossy()],
        )
        .unwrap();
        let exclusive_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO emails_fts (email_id, subject, sender, recipients, folder, body)
             VALUES (?1, 'Private Memo', 'Bob Jones bob@example.com', '', 'Inbox', 'Exclusive to first archive.')",
            params![exclusive_id],
        )
        .unwrap();
        let att_dir = settings.attachments_dir().join(exclusive_id.to_string());
        std::fs::create_dir_all(&att_dir).unwrap();
        let raw_att = att_dir.join("01-note.txt");
        std::fs::write(&raw_att, b"secret attachment").unwrap();
        conn.execute(
            "INSERT INTO attachments (email_id, filename, raw_path, conversion_status, markdown_text, created_at)
             VALUES (?1, 'note.txt', ?2, 'converted', 'secret attachment', '2026-02-02T10:00:00Z')",
            params![exclusive_id, raw_att.to_string_lossy()],
        )
        .unwrap();
        let att_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO attachments_fts (attachment_id, email_id, filename, content)
             VALUES (?1, ?2, 'note.txt', 'secret attachment')",
            params![att_id, exclusive_id],
        )
        .unwrap();

        (imp1.id, imp2.id, shared_id, exclusive_id, export_path, att_dir)
    };

    // Browse mode returns both emails.
    let (status, body) = send_json(
        &app,
        Request::builder().uri("/api/search").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["total"], 2);
    assert_eq!(body["mode"], "browse");

    // Lone quote in literal mode returns 200 with 0 results (not 422).
    let (status, body) = send_json(
        &app,
        Request::builder()
            .uri("/api/search?q=%22&literal=true")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["total"], 0);

    // Sender filter by sender_name works case-insensitively.
    let (status, body) = send_json(
        &app,
        Request::builder()
            .uri("/api/search?sender=alice%20smith")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["total"], 1);
    assert_eq!(body["results"][0]["id"], shared_id);

    // Out-of-range page still reports exact total.
    let (status, body) = send_json(
        &app,
        Request::builder()
            .uri("/api/search?q=budget&literal=true&page=5&per_page=10")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["total"], 1);
    assert_eq!(body["results"].as_array().unwrap().len(), 0);

    // Email detail lists both archives for the shared email.
    let (status, detail) = send_json(
        &app,
        Request::builder()
            .uri(format!("/api/emails/{shared_id}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(detail["archives"].as_array().unwrap().len(), 2);

    // Delete import 1: shared email survives under import 2; exclusive email + files are removed; local PST untouched.
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::DELETE)
                .uri(format!("/api/imports/{imp1_id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    assert!(local_pst.is_file(), "local source PST must never be deleted");
    assert!(!export_path.exists(), "exclusive export should be removed");
    assert!(!att_dir.exists(), "exclusive attachment directory should be removed");

    let (status, body) = send_json(
        &app,
        Request::builder().uri("/api/search").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["total"], 1);
    assert_eq!(body["results"][0]["id"], shared_id);
    assert_eq!(body["results"][0]["import_id"], imp2_id);

    // Exclusive email's attachment text must also be gone from FTS5.
    let (status, body) = send_json(
        &app,
        Request::builder()
            .uri("/api/search?q=secret&literal=true")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["total"], 0);
    let _ = exclusive_id;
}

#[tokio::test]
async fn chunked_upload_verifies_checksum_assembles_single_pass_and_abandons() {
    let temp = tempfile::tempdir().unwrap();
    let chunk_size = 1024 * 1024; // 1 MiB
    let (app, settings, _jobs) = test_app(&temp, chunk_size);

    // Build a 1 MiB + 16 byte payload with valid "!BDN" PST magic header.
    let total_size = (chunk_size + 16) as usize;
    let mut payload = vec![b'A'; total_size];
    payload[..4].copy_from_slice(b"!BDN");

    let (status, init) = send_json(
        &app,
        Request::builder()
            .method(Method::POST)
            .uri("/api/uploads/init")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "filename": "mailbox.pst", "total_size": total_size, "tags": ["Legal"] })
                    .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let upload_id = init["upload_id"].as_str().unwrap().to_string();
    assert_eq!(init["total_chunks"], 2);

    // Bad checksum on chunk 0 must be rejected with 422.
    let chunk0 = payload[..chunk_size as usize].to_vec();
    let (status, _) = send_json(
        &app,
        Request::builder()
            .method(Method::PUT)
            .uri(format!("/api/uploads/{upload_id}/chunks/0"))
            .header("x-chunk-sha256", "0000")
            .body(Body::from(chunk0.clone()))
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    // Valid chunk 0 & chunk 1 succeed.
    let hash0 = hex::encode(Sha256::digest(&chunk0));
    let (status, body) = send_json(
        &app,
        Request::builder()
            .method(Method::PUT)
            .uri(format!("/api/uploads/{upload_id}/chunks/0"))
            .header("x-chunk-sha256", hash0)
            .body(Body::from(chunk0))
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["received_chunk"], 0);

    let chunk1 = payload[chunk_size as usize..].to_vec();
    let hash1 = hex::encode(Sha256::digest(&chunk1));
    let (status, body) = send_json(
        &app,
        Request::builder()
            .method(Method::PUT)
            .uri(format!("/api/uploads/{upload_id}/chunks/1"))
            .header("x-chunk-sha256", hash1)
            .body(Body::from(chunk1))
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["missing_chunks"].as_array().unwrap().len(), 0);

    // Complete assembles the file in a single pass and computes full SHA-256.
    let expected_sha = hex::encode(Sha256::digest(&payload));
    let (status, completed) = send_json(
        &app,
        Request::builder()
            .method(Method::POST)
            .uri(format!("/api/uploads/{upload_id}/complete"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(completed["already_completed"], false);
    assert_eq!(completed["import"]["sha256"], expected_sha);
    assert_eq!(completed["import"]["tags"], json!(["Legal"]));
    assert!(settings.sources_dir().join(format!("{upload_id}.pst")).is_file());

    // Completing again is idempotent.
    let (status, again) = send_json(
        &app,
        Request::builder()
            .method(Method::POST)
            .uri(format!("/api/uploads/{upload_id}/complete"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(again["already_completed"], true);

    // Abandoning a completed upload is rejected with 409.
    let (status, _) = send_json(
        &app,
        Request::builder()
            .method(Method::DELETE)
            .uri(format!("/api/uploads/{upload_id}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
}

#[tokio::test]
async fn headless_mode_rejects_native_dialogs_and_reports_health() {
    let temp = tempfile::tempdir().unwrap();
    let (app, _, _) = test_app(&temp, 1024 * 1024);

    let (status, health) = send_json(
        &app,
        Request::builder().uri("/api/health").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(health["ok"], true);
    assert_eq!(health["mode"], "headless");

    let (status, _) = send_json(
        &app,
        Request::builder()
            .method(Method::POST)
            .uri("/api/dialogs/pick-archive")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED);

    let (status, _) = send_json(
        &app,
        Request::builder()
            .method(Method::POST)
            .uri("/api/dialogs/pick-folder")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
}
