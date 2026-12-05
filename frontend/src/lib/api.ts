import type {
  AttachmentMarkdown,
  EmailDetail,
  DatabaseLocation,
  ImportError,
  ImportJob,
  Overview,
  SearchFilters,
  SearchResponse,
  StartupReport,
  UploadActivity,
  UploadSession,
} from "../types";

export class ApiError extends Error {
  status: number;
  details: unknown;

  constructor(message: string, status: number, details: unknown = null) {
    super(message);
    this.name = "ApiError";
    this.status = status;
    this.details = details;
  }
}

async function readError(response: Response): Promise<ApiError> {
  let message = `${response.status} ${response.statusText}`;
  let details: unknown = null;
  try {
    const payload = await response.json();
    details = payload;
    if (typeof payload.detail === "string") {
      message = payload.detail;
    } else if (payload.detail && typeof payload.detail.message === "string") {
      message = payload.detail.message;
      details = payload.detail;
    } else if (typeof payload.message === "string") {
      message = payload.message;
    }
  } catch {
    // Keep the HTTP status text.
  }
  return new ApiError(message, response.status, details);
}

export async function api<T>(path: string, init: RequestInit = {}): Promise<T> {
  const headers = new Headers(init.headers);
  if (init.body && !headers.has("Content-Type") && typeof init.body === "string") {
    headers.set("Content-Type", "application/json");
  }
  const response = await fetch(path, { ...init, headers });
  if (!response.ok) throw await readError(response);
  if (response.status === 204) return undefined as T;
  return (await response.json()) as T;
}

function queryString(params: Record<string, string | number | boolean | null | undefined>): string {
  const search = new URLSearchParams();
  for (const [key, value] of Object.entries(params)) {
    if (value === null || value === undefined || value === "") continue;
    search.set(key, String(value));
  }
  const value = search.toString();
  return value ? `?${value}` : "";
}

export function fetchOverview(signal?: AbortSignal): Promise<Overview> {
  return api<Overview>("/api/overview", { signal });
}

export function fetchStartup(signal?: AbortSignal): Promise<StartupReport> {
  return api<StartupReport>("/api/startup", { signal });
}

export function fetchDatabaseLocation(signal?: AbortSignal): Promise<DatabaseLocation> {
  return api<DatabaseLocation>("/api/database", { signal });
}

export function requestDatabaseMove(folder: string): Promise<DatabaseLocation> {
  return api<DatabaseLocation>("/api/database/move", {
    method: "POST",
    body: JSON.stringify({ folder }),
  });
}

export function cancelDatabaseMove(): Promise<DatabaseLocation> {
  return api<DatabaseLocation>("/api/database/move", { method: "DELETE" });
}

export function requestStorageMove(folder: string): Promise<DatabaseLocation> {
  return api<DatabaseLocation>("/api/storage/move", {
    method: "POST",
    body: JSON.stringify({ folder }),
  });
}

export function cancelStorageMove(): Promise<DatabaseLocation> {
  return api<DatabaseLocation>("/api/storage/move", { method: "DELETE" });
}

export async function pickArchiveFile(): Promise<string | null> {
  const result = await api<{ path: string | null }>("/api/dialogs/pick-archive", {
    method: "POST",
  });
  return result.path;
}

export async function pickFolder(title?: string): Promise<string | null> {
  const result = await api<{ path: string | null }>("/api/dialogs/pick-folder", {
    method: "POST",
    body: JSON.stringify({ title }),
  });
  return result.path;
}

export function fetchImport(
  importId: number,
  signal?: AbortSignal,
): Promise<{ import: ImportJob; errors: ImportError[] }> {
  return api(`/api/imports/${importId}`, { signal });
}

export function deleteImport(importId: number): Promise<void> {
  return api(`/api/imports/${importId}`, { method: "DELETE" });
}

export function fetchSearch(
  query: string,
  filters: SearchFilters,
  page = 1,
  perPage = 30,
  signal?: AbortSignal,
): Promise<SearchResponse> {
  return api<SearchResponse>(
    `/api/search${queryString({
      q: query.trim() || null,
      literal: !filters.advancedSearch,
      sender: filters.sender || null,
      folder: filters.folder || null,
      archive_id: filters.archiveId ?? null,
      date_from: filters.dateFrom || null,
      date_to: filters.dateTo || null,
      has_attachments:
        filters.attachments === "any" ? null : filters.attachments === "with" ? true : false,
      page,
      per_page: perPage,
    })}`,
    { signal },
  );
}

