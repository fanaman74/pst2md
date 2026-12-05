use std::fs::OpenOptions;
use std::io::Write;

use rusqlite::Connection;
use serde_json::{Value, json};

use crate::config::Settings;
use crate::db;
use crate::search;
use crate::utils::now_iso;

/// A compact, self-describing readiness report used by the desktop startup
/// panel and by anyone probing the local service.
pub fn report(settings: &Settings) -> Value {
    let mode = if settings.headless { "headless" } else { "desktop" };
    let mut checks: Vec<Value> = Vec::new();
    let mut database = json!({
        "ok": false,
        "path": settings.db_path.to_string_lossy(),
        "emails": 0,
        "attachments": 0,
        "attachments_converted": 0,
        "size_bytes": std::fs::metadata(&settings.db_path).ok().map(|m| m.len()).unwrap_or(0),
    });
    let mut search = json!({
        "ok": false,
        "engine": "SQLite FTS5",
        "tokenizer": "porter unicode61",
        "emails_indexed": 0,
        "attachments_indexed": 0,
    });
    let mut archives = json!({
        "total": 0,
        "ready": 0,
        "indexing": 0,
        "failed": 0,
        "cancelled": 0,
    });

    let conn = db::open_db(&settings.db_path);
    if let Ok(conn) = &conn {
        match database_counts(conn) {
            Ok((emails, attachments, converted)) => {
                database["ok"] = Value::Bool(true);
                database["emails"] = Value::from(emails);
                database["attachments"] = Value::from(attachments);
                database["attachments_converted"] = Value::from(converted);
                checks.push(check(
                    "database",
                    "Archive database",
                    "ok",
                    format!("{emails} letters · {attachments} attachments"),
                ));
            }
            Err(error) => {
                checks.push(check(
                    "database",
                    "Archive database",
                    "error",
                    format!("Could not read library: {error}"),
                ));
            }
        }
        match search_counts(conn) {
            Ok((email_rows, attachment_rows)) => {
                let emails = database["emails"].as_i64().unwrap_or(0);
                let attachments = database["attachments"].as_i64().unwrap_or(0);
                let matching = email_rows == emails && attachment_rows == attachments;
                search["ok"] = Value::Bool(true);
                search["emails_indexed"] = Value::from(email_rows);
                search["attachments_indexed"] = Value::from(attachment_rows);
                checks.push(check(
                    "search",
                    "Search index",
                    if matching { "ok" } else { "warn" },
                    if matching {
                        format!("{email_rows} letters indexed · FTS5 ready")
                    } else {
                        format!(
                            "{email_rows} letter entries · {attachment_rows} attachment entries"
                        )
                    },
                ));
            }
            Err(error) => {
                checks.push(check(
                    "search",
                    "Search index",
                    "error",
                    format!("Full-text index unavailable: {error}"),
                ));
            }
        }
        if let Ok(items) = search::archive_summaries(conn, 500) {
            let total = items.len() as i64;
            let ready = items
                .iter()
                .filter(|item| item["status"] == "completed")
                .count() as i64;
            let indexing = items
                .iter()
                .filter(|item| matches!(item["status"].as_str(), Some("queued" | "processing" | "cancelling")))
                .count() as i64;
            let failed = items
                .iter()
                .filter(|item| item["status"] == "failed")
                .count() as i64;
            let cancelled = items
                .iter()
                .filter(|item| item["status"] == "cancelled")
                .count() as i64;
            archives = json!({
                "total": total,
                "ready": ready,
                "indexing": indexing,
                "failed": failed,
                "cancelled": cancelled,
            });
            let detail = if total == 0 {
                "Ready for your first PST or OST archive.".to_string()
            } else if indexing > 0 {
                format!("{ready} ready · {indexing} indexing")
            } else if failed > 0 {
                format!("{ready} ready · {failed} need attention")
            } else {
                format!("{ready} archive{} ready", if ready == 1 { "" } else { "s" })
            };
            checks.push(check(
                "archives",
                "Connected archives",
                if failed > 0 || total == 0 { "warn" } else { "ok" },
                detail,
            ));
        } else {
            checks.push(check(
                "archives",
                "Connected archives",
                "error",
                "Could not read archive history.",
            ));
        }
    } else {
        let error = conn.err().map(|value| value.to_string()).unwrap_or_default();
        checks.push(check(
            "database",
            "Archive database",
            "error",
            format!("Could not open {}: {error}", settings.db_path.display()),
        ));
        checks.push(check(
            "search",
            "Search index",
            "error",
            "Waiting for the archive database.",
        ));
        checks.push(check(
            "archives",
            "Connected archives",
            "error",
            "Waiting for the archive database.",
        ));
    }

    // The parser and converters are compiled into this executable. The check
    // is still useful in the startup panel as an explicit readiness signal.
    checks.push(check(
        "parser",
        "PST / OST engine",
        "ok",
        "Embedded Rust reader · PST + OST",
    ));

    let storage = storage_check(settings);
    checks.push(check(
        "storage",
        "Attachment store",
        if storage.0 { "ok" } else { "error" },
        storage.1,
    ));
    checks.push(check(
        "window",
        "Desktop window",
        if settings.headless { "warn" } else { "ok" },
        if settings.headless {
            "Headless API mode".to_string()
        } else {
            "Native desktop window".to_string()
        },
    ));

    let ok = database["ok"].as_bool() == Some(true)
        && search["ok"].as_bool() == Some(true)
        && checks.iter().all(|check| check["status"] != "error");

    json!({
        "ok": ok,
        "version": env!("CARGO_PKG_VERSION"),
        "engine": "rust",
        "mode": mode,
        "server_time": now_iso(),
        "database": database,
        "search": search,
        "archives": archives,
        "parser": {
            "ok": true,
            "engine": "embedded-rust",
            "formats": ["PST", "OST"],
        },
        "storage": {
            "ok": storage.0,
            "data_dir": settings.data_dir.to_string_lossy(),
            "storage_dir": settings.effective_storage_dir().to_string_lossy(),
            "writable": storage.0,
        },
        "checks": checks,
    })
}

