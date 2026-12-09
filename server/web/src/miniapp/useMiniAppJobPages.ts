import { keepPreviousData, useQuery } from "@tanstack/react-query";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { getJobs, type JobPage, type JobSummary } from "../api";
import { FALLBACK_POLL_MS } from "../hooks/queries";
import { formatMiniAppError } from "./errors";

type Filters = Record<string, string | undefined>;
type LoadJobs = (filters: Filters, signal?: AbortSignal) => Promise<JobPage>;

type PagedState = {
  filterKey: string;
  pages: JobPage[];
  loadingMore: boolean;
  loadMoreError: string | null;
};

const EMPTY_OPTIONS: JobPage["options"] = { states: [], projects: [], agents: [], targets: [] };

export function useMiniAppJobPages(filters: Record<string, string>, load: LoadJobs = getJobs, enabled = true) {
  const filterKey = useMemo(() => new URLSearchParams(Object.entries(filters).sort(([a], [b]) => a.localeCompare(b))).toString(), [filters]);

  const [pagedState, setPagedState] = useState<PagedState>(() => ({
    filterKey,
    pages: [],
    loadingMore: false,
    loadMoreError: null,
  }));

  const activeFilterKeyRef = useRef(filterKey);
  const requestSeqRef = useRef(0);
  const inFlightRef = useRef(false);
  const abortRef = useRef<AbortController | null>(null);

  useEffect(() => {
    activeFilterKeyRef.current = filterKey;
    requestSeqRef.current += 1;
    inFlightRef.current = false;
    abortRef.current?.abort();
    abortRef.current = null;
    setPagedState((prev) =>
      prev.filterKey === filterKey ? (prev.loadingMore ? { ...prev, loadingMore: false } : prev) : { filterKey, pages: [], loadingMore: false, loadMoreError: null },
    );
  }, [filterKey]);

  useEffect(() => {
    if (!enabled) {
      requestSeqRef.current += 1;
      inFlightRef.current = false;
      abortRef.current?.abort();
      abortRef.current = null;
      setPagedState((prev) => (prev.loadingMore ? { ...prev, loadingMore: false } : prev));
    }
  }, [enabled]);

  useEffect(
    () => () => {
      requestSeqRef.current += 1;
      inFlightRef.current = false;
      abortRef.current?.abort();
      abortRef.current = null;
    },
    [],
  );

  // Poll only the newest page so background refreshes stay O(1) under the gateway rate limit.
  const query = useQuery({
    queryKey: ["jobs", filters],
    queryFn: ({ signal }) => load(filters, signal),
    enabled,
    refetchInterval: enabled ? FALLBACK_POLL_MS : false,
    placeholderData: keepPreviousData,
  });

  const extraPages = pagedState.filterKey === filterKey ? pagedState.pages : [];
  const loadingMore = pagedState.filterKey === filterKey ? pagedState.loadingMore : false;
  const loadMoreError = pagedState.filterKey === filterKey ? pagedState.loadMoreError : null;

  const firstPage = query.data;
  const merged = useMemo(() => {
    const seen = new Set<string>();
    const jobs: JobSummary[] = [];
    const pages = firstPage ? [firstPage, ...extraPages] : [];
    for (const page of pages) {
      for (const job of page.jobs) {
        if (!seen.has(job.id)) {
          seen.add(job.id);
          jobs.push(job);
        }
      }
    }
    const tailPage = extraPages.length > 0 ? extraPages[extraPages.length - 1] : firstPage;
    return {
      jobs,
      options: firstPage?.options ?? EMPTY_OPTIONS,
      nextCursor: tailPage?.next_cursor ?? null,
    };
  }, [firstPage, extraPages]);

  const nextCursor = query.isPending ? null : merged.nextCursor;

  const loadMore = useCallback(async () => {
    if (inFlightRef.current || query.isPlaceholderData || !enabled || !nextCursor) return;
    const seq = ++requestSeqRef.current;
    const requestFilterKey = filterKey;
    const controller = new AbortController();
    abortRef.current = controller;
    inFlightRef.current = true;
    setPagedState((prev) =>
      prev.filterKey === requestFilterKey
        ? { ...prev, loadingMore: true, loadMoreError: null }
        : { filterKey: requestFilterKey, pages: [], loadingMore: true, loadMoreError: null },
    );

    try {
      const nextPage = await load({ ...filters, cursor: nextCursor }, controller.signal);
      if (requestSeqRef.current !== seq || activeFilterKeyRef.current !== requestFilterKey) return;
      setPagedState((prev) => {
        const basePages = prev.filterKey === requestFilterKey ? prev.pages : [];
        return {
          filterKey: requestFilterKey,
          pages: [...basePages, nextPage],
          loadingMore: false,
          loadMoreError: null,
        };
      });
    } catch (error) {
      if (requestSeqRef.current !== seq || activeFilterKeyRef.current !== requestFilterKey) return;
      setPagedState((prev) => ({
        filterKey: requestFilterKey,
        pages: prev.filterKey === requestFilterKey ? prev.pages : [],
        loadingMore: false,
        loadMoreError: formatMiniAppError(error, "Unable to load more jobs."),
      }));
    } finally {
      if (requestSeqRef.current === seq) {
        inFlightRef.current = false;
        abortRef.current = null;
      }
    }
  }, [enabled, filterKey, filters, load, nextCursor, query.isPlaceholderData]);

  return {
    jobs: merged.jobs,
    options: merged.options,
    nextCursor,
    loading: query.isPending && !query.isPlaceholderData,
    error: query.error,
    loadingMore,
    loadMoreError,
    loadMore,
  };
}
