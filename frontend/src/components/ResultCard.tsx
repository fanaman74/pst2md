import { Archive, Folder, Paperclip } from "lucide-react";
import type { SearchResult } from "../types";
import { cx, folderName, formatDate, senderLabel } from "../lib/format";
import { Avatar, HighlightedSnippet, MatchChips } from "./primitives";

interface ResultCardProps {
  result: SearchResult;
  selected: boolean;
  showArchive?: boolean;
  onSelect: (result: SearchResult) => void;
}

export function ResultCard({ result, selected, showArchive = false, onSelect }: ResultCardProps) {
  const sender = senderLabel(result.sender_name, result.sender_address);
  return (
    <button
      type="button"
      className={cx("result-card", selected && "is-selected")}
      onClick={() => onSelect(result)}
      aria-current={selected ? "true" : undefined}
    >
      <div className="result-topline">
        <Avatar name={result.sender_name} address={result.sender_address} size="sm" />
        <div className="result-sender-row">
          <span className="result-sender" title={result.sender_address || sender}>
            {sender}
          </span>
          <span className="result-date">{formatDate(result.date_utc)}</span>
        </div>
      </div>
      <div className="result-content">
        <h3 className="result-subject" title={result.subject}>
          {result.subject || "(no subject)"}
        </h3>
        <div className="result-meta-line">
          <span className="result-folder" title={result.folder}>
            <Folder size={9} strokeWidth={1.8} />
            {folderName(result.folder)}
          </span>
          {showArchive && result.source_name ? (
            <span className="result-archive" title={`Source archive: ${result.source_name}`}>
              <Archive size={9} strokeWidth={1.8} />
              {result.source_name}
            </span>
          ) : null}
        </div>
        <p className="result-snippet">
          <HighlightedSnippet text={result.snippet} />
        </p>
        <div className="result-foot">
          <MatchChips matches={result.matches} />
          {result.has_attachments && !result.matches.some((match) => match.kind === "attachment") ? (
            <span className="file-count">
              <Paperclip size={9} />
              {result.attachment_count}
            </span>
          ) : null}
        </div>
      </div>
    </button>
  );
}
