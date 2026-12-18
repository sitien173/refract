import { formatProgressRows } from "./progress-rows.mjs";

const TOOL_SHORT_NAME = "refract_progress";
const TOOL_FULL_NAME = "mcp__refract__refract_progress";
const REFRACT_MCP_SERVER = "plugin_refract_refract";
const REFRACT_MCP_LIST_TOOL = "list";
const REFRACT_MCP_PUBLISH_PROGRESS_TOOL = "publish_progress";
const REFRACT_MCP_TOOL_PATTERN = /^mcp__plugin_refract_refract__/;

const MIN_STEPS = 1;
const MAX_STEPS = 12;
const MAX_TITLE_LENGTH = 80;
const POLL_INTERVAL_MS = 3_000;
const COORDINATOR_HIDE_MS = 60_000;
const MAX_CONSECUTIVE_FAILURES = 3;
const MAX_WORKER_ROWS = 3;
const DEFAULT_RENDER_WIDTH = 80;

const STEP_STATUSES = new Set([
  "pending",
  "in_progress",
  "done",
  "skipped",
  "failed",
]);
const FORBIDDEN_TITLE_CHARS = /[\p{Cc}\p{Zl}\p{Zp}]/u;
// Matches Python's str.strip() whitespace set (excludes U+FEFF unlike JS trim()).
const PYTHON_BLANK_PATTERN = /^[\p{Zs}\u0009-\u000D\u001C-\u001F\u0085\u2028\u2029]*$/u;

const PROGRESS_TOOL_SPEC = {
  name: TOOL_SHORT_NAME,
  description:
    "Update the Coordinator progress checklist with a heading and 1 to 12 steps. Send the full list on every call.",
  inputSchema: {
    type: "object",
    properties: {
      title: {
        type: "string",
        description: "Non-blank heading, at most 80 characters.",
      },
      steps: {
        type: "array",
        minItems: MIN_STEPS,
        maxItems: MAX_STEPS,
        items: {
          type: "object",
          properties: {
            title: {
              type: "string",
              description:
                "Non-blank step title without control characters, at most 80 characters.",
            },
            status: {
              type: "string",
              enum: ["pending", "in_progress", "done", "skipped", "failed"],
            },
          },
          required: ["title", "status"],
          additionalProperties: false,
        },
      },
    },
    required: ["title", "steps"],
    additionalProperties: false,
  },
};

let coordinatorState = null;
let coordinatorFinishedAt = null;
let coordinatorStartedAt = null;
let coordinatorVersion = 0;
let workerRows = [];
let gitRoot = null;
let gitRootResolved = false;
let publishRoot = null;
let sessionCwd = null;
let lastToolPath = null;
let rootSeq = 0;
let pollTimer = null;
let hideTimer = null;
let consecutiveFailures = 0;
let pollInFlight = false;
let publishInFlight = false;
let pendingPublish = null;
let publishGeneration = 0;

/**
 * Returns a defensive copy of the current Coordinator progress list, or null.
 */
export function getCoordinatorState() {
  if (coordinatorState === null) {
    return null;
  }
  return {
    title: coordinatorState.title,
    steps: coordinatorState.steps.map((step) => ({
      title: step.title,
      status: step.status,
    })),
  };
}

function validateTitle(value, label) {
  if (typeof value !== "string") {
    return `${label} must be a string`;
  }
  if (FORBIDDEN_TITLE_CHARS.test(value)) {
    return `${label} must not contain control characters`;
  }
  if (PYTHON_BLANK_PATTERN.test(value)) {
    return `${label} must not be blank`;
  }
  if (Array.from(value).length > MAX_TITLE_LENGTH) {
    return `${label} must be at most ${MAX_TITLE_LENGTH} characters`;
  }
  return null;
}

function validateStep(item, stepNumber) {
  if (item === null || typeof item !== "object" || Array.isArray(item)) {
    return { error: `step ${stepNumber} must have only title and status` };
  }
  const keys = Object.keys(item);
  if (
    keys.length !== 2 ||
    !Object.hasOwn(item, "title") ||
    !Object.hasOwn(item, "status")
  ) {
    return { error: `step ${stepNumber} must have only title and status` };
  }
  const titleError = validateTitle(item.title, `step ${stepNumber} title`);
  if (titleError !== null) {
    return { error: titleError };
  }
  if (typeof item.status !== "string" || !STEP_STATUSES.has(item.status)) {
    return { error: `step ${stepNumber} status is invalid` };
  }
  return { value: { title: item.title, status: item.status } };
}

