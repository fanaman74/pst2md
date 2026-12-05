export type ImportStatus =
  | "queued"
  | "processing"
  | "cancelling"
  | "completed"
  | "failed"
  | "cancelled";

export interface ImportJob {
  id: number;
  source_name: string;
  tags: string[];
  source_path: string;
  source_kind: "local" | "upload" | string;
  source_size: number | null;
  sha256: string | null;
  status: ImportStatus;
  stage: string;
  current_folder: string | null;
  backend: string | null;
  total_messages: number;
  processed_messages: number;
  emails_created: number;
  duplicates_skipped: number;
  attachments_extracted: number;
  attachments_converted: number;
  errors_skipped: number;
  eta_seconds: number | null;
  attempts: number;
  error: string | null;
  percent: number;
  created_at: string;
  started_at: string | null;
  finished_at: string | null;
  updated_at: string;
}

export interface ImportError {
  id: number;
  import_id: number;
  message_id: string | null;
  folder: string | null;
  scope: string;
  filename: string | null;
  error: string;
  created_at: string;
}

export interface ArchiveSummary extends ImportJob {
  email_count: number;
  attachment_count: number;
  earliest_date: string | null;
  latest_date: string | null;
}

export interface SenderFacet {
  value: string;
  name: string;
  count: number;
}

export interface FolderFacet {
  value: string;
  count: number;
}

export interface ArchiveStats {
  emails: number;
  attachments: number;
  attachments_converted: number;
  emails_with_attachments: number;
  earliest_date: string | null;
  latest_date: string | null;
  imports?: Record<string, number>;
  database_size?: number | null;
  errors?: number;
}

export interface Capabilities {
  engine?: string;
  selected: "embedded" | string | null;
  reason: string | null;
  pst_ingest_available: boolean;
}

export interface Overview {
  facets: {
    folders: FolderFacet[];
    senders: SenderFacet[];
    stats: ArchiveStats;
  };
  imports: ImportJob[];
  archives: ArchiveSummary[];
  stats: ArchiveStats;
  capabilities: Capabilities;
  limits: {
    max_pst_bytes: number;
    chunk_size: number;
    max_attachment_bytes: number;
  };
  server_time: string;
}

export interface SearchMatch {
  kind: "email" | "attachment";
  location: string;
  snippet: string;
  score: number;
  attachment_id: number | null;
  attachment_filename: string | null;
}

export interface SearchResult {
  id: number;
  message_id: string;
  synthetic_message_id: boolean;
  subject: string;
  sender_name: string;
  sender_address: string;
  sender_initials: string;
  recipients_to: string[];
  recipients_cc: string[];
  recipients_bcc: string[];
  date_utc: string | null;
  date_display: string | null;
  folder: string;
  has_attachments: boolean;
  attachment_count: number;
  raw_size: number;
  import_id: number;
  source_name: string;
  markdown_path: string | null;
  snippet: string;
  matches: SearchMatch[];
  mode: "search" | "browse";
  search_score?: number | null;
}

export interface SearchResponse {
  query: string;
  mode: "search" | "browse";
  page: number;
  per_page: number;
  total: number;
  total_pages: number;
  took_ms: number;
  results: SearchResult[];
  filters: {
    sender: string | null;
    folder: string | null;
    archive_id: number | null;
    date_from: string | null;
    date_to: string | null;
    has_attachments: boolean | null;
  };
}

export type StartupStatus = "ok" | "warn" | "error";

export interface StartupCheck {
  id: string;
  label: string;
  status: StartupStatus;
  detail: string;
}

export interface StartupReport {
  ok: boolean;
  version: string;
  engine: string;
  mode: "desktop" | "headless" | string;
  server_time: string;
  database: {
    ok: boolean;
    path: string;
    emails: number;
    attachments: number;
    attachments_converted: number;
    size_bytes: number;
  };
  search: {
    ok: boolean;
    engine: string;
    tokenizer: string;
    emails_indexed: number;
    attachments_indexed: number;
  };
  archives: {
    total: number;
    ready: number;
    indexing: number;
    failed: number;
    cancelled: number;
  };
  parser: {
    ok: boolean;
    engine: string;
    formats: string[];
  };
  storage: {
    ok: boolean;
    data_dir: string;
    storage_dir?: string;
    writable: boolean;
  };
  checks: StartupCheck[];
}

declare global {
  interface Window {
    __PST2MD_DESKTOP__?: boolean;
  }
}

export interface Attachment {
  id: number;
  email_id: number;
  filename: string;
  content_type: string | null;
  size_bytes: number;
  sha256: string | null;
  conversion_status: "converted" | "unsupported" | "failed" | "pending" | string;
  conversion_error: string | null;
  is_inline: number;
  created_at: string;
  has_markdown: boolean;
  download_url: string;
  markdown_url: string;
}

export interface EmailArchiveRef {
  id: number;
  source_name: string;
}

export interface EmailDetail extends Omit<SearchResult, "snippet" | "matches" | "mode" | "search_score"> {
  body_markdown: string;
  attachments: Attachment[];
  archives?: EmailArchiveRef[];
  markdown_download_url: string;
}

export interface AttachmentMarkdown {
  id: number;
  email_id: number;
  filename: string;
  conversion_status: string;
  conversion_error: string | null;
  markdown: string;
}

export interface UploadSession {
  upload_id: string;
  filename: string;
  total_size: number;
  chunk_size: number;
  total_chunks: number;
  received_chunks: number[];
  missing_chunks: number[];
  bytes_received: number;
  next_missing: number | null;
  status: string;
  import_id: number | null;
  resumed: boolean;
}

export interface UploadActivity {
  filename: string;
  phase: "uploading" | "assembling";
  percent: number;
  chunkIndex: number;
  totalChunks: number;
  bytesSent: number;
  totalBytes: number;
}

export interface SearchFilters {
  advancedSearch: boolean;
  sender: string;
  folder: string;
  archiveId: number | null;
  dateFrom: string;
  dateTo: string;
  attachments: "any" | "with" | "without";
}

export interface DatabaseLocation {
  path: string;
  pinned: boolean;
  pending_path: string | null;
  last_error: string | null;
  storage_path: string;
  storage_custom: boolean;
  storage_pinned: boolean;
  pending_storage_path: string | null;
  storage_last_error: string | null;
}
