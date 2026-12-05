-- pst2md shared SQLite schema. Safe to apply on every boot.
-- Existing table shapes remain compatible with libraries from the earlier engine.

CREATE TABLE IF NOT EXISTS imports (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    source_name TEXT NOT NULL,
    source_path TEXT NOT NULL,
    source_kind TEXT NOT NULL DEFAULT 'upload',
    source_size INTEGER,
    sha256 TEXT,
    tags TEXT NOT NULL DEFAULT '[]',
    status TEXT NOT NULL DEFAULT 'queued',
    stage TEXT NOT NULL DEFAULT 'queued',
    current_folder TEXT,
    backend TEXT,
    total_messages INTEGER NOT NULL DEFAULT 0,
    processed_messages INTEGER NOT NULL DEFAULT 0,
    emails_created INTEGER NOT NULL DEFAULT 0,
    duplicates_skipped INTEGER NOT NULL DEFAULT 0,
    attachments_extracted INTEGER NOT NULL DEFAULT 0,
    attachments_converted INTEGER NOT NULL DEFAULT 0,
    errors_skipped INTEGER NOT NULL DEFAULT 0,
    eta_seconds INTEGER,
    attempts INTEGER NOT NULL DEFAULT 0,
    error TEXT,
    created_at TEXT NOT NULL,
    started_at TEXT,
    updated_at TEXT NOT NULL,
    finished_at TEXT
);

CREATE INDEX IF NOT EXISTS idx_imports_status ON imports(status);
CREATE INDEX IF NOT EXISTS idx_imports_created ON imports(created_at DESC);

CREATE TABLE IF NOT EXISTS uploads (
    id TEXT PRIMARY KEY,
    filename TEXT NOT NULL,
    total_size INTEGER NOT NULL,
    chunk_size INTEGER NOT NULL,
    tags TEXT NOT NULL DEFAULT '[]',
    status TEXT NOT NULL DEFAULT 'pending',
    import_id INTEGER REFERENCES imports(id) ON DELETE SET NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    completed_at TEXT
);

CREATE INDEX IF NOT EXISTS idx_uploads_pending ON uploads(status, filename, total_size);

CREATE TABLE IF NOT EXISTS emails (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    import_id INTEGER NOT NULL REFERENCES imports(id) ON DELETE CASCADE,
    message_id TEXT NOT NULL,
    synthetic_message_id INTEGER NOT NULL DEFAULT 0,
    subject TEXT NOT NULL DEFAULT '',
    sender_name TEXT NOT NULL DEFAULT '',
    sender_address TEXT NOT NULL DEFAULT '',
    recipients_to TEXT NOT NULL DEFAULT '[]',
    recipients_cc TEXT NOT NULL DEFAULT '[]',
    recipients_bcc TEXT NOT NULL DEFAULT '[]',
    date_utc TEXT,
    folder TEXT NOT NULL DEFAULT '',
    body_markdown TEXT NOT NULL DEFAULT '',
    markdown_path TEXT,
    has_attachments INTEGER NOT NULL DEFAULT 0,
    attachment_count INTEGER NOT NULL DEFAULT 0,
    raw_size INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    UNIQUE(message_id)
);

CREATE INDEX IF NOT EXISTS idx_emails_import ON emails(import_id);
CREATE INDEX IF NOT EXISTS idx_emails_folder ON emails(folder);
CREATE INDEX IF NOT EXISTS idx_emails_date ON emails(date_utc DESC);
CREATE INDEX IF NOT EXISTS idx_emails_sender_addr ON emails(sender_address COLLATE NOCASE);
CREATE INDEX IF NOT EXISTS idx_emails_sender_name ON emails(sender_name COLLATE NOCASE);
CREATE INDEX IF NOT EXISTS idx_emails_has_att ON emails(has_attachments, date_utc DESC);

CREATE TABLE IF NOT EXISTS email_archives (
    import_id INTEGER NOT NULL REFERENCES imports(id) ON DELETE CASCADE,
    email_id INTEGER NOT NULL REFERENCES emails(id) ON DELETE CASCADE,
    PRIMARY KEY (import_id, email_id)
) WITHOUT ROWID;

CREATE INDEX IF NOT EXISTS idx_email_archives_email ON email_archives(email_id);

CREATE TRIGGER IF NOT EXISTS link_new_email_to_archive AFTER INSERT ON emails
BEGIN
    INSERT INTO email_archives (import_id, email_id) VALUES (NEW.import_id, NEW.id);
END;

CREATE TABLE IF NOT EXISTS attachments (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    email_id INTEGER NOT NULL REFERENCES emails(id) ON DELETE CASCADE,
    filename TEXT NOT NULL,
    content_type TEXT,
    size_bytes INTEGER NOT NULL DEFAULT 0,
    sha256 TEXT,
    raw_path TEXT,
    markdown_path TEXT,
    markdown_text TEXT,
    conversion_status TEXT NOT NULL DEFAULT 'pending',
    conversion_error TEXT,
    is_inline INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_attachments_email ON attachments(email_id);
CREATE INDEX IF NOT EXISTS idx_attachments_status ON attachments(conversion_status);

CREATE TABLE IF NOT EXISTS errors (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    import_id INTEGER NOT NULL REFERENCES imports(id) ON DELETE CASCADE,
    message_id TEXT,
    folder TEXT,
    scope TEXT NOT NULL DEFAULT 'message',
    filename TEXT,
    error TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_errors_import ON errors(import_id, id DESC);

CREATE VIRTUAL TABLE IF NOT EXISTS emails_fts USING fts5(
    email_id UNINDEXED,
    subject,
    sender,
    recipients,
    folder,
    body,
    tokenize = 'porter unicode61'
);

CREATE VIRTUAL TABLE IF NOT EXISTS attachments_fts USING fts5(
    attachment_id UNINDEXED,
    email_id UNINDEXED,
    filename,
    content,
    tokenize = 'porter unicode61'
);

-- Rust-engine-only resume cursor. The previous engine ignored unknown tables.
CREATE TABLE IF NOT EXISTS import_checkpoints (
    import_id INTEGER PRIMARY KEY REFERENCES imports(id) ON DELETE CASCADE,
    folder_id INTEGER NOT NULL,
    entry_id INTEGER NOT NULL,
    processed_messages INTEGER NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
