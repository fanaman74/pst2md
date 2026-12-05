use std::path::PathBuf;
use std::sync::Arc;

use pst2md::config::Settings;
use pst2md::db;
use pst2md::events::EventBroker;
use pst2md::importer::{new_cancel_token, run_import};

#[test]
fn imports_real_pst_end_to_end() {
    let Some(path) = std::env::var_os("PST2MD_TEST_PST").map(PathBuf::from) else {
        eprintln!("skipping: PST2MD_TEST_PST is not set");
        return;
    };
    if !path.is_file() {
        eprintln!("skipping: fixture does not exist");
        return;
    }
    let temp = tempfile::tempdir().expect("temp dir");
    let data_dir = temp.path().to_path_buf();
    let settings = Arc::new(Settings {
        data_dir: data_dir.clone(),
        db_path: data_dir.join("pst2md.db"),
        db_path_pinned: false,
        storage_dir: None,
        storage_dir_pinned: false,
        host: "127.0.0.1".parse().unwrap(),
        port: 0,
        chunk_size: 50 * 1024 * 1024,
        max_pst_bytes: 15 * 1024_u64.pow(3),
        max_attachment_bytes: 250 * 1024 * 1024,
        max_body_bytes: 20 * 1024 * 1024,
        batch_size: 25,
        max_xlsx_rows: 10_000,
        max_spreadsheet_cols: 64,
        max_pdf_pages: 2000,
        headless: true,
        allowed_source_dirs: Vec::new(),
    });
    settings.ensure_directories().expect("dirs");
    db::init_db(&settings.db_path).expect("init db");
    let conn = db::open_db(&settings.db_path).expect("db");
    let size = std::fs::metadata(&path).unwrap().len() as i64;
    let import = db::insert_import(
        &conn,
        path.file_name().unwrap().to_string_lossy().as_ref(),
        path.to_string_lossy().as_ref(),
        "local",
        Some(size),
        None,
        &[],
    )
    .expect("insert import");
    drop(conn);

    let broker = EventBroker::new();
    let cancel = new_cancel_token();
    run_import(import.id, settings.clone(), broker, cancel);

    let conn = db::open_db(&settings.db_path).expect("db");
    let row = db::get_import(&conn, import.id).expect("import query").expect("row");
    println!(
        "status={} processed={} created={} dup={} attachments={} errors={} stage={} err={:?}",
        row.status,
        row.processed_messages,
        row.emails_created,
        row.duplicates_skipped,
        row.attachments_extracted,
        row.errors_skipped,
        row.stage,
        row.error
    );
    assert_eq!(row.status, "completed", "import failed: {:?}", row.error);
    assert!(row.processed_messages > 1000);
    assert!(row.emails_created > 1000);
    assert!(row.attachments_extracted > 0);
    let emails: i64 = conn
        .query_row("SELECT COUNT(*) FROM emails", [], |row| row.get(0))
        .unwrap();
    assert_eq!(emails, row.emails_created);
    let markdown_paths: Vec<String> = conn
        .prepare("SELECT markdown_path FROM emails WHERE markdown_path IS NOT NULL")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(markdown_paths.len() as i64, emails);
    assert!(markdown_paths.iter().all(|path| std::path::Path::new(path).is_file()));

    let hits: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM emails_fts WHERE emails_fts MATCH 'energy'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(hits > 0);
    let attachment_hits: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM attachments_fts WHERE attachments_fts MATCH 'excel OR model OR pdf'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    println!("hits={hits} attachment_hits={attachment_hits}");
}
