import { useEffect, useRef, useState, type CSSProperties } from "react";
import {
  AlertTriangle,
  Archive,
  Check,
  ChevronDown,
  ChevronRight,
  FileArchive,
  FolderInput,
  FolderOpen,
  HardDrive,
  Loader2,
  Lock,
  Plus,
  RefreshCw,
  Trash2,
  UploadCloud,
  X,
} from "lucide-react";
import type { Capabilities, ImportError, ImportJob, Overview, UploadActivity } from "../types";
import {
  ApiError,
  cancelImport,
  createLocalImport,
  deleteImport,
  fetchImport,
  pickArchiveFile,
  retryImport,
  uploadArchive,
} from "../lib/api";
import {
  clamp,
  cx,
  formatBytes,
  formatEta,
  formatNumber,
  formatRelative,
  folderName,
  stageLabel,
  statusTone,
} from "../lib/format";
interface IntakeModalProps {
  open: boolean;
  desktop?: boolean;
  focusImportId: number | null;
  imports: ImportJob[];
  capabilities: Capabilities | null;
  limits: Overview["limits"] | null;
  onClose: () => void;
  onImportStarted: (job: ImportJob) => void;
  onImportDeleted: (importId: number) => void;
  onUploadActivity: (activity: UploadActivity | null) => void;
  onNotify: (tone: "success" | "error" | "info", message: string) => void;
}

type Mode = "local" | "upload";
const ACCEPTED = ".pst,.ost";

function statusText(status: string): string {
  if (status === "completed") return "Indexed";
  if (status === "failed") return "Stopped";
  if (status === "cancelled") return "Cancelled";
  if (status === "cancelling") return "Cancelling";
  if (status === "queued") return "Queued";
  return "Indexing";
}

function statusClass(status: string): string {
  const tone = statusTone(status);
  if (tone === "active") return "active";
  if (tone === "done") return "done";
  if (tone === "error") return "error";
  return "muted";
}

function Badge({ status }: { status: string }) {
  return (
    <span className={`job-status-pill ${statusClass(status)}`}>
      {statusTone(status) === "active" ? <span className="pulse-dot" /> : null}
      {statusText(status)}
    </span>
  );
}

