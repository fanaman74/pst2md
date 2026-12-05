import type { CSSProperties } from "react";
import { CloudOff, History, Plus, ShieldCheck } from "lucide-react";
import type { ArchiveStats, ImportJob, UploadActivity } from "../types";
import { formatNumber, stageLabel } from "../lib/format";

interface HeaderProps {
  stats: ArchiveStats | null;
  activeImport: ImportJob | null;
  uploadActivity: UploadActivity | null;
  connected: boolean;
  archiveCount: number;
  onAddArchive: () => void;
  onOpenJob: (importId?: number) => void;
  onOpenStatus: () => void;
}

function BrandMark() {
  return (
    <span className="brand-mark" aria-hidden="true">
      <svg width="22" height="22" viewBox="0 0 24 24" fill="none">
        <path
          d="M4 8.4 12 3.5l8 4.9v7.2l-8 4.9-8-4.9V8.4Z"
          stroke="currentColor"
          strokeWidth="1.35"
          strokeLinejoin="round"
        />
        <path d="m4.5 8.7 7.5 4.4 7.5-4.4M12 13.1v6.5" stroke="#e1b46c" strokeWidth="1.35" />
      </svg>
    </span>
  );
}

export function Header({
  stats,
  activeImport,
  uploadActivity,
  connected,
  archiveCount,
  onAddArchive,
  onOpenJob,
  onOpenStatus,
}: HeaderProps) {
  const activePercent = uploadActivity
    ? Math.round(uploadActivity.percent)
    : activeImport
      ? Math.round(activeImport.percent)
      : 0;
  const activeLabel = uploadActivity
    ? `Uploading ${activePercent}%`
    : activeImport
      ? `${stageLabel(activeImport.stage)} ${activeImport.percent > 0 ? `${Math.round(activeImport.percent)}%` : ""}`
      : "";

  return (
    <header className="topbar">
      <div className="brand">
        <BrandMark />
        <div>
          <span className="brand-name">pst2md</span>
          <span className="brand-kicker">A private archive</span>
        </div>
      </div>

      <div className="topbar-center">
        <div className="archive-pills" aria-label="Archive totals">
          <span className="archive-pill">
            <strong>{formatNumber(stats?.emails ?? 0)}</strong> letters
          </span>
          <span className="archive-pill">
            <strong>{formatNumber(stats?.attachments ?? 0)}</strong> attachments
          </span>
          <span className="archive-pill">
            <strong>{formatNumber(stats?.attachments_converted ?? 0)}</strong> readable
          </span>
          {archiveCount > 1 ? (
            <span className="archive-pill archive-pill-sources">
              <strong>{formatNumber(archiveCount)}</strong> archives
            </span>
          ) : null}
        </div>
      </div>

      <div className="topbar-actions">
        <button
          type="button"
          className={`local-state ${connected ? "" : "offline"}`}
          title={connected ? "Open connection details" : "Live updates reconnecting — open connection details"}
          onClick={onOpenStatus}
        >
          <span className="dot" />
          {connected ? (
            <>
              <ShieldCheck size={11} strokeWidth={2} />
              Local only
            </>
          ) : (
            <>
              <CloudOff size={11} strokeWidth={2} />
              Reconnecting
            </>
          )}
        </button>

        {uploadActivity || activeImport ? (
          <button
            type="button"
            className="job-pill"
            onClick={() => onOpenJob(activeImport?.id)}
            title={activeLabel}
          >
            <span
              className="mini-progress"
              style={
                {
                  "--job-percent": Math.max(4, activePercent),
                } as CSSProperties
              }
            />
            <span className="job-label">{activeLabel}</span>
          </button>
        ) : null}

        <button type="button" className="primary-button" onClick={onAddArchive}>
          <Plus size={15} strokeWidth={2.2} />
          Add archive
        </button>

        <button
          type="button"
          className="icon-button hidden sm:inline-grid"
          onClick={() => onOpenJob()}
          title="Archive intake history"
          aria-label="Archive intake history"
        >
          <History size={16} strokeWidth={1.7} />
        </button>
      </div>
    </header>
  );
}