export function fetchEmail(emailId: number, signal?: AbortSignal): Promise<EmailDetail> {
  return api<EmailDetail>(`/api/emails/${emailId}`, { signal });
}

export function fetchAttachmentMarkdown(
  attachmentId: number,
  signal?: AbortSignal,
): Promise<AttachmentMarkdown> {
  return api<AttachmentMarkdown>(`/api/attachments/${attachmentId}/markdown`, { signal });
}

export function createLocalImport(path: string, tags?: string[]): Promise<{ import: ImportJob }> {
  return api("/api/imports/local", {
    method: "POST",
    body: JSON.stringify({ path, tags }),
  });
}

export function cancelImport(importId: number): Promise<{ import: ImportJob }> {
  return api(`/api/imports/${importId}/cancel`, { method: "POST" });
}

export function retryImport(importId: number): Promise<{ import: ImportJob }> {
  return api(`/api/imports/${importId}/retry`, { method: "POST" });
}

function initUpload(file: File, tags?: string[]): Promise<UploadSession> {
  return api<UploadSession>("/api/uploads/init", {
    method: "POST",
    body: JSON.stringify({ filename: file.name, total_size: file.size, tags }),
  });
}

function fetchUpload(uploadId: string): Promise<UploadSession> {
  return api<UploadSession>(`/api/uploads/${uploadId}`);
}

function putChunk(
  uploadId: string,
  index: number,
  blob: Blob,
  signal?: AbortSignal,
): Promise<UploadSession & { received_chunk: number }> {
  return api(`/api/uploads/${uploadId}/chunks/${index}`, {
    method: "PUT",
    headers: { "Content-Type": "application/octet-stream" },
    body: blob,
    signal,
  });
}

function completeUpload(uploadId: string): Promise<{ import: ImportJob; already_completed: boolean }> {
  return api(`/api/uploads/${uploadId}/complete`, { method: "POST" });
}

function delay(ms: number): Promise<void> {
  return new Promise((resolve) => window.setTimeout(resolve, ms));
}

interface UploadCallbacks {
  onActivity: (activity: UploadActivity) => void;
  signal?: AbortSignal;
  tags?: string[];
}

export async function uploadArchive(
  file: File,
  { onActivity, signal, tags }: UploadCallbacks,
): Promise<ImportJob> {
  let session = await initUpload(file, tags);
  if (session.status === "completed" && session.import_id) {
    throw new ApiError(
      "This file is already completed. Choose it again to start a new import or use local path mode.",
      409,
    );
  }
  const totalChunks = session.total_chunks;
  const report = (phase: "uploading" | "assembling", chunkIndex: number) => {
    const percent =
      phase === "assembling"
        ? 100
        : Math.min(99, (session.bytes_received / Math.max(1, file.size)) * 100);
    onActivity({
      filename: file.name,
      phase,
      percent,
      chunkIndex,
      totalChunks,
      bytesSent: session.bytes_received,
      totalBytes: file.size,
    });
  };
  report("uploading", session.next_missing ?? 0);

  while (session.missing_chunks.length > 0) {
    if (signal?.aborted) throw new DOMException("Upload aborted", "AbortError");
    const index = session.missing_chunks[0];
    const start = index * session.chunk_size;
    const end = Math.min(file.size, start + session.chunk_size);
    const blob = file.slice(start, end);
    let lastError: unknown = null;
    let accepted = false;
    for (let attempt = 0; attempt < 3; attempt += 1) {
      try {
        const result = await putChunk(session.upload_id, index, blob, signal);
        session = { ...result };
        accepted = true;
        break;
      } catch (error) {
        if (error instanceof DOMException && error.name === "AbortError") throw error;
        lastError = error;
        if (attempt < 2) await delay(500 * 2 ** attempt);
      }
    }
    if (!accepted) {
      // A network error can hide a successful server-side PUT. Re-read session
      // state once before failing the whole upload.
      const refreshed = await fetchUpload(session.upload_id);
      if (refreshed.missing_chunks.includes(index)) {
        throw lastError instanceof Error
          ? lastError
          : new ApiError("Could not upload this chunk.", 0);
      }
      session = refreshed;
    }
    report("uploading", session.next_missing ?? 0);
  }

  onActivity({
    filename: file.name,
    phase: "assembling",
    percent: 100,
    chunkIndex: totalChunks,
    totalChunks,
    bytesSent: file.size,
    totalBytes: file.size,
  });
  const result = await completeUpload(session.upload_id);
  return result.import;
}
