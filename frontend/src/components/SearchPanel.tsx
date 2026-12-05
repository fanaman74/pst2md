import { useEffect, useRef, useState } from "react";
import {
  Archive,
  ArrowDownToLine,
  ChevronDown,
  HelpCircle,
  Loader2,
  Plus,
  Search,
  SearchX,
  SlidersHorizontal,
  X,
} from "lucide-react";
import type { ArchiveSummary, SearchFilters, SearchResult, SenderFacet, FolderFacet } from "../types";
import { formatDate, formatNumber, folderName } from "../lib/format";
import { FilterBar } from "./FilterBar";
import { ResultCard } from "./ResultCard";
import { SearchableSelect, type SearchOption } from "./SearchableSelect";

interface SearchPanelProps {
  query: string;
  onQueryChange: (value: string) => void;
  filters: SearchFilters;
  onFiltersChange: (patch: Partial<SearchFilters>) => void;
  onClearFilters: () => void;
  senders: SenderFacet[];
  folders: FolderFacet[];
  archives: ArchiveSummary[];
  results: SearchResult[];
  total: number;
  tookMs: number | null;
  loading: boolean;
  loadingMore: boolean;
  error: string | null;
  selectedId: number | null;
  onSelectResult: (result: SearchResult) => void;
  onLoadMore: () => void;
  archiveEmpty: boolean;
  onAddArchive: () => void;
}

function activeFilterCount(filters: SearchFilters): number {
  let count = 0;
  if (filters.sender) count += 1;
  if (filters.folder) count += 1;
  if (filters.dateFrom || filters.dateTo) count += 1;
  if (filters.attachments !== "any") count += 1;
  return count;
}

