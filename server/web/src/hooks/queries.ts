import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useEffect, useSyncExternalStore } from "react";
import {
  answerSessionAsk,
  type BoardDetail,
  type BoardDiff,
  type BoardsResponse,
  type CoordinatorProgress,
  closeProgress,
  DashboardApiError,
  getBoard,
  getBoardDiff,
  getBoards,
  getJob,
  getMemory,
  getOverview,
  getPhaseJournal,
  getQuotas,
  getSession,
  getSessionAsks,
  getUpdate,
  isLoginRequiredError,
  isTerminalJobState,
  type JobDetail,
  login,
  logout,
  type MemoryResponse,
  type Overview,
  type PhaseJournal,
  type Quotas,
  type Session,
  type SessionAskAnswerBody,
  type SessionAsks,
  type UpdateStatus,
} from "../api";

/** Fallback refetch interval; the server event stream triggers the real refreshes. */
export const FALLBACK_POLL_MS = 30_000;
/** Fallback quotas poll interval; the server sends `poll_interval_s` from `[daemon] quota_poll_interval_s`. */
export const QUOTAS_POLL_MS = 300_000;
export const UPDATE_POLL_MS = 300_000;
const ERROR_POLL_MS = 5000;

export function useJobDetail(
  id: string | null,
  options?: {
    load?: (id: string, signal?: AbortSignal) => Promise<JobDetail>;
    onNotFound?: () => void;
  },
) {
  const load = options?.load ?? getJob;
  const onNotFound = options?.onNotFound;

  const query = useQuery({
    queryKey: ["job", id],
    queryFn: ({ signal }) => {
      if (!id) throw new Error("Job ID required");
      return load(id, signal);
    },
    enabled: Boolean(id),
    refetchInterval: (q) => {
      const data = q.state.data;
      if (data && isTerminalJobState(data.state)) {
        return false;
      }
      return q.state.error ? ERROR_POLL_MS : FALLBACK_POLL_MS;
    },
  });

  useEffect(() => {
    if (query.error instanceof DashboardApiError && query.error.status === 404) {
      onNotFound?.();
    }
  }, [query.error, onNotFound]);

  return query;
}

export function useQuotas(options?: { load?: (signal?: AbortSignal) => Promise<Quotas> }) {
  const load = options?.load ?? getQuotas;

  return useQuery({
    queryKey: ["quotas"],
    queryFn: ({ signal }) => load(signal),
    refetchInterval: (q) => {
      const seconds = q.state.data?.poll_interval_s;
      return seconds ? seconds * 1000 : QUOTAS_POLL_MS;
    },
  });
}

export function useUpdate(options?: { load?: (signal?: AbortSignal) => Promise<UpdateStatus> }) {
  const load = options?.load ?? getUpdate;

  return useQuery({
    queryKey: ["update"],
    queryFn: ({ signal }) => load(signal),
    refetchInterval: UPDATE_POLL_MS,
  });
}

export function useCloseProgress(options?: { close?: typeof closeProgress }) {
  const close = options?.close ?? closeProgress;
  const queryClient = useQueryClient();

  return useMutation({
    mutationFn: (snapshot: Pick<CoordinatorProgress, "repo_root" | "updated_at">) => close(snapshot.repo_root, snapshot.updated_at),
    retry: false,
    onSuccess: () => queryClient.invalidateQueries({ queryKey: ["overview"] }),
  });
}

export function useOverview(options?: { load?: (signal?: AbortSignal) => Promise<Overview>; enabled?: boolean }) {
  const load = options?.load ?? getOverview;
  const enabled = options?.enabled ?? true;

  return useQuery({
    queryKey: ["overview"],
    queryFn: ({ signal }) => load(signal),
    enabled,
    refetchInterval: enabled ? FALLBACK_POLL_MS : false,
  });
}

/**
 * The active jobs for the attention count. The overview reply is the only one with questions and timeouts. Its own key keeps step events
 * from reading it again; every other job event, a resync, and the fallback poll do.
 */
export function useAttentionJobs(options?: { load?: (signal?: AbortSignal) => Promise<Overview>; enabled?: boolean }) {
  const load = options?.load ?? getOverview;
  const enabled = options?.enabled ?? true;

  return useQuery({
    queryKey: ["attention"],
    queryFn: ({ signal }) => load(signal),
    enabled,
    refetchInterval: enabled ? FALLBACK_POLL_MS : false,
    // No server event marks a near timeout, so the tab title of a hidden tab needs this poll.
    refetchIntervalInBackground: true,
  });
}

export function useSessionAsks(options?: { load?: (signal?: AbortSignal) => Promise<SessionAsks>; enabled?: boolean }) {
  const load = options?.load ?? getSessionAsks;
  const enabled = options?.enabled ?? true;

  return useQuery({
    queryKey: ["session-asks"],
    queryFn: ({ signal }) => load(signal),
    enabled,
    refetchInterval: enabled ? FALLBACK_POLL_MS : false,
  });
}

