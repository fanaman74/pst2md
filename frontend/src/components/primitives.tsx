import type { CSSProperties } from "react";
import { Mail, Paperclip } from "lucide-react";
import type { SearchMatch } from "../types";
import { cx } from "../lib/format";

interface SnippetProps {
  text: string;
  className?: string;
}

/**
 * FTS snippets carry private-use control characters around matched terms. They
 * are rendered as React text, never injected as HTML.
 */
export function HighlightedSnippet({ text, className }: SnippetProps) {
  if (!text) return null;
  const parts: Array<{ text: string; marked: boolean }> = [];
  let buffer = "";
  let marked = false;
  const flush = () => {
    if (buffer) parts.push({ text: buffer, marked });
    buffer = "";
  };
  for (const char of text) {
    if (char === "\u0001") {
      flush();
      marked = true;
    } else if (char === "\u0002") {
      flush();
      marked = false;
    } else {
      buffer += char;
    }
  }
  flush();
  return (
    <span className={className}>
      {parts.map((part, index) =>
        part.marked ? <mark key={index}>{part.text}</mark> : <span key={index}>{part.text}</span>,
      )}
    </span>
  );
}

const avatarTones = 6;

export function hashString(value: string): number {
  let hash = 0;
  for (let index = 0; index < value.length; index += 1) {
    hash = (hash * 31 + value.charCodeAt(index)) | 0;
  }
  return Math.abs(hash);
}

interface AvatarProps {
  name: string;
  address?: string;
  size?: "sm" | "md" | "lg";
  className?: string;
}

export function Avatar({ name, address = "", size = "sm", className }: AvatarProps) {
  const label = (name.trim() || address.trim() || "?").trim();
  const pieces = label.split(/[\s@._-]+/).filter(Boolean);
  const initials =
    pieces.length > 1 ? `${pieces[0][0]}${pieces[pieces.length - 1][0]}` : label.slice(0, 2);
  const tone = hashString(label.toLowerCase()) % avatarTones;
  return (
    <span
      aria-hidden="true"
      className={cx("avatar", `avatar-${size}`, `avatar-tone-${tone}`, className)}
      style={{ "--avatar-seed": tone } as CSSProperties}
    >
      {initials.toUpperCase()}
    </span>
  );
}

interface MatchChipsProps {
  matches: SearchMatch[];
  limit?: number;
}

export function MatchChips({ matches, limit = 3 }: MatchChipsProps) {
  if (!matches.length) return null;
  const shown = matches.slice(0, limit);
  const remaining = matches.length - shown.length;
  return (
    <>
      {shown.map((match, index) => {
        if (match.kind === "attachment") {
          return (
            <span
              key={`${match.attachment_id}-${index}`}
              className="match-chip attachment"
              title={`${match.location}: ${match.attachment_filename ?? ""}`}
            >
              <Paperclip size={9} strokeWidth={2} />
              <span>{match.attachment_filename || "Attachment"}</span>
            </span>
          );
        }
        return (
          <span key={`email-${index}`} className="match-chip email" title={match.location}>
            <Mail size={9} strokeWidth={2} />
            <span>{match.location === "Body" ? "Email body" : match.location}</span>
          </span>
        );
      })}
      {remaining > 0 ? <span className="match-more">+{remaining} more</span> : null}
    </>
  );
}