export function SearchPanel({
  query,
  onQueryChange,
  filters,
  onFiltersChange,
  onClearFilters,
  senders,
  folders,
  archives,
  results,
  total,
  tookMs,
  loading,
  loadingMore,
  error,
  selectedId,
  onSelectResult,
  onLoadMore,
  archiveEmpty,
  onAddArchive,
}: SearchPanelProps) {
  const inputRef = useRef<HTMLInputElement>(null);
  const tipsRef = useRef<HTMLDivElement>(null);
  const resultsRef = useRef<HTMLDivElement>(null);
  const [filtersOpen, setFiltersOpen] = useState(true);
  const [tipsOpen, setTipsOpen] = useState(false);

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      const target = event.target as HTMLElement | null;
      const editing =
        target?.tagName === "INPUT" ||
        target?.tagName === "TEXTAREA" ||
        target?.tagName === "SELECT" ||
        target?.isContentEditable;
      if ((event.key === "/" && !editing) || ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === "k")) {
        event.preventDefault();
        inputRef.current?.focus();
        inputRef.current?.select();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, []);

  useEffect(() => {
    if (!tipsOpen) return;
    const close = (event: MouseEvent) => {
      if (tipsRef.current && !tipsRef.current.contains(event.target as Node)) setTipsOpen(false);
    };
    document.addEventListener("mousedown", close);
    return () => document.removeEventListener("mousedown", close);
  }, [tipsOpen]);

  const filterCount = activeFilterCount(filters);
  const senderLabel = senders.find((item) => item.value === filters.sender)?.name || filters.sender;
  const folderLabel = folderName(filters.folder);
  const nameCounts = new Map<string, number>();
  for (const archive of archives) {
    nameCounts.set(archive.source_name, (nameCounts.get(archive.source_name) ?? 0) + 1);
  }
  const archiveOptions: SearchOption[] = archives.map((archive) => ({
    value: String(archive.id),
    label:
      (nameCounts.get(archive.source_name) ?? 0) > 1
        ? `${archive.source_name} · #${archive.id}`
        : archive.source_name,
    meta: archive.tags.length ? archive.tags.join(", ") : undefined,
    count: archive.email_count,
  }));
  const selectedArchive = archives.find((archive) => archive.id === filters.archiveId) ?? null;
  if (filters.archiveId !== null && !selectedArchive) {
    archiveOptions.unshift({
      value: String(filters.archiveId),
      label: `Archive #${filters.archiveId}`,
    });
  }
  const archiveKey = filters.archiveId === null ? "" : String(filters.archiveId);
  const archiveLabel = archiveOptions.find((option) => option.value === archiveKey)?.label ?? "";
  const scopeCount =
    archives.length === 0
      ? "no archives"
      : filters.archiveId === null
        ? `${formatNumber(archives.length)} ${archives.length === 1 ? "archive" : "archives"}`
        : `1 of ${formatNumber(archives.length)}`;
  const filtered = filterCount > 0 || filters.archiveId !== null;

  useEffect(() => {
    if (resultsRef.current) resultsRef.current.scrollTop = 0;
  }, [query, filters.advancedSearch, filters.sender, filters.folder, filters.archiveId, filters.dateFrom, filters.dateTo, filters.attachments]);

  return (
    <section className="search-pane" aria-label="Search and filter the archive">
      <div className="search-tools">
        <div className="search-box">
          <Search size={16} strokeWidth={1.9} className="shrink-0 text-muted" aria-hidden="true" />
          <input
            ref={inputRef}
            value={query}
            onChange={(event) => onQueryChange(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === "Escape") {
                if (query) onQueryChange("");
                else event.currentTarget.blur();
              }
            }}
            placeholder={
              filters.archiveId !== null
                ? `Search ${archiveLabel}…`
                : "Search every letter and attachment…"
            }
            aria-label={filters.archiveId !== null ? "Search the selected archive" : "Search all archives"}
            autoComplete="off"
            spellCheck={false}
          />
          {query ? (
            <button
              type="button"
              className="icon-button !h-6 !w-6"
              onClick={() => {
                onQueryChange("");
                inputRef.current?.focus();
              }}
              aria-label="Clear search"
              title="Clear search"
            >
              <X size={12} />
            </button>
          ) : (
            <span className="kbd" title="Press / to focus search">
              /
            </span>
          )}
        </div>

        <div className="search-scope-row">
          <span className="search-scope-label">
            <Archive size={10} strokeWidth={1.8} />
            Scope
          </span>
          <div className="search-scope-control">
            <SearchableSelect
              value={archiveKey}
              options={archiveOptions}
              onChange={(value) => onFiltersChange({ archiveId: value ? Number(value) : null })}
              ariaLabel="Select archive search scope"
              placeholder="All archives"
              searchPlaceholder="Search archives or tags…"
              allLabel="All archives"
              emptyLabel="No archive matches that search"
            />
          </div>
          <span className="search-scope-count">{scopeCount}</span>
        </div>

        <div className="tools-row">
          <span className="tools-title">
            <SlidersHorizontal size={11} strokeWidth={1.8} />
            Filters
            {filterCount > 0 ? <span className="filter-count">{filterCount}</span> : null}
          </span>
          <div className="flex items-center gap-1">
            <div className="search-tips-wrap" ref={tipsRef}>
              <button
                type="button"
                className="filter-toggle"
                onClick={() => setTipsOpen((value) => !value)}
                aria-expanded={tipsOpen}
              >
                <HelpCircle size={12} strokeWidth={1.8} />
                Syntax
              </button>
              {tipsOpen ? (
                <div className="search-tips" role="dialog" aria-label="Search syntax tips">
                  <label className="flex items-center gap-2">
                    <input
                      type="checkbox"
                      checked={filters.advancedSearch}
                      onChange={(event) => onFiltersChange({ advancedSearch: event.target.checked })}
                    />
                    Advanced search syntax
                  </label>
                  <p>
                    Use quotes for an exact phrase. Enable advanced syntax to combine words with{" "}
                    <strong>AND</strong>, <strong>OR</strong>, <strong>NOT</strong>, or use{" "}
                    <strong>*</strong> for a prefix.
                  </p>
                  <code>"forward curve"</code>
                  <code>contract* AND review</code>
                  <code>risk NOT weather</code>
                </div>
              ) : null}
            </div>
            <button
              type="button"
              className={`filter-toggle ${filtersOpen ? "is-open" : ""}`}
              onClick={() => setFiltersOpen((value) => !value)}
              aria-expanded={filtersOpen}
            >
              {filtersOpen ? "Hide" : "Show"}
              <ChevronDown
                size={12}
                strokeWidth={2}
                style={{ transform: filtersOpen ? "rotate(180deg)" : undefined, transition: "transform 130ms" }}
              />
            </button>
          </div>
        </div>

        {filtersOpen ? (
          <FilterBar
            filters={filters}
            senders={senders}
            folders={folders}
            onChange={onFiltersChange}
          />
        ) : null}

        {filterCount > 0 ? (
          <div className="active-filters" aria-label="Active filters">
            {filters.sender ? (
              <span className="active-filter">
                <span title={filters.sender}>From: {senderLabel}</span>
                <button type="button" onClick={() => onFiltersChange({ sender: "" })} aria-label="Remove sender filter">
                  <X size={9} />
                </button>
              </span>
            ) : null}
            {filters.folder ? (
              <span className="active-filter">
                <span title={filters.folder}>Folder: {folderLabel}</span>
                <button type="button" onClick={() => onFiltersChange({ folder: "" })} aria-label="Remove folder filter">
                  <X size={9} />
                </button>
              </span>
            ) : null}
            {filters.dateFrom || filters.dateTo ? (
              <span className="active-filter">
                <span>
                  {filters.dateFrom ? `From ${formatDate(filters.dateFrom)}` : "Any date"}
                  {filters.dateTo ? ` → ${formatDate(filters.dateTo)}` : ""}
                </span>
                <button
                  type="button"
                  onClick={() => onFiltersChange({ dateFrom: "", dateTo: "" })}
                  aria-label="Remove date filter"
                >
                  <X size={9} />
                </button>
              </span>
            ) : null}
            {filters.attachments !== "any" ? (
              <span className="active-filter">
                <span>{filters.attachments === "with" ? "With attachments" : "Without attachments"}</span>
                <button
                  type="button"
                  onClick={() => onFiltersChange({ attachments: "any" })}
                  aria-label="Remove attachment filter"
                >
                  <X size={9} />
                </button>
              </span>
            ) : null}
            <button type="button" className="text-button ml-auto !text-[9.5px]" onClick={onClearFilters}>
              Clear all
            </button>
          </div>
        ) : null}
      </div>

      <div className="results-head">
        <p className="results-count" aria-live="polite">
          {loading && results.length === 0 ? "Searching…" : `${formatNumber(total)} ${total === 1 ? "letter" : "letters"}`}
          {!loading && tookMs !== null ? <span>{tookMs} ms</span> : null}
        </p>
        <span className="results-context">
          {query || filtered ? "search results" : "latest arrivals"}
        </span>
      </div>

      {loading && results.length > 0 ? <div className="loading-thread" aria-hidden="true" /> : null}

      <div className="results-region" ref={resultsRef}>
        {error ? (
          <div className="search-error" role="alert">
            <SearchX size={14} className="mt-0.5 shrink-0" />
            <span>{error}</span>
          </div>
        ) : null}

        {loading && results.length === 0 ? (
          <div className="result-list" aria-hidden="true">
            {[0, 1, 2, 3, 4].map((index) => (
              <div className="result-skeleton" key={index}>
                <div className="skeleton-line medium" />
                <div className="skeleton-line wide" style={{ width: `${88 - index * 4}%` }} />
                <div className="skeleton-line short" />
              </div>
            ))}
          </div>
        ) : results.length > 0 ? (
          <>
            <div className="result-list">
              {results.map((result) => (
                <ResultCard
                  key={result.id}
                  result={result}
                  selected={selectedId === result.id}
                  showArchive={archives.length > 1 && filters.archiveId === null}
                  onSelect={onSelectResult}
                />
              ))}
            </div>
            {results.length < total ? (
              <button type="button" className="load-more" onClick={onLoadMore} disabled={loadingMore}>
                {loadingMore ? <Loader2 size={12} className="spin" /> : <ArrowDownToLine size={12} />}
                {loadingMore ? "Retrieving…" : `Load ${Math.min(30, total - results.length)} more`}
              </button>
            ) : (
              <p className="results-footnote">
                {archiveEmpty ? "No letters indexed yet." : `${formatNumber(total)} ${total === 1 ? "letter" : "letters"} in this collection`}
              </p>
            )}
          </>
        ) : !loading ? (
          <div className="empty-results">
            <span className="empty-orbit">
              {archiveEmpty ? <Plus size={20} /> : <SearchX size={20} />}
            </span>
            {archiveEmpty ? (
              <>
                <h3>The shelves are empty</h3>
                <p>Add a PST archive and pst2md will turn every letter into a searchable Markdown page.</p>
                <button type="button" className="primary-button" onClick={onAddArchive}>
                  <Plus size={14} />
                  Add your first archive
                </button>
              </>
            ) : (
              <>
                <h3>Nothing on this shelf</h3>
                <p>
                  {filtered || query
                    ? "No letters match this search. Try fewer filters, a broader phrase, or plain keywords."
                    : "No letters have been indexed yet."}
                </p>
                {filtered ? (
                  <button type="button" className="secondary-button mt-4" onClick={onClearFilters}>
                    Clear filters
                  </button>
                ) : null}
              </>
            )}
          </div>
        ) : null}
      </div>
    </section>
  );
}
