import { useCallback, useLayoutEffect, useRef } from "react";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { cn } from "@/lib/utils";
import { type JobDetail as Detail, isTerminalJobState, type OutputPage } from "../api";
import { abbreviateId, formatReasoning, jobStateTone, jobTitle, stateBadgeClass, stateDotClass } from "../lib/jobs";
import { type DashboardTab, TABS } from "../router";
import type { RunStats, TranscriptRow } from "../transcript/reduce";
import { AttemptsPanel } from "./AttemptsPanel";
import { CopyButton } from "./CopyButton";
import { InAppLink } from "./InAppLink";
import { JobProgress } from "./JobProgress";
import { JobDetailContext } from "./job/JobDetailContext";
import { JobOutcomeSummary } from "./job/JobOutcomeSummary";
import { Markdown } from "./Markdown";
import { StepsChecklist } from "./StepsChecklist";
import { TranscriptView } from "./TranscriptView";

type DetailError = { status?: number; message?: string };
type NonTranscriptTab = Exclude<DashboardTab, "transcript">;

type JobDetailProps = {
  detail: Detail | null;
  events: readonly TranscriptRow[];
  stats?: RunStats | null;
  tab: DashboardTab;
  onTabChange: (tab: DashboardTab) => void;
  actions: React.ReactNode;
  loading?: boolean;
  error?: DetailError | null;
  /** Shows below the hint while no job is selected. */
  emptyContent?: React.ReactNode;
  /** The URL of the job's board, or null when no single board matches. */
  boardHref?: string | null;
  onNavigate?: (path: string) => void;
  outputStatus?: OutputPage | null;
  outputLoading?: boolean;
  outputError?: string | null;
};

const TAB_LABELS: Record<DashboardTab, string> = { transcript: "Transcript", prompt: "Prompt", result: "Result", metadata: "Metadata", attempts: "Attempts" };
const TAB_PANEL_CLASS = "min-h-0 flex-1 overflow-y-auto rounded-sm focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-inset";

function metadataRows(detail: Detail): [string, string | number | null | undefined][] {
  return [
    ["Title", detail.title || null],
    ["State", detail.state],
    ["Project", detail.project_id],
    ["Project root", detail.project_root],
    ["Agent", detail.agent],
    ["Profile", detail.profile],
    ["Target", detail.target],
    ["Session", detail.session],
    ["From job", detail.from_job || null],
    ["Created", detail.created_at],
    ["Updated", detail.updated_at],
    ["Started", detail.started_at],
    ["Finished", detail.finished_at],
    ["Model", detail.result?.model],
    ["Reasoning", detail.reasoning || null],
    ["Duration (ms)", detail.result?.duration_ms],
    ["Failure kind", detail.failure_kind],
    ["Error", detail.result?.error],
    ["Host job", detail.host == null ? null : detail.host ? "Yes" : "No"],
  ];
}

/** The worker session next to the job ID. A host job has no worker session, and an older server sends no field, so both show nothing. */
function WorkerSession({ detail }: { detail: Detail }) {
  const id = detail.backend_session_id;
  if (detail.host || id === undefined) return null;
  return (
    <div className="flex min-w-0 items-center">
      <dt className="sr-only">Worker session</dt>
      <dd className="flex min-w-0 items-center gap-1 text-muted-foreground">
        {id ? (
          <>
            <span className="font-mono break-all" title={id}>
              Session {abbreviateId(id)}
            </span>
            <CopyButton text={id} label={`Copy session ID ${abbreviateId(id)}`} />
          </>
        ) : (
          "Session not recorded"
        )}
      </dd>
    </div>
  );
}

function ErrorPanel({ error }: { error: DetailError }) {
  return (
    <section aria-label="Job detail" className="flex min-h-0 flex-1 flex-col">
      <div role="alert" className="callout callout-error">
        {error.status === 404 ? "Job not found." : (error.message ?? "Unable to load job.")}
      </div>
    </section>
  );
}

