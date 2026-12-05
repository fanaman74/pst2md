import { ChevronDown } from "lucide-react";
import type { FolderFacet, SearchFilters, SenderFacet } from "../types";
import { SearchableSelect, type SearchOption } from "./SearchableSelect";

interface FilterBarProps {
  filters: SearchFilters;
  senders: SenderFacet[];
  folders: FolderFacet[];
  onChange: (patch: Partial<SearchFilters>) => void;
}

export function FilterBar({ filters, senders, folders, onChange }: FilterBarProps) {
  const senderInList = senders.some((sender) => sender.value === filters.sender);

  const senderOptions: SearchOption[] = senders.map((sender) => ({
    value: sender.value,
    label: sender.name,
    meta: sender.name === sender.value ? undefined : sender.value,
    count: sender.count,
  }));
  if (filters.sender && !senderInList) {
    senderOptions.unshift({ value: filters.sender, label: filters.sender });
  }

  return (
    <div className="filter-grid">
      <div className="filter-field">
        <span className="filter-label">Sender</span>
        <SearchableSelect
          value={filters.sender}
          options={senderOptions}
          onChange={(sender) => onChange({ sender })}
          ariaLabel="Filter by sender"
          placeholder="Any sender"
          searchPlaceholder="Search senders…"
          allLabel="Anyone"
          emptyLabel="No sender matches that search"
        />
      </div>

      <label className="filter-field">
        <span className="filter-label">Folder</span>
        <span className="select-wrap">
          <select
            value={filters.folder}
            onChange={(event) => onChange({ folder: event.target.value })}
            aria-label="Filter by folder"
            title={filters.folder || "All folders"}
          >
            <option value="">All folders</option>
            {filters.folder && !folders.some((folder) => folder.value === filters.folder) ? (
              <option value={filters.folder}>{filters.folder}</option>
            ) : null}
            {folders.map((folder) => (
              <option key={folder.value} value={folder.value}>
                {folder.value} ({folder.count})
              </option>
            ))}
          </select>
          <ChevronDown size={12} strokeWidth={2} />
        </span>
      </label>

      <div className="date-range filter-wide">
        <label className="filter-field">
          <span className="filter-label">From date</span>
          <input
            className="date-input"
            type="date"
            value={filters.dateFrom}
            max={filters.dateTo || undefined}
            onChange={(event) => onChange({ dateFrom: event.target.value })}
            aria-label="From date"
          />
        </label>
        <span className="dash" aria-hidden="true">
          /
        </span>
        <label className="filter-field">
          <span className="filter-label">To date</span>
          <input
            className="date-input"
            type="date"
            value={filters.dateTo}
            min={filters.dateFrom || undefined}
            onChange={(event) => onChange({ dateTo: event.target.value })}
            aria-label="To date"
          />
        </label>
      </div>

      <div className="filter-field filter-wide">
        <span className="filter-label">Attachments</span>
        <div className="attachment-toggle" role="group" aria-label="Attachment filter">
          {(
            [
              ["any", "Any"],
              ["with", "With files"],
              ["without", "No files"],
            ] as const
          ).map(([value, label]) => (
            <button
              key={value}
              type="button"
              className={filters.attachments === value ? "is-active" : ""}
              aria-pressed={filters.attachments === value}
              onClick={() => onChange({ attachments: value })}
            >
              {label}
            </button>
          ))}
        </div>
      </div>
    </div>
  );
}
