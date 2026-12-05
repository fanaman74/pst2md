import { useEffect, useMemo, useRef, useState } from "react";
import {
  Archive,
  ArrowLeft,
  Download,
  FileText,
  Folder,
  Inbox,
  Loader2,
  Lock,
  MailOpen,
  Paperclip,
  Plus,
  X,
} from "lucide-react";
import type { Attachment, EmailDetail } from "../types";
import { fetchAttachmentMarkdown } from "../lib/api";
import {
  fileExtension,
  formatBytes,
  formatDateTime,
  formatNumber,
  senderLabel,
} from "../lib/format";
import { Avatar } from "./primitives";
import { MarkdownView } from "./MarkdownView";

interface ReaderPaneProps {
  detail: EmailDetail | null;
  selectedId: number | null;
  searchQuery?: string;
  loading: boolean;
  error: string | null;
  mobileOpen: boolean;
  hasAnyEmails: boolean;
  onClose: () => void;
  onAddArchive: () => void;
  onSearchSuggestion: (query: string, advanced?: boolean) => void;
  onRetry: () => void;
}

const FTS_OPERATORS = new Set(["AND", "OR", "NOT", "NEAR"]);

function extractHighlightTerms(query: string): string[] {
  const trimmed = query.trim();
  if (!trimmed) return [];
  const terms: string[] = [];
  const regex = /"([^"]+)"|([^\s"]+)/g;
  let match: RegExpExecArray | null;
  while ((match = regex.exec(trimmed)) !== null) {
    const raw = (match[1] ?? match[2] ?? "").replace(/\*+$/g, "").trim();
    if (!raw || FTS_OPERATORS.has(raw)) continue;
    terms.push(raw);
  }
  return terms;
}

function RecipientLine({ label, recipients }: { label: string; recipients: string[] }) {
  if (!recipients.length) return null;
  const primary = recipients.slice(0, 3).join(", ");
  const rest = recipients.slice(3);
  return (
    <div className="reader-recipient">
      <strong>{label}:</strong>{" "}
      <span>{primary}</span>
      {rest.length > 0 ? (
        <details>
          <summary> +{rest.length} more</summary>
          <div style={{ marginTop: 4 }}>{rest.join(", ")}</div>
        </details>
      ) : null}
    </div>
  );
}

function ConversionLabel({ attachment }: { attachment: Attachment }) {
  const labels: Record<string, string> = {
    converted: "Markdown",
    unsupported: "Original only",
    failed: "Unreadable",
    pending: "Pending",
  };
  return (
    <span className={`status-pill ${attachment.conversion_status}`}>
      {labels[attachment.conversion_status] ?? attachment.conversion_status}
    </span>
  );
}

function AttachmentRow({
  attachment,
  open,
  onToggle,
}: {
  attachment: Attachment;
  open: boolean;
  onToggle: () => void;
}) {
  const canRead = attachment.conversion_status === "converted" && attachment.has_markdown;
  return (
    <div className="attachment-card">
      <span className="file-icon">
        <FileText size={15} strokeWidth={1.5} />
        <span>{fileExtension(attachment.filename).slice(0, 4)}</span>
      </span>
      <div className="attachment-info">
        <span className="attachment-name" title={attachment.filename}>
          {attachment.filename}
        </span>
        <div className="attachment-meta">
          <span>{formatBytes(attachment.size_bytes)}</span>
          <span>·</span>
          <ConversionLabel attachment={attachment} />
          {attachment.is_inline ? <span>inline</span> : null}
        </div>
        {attachment.conversion_status === "unsupported" && attachment.conversion_error ? (
          <p className="attachment-error">{attachment.conversion_error}</p>
        ) : null}
        {attachment.conversion_status === "failed" && attachment.conversion_error ? (
          <p className="attachment-error">{attachment.conversion_error}</p>
        ) : null}
      </div>
      <div className="attachment-actions">
        {canRead ? (
          <button
            type="button"
            className="attachment-action"
            onClick={onToggle}
            aria-expanded={open}
            title={open ? "Close extracted text" : "Read extracted text"}
            aria-label={open ? "Close extracted text" : "Read extracted text"}
          >
            {open ? <X size={13} /> : <FileText size={13} />}
          </button>
        ) : null}
        <a
          className="attachment-action"
          href={attachment.download_url}
          title="Download original attachment"
          aria-label={`Download ${attachment.filename}`}
        >
          <Download size={13} />
        </a>
      </div>
    </div>
  );
}