function validateProgressInput(input) {
  const titleError = validateTitle(input?.title, "title");
  if (titleError !== null) {
    return { error: titleError };
  }
  const rawSteps = input?.steps;
  if (
    !Array.isArray(rawSteps) ||
    rawSteps.length < MIN_STEPS ||
    rawSteps.length > MAX_STEPS
  ) {
    return {
      error: `steps must be a list of ${MIN_STEPS} to ${MAX_STEPS} items`,
    };
  }
  const steps = [];
  for (let i = 0; i < rawSteps.length; i += 1) {
    const checked = validateStep(rawSteps[i], i + 1);
    if (checked.error) {
      return { error: checked.error };
    }
    steps.push(checked.value);
  }
  return { value: { title: input.title, steps } };
}

function formatProgressReply(steps) {
  const total = steps.length;
  const done = steps.filter((step) => step.status === "done").length;
  const active = steps.find((step) => step.status === "in_progress");
  if (active) {
    return `${done}/${total}, in_progress: ${active.title}`;
  }
  const failed = steps.find((step) => step.status === "failed");
  if (failed) {
    return `${done}/${total}, failed: ${failed.title}`;
  }
  const pending = steps.find((step) => step.status === "pending");
  if (pending) {
    return `${done}/${total}, pending: ${pending.title}`;
  }
  const terminal = steps.every((step) => step.status === "skipped")
    ? "skipped"
    : "done";
  return `${done}/${total}, ${terminal}`;
}

function hasInProgressCoordinatorStep() {
  return Boolean(
    coordinatorState?.steps?.some((step) => step.status === "in_progress"),
  );
}

function isCoordinatorTerminal(steps) {
  return steps.every(
    (step) => step.status === "done" || step.status === "skipped",
  );
}

function stopPolling() {
  if (pollTimer !== null) {
    try {
      pollTimer.cancel();
    } catch {
      // Best-effort cancellation.
    }
    pollTimer = null;
  }
}

function stopHideTimer() {
  if (hideTimer !== null) {
    try {
      hideTimer.cancel();
    } catch {
      // Best-effort cancellation.
    }
    hideTimer = null;
  }
}

function resetModuleState() {
  stopPolling();
  stopHideTimer();
  coordinatorState = null;
  coordinatorFinishedAt = null;
  coordinatorStartedAt = null;
  coordinatorVersion = 0;
  workerRows = [];
  gitRoot = null;
  gitRootResolved = false;
  publishRoot = null;
  sessionCwd = null;
  lastToolPath = null;
  rootSeq += 1;
  consecutiveFailures = 0;
  pollInFlight = false;
  publishInFlight = false;
  pendingPublish = null;
  publishGeneration += 1;
}

function safeInvalidate($) {
  try {
    const maybePromise = $.ui.invalidate("ui.render");
    if (maybePromise && typeof maybePromise.catch === "function") {
      maybePromise.catch(() => undefined);
    }
  } catch {
    // Best-effort UI refresh.
  }
}

async function safeClockNow($) {
  try {
    const value = await $.clock.now();
    if (typeof value === "number" && Number.isFinite(value)) {
      return value;
    }
  } catch {
    // Fall back to wall clock when $.clock.now is unavailable.
  }
  return Date.now();
}

async function readGitRoot($, cwd) {
  try {
    const init = cwd ? { cwd } : undefined;
    const res = await $.process.run(["git", "rev-parse", "--show-toplevel"], init);
    if (res && res.exitCode === 0 && typeof res.stdout === "string") {
      const trimmed = res.stdout.replace(/[\r\n]+$/u, "");
      return trimmed.length > 0 ? trimmed : null;
    }
  } catch {
    // Treat a failed git call as outside Git.
  }
  return null;
}

async function resolveGitRoot($, cwd) {
  gitRootResolved = true;
  gitRoot = await readGitRoot($, cwd);
  publishRoot ??= gitRoot;
  return gitRoot;
}

/**
 * Polls the project of a Refract tool call path. The session can change
 * directory without a new session.start, for example after EnterWorktree.
 */
async function followProjectPath($, path) {
  const seq = ++rootSeq;
  const root = await readGitRoot($, path);
  if (seq !== rootSeq || root === null || root === gitRoot) {
    return;
  }
  stopPolling();
  gitRoot = root;
  gitRootResolved = true;
  publishRoot ??= root;
  workerRows = [];
  safeInvalidate($);
  startPollTimer($);
}

function parseTimestamp(value) {
  const ms = typeof value === "string" ? Date.parse(value) : Number.NaN;
  return Number.isFinite(ms) ? ms : null;
}

