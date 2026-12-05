import { useEffect, useRef } from "react";
import {
  AlertTriangle,
  Archive,
  ArrowRight,
  CheckCircle2,
  Cpu,
  Database,
  HardDrive,
  Loader2,
  RefreshCw,
  Search,
  ShieldCheck,
  X,
  XCircle,
} from "lucide-react";
import type { StartupCheck, StartupReport, StartupStatus } from "../types";
import { formatBytes, formatNumber } from "../lib/format";
import { DatabaseLocationPanel } from "./DatabaseLocationPanel";

interface StartupModalProps {
  open: boolean;
  report: StartupReport | null;
  loading: boolean;
  error: string | null;
  desktop: boolean;
  onRetry: () => void;
  onClose: () => void;
  onAddArchive: () => void;
}

function CheckIcon({ id }: { id: string }) {
  if (id === "database") return <Database size={14} strokeWidth={1.6} />;
  if (id === "search") return <Search size={14} strokeWidth={1.6} />;
  if (id === "parser") return <Cpu size={14} strokeWidth={1.6} />;
  if (id === "storage") return <HardDrive size={14} strokeWidth={1.6} />;
  if (id === "archives") return <Archive size={14} strokeWidth={1.6} />;
  return <ShieldCheck size={14} strokeWidth={1.6} />;
}

function StatusMark({ status }: { status: StartupStatus }) {
  if (status === "ok") return <CheckCircle2 size={15} strokeWidth={1.8} />;
  if (status === "warn") return <AlertTriangle size={15} strokeWidth={1.8} />;
  return <XCircle size={15} strokeWidth={1.8} />;
}

function CheckRow({ check, index, desktop }: { check: StartupCheck; index: number; desktop: boolean }) {
  const detail =
    check.id === "window" && desktop && check.status === "warn"
      ? { ...check, status: "ok" as const, detail: "Native desktop window" }
      : check;
  return (
    <li className={`startup-check ${detail.status}`} style={{ animationDelay: `${120 + index * 55}ms` }}>
      <span className="startup-check-icon">
        <CheckIcon id={detail.id} />
      </span>
      <span className="startup-check-copy">
        <span className="startup-check-label">{detail.label}</span>
        <span className="startup-check-detail">{detail.detail}</span>
      </span>
      <span className="startup-check-status" aria-label={detail.status}>
        <StatusMark status={detail.status} />
      </span>
    </li>
  );
}

export function StartupModal({
  open,
  report,
  loading,
  error,
  desktop,
  onRetry,
  onClose,
  onAddArchive,
}: StartupModalProps) {
  const primaryRef = useRef<HTMLButtonElement>(null);
  const panelRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!open) return;
    const timer = window.setTimeout(() => primaryRef.current?.focus({ preventScroll: true }), 80);
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        onClose();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => {
      window.clearTimeout(timer);
      window.removeEventListener("keydown", onKeyDown);
    };
  }, [open, onClose]);

  if (!open) return null;

  const healthy = report?.ok ?? false;
  const checks = report?.checks ?? [];
  const noArchives = (report?.archives.total ?? 0) === 0;
  const title = loading
    ? "Opening your archive…"
    : error
      ? "The local service needs a nudge."
      : healthy
        ? "Everything is connected."
        : "Some checks need attention.";
  const subtitle = loading
    ? "Checking the database, search index, parser, and attachment store."
    : error
      ? error
      : noArchives
        ? "Your local reading room is ready. Bring in a PST or OST to begin."
        : "Your letters, search index, and originals are ready on this machine.";

  return (
    <div
      className="startup-backdrop"
      role="presentation"
      onMouseDown={(event) => {
        if (event.target === event.currentTarget) onClose();
      }}
    >
      <div
        ref={panelRef}
        className="startup-card"
        role="dialog"
        aria-modal="true"
        aria-labelledby="startup-title"
      >
        <div className="startup-aurora" aria-hidden="true" />
        <button type="button" className="startup-close" onClick={onClose} aria-label="Close connection status">
          <X size={15} />
        </button>

        <header className="startup-head">
          <div className="startup-brand-row">
            <span className="startup-mark" aria-hidden="true">
              <svg width="26" height="26" viewBox="0 0 24 24" fill="none">
                <path
                  d="M4 8.4 12 3.5l8 4.9v7.2l-8 4.9-8-4.9V8.4Z"
                  stroke="currentColor"
                  strokeWidth="1.3"
                  strokeLinejoin="round"
                />
                <path d="m4.5 8.7 7.5 4.4 7.5-4.4M12 13.1v6.5" stroke="#e1b46c" strokeWidth="1.3" />
              </svg>
            </span>
            <span className="startup-wordmark">pst2md</span>
            <span className={`startup-mode ${desktop ? "is-desktop" : ""}`}>
              <span className="dot" />
              {desktop ? "Desktop app" : "Local preview"}
            </span>
          </div>
          <h2 id="startup-title">{title}</h2>
          <p className="startup-subtitle">{subtitle}</p>
        </header>

        {loading ? (
          <div className="startup-loading" role="status" aria-live="polite">
            <span className="startup-loader">
              <span />
              <span />
              <span />
              <Loader2 size={18} className="spin" />
            </span>
            <div>
              <strong>Checking local systems</strong>
              <span>Database · FTS5 index · PST engine · attachments</span>
            </div>
          </div>
        ) : error ? (
          <div className="startup-error" role="alert">
            <XCircle size={18} className="shrink-0" />
            <div>
              <strong>The local API did not answer.</strong>
              <p>{error}</p>
            </div>
          </div>
        ) : (
          <>
            <ul className="startup-checks">
              {checks.map((check, index) => (
                <CheckRow key={check.id} check={check} index={index} desktop={desktop} />
              ))}
            </ul>

            <div className="startup-stats">
              <div>
                <span className="startup-stat-value">{formatNumber(report?.archives.ready ?? 0)}</span>
                <span className="startup-stat-label">archives</span>
              </div>
              <div>
                <span className="startup-stat-value">{formatNumber(report?.database.emails ?? 0)}</span>
                <span className="startup-stat-label">letters</span>
              </div>
              <div>
                <span className="startup-stat-value">{formatNumber(report?.database.attachments ?? 0)}</span>
                <span className="startup-stat-label">attachments</span>
              </div>
              <div>
                <span className="startup-stat-value">{formatBytes(report?.database.size_bytes ?? 0)}</span>
                <span className="startup-stat-label">library</span>
              </div>
            </div>

            <DatabaseLocationPanel desktop={desktop} />

            {report?.mode === "headless" && !desktop ? (
              <div className="startup-note">
                <ShieldCheck size={12} />
                This is the headless local service. Launch <strong>pst2md.exe</strong> without
                <code> --headless</code> for the desktop window.
              </div>
            ) : null}
          </>
        )}

        <footer className="startup-foot">
          <span className="startup-privacy">
            <ShieldCheck size={10} />
            Local only · no cloud · v{report?.version ?? "—"}
          </span>
          <div className="startup-actions">
            {!loading ? (
              <button type="button" className="startup-recheck" onClick={onRetry}>
                <RefreshCw size={11} />
                Recheck
              </button>
            ) : null}
            <button
              ref={primaryRef}
              type="button"
              className="startup-enter"
              onClick={noArchives && !error ? onAddArchive : onClose}
              disabled={loading}
            >
              {noArchives && !error ? "Add your first archive" : "Enter reading room"}
              {noArchives && !error ? <span className="startup-plus">+</span> : <ArrowRight size={13} />}
            </button>
          </div>
        </footer>

      </div>
    </div>
  );
}