function AttachmentPreview({
  attachment,
  highlightTerms,
}: {
  attachment: Attachment;
  highlightTerms: string[];
}) {
  const [markdown, setMarkdown] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);

  useEffect(() => {
    const controller = new AbortController();
    setLoading(true);
    setError(null);
    setMarkdown("");
    fetchAttachmentMarkdown(attachment.id, controller.signal)
      .then((data) => {
        if (!controller.signal.aborted) setMarkdown(data.markdown);
      })
      .catch((reason: unknown) => {
        if (controller.signal.aborted) return;
        setError(reason instanceof Error ? reason.message : "Could not load extracted text.");
      })
      .finally(() => {
        if (!controller.signal.aborted) setLoading(false);
      });
    return () => controller.abort();
  }, [attachment.id]);

  return (
    <div className="attachment-preview">
      <div className="attachment-preview-head">
        <span>Extracted text · {attachment.filename}</span>
        <a
          href={attachment.download_url}
          className="text-button !text-[9px]"
          title="Download the original attachment"
        >
          <Download size={10} />
          Original
        </a>
      </div>
      <div className="attachment-preview-body">
        {loading ? (
          <div className="flex items-center gap-2 text-[11px] text-muted">
            <Loader2 size={13} className="spin" />
            Opening extracted text…
          </div>
        ) : error ? (
          <p className="preview-empty">{error}</p>
        ) : markdown ? (
          <MarkdownView markdown={markdown} highlightTerms={highlightTerms} />
        ) : (
          <p className="preview-empty">No extracted text is available for this attachment.</p>
        )}
      </div>
    </div>
  );
}