function JobProgress({ job }: { job: ImportJob }) {
  const percent = clamp(job.percent, 0, 100);
  const active = statusTone(job.status) === "active";
  const indeterminate = active && job.total_messages === 0;
  const [errorsOpen, setErrorsOpen] = useState(false);
  const [errorsLoading, setErrorsLoading] = useState(false);
  const [errorsList, setErrorsList] = useState<ImportError[]>([]);
  const [errorsFetchError, setErrorsFetchError] = useState<string | null>(null);

  useEffect(() => {
    setErrorsOpen(false);
    setErrorsList([]);
    setErrorsFetchError(null);
  }, [job.id]);

  useEffect(() => {
    if (!errorsOpen) return;
    const controller = new AbortController();
    setErrorsLoading(true);
    setErrorsFetchError(null);
    fetchImport(job.id, controller.signal)
      .then((payload) => {
        if (!controller.signal.aborted) setErrorsList(payload.errors);
      })
      .catch((reason: unknown) => {
        if (!controller.signal.aborted) {
          setErrorsFetchError(reason instanceof Error ? reason.message : "Could not load error log.");
        }
      })
      .finally(() => {
        if (!controller.signal.aborted) setErrorsLoading(false);
      });
    return () => controller.abort();
  }, [errorsOpen, job.id, job.errors_skipped]);

  return (
    <div className="import-progress-card">
      <div className="import-progress-top">
        <div className="min-w-0">
          <h3 className="import-progress-title" title={job.source_name}>
            {job.source_name}
          </h3>
          <p className="import-progress-file" title={job.source_path}>
            {stageLabel(job.stage)} · {formatBytes(job.source_size)}
            {job.backend ? ` · ${job.backend}` : ""}
          </p>
        </div>
        <Badge status={job.status} />
      </div>

      {job.tags.length > 0 ? (
        <p className="form-help mb-2 [overflow-wrap:anywhere]">
          <strong>Tags</strong> {job.tags.join(", ")}
        </p>
      ) : null}

      <div
        className={`progress-bar ${indeterminate ? "is-indeterminate" : ""}`}
        role="progressbar"
        aria-label="Archive indexing progress"
        aria-valuemin={0}
        aria-valuemax={100}
        aria-valuenow={indeterminate ? undefined : Math.round(percent)}
      >
        <span style={{ width: `${indeterminate ? 35 : percent}%` }} />
      </div>
      <div className="progress-caption">
        <span className="folder" title={job.current_folder ?? undefined}>
          {job.current_folder ? <FolderInput size={10} /> : null}
          {job.current_folder ??
            (job.status === "queued"
              ? "Waiting for a free worker"
              : job.status === "completed"
                ? "Index optimised and ready"
                : stageLabel(job.stage))}
        </span>
        <span className="percent">{indeterminate ? "working" : `${percent.toFixed(0)}%`}</span>
      </div>

      <div className="job-metrics">
        <div className="job-metric">
          <div className="job-metric-label">Indexed</div>
          <div className="job-metric-value">
            {formatNumber(job.processed_messages)}
            {job.total_messages > 0 ? <small> / {formatNumber(job.total_messages)}</small> : null}
          </div>
        </div>
        <div className="job-metric">
          <div className="job-metric-label">Attachments</div>
          <div className="job-metric-value">
            {formatNumber(job.attachments_converted)}
            <small> / {formatNumber(job.attachments_extracted)}</small>
          </div>
        </div>
        <div className="job-metric">
          <div className="job-metric-label">Errors skipped</div>
          <div className="job-metric-value">
            {job.errors_skipped > 0 ? (
              <button
                type="button"
                className="job-errors-trigger"
                onClick={() => setErrorsOpen((open) => !open)}
                aria-expanded={errorsOpen}
                title="Inspect skipped message and attachment errors"
              >
                {formatNumber(job.errors_skipped)}
                <ChevronDown
                  size={12}
                  style={{ transform: errorsOpen ? "rotate(180deg)" : undefined }}
                />
              </button>
            ) : (
              formatNumber(job.errors_skipped)
            )}
          </div>
        </div>
        <div className="job-metric">
          <div className="job-metric-label">Time left</div>
          <div className="job-metric-value" style={{ fontSize: 16 }}>
            {active ? formatEta(job.eta_seconds) : job.status === "completed" ? "Complete" : "—"}
          </div>
        </div>
      </div>

      {job.duplicates_skipped > 0 ? (
        <p className="mt-2 text-[9px] text-muted">
          {formatNumber(job.duplicates_skipped)} duplicate Message-ID
          {job.duplicates_skipped === 1 ? "" : "s"} skipped automatically.
        </p>
      ) : null}
      {job.error ? (
        <div className="job-error" role="alert">
          {job.error}
        </div>
      ) : null}

      {errorsOpen ? (
        <div className="import-errors-panel" aria-label="Import error details">
          <div className="import-errors-head">
            <span>Recent errors (up to 100)</span>
            <button
              type="button"
              className="text-button !text-[9px]"
              onClick={() => setErrorsOpen(false)}
            >
              Hide
            </button>
          </div>
          {errorsLoading ? (
            <div className="flex items-center gap-2 py-2 text-[10px] text-muted">
              <Loader2 size={12} className="spin" />
              Loading error log…
            </div>
          ) : errorsFetchError ? (
            <p className="text-[10px] text-rust">{errorsFetchError}</p>
          ) : errorsList.length === 0 ? (
            <p className="text-[10px] text-muted">No detailed error entries recorded.</p>
          ) : (
            <ul className="import-errors-list">
              {errorsList.map((entry) => (
                <li key={entry.id} className="import-error-item">
                  <div className="import-error-meta">
                    <span className="import-error-scope">{entry.scope}</span>
                    {entry.filename ? <span className="truncate">{entry.filename}</span> : null}
                    {entry.folder ? <span className="truncate text-muted">{entry.folder}</span> : null}
                  </div>
                  <p className="import-error-text">{entry.error}</p>
                </li>
              ))}
            </ul>
          )}
        </div>
      ) : null}
    </div>
  );
}