fn database_counts(conn: &Connection) -> rusqlite::Result<(i64, i64, i64)> {
    let emails: i64 = conn.query_row("SELECT COUNT(*) FROM emails", [], |row| row.get(0))?;
    let attachments: i64 =
        conn.query_row("SELECT COUNT(*) FROM attachments", [], |row| row.get(0))?;
    let converted: i64 = conn.query_row(
        "SELECT COUNT(*) FROM attachments WHERE conversion_status='converted'",
        [],
        |row| row.get(0),
    )?;
    Ok((emails, attachments, converted))
}

fn search_counts(conn: &Connection) -> rusqlite::Result<(i64, i64)> {
    let emails: i64 = conn.query_row("SELECT COUNT(*) FROM emails_fts", [], |row| row.get(0))?;
    let attachments: i64 =
        conn.query_row("SELECT COUNT(*) FROM attachments_fts", [], |row| row.get(0))?;
    Ok((emails, attachments))
}

fn storage_check(settings: &Settings) -> (bool, String) {
    let storage_root = settings.effective_storage_dir();
    let test_path = storage_root
        .join(format!(".pst2md-write-test-{}", std::process::id()));
    let probe = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&test_path)
        .and_then(|mut file| {
            file.write_all(b"ok")?;
            file.flush()
        })
        .and_then(|_| std::fs::remove_file(&test_path));
    match probe {
        Ok(()) => (
            true,
            format!("Writable · {}", settings.attachments_dir().display()),
        ),
        Err(error) => (
            false,
            format!("Cannot write to {}: {error}", storage_root.display()),
        ),
    }
}

fn check(id: &str, label: &str, status: &str, detail: impl Into<String>) -> Value {
    json!({
        "id": id,
        "label": label,
        "status": status,
        "detail": detail.into(),
    })
}
