export function formatNumber(value: number | null | undefined): string {
  if (value === null || value === undefined) return "0";
  return new Intl.NumberFormat(undefined).format(value);
}

export function formatBytes(value: number | null | undefined): string {
  if (value === null || value === undefined) return "—";
  if (value < 1024) return `${value} B`;
  const units = ["KB", "MB", "GB", "TB"];
  let size = value / 1024;
  let unit = 0;
  while (size >= 1024 && unit < units.length - 1) {
    size /= 1024;
    unit += 1;
  }
  return `${size >= 10 ? size.toFixed(0) : size.toFixed(1)} ${units[unit]}`;
}

function parseDate(value: string | null | undefined): Date | null {
  if (!value) return null;
  if (/^\d{4}-\d{2}-\d{2}$/.test(value)) {
    const [year, month, day] = value.split("-").map(Number);
    return new Date(year, month - 1, day);
  }
  const date = new Date(value);
  return Number.isNaN(date.getTime()) ? null : date;
}

export function formatDate(value: string | null | undefined, opts?: Intl.DateTimeFormatOptions): string {
  const date = parseDate(value);
  if (!date) return "Undated";
  return new Intl.DateTimeFormat(undefined, {
    day: "numeric",
    month: "short",
    year: "numeric",
    ...opts,
  }).format(date);
}

export function formatDateTime(value: string | null | undefined): string {
  const date = parseDate(value);
  if (!date) return "Undated";
  return new Intl.DateTimeFormat(undefined, {
    day: "numeric",
    month: "long",
    year: "numeric",
    hour: "2-digit",
    minute: "2-digit",
  }).format(date);
}

export function formatRelative(value: string | null | undefined): string {
  const date = parseDate(value);
  if (!date) return "just now";
  const delta = Date.now() - date.getTime();
  const seconds = Math.round(delta / 1000);
  if (seconds < 60) return "just now";
  const minutes = Math.round(seconds / 60);
  if (minutes < 60) return `${minutes}m ago`;
  const hours = Math.round(minutes / 60);
  if (hours < 24) return `${hours}h ago`;
  const days = Math.round(hours / 24);
  if (days < 7) return `${days}d ago`;
  return formatDate(value);
}

export function formatEta(seconds: number | null | undefined): string {
  if (seconds === null || seconds === undefined) return "Calculating";
  if (seconds <= 0) return "Finishing";
  if (seconds < 60) return "Under a minute";
  const minutes = Math.ceil(seconds / 60);
  if (minutes < 60) return `About ${minutes} min`;
  const hours = Math.floor(minutes / 60);
  const rest = minutes % 60;
  return rest ? `About ${hours}h ${rest}m` : `About ${hours}h`;
}

export function initials(name: string, address: string): string {
  const source = name.trim() || address.trim();
  if (!source) return "?";
  const parts = source.split(/[\s@._-]+/).filter(Boolean);
  if (parts.length === 1) return parts[0].slice(0, 2).toUpperCase();
  return (parts[0][0] + parts[parts.length - 1][0]).toUpperCase();
}

export function senderLabel(name: string, address: string): string {
  if (name && address && name.toLowerCase() !== address.toLowerCase()) return name;
  return name || address || "Unknown sender";
}

export function senderDetail(name: string, address: string): string {
  if (name && address && name.toLowerCase() !== address.toLowerCase()) return address;
  return "";
}

export function folderName(folder: string): string {
  const parts = folder.split("/").filter(Boolean);
  return parts[parts.length - 1] || "Unfiled";
}

export function folderParents(folder: string): string {
  const parts = folder.split("/").filter(Boolean);
  return parts.slice(0, -1).join(" / ");
}

export function fileExtension(filename: string): string {
  const match = /\.([a-z0-9]{1,8})$/i.exec(filename || "");
  return match ? match[1].toLowerCase() : "file";
}

export function stripMarkdown(markdown: string): string {
  return markdown
    .replace(/```[\s\S]*?```/g, " ")
    .replace(/!\[[^\]]*\]\([^)]*\)/g, " ")
    .replace(/\[([^\]]+)\]\([^)]*\)/g, "$1")
    .replace(/<[^>]+>/g, " ")
    .replace(/[#>*_`~-]+/g, " ")
    .replace(/\s+/g, " ")
    .trim();
}

export function stageLabel(stage: string): string {
  switch (stage) {
    case "queued":
      return "Queued";
    case "opening":
      return "Opening archive";
    case "scanning":
      return "Reading folder map";
    case "extracting":
      return "Extracting messages";
    case "processing":
      return "Indexing letters";
    case "finalizing":
      return "Optimising the index";
    case "completed":
      return "Indexed";
    case "failed":
      return "Stopped";
    case "cancelled":
      return "Cancelled";
    case "cancelling":
      return "Cancelling";
    default:
      return stage ? stage[0].toUpperCase() + stage.slice(1) : "Working";
  }
}

export function statusTone(status: string): "active" | "done" | "error" | "muted" {
  if (status === "completed") return "done";
  if (status === "failed") return "error";
  if (status === "processing" || status === "queued" || status === "cancelling") return "active";
  return "muted";
}

export function plural(value: number, singular: string, pluralValue?: string): string {
  return value === 1 ? singular : pluralValue ?? `${singular}s`;
}

export function clamp(value: number, min: number, max: number): number {
  return Math.min(max, Math.max(min, value));
}

export function cx(...values: Array<string | false | null | undefined>): string {
  return values.filter(Boolean).join(" ");
}