/** A 409 means the other side answered first, so the list refreshes on success and on failure. */
export function useAnswerSessionAsk(options?: { answer?: typeof answerSessionAsk }) {
  const answer = options?.answer ?? answerSessionAsk;
  const queryClient = useQueryClient();

  return useMutation({
    mutationFn: (vars: { id: string; body: SessionAskAnswerBody }) => answer(vars.id, vars.body),
    retry: false,
    onSettled: () => queryClient.invalidateQueries({ queryKey: ["session-asks"] }),
  });
}

/** The user memory files. No server event marks a change, so the poll finds it. */
export function useMemoryScopes(options?: { load?: (signal?: AbortSignal) => Promise<MemoryResponse>; enabled?: boolean }) {
  const load = options?.load ?? getMemory;
  const enabled = options?.enabled ?? true;

  return useQuery({
    queryKey: ["memory"],
    queryFn: ({ signal }) => load(signal),
    enabled,
    refetchInterval: enabled ? FALLBACK_POLL_MS : false,
  });
}

export function useBoards(options?: { load?: (signal?: AbortSignal) => Promise<BoardsResponse>; enabled?: boolean }) {
  const load = options?.load ?? getBoards;
  const enabled = options?.enabled ?? true;

  return useQuery({
    queryKey: ["boards"],
    queryFn: ({ signal }) => load(signal),
    enabled,
    refetchInterval: enabled ? FALLBACK_POLL_MS : false,
  });
}

export function useBoard(id: string | null, options?: { load?: (id: string, signal?: AbortSignal) => Promise<BoardDetail> }) {
  const load = options?.load ?? getBoard;

  return useQuery({
    queryKey: ["boards", id],
    queryFn: ({ signal }) => {
      if (!id) throw new Error("Board ID required");
      return load(id, signal);
    },
    enabled: Boolean(id),
    refetchInterval: (q) => (q.state.error ? ERROR_POLL_MS : FALLBACK_POLL_MS),
  });
}

/** Checkpoints never change, so a diff stays fresh for the life of the page. */
export function useBoardDiff(
  id: string | null,
  range: { base: string; target: string } | null,
  options?: { load?: (id: string, base: string, target: string, signal?: AbortSignal) => Promise<BoardDiff> },
) {
  const load = options?.load ?? getBoardDiff;

  return useQuery({
    queryKey: ["board-diff", id, range?.base ?? null, range?.target ?? null],
    queryFn: ({ signal }) => {
      if (!id || !range) throw new Error("Board and checkpoints required");
      return load(id, range.base, range.target, signal);
    },
    enabled: Boolean(id && range),
    staleTime: Number.POSITIVE_INFINITY,
  });
}

export function usePhaseJournal(
  boardId: string | null,
  phase: number | null,
  options?: { load?: (boardId: string, phase: number, signal?: AbortSignal) => Promise<PhaseJournal> },
) {
  const load = options?.load ?? getPhaseJournal;

  return useQuery({
    queryKey: ["boards", boardId, "phases", phase, "journal"],
    queryFn: ({ signal }) => {
      if (!boardId || phase === null) throw new Error("Board and phase required");
      return load(boardId, phase, signal);
    },
    enabled: Boolean(boardId) && phase !== null,
    refetchInterval: (q) => (q.state.error ? ERROR_POLL_MS : FALLBACK_POLL_MS),
  });
}

export function useSession(options?: { load?: (signal?: AbortSignal) => Promise<Session> }) {
  const load = options?.load ?? getSession;

  return useQuery({
    queryKey: ["session"],
    queryFn: ({ signal }) => load(signal),
  });
}

/**
 * The mutation is dropped as soon as the login view unmounts (`gcTime: 0`), so the token does not stay in the mutation cache.
 * It resolves after every active query has refetched, so the login view stays pending until the dashboard has its data.
 */
export function useLogin(options?: { login?: typeof login }) {
  const doLogin = options?.login ?? login;
  const queryClient = useQueryClient();

  return useMutation({
    mutationFn: (token: string) => doLogin(token),
    retry: false,
    gcTime: 0,
    onSuccess: () => queryClient.invalidateQueries(),
  });
}

export function useLogout(options?: { logout?: typeof logout }) {
  const doLogout = options?.logout ?? logout;
  const queryClient = useQueryClient();

  return useMutation({
    mutationFn: () => doLogout(),
    retry: false,
    onSuccess: () => queryClient.invalidateQueries(),
  });
}

/** True while an enabled query holds a `login_required` error, for example after the session expired. A login refetches enabled queries only. */
export function useLoginRequired(): boolean {
  const queryCache = useQueryClient().getQueryCache();
  return useSyncExternalStore(
    (notify) => queryCache.subscribe(notify),
    () => queryCache.getAll().some((query) => query.isActive() && isLoginRequiredError(query.state.error)),
  );
}