function parseWorkerRow(item) {
  if (item === null || typeof item !== "object" || Array.isArray(item)) {
    return null;
  }
  const agent = typeof item.agent === "string" ? item.agent : "";
  const targetId = typeof item.target_id === "string" ? item.target_id : "";
  if (!agent && !targetId) {
    return null;
  }
  let steps = null;
  if (
    item.steps !== null &&
    typeof item.steps === "object" &&
    !Array.isArray(item.steps) &&
    typeof item.steps.done === "number" &&
    Number.isFinite(item.steps.done) &&
    typeof item.steps.total === "number" &&
    Number.isFinite(item.steps.total) &&
    item.steps.total > 0
  ) {
    const total = Math.floor(item.steps.total);
    steps = {
      done: Math.min(total, Math.max(0, Math.floor(item.steps.done))),
      total,
      current: typeof item.steps.current === "string" ? item.steps.current : null,
    };
  }
  return { agent, target_id: targetId, steps, createdAtMs: parseTimestamp(item.created_at) };
}

function parseListWorkers(result) {
  if (!result || typeof result !== "object" || result.isError === true) {
    return null;
  }
  if (!Array.isArray(result.content)) {
    return null;
  }
  const textParts = [];
  for (const block of result.content) {
    if (block && block.type === "text" && typeof block.text === "string") {
      textParts.push(block.text);
    }
  }
  if (textParts.length === 0) {
    return null;
  }
  let parsed;
  try {
    parsed = JSON.parse(textParts.join(""));
  } catch {
    return null;
  }
  if (
    !parsed ||
    typeof parsed !== "object" ||
    Array.isArray(parsed) ||
    !Array.isArray(parsed.active)
  ) {
    return null;
  }
  const workers = [];
  for (const item of parsed.active) {
    const row = parseWorkerRow(item);
    if (row !== null) {
      workers.push(row);
      if (workers.length >= MAX_WORKER_ROWS) {
        break;
      }
    }
  }
  return workers;
}

function handlePollFailure($, activeTimer) {
  if (pollTimer !== activeTimer) {
    return;
  }
  consecutiveFailures += 1;
  if (consecutiveFailures >= MAX_CONSECUTIVE_FAILURES) {
    workerRows = [];
    stopPolling();
    safeInvalidate($);
  }
}

async function pollOnce($, activeTimer) {
  if (pollInFlight || pollTimer !== activeTimer || gitRoot === null) {
    return;
  }
  pollInFlight = true;
  try {
    const result = await $.mcp.call(REFRACT_MCP_SERVER, REFRACT_MCP_LIST_TOOL, {
      path: gitRoot,
    });
    if (pollTimer !== activeTimer) {
      return;
    }
    const parsed = parseListWorkers(result);
    if (parsed === null) {
      handlePollFailure($, activeTimer);
      return;
    }
    consecutiveFailures = 0;
    workerRows = parsed;
    safeInvalidate($);
    if (workerRows.length === 0 && !hasInProgressCoordinatorStep()) {
      stopPolling();
    }
  } catch {
    handlePollFailure($, activeTimer);
  } finally {
    pollInFlight = false;
  }
}

function startPollTimer($) {
  if (pollTimer !== null || gitRoot === null) {
    return;
  }
  try {
    let timer = null;
    timer = $.clock.every(POLL_INTERVAL_MS, () => {
      void pollOnce($, timer);
    });
    pollTimer = timer;
  } catch {
    pollTimer = null;
  }
}

function copyProgressState(state) {
  return {
    title: state.title,
    steps: state.steps.map((step) => ({ title: step.title, status: step.status })),
  };
}

async function drainPublish($) {
  if (publishInFlight) {
    return;
  }
  publishInFlight = true;
  const gen = publishGeneration;
  try {
    while (pendingPublish !== null && gen === publishGeneration) {
      const nextItem = pendingPublish;
      pendingPublish = null;
      try {
        const targetRoot = nextItem.root ?? (await resolveGitRoot($, sessionCwd));
        if (gen !== publishGeneration || targetRoot === null) {
          continue;
        }
        await $.mcp.call(REFRACT_MCP_SERVER, REFRACT_MCP_PUBLISH_PROGRESS_TOOL, {
          path: targetRoot,
          title: nextItem.state.title,
          steps: nextItem.state.steps,
        });
      } catch {
        // Failed or rejected publish never changes the reply, band, or hide timer.
      }
    }
  } finally {
    if (gen === publishGeneration) {
      publishInFlight = false;
    }
  }
}

function enqueuePublish($, root, state) {
  if (gitRootResolved && root === null) {
    return;
  }
  pendingPublish = { root, state: copyProgressState(state) };
  void drainPublish($);
}

function ensurePolling($) {
  if (pollTimer !== null) {
    return;
  }
  if (gitRootResolved) {
    startPollTimer($);
    return;
  }
  void resolveGitRoot($, sessionCwd).then(() => {
    startPollTimer($);
  });
}

