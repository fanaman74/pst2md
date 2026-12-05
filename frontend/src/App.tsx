import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { AlertCircle, CheckCircle2, Info, X } from "lucide-react";
import { Header } from "./components/Header";
import { SearchPanel } from "./components/SearchPanel";
import { ReaderPane } from "./components/ReaderPane";
import { IntakeModal } from "./components/IntakeModal";
import { StartupModal } from "./components/StartupModal";
import { useDebouncedValue, useMediaQuery } from "./lib/hooks";
import { useEventStream } from "./lib/useEventStream";
import {
  ApiError,
  fetchEmail,
  fetchOverview,
  fetchSearch,
  fetchStartup,
} from "./lib/api";
import type {
  ArchiveStats,
  ArchiveSummary,
  EmailDetail,
  FolderFacet,
  ImportJob,
  Overview,
  SearchFilters,
  SearchResponse,
  SearchResult,
  SenderFacet,
  StartupReport,
  UploadActivity,
} from "./types";

const EMPTY_FILTERS: SearchFilters = {
  sender: "",
  folder: "",
  archiveId: null,
  advancedSearch: false,
  dateFrom: "",
  dateTo: "",
  attachments: "any",
};

const ACTIVE_STATUSES = new Set(["queued", "processing", "cancelling"]);
const PER_PAGE = 30;
const MAX_DETAIL_CACHE = 100;

interface ToastState {
  id: number;
  tone: "success" | "error" | "info";
  message: string;
}

function readInitialState(): {
  query: string;
  filters: SearchFilters;
  selectedId: number | null;
} {
  if (typeof window === "undefined") {
    return { query: "", filters: { ...EMPTY_FILTERS }, selectedId: null };
  }
  const params = new URLSearchParams(window.location.search);
  const files = params.get("files");
  const attachments: SearchFilters["attachments"] =
    files === "with" || files === "without" ? files : "any";
  const email = Number(params.get("email"));
  const archiveId = Number(params.get("archive"));
  return {
    query: params.get("q") ?? "",
    filters: {
      advancedSearch: params.get("advanced") === "1",
      sender: params.get("sender") ?? "",
      folder: params.get("folder") ?? "",
      archiveId: Number.isFinite(archiveId) && archiveId > 0 ? archiveId : null,
      dateFrom: params.get("from") ?? "",
      dateTo: params.get("to") ?? "",
      attachments,
    },
    selectedId: Number.isFinite(email) && email > 0 ? email : null,
  };
}

function mergeImports(current: ImportJob[], incoming: ImportJob[]): ImportJob[] {
  const map = new Map<number, ImportJob>(current.map((job) => [job.id, job]));
  for (const job of incoming) {
    const previous = map.get(job.id);
    if (!previous || String(job.updated_at) >= String(previous.updated_at)) {
      map.set(job.id, job);
    }
  }
  return [...map.values()].sort((a, b) => b.id - a.id);
}

function isActive(job: ImportJob): boolean {
  return ACTIVE_STATUSES.has(job.status);
}

function selectHeaderJob(imports: ImportJob[]): ImportJob | null {
  return (
    imports.find((job) => job.status === "processing" || job.status === "cancelling") ??
    imports.find((job) => job.status === "queued") ??
    null
  );
}

function errorMessage(error: unknown, fallback: string): string {
  if (error instanceof ApiError) return error.message;
  if (error instanceof Error) return error.message;
  return fallback;
}

function Toast({
  toast,
  onClose,
}: {
  toast: ToastState;
  onClose: () => void;
}) {
  const Icon = toast.tone === "success" ? CheckCircle2 : toast.tone === "error" ? AlertCircle : Info;
  return (
    <div className={`toast ${toast.tone}`} role="status" aria-live="polite">
      <Icon size={15} className="mt-0.5 shrink-0" />
      <span className="pr-2">{toast.message}</span>
      <button type="button" className="close" onClick={onClose} aria-label="Dismiss notification">
        <X size={12} />
      </button>
    </div>
  );
}