export function ReaderPane({
  detail,
  selectedId,
  searchQuery = "",
  loading,
  error,
  mobileOpen,
  hasAnyEmails,
  onClose,
  onAddArchive,
  onSearchSuggestion,
  onRetry,
}: ReaderPaneProps) {
  const scrollRef = useRef<HTMLDivElement>(null);
  const paneRef = useRef<HTMLElement>(null);
  const [openAttachmentId, setOpenAttachmentId] = useState<number | null>(null);
  const highlightTerms = useMemo(() => extractHighlightTerms(searchQuery), [searchQuery]);

  useEffect(() => {
    setOpenAttachmentId(null);
    if (scrollRef.current) scrollRef.current.scrollTop = 0;
    if (mobileOpen && selectedId !== null) {
      window.setTimeout(() => paneRef.current?.focus({ preventScroll: true }), 20);
    }
  }, [selectedId, mobileOpen]);

  const isShowingSkeleton =
    loading || (selectedId !== null && detail !== null && detail.id !== selectedId);

  return (
    <section
      ref={paneRef}
      className={`reader-pane ${mobileOpen ? "is-mobile-open" : ""}`}
      aria-label="Letter reader"
      tabIndex={-1}
    >
      <div className="reader-topbar">
        <div className="reader-topbar-left">
          <button
            type="button"
            className="icon-button mobile-back"
            onClick={onClose}
            aria-label="Back to search results"
          >
            <ArrowLeft size={17} />
          </button>
          <span className="reader-kicker">
            Reading room{detail ? (
              <>
                <span className="dot">·</span>
                {formatDateTime(detail.date_utc)}
              </>
            ) : null}
          </span>
        </div>
        <div className="reader-topbar-actions">
          {detail ? (
            <a
              className="reader-download"
              href={detail.markdown_download_url}
              title="Download this letter as Markdown"
            >
              <Download size={12} />
              <span>Export .md</span>
            </a>
          ) : null}
        </div>
      </div>

      <div className="reader-scroll" ref={scrollRef}>
        {selectedId === null ? (
          <div className="empty-reader">
            <div className="empty-reader-inner">
              <div className="reader-emblem" aria-hidden="true">
                <span className="orbit" />
                <span className="orbit" />
                <span className="orbit" />
                <span className="envelope">
                  {hasAnyEmails ? <MailOpen size={24} strokeWidth={1.35} /> : <Inbox size={24} strokeWidth={1.35} />}
                </span>
              </div>
              <h1>{hasAnyEmails ? "A quiet place for your correspondence." : "Your archive is waiting."}</h1>
              <p>
                {hasAnyEmails
                  ? "Choose a letter from the collection to read its Markdown, open an attachment, or download the original."
                  : "Add an Outlook PST archive. pst2md reads it locally, turns every letter into Markdown, and makes the whole history searchable in seconds."}
              </p>
              {!hasAnyEmails ? (
                <button type="button" className="primary-button" onClick={onAddArchive}>
                  <Plus size={14} />
                  Add your first archive
                </button>
              ) : (
                <div className="reader-suggestions">
                  <span className="label">Try a search</span>
                  {(
                    [
                      ['"meeting notes"', false],
                      ["invoice*", true],
                      ["budget AND review", true],
                    ] as const
                  ).map(([suggestion, advanced]) => (
                    <button
                      key={suggestion}
                      type="button"
                      onClick={() => onSearchSuggestion(suggestion, advanced)}
                    >
                      {suggestion}
                    </button>
                  ))}
                </div>
              )}
              <div className="mt-7 flex items-center justify-center gap-1.5 text-[9px] uppercase tracking-[0.12em] text-muted">
                <Lock size={9} />
                private by design · no network calls
              </div>
            </div>
          </div>
        ) : isShowingSkeleton ? (
          <div className="reader-loading" aria-busy="true" aria-label="Loading letter">
            <div className="skeleton-line short" style={{ marginBottom: 20 }} />
            <div className="skeleton-line wide" style={{ height: 27, width: "78%" }} />
            <div className="skeleton-line wide" style={{ height: 27, width: "55%" }} />
            <div className="mt-8 flex items-center gap-3">
              <span className="avatar avatar-lg avatar-tone-0" />
              <div className="flex-1">
                <div className="skeleton-line medium" />
                <div className="skeleton-line short" style={{ marginTop: 7 }} />
              </div>
            </div>
            <div className="mt-8">
              {[0, 1, 2, 3, 4, 5].map((index) => (
                <div
                  className="skeleton-line"
                  key={index}
                  style={{ marginTop: index === 0 ? 0 : 9, width: `${96 - (index % 3) * 9}%` }}
                />
              ))}
            </div>
          </div>
        ) : error ? (
          <div className="empty-reader">
            <div className="empty-reader-inner">
              <div className="reader-emblem" aria-hidden="true">
                <span className="orbit" />
                <span className="orbit" />
                <span className="orbit" />
                <span className="envelope">
                  <Inbox size={24} strokeWidth={1.35} />
                </span>
              </div>
              <h1>This letter could not be opened.</h1>
              <p>{error}</p>
              <button type="button" className="secondary-button mt-5" onClick={onRetry}>
                Try again
              </button>
            </div>
          </div>
        ) : detail ? (
          <article className="reader-document">
            <header className="reader-head">
              <div className="reader-folder-label" title={detail.folder}>
                <Folder size={10} strokeWidth={1.7} />
                <span>{detail.folder.split("/").filter(Boolean).join(" / ")}</span>
                {detail.archives && detail.archives.length > 0 ? (
                  <span
                    className="reader-source"
                    title={`Source archive${detail.archives.length > 1 ? "s" : ""}: ${detail.archives
                      .map((a) => a.source_name)
                      .join(", ")}`}
                  >
                    <Archive size={9} strokeWidth={1.7} />
                    {detail.archives.length === 1
                      ? detail.archives[0].source_name
                      : `${detail.archives[0].source_name} +${detail.archives.length - 1}`}
                  </span>
                ) : detail.source_name ? (
                  <span className="reader-source" title={`Source archive: ${detail.source_name}`}>
                    <Archive size={9} strokeWidth={1.7} />
                    {detail.source_name}
                  </span>
                ) : null}
              </div>
              <h1 className="reader-subject">{detail.subject || "(no subject)"}</h1>
              <div className="reader-sender-block">
                <Avatar name={detail.sender_name} address={detail.sender_address} size="lg" />
                <div className="reader-sender-meta">
                  <div className="reader-sender-name">
                    <span>{senderLabel(detail.sender_name, detail.sender_address)}</span>
                    {detail.sender_address && detail.sender_name.toLowerCase() !== detail.sender_address.toLowerCase() ? (
                      <span className="email">{detail.sender_address}</span>
                    ) : null}
                  </div>
                  <RecipientLine label="To" recipients={detail.recipients_to} />
                  <RecipientLine label="Cc" recipients={detail.recipients_cc} />
                  <div className="reader-date-line">
                    {formatDateTime(detail.date_utc)}
                    {detail.has_attachments ? (
                      <>
                        <span style={{ margin: "0 6px", color: "var(--color-line-strong)" }}>·</span>
                        <span className="inline-flex items-center gap-1">
                          <Paperclip size={9} />
                          {formatNumber(detail.attachment_count)}{" "}
                          {detail.attachment_count === 1 ? "attachment" : "attachments"}
                        </span>
                      </>
                    ) : null}
                  </div>
                </div>
              </div>
              <div className="reader-divider" aria-hidden="true">
                <span />
              </div>
            </header>

            {detail.body_markdown ? (
              <MarkdownView markdown={detail.body_markdown} highlightTerms={highlightTerms} />
            ) : (
              <p className="no-body-note">
                No readable message body was found. The exported Markdown and any attachments remain
                available.
              </p>
            )}

            {detail.attachments.length > 0 ? (
              <section className="attachments-section" aria-label="Attachments">
                <div className="attachments-head">
                  <h2>Attachments</h2>
                  <span>
                    {detail.attachments.length} {detail.attachments.length === 1 ? "file" : "files"}
                  </span>
                </div>
                <div className="attachment-list">
                  {detail.attachments.map((attachment) => (
                    <div key={attachment.id}>
                      <AttachmentRow
                        attachment={attachment}
                        open={openAttachmentId === attachment.id}
                        onToggle={() =>
                          setOpenAttachmentId((current) => (current === attachment.id ? null : attachment.id))
                        }
                      />
                      {openAttachmentId === attachment.id ? (
                        <AttachmentPreview
                          attachment={attachment}
                          highlightTerms={highlightTerms}
                        />
                      ) : null}
                    </div>
                  ))}
                </div>
              </section>
            ) : null}

            <footer className="mt-10 flex items-center justify-between gap-3 border-t border-line pt-4 text-[9px] text-muted">
              <span className="truncate" title={detail.message_id}>
                {detail.synthetic_message_id ? "synthetic id · " : ""}
                {detail.message_id}
              </span>
              <a href={detail.markdown_download_url} className="text-button shrink-0 !text-[9px]">
                <Download size={9} />
                Markdown
              </a>
            </footer>
          </article>
        ) : null}
      </div>
    </section>
  );
}