async function updateCoordinatorSchedule($, steps, version) {
  stopHideTimer();
  if (!isCoordinatorTerminal(steps)) {
    coordinatorFinishedAt = null;
    return;
  }
  const now = await safeClockNow($);
  if (version !== coordinatorVersion) {
    return;
  }
  coordinatorFinishedAt = now;
  try {
    hideTimer = $.clock.after(COORDINATOR_HIDE_MS, () => {
      hideTimer = null;
      safeInvalidate($);
    });
  } catch {
    hideTimer = null;
  }
}

function getVisibleCoordinator(now) {
  if (coordinatorState === null) {
    return null;
  }
  if (
    coordinatorFinishedAt !== null &&
    now - coordinatorFinishedAt >= COORDINATOR_HIDE_MS
  ) {
    return null;
  }
  return coordinatorState;
}

function resolveRenderWidth(e) {
  const bodyColumns = e?.props?.bodyColumns;
  if (typeof bodyColumns === "number" && Number.isFinite(bodyColumns)) {
    return Math.floor(bodyColumns);
  }
  const viewportColumns = e?.viewport?.columns;
  if (typeof viewportColumns === "number" && Number.isFinite(viewportColumns)) {
    return Math.floor(viewportColumns);
  }
  return DEFAULT_RENDER_WIDTH;
}

/**
 * Registers the refract_progress tool, worker polling, and terminal AbovePrompt rendering.
 */
export function register(on) {
  resetModuleState();

  on("session.start", async ($, e, next) => {
    stopPolling();
    const prevRoot = gitRoot;
    sessionCwd =
      typeof e?.cwd === "string" && e.cwd.length > 0 ? e.cwd : null;
    lastToolPath = sessionCwd;
    rootSeq += 1;
    await $.tool.register(PROGRESS_TOOL_SPEC).catch(() => undefined);
    publishRoot = await resolveGitRoot($, sessionCwd);
    if (prevRoot !== null && gitRoot !== prevRoot) {
      workerRows = [];
    }
    return next(e);
  });

  on("tool.call", { tool: TOOL_FULL_NAME }, async ($, e) => {
    const checked = validateProgressInput(e);
    if (checked.error) {
      return { deny: checked.error };
    }
    if (coordinatorState === null || coordinatorFinishedAt !== null) {
      coordinatorStartedAt = await safeClockNow($);
    }
    coordinatorState = checked.value;
    coordinatorVersion += 1;
    await updateCoordinatorSchedule($, coordinatorState.steps, coordinatorVersion);
    enqueuePublish($, publishRoot, coordinatorState);
    consecutiveFailures = 0;
    ensurePolling($);
    safeInvalidate($);
    return { result: formatProgressReply(coordinatorState.steps) };
  }).catch(() => ({ deny: "refract_progress failed" }));

  on("tool.call", { tool: REFRACT_MCP_TOOL_PATTERN }, ($, e, next) => {
    try {
      consecutiveFailures = 0;
      ensurePolling($);
      if (typeof e?.path === "string" && e.path.length > 0 && e.path !== lastToolPath) {
        lastToolPath = e.path;
        void followProjectPath($, e.path);
      }
    } catch {
      // Best-effort polling trigger must never block Refract tool calls.
    }
    return next(e);
  }).catch((_$, e, next) => next(e));

  on("ui.render", { component: "AbovePrompt" }, async ($, e, next) => {
    if (e.surface !== "terminal" || e.props?.hasSurvey === true) {
      return next(e);
    }
    const now = await safeClockNow($);
    const visibleCoordinator = getVisibleCoordinator(now);
    if (
      pollTimer === null &&
      consecutiveFailures < MAX_CONSECUTIVE_FAILURES &&
      (workerRows.length > 0 || hasInProgressCoordinatorStep())
    ) {
      ensurePolling($);
    }
    // Worker created_at is server wall time, so compare it with Date.now().
    const wallNow = Date.now();
    const rows = formatProgressRows({
      coordinator:
        visibleCoordinator !== null && coordinatorStartedAt !== null
          ? { ...visibleCoordinator, elapsedMs: (coordinatorFinishedAt ?? now) - coordinatorStartedAt }
          : visibleCoordinator,
      workers: workerRows.map((worker) =>
        worker.createdAtMs === null ? worker : { ...worker, elapsedMs: wallNow - worker.createdAtMs },
      ),
      width: resolveRenderWidth(e),
    });
    if (rows.length === 0) {
      return next(e);
    }
    const { Box, Text } = $.ui.resolve(e);
    return Box({
      flexDirection: "column",
      children: rows.map((row) => Text({ wrap: "truncate-end", children: row })),
    });
  });
}