export function IntakeModal({
  open,
  desktop = false,
  focusImportId,
  imports,
  capabilities,
  limits,
  onClose,
  onImportStarted,
  onImportDeleted,
  onUploadActivity,
  onNotify,
}: IntakeModalProps) {
  const modalRef = useRef<HTMLDivElement>(null);
  const closeRef = useRef<HTMLButtonElement>(null);
  const previousFocus = useRef<HTMLElement | null>(null);
  const [mode, setMode] = useState<Mode>("local");
  const [localPath, setLocalPath] = useState("");
  const [file, setFile] = useState<File | null>(null);
  const [tagsInput, setTagsInput] = useState<string | null>(null);
  const [dragging, setDragging] = useState(false);
  const [submitting, setSubmitting] = useState(false);
  const [uploading, setUploading] = useState(false);
  const [formError, setFormError] = useState<string | null>(null);
  const [actionBusy, setActionBusy] = useState(false);
  const [confirmDeleteId, setConfirmDeleteId] = useState<number | null>(null);
  const [viewJobId, setViewJobId] = useState<number | null>(null);
  const [upload, setUpload] = useState<UploadActivity | null>(null);
  const fileInputRef = useRef<HTMLInputElement>(null);

  const backendAvailable = capabilities?.pst_ingest_available ?? true;
  const selectedJob = viewJobId !== null ? imports.find((job) => job.id === viewJobId) ?? null : null;
  const activeImport = imports.find((job) => statusTone(job.status) === "active") ?? null;
  const recent = imports.slice(0, 6);
  const tags = tagsInput?.split(",").map((tag) => tag.trim()).filter(Boolean);

  useEffect(() => {
    if (!open) return;
    previousFocus.current = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    setViewJobId(focusImportId);
    setConfirmDeleteId(null);
    setFormError(null);
    window.setTimeout(() => closeRef.current?.focus({ preventScroll: true }), 30);
    return () => {
      previousFocus.current?.focus?.({ preventScroll: true });
    };
  }, [open, focusImportId]);

  useEffect(() => {
    if (!open) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        onClose();
        return;
      }
      if (event.key !== "Tab" || !modalRef.current) return;
      const focusable = Array.from(
        modalRef.current.querySelectorAll<HTMLElement>(
          'button:not([disabled]), a[href], input:not([disabled]):not([type="hidden"]), select:not([disabled]), [tabindex]:not([tabindex="-1"])',
        ),
      ).filter((element) => element.offsetParent !== null);
      if (!focusable.length) return;
      const first = focusable[0];
      const last = focusable[focusable.length - 1];
      if (event.shiftKey && document.activeElement === first) {
        event.preventDefault();
        last.focus();
      } else if (!event.shiftKey && document.activeElement === last) {
        event.preventDefault();
        first.focus();
      }
    };
    document.addEventListener("keydown", onKeyDown);
    return () => document.removeEventListener("keydown", onKeyDown);
  }, [open, onClose]);

  function chooseFile(candidate: File | null) {
    setFormError(null);
    if (!candidate) {
      setFile(null);
      return;
    }
    const lower = candidate.name.toLowerCase();
    if (!lower.endsWith(".pst") && !lower.endsWith(".ost")) {
      setFormError("Choose a .pst or .ost archive.");
      return;
    }
    if (limits && candidate.size > limits.max_pst_bytes) {
      setFormError(`This archive is larger than the ${formatBytes(limits.max_pst_bytes)} limit.`);
      return;
    }
    if (candidate.size === 0) {
      setFormError("That file is empty.");
      return;
    }
    setFile(candidate);
  }

  async function submitLocal() {
    if (!localPath.trim()) {
      setFormError("Enter the full path to a PST or OST file on this computer.");
      return;
    }
    if (!backendAvailable) {
      setFormError("The embedded PST/OST parser is unavailable.");
      return;
    }
    setSubmitting(true);
    setFormError(null);
    try {
      const response = await createLocalImport(localPath.trim(), tags);
      setTagsInput(null);
      onImportStarted(response.import);
      setViewJobId(response.import.id);
      onNotify("success", "Archive added to the local intake queue.");
    } catch (error) {
      const message = error instanceof ApiError ? error.message : "The archive could not be added.";
      setFormError(message);
      onNotify("error", message);
    } finally {
      setSubmitting(false);
    }
  }

  async function submitUpload() {
    if (!file) {
      setFormError("Choose a PST or OST archive first.");
      return;
    }
    if (!backendAvailable) {
      setFormError("The embedded PST/OST parser is unavailable.");
      return;
    }
    setUploading(true);
    setSubmitting(true);
    setFormError(null);
    try {
      const job = await uploadArchive(file, {
        tags,
        onActivity: (activity) => {
          setUpload(activity);
          onUploadActivity(activity);
        },
      });
      onUploadActivity(null);
      setUpload(null);
      onImportStarted(job);
      setViewJobId(job.id);
      setTagsInput(null);
      setFile(null);
      setMode("local");
      onNotify("success", "Archive uploaded and queued for indexing.");
    } catch (error) {
      const message =
        error instanceof ApiError
          ? error.message
          : error instanceof Error
            ? error.message
            : "The upload did not complete.";
      setFormError(
        message.includes("resume") || message.includes("missing")
          ? message
          : `${message} Uploaded chunks are safe; choose the same file and try again to resume.`,
      );
      onNotify("error", "Archive upload was interrupted. You can resume it.");
      onUploadActivity(null);
      setUpload(null);
    } finally {
      setUploading(false);
      setSubmitting(false);
    }
  }

  async function handleCancel(job: ImportJob) {
    setActionBusy(true);
    try {
      const result = await cancelImport(job.id);
      onImportStarted(result.import);
      onNotify("info", "Cancelling after the current batch.");
    } catch (error) {
      onNotify("error", error instanceof Error ? error.message : "Could not cancel the import.");
    } finally {
      setActionBusy(false);
    }
  }

  async function handleRetry(job: ImportJob) {
    setActionBusy(true);
    try {
      const result = await retryImport(job.id);
      onImportStarted(result.import);
      setViewJobId(result.import.id);
      onNotify("info", "Import re-queued. Existing batches will not be duplicated.");
    } catch (error) {
      onNotify("error", error instanceof Error ? error.message : "Could not retry the import.");
    } finally {
      setActionBusy(false);
    }
  }

  async function browseLocalArchive() {
    setFormError(null);
    try {
      const picked = await pickArchiveFile();
      if (picked) setLocalPath(picked);
    } catch (error) {
      setFormError(error instanceof Error ? error.message : "Could not open the file picker.");
    }
  }

  async function handleDelete(job: ImportJob) {
    setActionBusy(true);
    try {
      await deleteImport(job.id);
      setConfirmDeleteId(null);
      setViewJobId(null);
      onImportDeleted(job.id);
      onNotify("success", `Removed "${job.source_name}" from the library.`);
    } catch (error) {
      onNotify("error", error instanceof Error ? error.message : "Could not remove the archive.");
    } finally {
      setActionBusy(false);
    }
  }

  function openJob(job: ImportJob) {
    setConfirmDeleteId(null);
    setViewJobId(job.id);
  }

  function startAnother() {
    setViewJobId(null);
    setFormError(null);
    setMode("local");
    window.setTimeout(() => fileInputRef.current?.focus({ preventScroll: true }), 20);
  }

  if (!open) return null;

  const busy = submitting || uploading;
  const submit = mode === "local" ? submitLocal : submitUpload;
  const modalTitle = selectedJob
    ? selectedJob.status === "completed"
      ? "Archive indexed."
      : selectedJob.status === "failed"
        ? "Intake stopped."
        : "Indexing in progress."
    : uploading
      ? "Sending your archive."
      : "Bring a mailbox in.";
  const modalSubtitle = selectedJob
    ? selectedJob.status === "completed"
      ? "The index is optimised. Every readable word is now on the shelf."
      : "Live progress is streamed straight from the local worker."
    : uploading
      ? "The file moves through a resumable chunk pipeline into a local source file."
      : "Read locally. Convert to Markdown. Keep the originals. Nothing is uploaded to a service.";

  return (
    <div
      className="modal-backdrop"
      role="presentation"
      onMouseDown={(event) => {
        if (event.target === event.currentTarget) onClose();
      }}
    >
      <div
        ref={modalRef}
        className="modal-card"
        role="dialog"
        aria-modal="true"
        aria-labelledby="intake-title"
        tabIndex={-1}
      >
        <div className="modal-header">
          <div>
            <h2 className="modal-title" id="intake-title">
              {modalTitle}
            </h2>
            <p className="modal-subtitle">{modalSubtitle}</p>
          </div>
          <button ref={closeRef} type="button" className="modal-close" onClick={onClose} aria-label="Close intake">
            <X size={15} />
          </button>
        </div>

        <div className="modal-body">
          {capabilities !== null && !capabilities.pst_ingest_available ? (
            <div className="capability-banner" role="alert">
              <AlertTriangle size={15} className="mt-0.5 shrink-0" />
              <span>
                <strong>PST/OST engine unavailable.</strong>{" "}
                {capabilities?.reason ?? "Restart pst2md and try again."}
              </span>
            </div>
          ) : null}

          {selectedJob ? (
            <>
              <JobProgress job={selectedJob} />
              <div className="job-actions">
                {statusTone(selectedJob.status) === "active" ? (
                  <button
                    type="button"
                    className="secondary-button"
                    onClick={() => void handleCancel(selectedJob)}
                    disabled={actionBusy || selectedJob.status === "cancelling"}
                  >
                    {actionBusy ? <Loader2 size={12} className="spin" /> : null}
                    {selectedJob.status === "cancelling" ? "Cancelling…" : "Cancel import"}
                  </button>
                ) : null}
                {selectedJob.status === "failed" || selectedJob.status === "cancelled" ? (
                  <button
                    type="button"
                    className="secondary-button"
                    onClick={() => void handleRetry(selectedJob)}
                    disabled={actionBusy}
                  >
                    {actionBusy ? <Loader2 size={12} className="spin" /> : <RefreshCw size={12} />}
                    Retry import
                  </button>
                ) : null}
                {statusTone(selectedJob.status) !== "active" ? (
                  confirmDeleteId === selectedJob.id ? (
                    <>
                      <button
                        type="button"
                        className="danger-button"
                        onClick={() => void handleDelete(selectedJob)}
                        disabled={actionBusy}
                      >
                        {actionBusy ? <Loader2 size={12} className="spin" /> : <Trash2 size={12} />}
                        Confirm remove
                      </button>
                      <button
                        type="button"
                        className="secondary-button"
                        onClick={() => setConfirmDeleteId(null)}
                        disabled={actionBusy}
                      >
                        Keep
                      </button>
                    </>
                  ) : (
                    <button
                      type="button"
                      className="secondary-button"
                      onClick={() => setConfirmDeleteId(selectedJob.id)}
                      disabled={actionBusy}
                      title="Remove this archive and its exclusive emails from the library (original local PST is never touched)"
                    >
                      <Trash2 size={12} />
                      Remove
                    </button>
                  )
                ) : null}
                <button type="button" className="secondary-button" onClick={startAnother}>
                  <Plus size={12} />
                  Add another
                </button>
                {selectedJob.status === "completed" ? (
                  <button type="button" className="primary-button" onClick={onClose}>
                    <Check size={13} />
                    Search the archive
                  </button>
                ) : null}
              </div>

              {recent.length > 1 ? (
                <>
                  <hr className="section-rule" />
                  <div className="recent-title">Recent intakes</div>
                  <div className="recent-list">
                    {recent.map((job) => (
                      <button
                        type="button"
                        key={job.id}
                        className={cx("recent-row", job.id === selectedJob.id && "is-active")}
                        onClick={() => openJob(job)}
                      >
                        <Archive size={14} className="shrink-0 text-muted" />
                        <span className="recent-info">
                          <span className="recent-name">{job.source_name}</span>
                          <span className="recent-meta">
                            {formatRelative(job.created_at)} · {formatNumber(job.emails_created)} indexed
                          </span>
                        </span>
                        <span className={`mini-status ${statusClass(job.status)}`}>
                          <span className="dot" />
                          {statusText(job.status)}
                        </span>
                        <ChevronRight size={12} className="text-muted" />
                      </button>
                    ))}
                  </div>
                </>
              ) : null}
            </>
          ) : uploading ? (
            <>
              <div className="upload-progress">
                <div className="upload-progress-title">
                  <span>{upload?.phase === "assembling" ? "Assembling the archive" : "Sending the archive"}</span>
                  <span>{upload ? `${Math.round(upload.percent)}%` : "preparing"}</span>
                </div>
                <div
                  className={`progress-bar ${upload ? "" : "is-indeterminate"}`}
                  role="progressbar"
                  aria-label="Archive upload progress"
                  aria-valuemin={0}
                  aria-valuemax={100}
                  aria-valuenow={upload ? Math.round(upload.percent) : undefined}
                >
                  <span style={{ width: `${Math.max(2, upload?.percent ?? 35)}%` }} />
                </div>
                <div className="upload-sub">
                  {!upload
                    ? "Opening a resumable upload session…"
                    : upload.phase === "assembling"
                      ? "Writing one local source file. This can take a while for very large archives."
                      : `Chunk ${Math.min(upload.chunkIndex + 1, upload.totalChunks)} of ${upload.totalChunks} · ${formatBytes(upload.bytesSent)} of ${formatBytes(upload.totalBytes)}`}
                </div>
                <p className="form-help mt-2">
                  Uploads resume automatically if the connection drops. Closing this sheet minimises
                  the intake; the header keeps showing progress.
                </p>
              </div>
              <div className="flex items-center justify-center gap-2 py-5 text-[10px] text-muted">
                <Loader2 size={13} className="spin" />
                {upload?.phase === "assembling" ? "Assembling locally…" : "Sending chunks to this machine…"}
              </div>
            </>
          ) : (
            <>
              {activeImport ? (
                <button type="button" className="job-pill mb-4 w-full !max-w-none !justify-start" onClick={() => openJob(activeImport)}>
                  <span
                    className="mini-progress"
                    style={{ "--job-percent": Math.max(4, activeImport.percent) } as CSSProperties}
                  />
                  <span className="job-label !flex-1 text-left">
                    {activeImport.source_name}
                    <span className="ml-1 text-muted">{Math.round(activeImport.percent)}%</span>
                  </span>
                  <ChevronRight size={12} />
                </button>
              ) : null}

              <div className="mode-tabs" role="tablist" aria-label="Import method">
                <button
                  type="button"
                  role="tab"
                  aria-selected={mode === "local"}
                  className={mode === "local" ? "is-active" : ""}
                  onClick={() => setMode("local")}
                  disabled={uploading}
                >
                  <HardDrive size={13} />
                  Local path
                </button>
                <button
                  type="button"
                  role="tab"
                  aria-selected={mode === "upload"}
                  className={mode === "upload" ? "is-active" : ""}
                  onClick={() => setMode("upload")}
                  disabled={uploading}
                >
                  <UploadCloud size={13} />
                  Upload a copy
                </button>
              </div>

              {mode === "local" ? (
                <div className="form-section">
                  <label className="form-label" htmlFor="local-path">
                    Path on this computer
                  </label>
                  <div className="path-input-row">
                    <input
                      id="local-path"
                      className="path-input"
                      value={localPath}
                      onChange={(event) => setLocalPath(event.target.value)}
                      placeholder={"D:\\Archives\\outlook.pst"}
                      spellCheck={false}
                      autoComplete="off"
                      onKeyDown={(event) => {
                        if (event.key === "Enter" && !busy) void submitLocal();
                      }}
                    />
                    {desktop ? (
                      <button
                        type="button"
                        className="secondary-button shrink-0"
                        onClick={() => void browseLocalArchive()}
                        disabled={busy}
                        title="Browse for a .pst or .ost file"
                      >
                        <FolderOpen size={13} />
                        Browse…
                      </button>
                    ) : null}
                  </div>
                  <p className="form-help">
                    The archive is read in place — a 15 GB file is not copied. Use an absolute path
                    (or a path relative to the server's working directory).
                  </p>
                </div>
              ) : (
                <div className="form-section">
                  <div
                    className={cx("dropzone", dragging && "is-dragging")}
                    onDragOver={(event) => {
                      event.preventDefault();
                      setDragging(true);
                    }}
                    onDragLeave={(event) => {
                      if (!event.currentTarget.contains(event.relatedTarget as Node)) setDragging(false);
                    }}
                    onDrop={(event) => {
                      event.preventDefault();
                      setDragging(false);
                      const dropped = event.dataTransfer.files?.[0] ?? null;
                      chooseFile(dropped);
                    }}
                  >
                    <span className="dropzone-icon">
                      <UploadCloud size={18} strokeWidth={1.7} />
                    </span>
                    <p className="dropzone-title">Drop an Outlook archive here</p>
                    <p className="dropzone-sub">
                      or{" "}
                      <label htmlFor="pst-file" className="cursor-pointer font-medium text-pine underline underline-offset-2">
                        choose a .pst / .ost file
                      </label>
                    </p>
                    <input
                      id="pst-file"
                      ref={fileInputRef}
                      type="file"
                      accept={ACCEPTED}
                      onChange={(event) => chooseFile(event.target.files?.[0] ?? null)}
                    />
                    <p className="upload-note">
                      <Lock size={9} />
                      Sent only to the pst2md process on this machine, in {formatBytes(limits?.chunk_size ?? 50 * 1024 * 1024)} chunks.
                    </p>
                  </div>

                  {file ? (
                    <div className="selected-file">
                      <span className="file-icon">
                        <FileArchive size={14} />
                        <span>PST</span>
                      </span>
                      <span className="selected-file-info">
                        <span className="selected-file-name">{file.name}</span>
                        <span className="selected-file-meta">
                          {formatBytes(file.size)} · resumable chunk upload
                        </span>
                      </span>
                      <button
                        type="button"
                        className="icon-button !h-7 !w-7"
                        onClick={() => {
                          setFile(null);
                          if (fileInputRef.current) fileInputRef.current.value = "";
                        }}
                        aria-label="Remove selected file"
                        disabled={uploading}
                      >
                        <X size={12} />
                      </button>
                    </div>
                  ) : null}

                </div>
              )}

              <div className="form-section">
                <label className="form-label" htmlFor="archive-tags">Tags (optional)</label>
                <input
                  id="archive-tags"
                  className="path-input"
                  value={tagsInput ?? ""}
                  onChange={(event) => setTagsInput(event.target.value)}
                  placeholder="Finance, 2024"
                  aria-describedby="archive-tags-help"
                  autoComplete="off"
                  disabled={busy}
                />
                <p id="archive-tags-help" className="form-help">Separate tags with commas.</p>
                <div className="form-actions">
                  <button
                    type="button"
                    className="primary-button"
                    onClick={() => void submit()}
                    disabled={busy || !backendAvailable || (mode === "upload" && !file)}
                  >
                    {busy ? <Loader2 size={13} className="spin" /> : mode === "local"
                      ? <FolderInput size={13} />
                      : <UploadCloud size={13} />}
                    {mode === "local" ? "Add from disk" : "Upload & ingest"}
                  </button>
                </div>
              </div>

              {formError ? (
                <div className="form-error" role="alert">
                  <AlertTriangle size={13} className="mt-0.5 shrink-0" />
                  <span>{formError}</span>
                </div>
              ) : null}

              {recent.length > 0 ? (
                <>
                  <hr className="section-rule" />
                  <div className="recent-title">
                    <span>Recent intakes</span>
                    <span>{imports.length} total</span>
                  </div>
                  <div className="recent-list">
                    {recent.map((job) => (
                      <button type="button" key={job.id} className="recent-row" onClick={() => openJob(job)}>
                        <Archive size={14} className="shrink-0 text-muted" />
                        <span className="recent-info">
                          <span className="recent-name">{job.source_name}</span>
                          <span className="recent-meta">
                            {formatRelative(job.created_at)} · {formatNumber(job.emails_created)} indexed
                            {job.current_folder ? ` · ${folderName(job.current_folder)}` : ""}
                          </span>
                        </span>
                        <span className={`mini-status ${statusClass(job.status)}`}>
                          <span className="dot" />
                          {statusText(job.status)}
                        </span>
                        <ChevronRight size={12} className="text-muted" />
                      </button>
                    ))}
                  </div>
                </>
              ) : (
                <p className="mt-5 text-center text-[10px] text-muted">
                  No intakes yet. Add an archive above to begin.
                </p>
              )}
            </>
          )}
        </div>

        <div className="modal-footer">
          <span className="flex items-center gap-1.5 text-[9px] uppercase tracking-[0.1em] text-muted">
            <Lock size={9} />
            Processed entirely on this machine
          </span>
          <button type="button" className="secondary-button" onClick={onClose}>
            {uploading ? "Minimise" : "Close"}
          </button>
        </div>
      </div>
    </div>
  );
}