export default function App() {
  const initial = useMemo(readInitialState, []);
  const isDesktop = useMediaQuery("(min-width: 1024px)");

  const [query, setQuery] = useState(initial.query);
  const [filters, setFilters] = useState<SearchFilters>(initial.filters);
  const [selectedId, setSelectedId] = useState<number | null>(initial.selectedId);
  const debouncedQuery = useDebouncedValue(query, 280);

  const [results, setResults] = useState<SearchResult[]>([]);
  const [total, setTotal] = useState(0);
  const [tookMs, setTookMs] = useState<number | null>(null);
  const [page, setPage] = useState(1);
  const [searchLoading, setSearchLoading] = useState(true);
  const [loadingMore, setLoadingMore] = useState(false);
  const [searchError, setSearchError] = useState<string | null>(null);
  const [searchLoaded, setSearchLoaded] = useState(false);
  const [refreshTick, setRefreshTick] = useState(0);

  const [detail, setDetail] = useState<EmailDetail | null>(null);
  const [detailLoading, setDetailLoading] = useState(false);
  const [detailError, setDetailError] = useState<string | null>(null);
  const [detailRetryTick, setDetailRetryTick] = useState(0);
  const detailCache = useRef(new Map<number, EmailDetail>());

  const [overview, setOverview] = useState<Overview | null>(null);
  const [imports, setImports] = useState<ImportJob[]>([]);
  const [uploadActivity, setUploadActivity] = useState<UploadActivity | null>(null);
  const [toast, setToast] = useState<ToastState | null>(null);
  const [intakeOpen, setIntakeOpen] = useState(false);
  const [intakeFocusId, setIntakeFocusId] = useState<number | null>(null);

  const [startupOpen, setStartupOpen] = useState(true);
  const [startupReport, setStartupReport] = useState<StartupReport | null>(null);
  const [startupLoading, setStartupLoading] = useState(true);
  const [startupError, setStartupError] = useState<string | null>(null);

  const refreshTimer = useRef<number | null>(null);
  const overviewAbort = useRef<AbortController | null>(null);
  const searchAbort = useRef<AbortController | null>(null);
  const loadMoreAbort = useRef<AbortController | null>(null);
  const startupAbort = useRef<AbortController | null>(null);
  const latestCriteria = useRef("");
  const wasConnected = useRef(false);
  const notifyRef = useRef<(tone: ToastState["tone"], message: string) => void>(() => undefined);

  const cacheDetail = useCallback((item: EmailDetail) => {
    const cache = detailCache.current;
    cache.delete(item.id);
    cache.set(item.id, item);
    while (cache.size > MAX_DETAIL_CACHE) {
      const oldest = cache.keys().next().value;
      if (oldest === undefined) break;
      cache.delete(oldest);
    }
  }, []);

  const notify = useCallback((tone: ToastState["tone"], message: string) => {
    setToast({ id: Date.now(), tone, message });
  }, []);
  notifyRef.current = notify;

  useEffect(() => {
    if (!toast) return;
    const timer = window.setTimeout(() => setToast(null), toast.tone === "error" ? 8000 : 5500);
    return () => window.clearTimeout(timer);
  }, [toast]);

  const loadOverview = useCallback(
    async (silent = false) => {
      overviewAbort.current?.abort();
      const controller = new AbortController();
      overviewAbort.current = controller;
      try {
        const data = await fetchOverview(controller.signal);
        if (controller.signal.aborted) return;
        setOverview(data);
        setImports((current) => mergeImports(current, data.imports));
      } catch (error) {
        if (controller.signal.aborted) return;
        if (!silent) {
          notifyRef.current("error", errorMessage(error, "Could not reach the local archive service."));
        }
      }
    },
    [],
  );

  useEffect(() => {
    void loadOverview();
    return () => overviewAbort.current?.abort();
  }, [loadOverview]);

  const loadStartup = useCallback(async (open = true) => {
    startupAbort.current?.abort();
    const controller = new AbortController();
    startupAbort.current = controller;
    if (open) setStartupOpen(true);
    setStartupLoading(true);
    setStartupError(null);
    try {
      const report = await fetchStartup(controller.signal);
      if (!controller.signal.aborted) setStartupReport(report);
    } catch (error) {
      if (!controller.signal.aborted) {
        setStartupError(errorMessage(error, "Could not reach the local service."));
      }
    } finally {
      if (!controller.signal.aborted) setStartupLoading(false);
    }
  }, []);

  useEffect(() => {
    void loadStartup(true);
    return () => startupAbort.current?.abort();
  }, [loadStartup]);

  const scheduleArchiveRefresh = useCallback(() => {
    if (refreshTimer.current !== null) window.clearTimeout(refreshTimer.current);
    refreshTimer.current = window.setTimeout(() => {
      setRefreshTick((value) => value + 1);
      void loadOverview(true);
    }, 450);
  }, [loadOverview]);

  useEffect(() => {
    return () => {
      if (refreshTimer.current !== null) window.clearTimeout(refreshTimer.current);
    };
  }, []);

  const connected = useEventStream({
    onSnapshot: (snapshotImports) => {
      setImports((current) => mergeImports(current, snapshotImports));
    },
    onImport: (job) => {
      setImports((current) => mergeImports(current, [job]));
      if (!isActive(job)) scheduleArchiveRefresh();
    },
    onStats: () => {
      scheduleArchiveRefresh();
    },
  });

  useEffect(() => {
    if (connected && wasConnected.current) {
      void loadOverview(true);
      setRefreshTick((value) => value + 1);
    }
    if (connected) wasConnected.current = true;
  }, [connected, loadOverview]);

  useEffect(() => {
    if (connected) return;
    const timer = window.setInterval(() => {
      void loadOverview(true);
    }, 6000);
    return () => window.clearInterval(timer);
  }, [connected, loadOverview]);

  // Search whenever the debounced expression, filters, or archive generation changes.
  useEffect(() => {
    const controller = new AbortController();
    searchAbort.current?.abort();
    loadMoreAbort.current?.abort();
    searchAbort.current = controller;
    const criteria = JSON.stringify([debouncedQuery, filters]);
    latestCriteria.current = criteria;
    setSearchLoading(true);
    setLoadingMore(false);
    setSearchLoaded(false);
    setSearchError(null);

    fetchSearch(debouncedQuery, filters, 1, PER_PAGE, controller.signal)
      .then((data: SearchResponse) => {
        if (controller.signal.aborted) return;
        setResults(data.results);
        setTotal(data.total);
        setTookMs(data.took_ms);
        setPage(1);
        setSearchLoaded(true);
      })
      .catch((error: unknown) => {
        if (controller.signal.aborted) return;
        setResults([]);
        setTotal(0);
        setTookMs(null);
        setSearchError(errorMessage(error, "Search could not be completed."));
        setSearchLoaded(true);
      })
      .finally(() => {
        if (!controller.signal.aborted) setSearchLoading(false);
      });

    return () => controller.abort();
    // filters is intentionally serialized through its values below.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [debouncedQuery, filters.advancedSearch, filters.sender, filters.folder, filters.archiveId, filters.dateFrom, filters.dateTo, filters.attachments, refreshTick]);

  // On desktop, keep the reader populated with the first result when the
  // current selection is no longer part of the result set.
  useEffect(() => {
    if (!isDesktop || !searchLoaded) return;
    if (results.length === 0) {
      setSelectedId(null);
      return;
    }
    if (selectedId === null || !results.some((result) => result.id === selectedId)) {
      setSelectedId(results[0].id);
    }
  }, [isDesktop, results, searchLoaded, selectedId]);

  useEffect(() => {
    if (selectedId === null) {
      setDetail(null);
      setDetailError(null);
      setDetailLoading(false);
      return;
    }
    const cached = detailCache.current.get(selectedId);
    if (cached) {
      cacheDetail(cached);
      setDetail(cached);
      setDetailError(null);
      setDetailLoading(false);
      return;
    }
    const controller = new AbortController();
    setDetail(null);
    setDetailError(null);
    setDetailLoading(true);
    fetchEmail(selectedId, controller.signal)
      .then((data) => {
        if (controller.signal.aborted) return;
        cacheDetail(data);
        setDetail(data);
      })
      .catch((error: unknown) => {
        if (controller.signal.aborted) return;
        setDetailError(errorMessage(error, "This letter could not be loaded."));
      })
      .finally(() => {
        if (!controller.signal.aborted) setDetailLoading(false);
      });
    return () => controller.abort();
  }, [selectedId, detailRetryTick, cacheDetail]);

  useEffect(() => {
    const params = new URLSearchParams();
    if (query) params.set("q", query);
    if (filters.advancedSearch) params.set("advanced", "1");
    if (filters.sender) params.set("sender", filters.sender);
    if (filters.folder) params.set("folder", filters.folder);
    if (filters.archiveId !== null) params.set("archive", String(filters.archiveId));
    if (filters.dateFrom) params.set("from", filters.dateFrom);
    if (filters.dateTo) params.set("to", filters.dateTo);
    if (filters.attachments !== "any") params.set("files", filters.attachments);
    if (selectedId !== null) params.set("email", String(selectedId));
    const value = params.toString();
    window.history.replaceState(null, "", value ? `${window.location.pathname}?${value}` : window.location.pathname);
  }, [query, filters, selectedId]);

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape" && !intakeOpen && !startupOpen && !isDesktop && selectedId !== null) {
        setSelectedId(null);
        return;
      }
      if (intakeOpen || startupOpen || results.length === 0) return;
      if (event.metaKey || event.ctrlKey || event.altKey) return;
      const target = event.target as HTMLElement | null;
      const editing =
        target?.tagName === "INPUT" ||
        target?.tagName === "TEXTAREA" ||
        target?.tagName === "SELECT" ||
        target?.isContentEditable;
      if (editing) return;

      const delta =
        event.key === "ArrowDown" || event.key === "j"
          ? 1
          : event.key === "ArrowUp" || event.key === "k"
            ? -1
            : 0;
      if (delta === 0) return;
      event.preventDefault();
      const currentIndex = results.findIndex((item) => item.id === selectedId);
      const nextIndex =
        currentIndex === -1
          ? delta > 0
            ? 0
            : results.length - 1
          : Math.min(results.length - 1, Math.max(0, currentIndex + delta));
      const next = results[nextIndex];
      if (next && next.id !== selectedId) {
        setSelectedId(next.id);
        window.requestAnimationFrame(() => {
          document
            .querySelector<HTMLElement>('.result-card[aria-current="true"]')
            ?.scrollIntoView({ block: "nearest" });
        });
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [intakeOpen, startupOpen, isDesktop, selectedId, results]);

  const handleFiltersChange = useCallback((patch: Partial<SearchFilters>) => {
    setFilters((current) => ({ ...current, ...patch }));
  }, []);

  const clearFilters = useCallback(() => {
    setFilters((current) => ({ ...EMPTY_FILTERS, advancedSearch: current.advancedSearch }));
  }, []);

  async function loadMore() {
    if (loadingMore || results.length >= total) return;
    const criteria = latestCriteria.current;
    loadMoreAbort.current?.abort();
    const controller = new AbortController();
    loadMoreAbort.current = controller;
    setLoadingMore(true);
    try {
      const nextPage = page + 1;
      const data = await fetchSearch(debouncedQuery, filters, nextPage, PER_PAGE, controller.signal);
      if (controller.signal.aborted || latestCriteria.current !== criteria) return;
      setResults((current) => {
        const seen = new Set(current.map((item) => item.id));
        return [...current, ...data.results.filter((item) => !seen.has(item.id))];
      });
      setTotal(data.total);
      setTookMs(data.took_ms);
      setPage(nextPage);
    } catch (error) {
      if (controller.signal.aborted) return;
      setSearchError(errorMessage(error, "More results could not be loaded."));
    } finally {
      if (!controller.signal.aborted) setLoadingMore(false);
    }
  }

  function openIntake(focusId: number | null = null) {
    setIntakeFocusId(focusId);
    setIntakeOpen(true);
  }

  const handleImportStarted = useCallback((job: ImportJob) => {
    setImports((current) => mergeImports(current, [job]));
  }, []);

  const handleImportDeleted = useCallback(
    (importId: number) => {
      detailCache.current.clear();
      setImports((current) => current.filter((job) => job.id !== importId));
      setFilters((current) =>
        current.archiveId === importId ? { ...current, archiveId: null } : current,
      );
      setRefreshTick((value) => value + 1);
      void loadOverview(true);
    },
    [loadOverview],
  );

  const isDesktopShell = Boolean(window.__PST2MD_DESKTOP__) || startupReport?.mode === "desktop";

  const activeImport = useMemo(() => selectHeaderJob(imports), [imports]);
  const stats: ArchiveStats | null = overview?.stats ?? null;
  const senders: SenderFacet[] = overview?.facets.senders ?? [];
  const folders: FolderFacet[] = overview?.facets.folders ?? [];
  const archives: ArchiveSummary[] = overview?.archives ?? [];
  const hasAnyEmails = (stats?.emails ?? 0) > 0;
  const mobileReaderOpen = !isDesktop && selectedId !== null;

  return (
    <div className="app-shell">
      <Header
        stats={stats}
        activeImport={activeImport}
        uploadActivity={uploadActivity}
        connected={connected}
        archiveCount={archives.length}
        onAddArchive={() => openIntake()}
        onOpenJob={(importId) => openIntake(importId ?? activeImport?.id ?? null)}
        onOpenStatus={() => void loadStartup(true)}
      />
      <div className="workspace">
        <SearchPanel
          query={query}
          onQueryChange={setQuery}
          filters={filters}
          onFiltersChange={handleFiltersChange}
          onClearFilters={clearFilters}
          senders={senders}
          folders={folders}
          archives={archives}
          results={results}
          total={total}
          tookMs={tookMs}
          loading={searchLoading}
          loadingMore={loadingMore}
          error={searchError}
          selectedId={selectedId}
          onSelectResult={(result) => setSelectedId(result.id)}
          onLoadMore={() => void loadMore()}
          archiveEmpty={!searchLoading && stats !== null && stats.emails === 0}
          onAddArchive={() => openIntake()}
        />

        <ReaderPane
          detail={detail}
          selectedId={selectedId}
          searchQuery={debouncedQuery}
          loading={detailLoading}
          error={detailError}
          mobileOpen={mobileReaderOpen}
          hasAnyEmails={hasAnyEmails}
          onClose={() => setSelectedId(null)}
          onAddArchive={() => openIntake()}
          onSearchSuggestion={(value, advanced) => {
            if (advanced !== undefined) {
              setFilters((current) => ({ ...current, advancedSearch: advanced }));
            }
            setQuery(value);
            setSelectedId(null);
          }}
          onRetry={() => setDetailRetryTick((value) => value + 1)}
        />
      </div>

      <IntakeModal
        open={intakeOpen}
        desktop={isDesktopShell}
        focusImportId={intakeFocusId}
        imports={imports}
        capabilities={overview?.capabilities ?? null}
        limits={overview?.limits ?? null}
        onClose={() => setIntakeOpen(false)}
        onImportStarted={handleImportStarted}
        onImportDeleted={handleImportDeleted}
        onUploadActivity={setUploadActivity}
        onNotify={notify}
      />

      <StartupModal
        open={startupOpen}
        report={startupReport}
        loading={startupLoading}
        error={startupError}
        desktop={isDesktopShell}
        onRetry={() => void loadStartup(true)}
        onClose={() => setStartupOpen(false)}
        onAddArchive={() => {
          setStartupOpen(false);
          openIntake();
        }}
      />

      {toast ? <Toast toast={toast} onClose={() => setToast(null)} /> : null}
    </div>
  );
}