export function JobDetail({
  detail,
  events,
  stats,
  tab,
  onTabChange,
  actions,
  loading,
  error,
  emptyContent,
  boardHref,
  onNavigate,
  outputStatus,
  outputLoading,
  outputError,
}: JobDetailProps) {
  const stepsSlotRef = useRef<HTMLDivElement>(null);
  const transcriptPanelRef = useRef<HTMLDivElement>(null);
  const nonTranscriptRefs = useRef<Partial<Record<NonTranscriptTab, HTMLDivElement | null>>>({});
  const prevStepsLayout = useRef<{ jobId: string | null; height: number; clipped: number }>({ jobId: null, height: 0, clipped: 0 });
  const savedTranscriptScroll = useRef<{ jobId: string | null; top: number }>({ jobId: null, top: 0 });
  const prevTab = useRef<DashboardTab>(tab);

  const syncStepsScrollOffset = useCallback(() => {
    const slot = stepsSlotRef.current;
    const jobId = detail?.id ?? null;
    const height = slot ? slot.getBoundingClientRect().height : 0;
    // The height that the header hides, in the part above the steps and in its own scroll. It is above 0 while the header is at its cap.
    const above = slot?.previousElementSibling;
    const header = slot?.parentElement;
    const clipped = above && header ? above.scrollHeight - above.clientHeight + header.scrollHeight - header.clientHeight : 0;
    const prev = prevStepsLayout.current;
    prevStepsLayout.current = { jobId, height, clipped };
    if (!slot || !jobId || prev.jobId !== jobId) return;
    // A capped header takes new steps from the part above them, so only the rest moves the transcript.
    const grown = height - prev.height;
    let delta = 0;
    if (grown > 0) delta = Math.max(0, grown - clipped);
    else if (clipped === 0) delta = Math.min(0, grown + prev.clipped);
    if (delta === 0) return;
    const scroller = transcriptPanelRef.current;
    if (!scroller || scroller.hidden || scroller.scrollTop <= 0) return;
    scroller.scrollTop += delta;
    savedTranscriptScroll.current = { jobId, top: scroller.scrollTop };
  }, [detail?.id]);

  // Keep a scrolled transcript anchored when steps mount or resize above it.
  // biome-ignore lint/correctness/useExhaustiveDependencies: detail?.steps triggers measurement after commit
  useLayoutEffect(() => {
    syncStepsScrollOffset();
  }, [detail?.id, detail?.steps, syncStepsScrollOffset]);

  // Preserve transcript scroll across tab switches (even if the browser clears scrollTop on display: none) and reset non-transcript tabs to top.
  useLayoutEffect(() => {
    const jobId = detail?.id ?? null;
    const wasTab = prevTab.current;
    prevTab.current = tab;
    if (!jobId) return;
    if (savedTranscriptScroll.current.jobId !== jobId) {
      savedTranscriptScroll.current = { jobId, top: 0 };
    }
    if (tab === "transcript") {
      const panel = transcriptPanelRef.current;
      if (panel && wasTab !== "transcript") {
        panel.scrollTop = savedTranscriptScroll.current.top;
      }
      return;
    }
    const panel = nonTranscriptRefs.current[tab];
    if (panel) panel.scrollTop = 0;
  }, [tab, detail?.id]);

  const setNonTranscriptRef = (name: NonTranscriptTab) => (node: HTMLDivElement | null) => {
    nonTranscriptRefs.current[name] = node;
  };

  // A failed first load replaces the pane; a failed refresh keeps the last good detail.
  if (error && !detail) return <ErrorPanel error={error} />;
  if (loading && !detail) {
    return (
      <section aria-label="Job detail" className="flex min-h-0 flex-1 flex-col">
        <p role="status" className="text-sm text-muted-foreground">
          Loading job…
        </p>
      </section>
    );
  }
  if (!detail) {
    return (
      <section aria-label="Job detail" className="flex min-h-0 flex-1 flex-col gap-4 overflow-y-auto">
        <p className="text-sm text-muted-foreground">Select a job to view its details.</p>
        {emptyContent}
      </section>
    );
  }

  const stateTone = jobStateTone(detail.state);
  // Without a title or an agent, the heading names the full job ID, so no second ID line is needed.
  const derived = jobTitle(detail);
  const idOnly = derived.fallback && !detail.agent?.trim();
  const title = idOnly ? `Job ${detail.id}` : derived.text;
  const transcriptComplete = Boolean(outputStatus?.terminal && !outputStatus.has_more);
  const hasMore = Boolean(outputStatus?.has_more);

  return (
    <section aria-label="Job detail" className="flex min-h-0 flex-1 flex-col gap-2.5">
      {/* The cap keeps the transcript visible on short screens. The part above the steps scrolls, so the steps stay in view.
          It keeps a minimum height, so open steps never hide the title and the actions; the header scrolls when both do not fit. */}
      <div data-slot="job-detail-header" className="flex max-h-[40%] shrink-0 flex-col overflow-y-auto">
        <div className="flex min-h-18 flex-col gap-2 overflow-y-auto [&>*]:shrink-0">
          {error && (
            <div role="status" className="callout callout-warning">
              Showing the last loaded details. Refreshing failed: {error.message ?? "Unable to refresh job."}
            </div>
          )}
          <div className="flex flex-wrap items-start justify-between gap-2">
            <h2 className="min-w-0 text-xl font-semibold tracking-tight break-words">{title}</h2>
            <span
              data-state-tone={stateTone}
              className={cn("inline-flex shrink-0 items-center gap-1.5 rounded-full px-2.5 py-0.5 text-xs font-medium leading-tight", stateBadgeClass(stateTone))}
            >
              <span aria-hidden="true" className={cn("size-1.5 shrink-0 rounded-full", stateDotClass(stateTone))} />
              <span>{detail.state}</span>
            </span>
          </div>
          <div className="flex flex-wrap items-center justify-between gap-x-6 gap-y-2">
            <dl className="flex flex-wrap items-baseline gap-x-6 gap-y-1 text-sm">
              {!idOnly && (
                <div className="flex min-w-0 items-baseline">
                  <dt className="sr-only">ID</dt>
                  <dd className="font-mono break-all text-muted-foreground">Job {detail.id}</dd>
                </div>
              )}
              <WorkerSession detail={detail} />
              <div className="flex items-baseline gap-2">
                <dt className="text-muted-foreground">Agent</dt>
                <dd>{detail.agent ?? "Not specified"}</dd>
              </div>
              <div className="flex items-baseline gap-2">
                <dt className="text-muted-foreground">Target</dt>
                <dd>{detail.target ?? "Not specified"}</dd>
              </div>
              <div className="flex min-w-0 items-baseline gap-2">
                <dt className="text-muted-foreground">Session</dt>
                <dd className="break-all">{detail.session ?? "Not specified"}</dd>
              </div>
              <div className="flex items-baseline gap-2">
                <dt className="text-muted-foreground">Reasoning</dt>
                <dd>{formatReasoning(detail.effective_reasoning ?? detail.reasoning)}</dd>
              </div>
              {boardHref && onNavigate && (
                <div className="flex items-baseline gap-2">
                  <dt className="text-muted-foreground">Board</dt>
                  <dd>
                    <InAppLink href={boardHref} onNavigate={onNavigate} className="font-medium text-primary underline-offset-4 hover:underline">
                      Open board
                    </InAppLink>
                  </dd>
                </div>
              )}
            </dl>
            <JobDetailContext.Provider value={{ host: Boolean(detail.host) }}>{actions}</JobDetailContext.Provider>
          </div>
          {outputError && (
            <div role="alert" className="callout callout-error">
              {outputError}
            </div>
          )}
          {outputLoading && (
            <p role="status" className="text-sm text-muted-foreground">
              Loading output…
            </p>
          )}
          {outputStatus?.available === false && (
            <p role="status" className="text-sm text-muted-foreground">
              Output unavailable
            </p>
          )}
          <JobProgress detail={detail} stats={stats ?? null} />
          <JobOutcomeSummary key={detail.id} detail={detail} rows={events} hasMore={hasMore} onOpenTab={onTabChange} />
        </div>
        <div ref={stepsSlotRef} data-slot="steps-slot" className="max-h-32 min-w-0 shrink-0 overflow-y-auto [&:not(:empty)]:pt-2">
          <StepsChecklist key={detail.id} steps={detail.steps} onToggle={syncStepsScrollOffset} />
        </div>
      </div>
      <Tabs value={tab} onValueChange={(value) => onTabChange(value as DashboardTab)} className="relative flex min-h-0 flex-1 flex-col gap-2.5">
        <TabsList aria-label="Job sections" className="shrink-0 max-sm:max-w-full max-sm:overflow-x-auto">
          {TABS.map((value) => (
            <TabsTrigger key={value} value={value} className="max-sm:min-h-10 shrink-0">
              {TAB_LABELS[value]}
            </TabsTrigger>
          ))}
        </TabsList>
        <TabsContent
          ref={transcriptPanelRef}
          value="transcript"
          keepMounted
          tabIndex={0}
          aria-label="Transcript"
          className={TAB_PANEL_CLASS}
          onScroll={(event) => {
            if (tab === "transcript" && !event.currentTarget.hidden) {
              savedTranscriptScroll.current = { jobId: detail.id, top: event.currentTarget.scrollTop };
            }
          }}
        >
          <TranscriptView key={detail.id} rows={events} terminal={transcriptComplete} finished={isTerminalJobState(detail.state)} />
        </TabsContent>
        <TabsContent ref={setNonTranscriptRef("prompt")} value="prompt" tabIndex={0} aria-label="Prompt" className={TAB_PANEL_CLASS}>
          <Markdown text={detail.prompt} />
        </TabsContent>
        <TabsContent ref={setNonTranscriptRef("result")} value="result" tabIndex={0} aria-label="Result" className={TAB_PANEL_CLASS}>
          {detail.result?.text ? <Markdown text={detail.result.text} /> : <p className="text-sm">No result yet.</p>}
        </TabsContent>
        <TabsContent ref={setNonTranscriptRef("metadata")} value="metadata" tabIndex={0} aria-label="Metadata" className={TAB_PANEL_CLASS}>
          <dl className="grid grid-cols-[max-content_1fr] gap-x-4 gap-y-1 text-sm">
            {metadataRows(detail).map(([label, value]) => (
              <div key={label} className="contents">
                <dt className="text-muted-foreground">{label}</dt>
                <dd className="break-all">{value ?? "Not specified"}</dd>
              </div>
            ))}
          </dl>
        </TabsContent>
        <TabsContent ref={setNonTranscriptRef("attempts")} value="attempts" tabIndex={0} aria-label="Attempts" className={TAB_PANEL_CLASS}>
          <AttemptsPanel attempts={detail.attempts} />
        </TabsContent>
      </Tabs>
    </section>
  );
}
