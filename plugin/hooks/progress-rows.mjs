const BAR_WIDTH = 10;
const BAR_MIN_COLUMNS = 40;
const DEFAULT_WIDTH = 80;
const MAX_WORKER_ROWS = 3;
const BAR_FILLED = "\u2588";
const BAR_EMPTY = "\u2591";

const CONTROL_CHAR_RE = /[\p{Cc}\p{Zl}\p{Zp}]/u;
const ZERO_WIDTH_BMP_RE = /[\p{Mn}\p{Me}\p{Cf}\p{Cs}]/u;

// Sorted BMP East Asian Wide (W) and Fullwidth (F) ranges (Unicode 15.1),
// which also cover all BMP Emoji_Presentation code points.
const BMP_WIDE_RANGES = [
  [0x1100, 0x115f],
  [0x231a, 0x231b],
  [0x2329, 0x232a],
  [0x23e9, 0x23ec],
  [0x23f0, 0x23f0],
  [0x23f3, 0x23f3],
  [0x25fd, 0x25fe],
  [0x2614, 0x2615],
  [0x2630, 0x2637],
  [0x2648, 0x2653],
  [0x267f, 0x267f],
  [0x268a, 0x268f],
  [0x2693, 0x2693],
  [0x26a1, 0x26a1],
  [0x26aa, 0x26ab],
  [0x26bd, 0x26be],
  [0x26c4, 0x26c5],
  [0x26ce, 0x26ce],
  [0x26d4, 0x26d4],
  [0x26ea, 0x26ea],
  [0x26f2, 0x26f3],
  [0x26f5, 0x26f5],
  [0x26fa, 0x26fa],
  [0x26fd, 0x26fd],
  [0x2705, 0x2705],
  [0x270a, 0x270b],
  [0x2728, 0x2728],
  [0x274c, 0x274c],
  [0x274e, 0x274e],
  [0x2753, 0x2755],
  [0x2757, 0x2757],
  [0x2795, 0x2797],
  [0x27b0, 0x27b0],
  [0x27bf, 0x27bf],
  [0x2b1b, 0x2b1c],
  [0x2b50, 0x2b50],
  [0x2b55, 0x2b55],
  [0x2e80, 0x2e99],
  [0x2e9b, 0x2ef3],
  [0x2f00, 0x2fd5],
  [0x2ff0, 0x303e],
  [0x3041, 0x3096],
  [0x3099, 0x30ff],
  [0x3105, 0x312f],
  [0x3131, 0x318e],
  [0x3190, 0x31e5],
  [0x31ef, 0x321e],
  [0x3220, 0x3247],
  [0x3250, 0xa48c],
  [0xa490, 0xa4c6],
  [0xa960, 0xa97c],
  [0xac00, 0xd7a3],
  [0xf900, 0xfaff],
  [0xfe10, 0xfe19],
  [0xfe30, 0xfe52],
  [0xfe54, 0xfe66],
  [0xfe68, 0xfe6b],
  [0xff01, 0xff60],
  [0xffe0, 0xffe6],
];

function inSortedRanges(cp, ranges) {
  let lo = 0;
  let hi = ranges.length - 1;
  while (lo <= hi) {
    const mid = (lo + hi) >> 1;
    const [start, end] = ranges[mid];
    if (cp < start) {
      hi = mid - 1;
    } else if (cp > end) {
      lo = mid + 1;
    } else {
      return true;
    }
  }
  return false;
}

function isWidth1Bmp(ch) {
  const cp = ch.codePointAt(0);
  if (cp === undefined || cp > 0xffff) {
    return false;
  }
  if (cp >= 0x20 && cp <= 0x7e) {
    return true;
  }
  if (cp >= 0xd800 && cp <= 0xdfff) {
    return false;
  }
  if (CONTROL_CHAR_RE.test(ch) || ZERO_WIDTH_BMP_RE.test(ch)) {
    return false;
  }
  if ((cp >= 0x1160 && cp <= 0x11ff) || (cp >= 0xd7b0 && cp <= 0xd7ff)) {
    return false;
  }
  return !inSortedRanges(cp, BMP_WIDE_RANGES);
}

/**
 * Strips control characters and replaces every character that is not a width-1
 * BMP character with '?'.
 */
export function cleanTitle(value) {
  if (typeof value !== "string") {
    return "";
  }
  let out = "";
  for (const ch of value) {
    if (CONTROL_CHAR_RE.test(ch)) {
      continue;
    }
    out += isWidth1Bmp(ch) ? ch : "?";
  }
  return out;
}

function clipText(text, maxWidth) {
  if (maxWidth <= 0) {
    return "";
  }
  if (text.length <= maxWidth) {
    return text;
  }
  if (maxWidth <= 3) {
    return text.slice(0, maxWidth);
  }
  return `${text.slice(0, maxWidth - 3)}...`;
}

function buildBar(done, total) {
  const safeTotal = total > 0 ? total : 1;
  const clampedDone = Math.max(0, Math.min(done, safeTotal));
  const filled = Math.round((clampedDone / safeTotal) * BAR_WIDTH);
  return BAR_FILLED.repeat(filled) + BAR_EMPTY.repeat(BAR_WIDTH - filled);
}

function formatElapsed(ms) {
  if (typeof ms !== "number" || !Number.isFinite(ms)) {
    return "";
  }
  const total = Math.floor(Math.max(0, ms) / 1000);
  const hours = Math.floor(total / 3600);
  const minutes = Math.floor((total % 3600) / 60);
  const pad = (n) => String(n).padStart(2, "0");
  if (hours > 0) {
    return `${hours}h ${pad(minutes)}m`;
  }
  if (minutes > 0) {
    return `${minutes}m ${pad(total % 60)}s`;
  }
  return `${total}s`;
}

function composeRow({ prefix, bar, count, elapsed = "", tail, width }) {
  const middle = [bar, count, elapsed].filter(Boolean).join(" ");
  const full = [prefix, middle, tail].filter(Boolean).join(" ");
  if (full.length <= width) {
    return full;
  }
  if (prefix && middle && tail) {
    const available = width - middle.length - 2;
    if (available >= 2) {
      const tailBudget = Math.min(
        tail.length,
        Math.max(Math.ceil(available / 2), available - prefix.length),
      );
      const prefixBudget = available - tailBudget;
      if (prefixBudget >= 1 && tailBudget >= 1) {
        return clipText(
          `${clipText(prefix, prefixBudget)} ${middle} ${clipText(tail, tailBudget)}`,
          width,
        );
      }
    }
  } else if (prefix && middle) {
    const available = width - middle.length - 1;
    if (available >= 1) {
      return clipText(`${clipText(prefix, available)} ${middle}`, width);
    }
  } else if (prefix && tail) {
    const available = width - tail.length - 1;
    if (available >= 1) {
      return clipText(`${clipText(prefix, available)} ${tail}`, width);
    }
  }
  return clipText(full, width);
}

function summarizeCoordinatorSteps(steps) {
  const total = steps.length;
  const done = steps.filter((step) => step.status === "done").length;
  const active = steps.find((step) => step.status === "in_progress");
  if (active) {
    return { done, total, tail: cleanTitle(active.title) };
  }
  const failed = steps.find((step) => step.status === "failed");
  if (failed) {
    const title = cleanTitle(failed.title);
    return { done, total, tail: title ? `failed: ${title}` : "failed" };
  }
  const pending = steps.find((step) => step.status === "pending");
  if (pending) {
    const title = cleanTitle(pending.title);
    return { done, total, tail: title ? `pending: ${title}` : "pending" };
  }
  const allSkipped = steps.every((step) => step.status === "skipped");
  return { done, total, tail: allSkipped ? "skipped" : "done" };
}

function formatCoordinatorRow(coordinator, width) {
  if (
    !coordinator ||
    typeof coordinator !== "object" ||
    !Array.isArray(coordinator.steps) ||
    coordinator.steps.length === 0
  ) {
    return null;
  }
  const title = cleanTitle(coordinator.title);
  const { done, total, tail } = summarizeCoordinatorSteps(coordinator.steps);
  const bar = width >= BAR_MIN_COLUMNS ? buildBar(done, total) : "";
  return composeRow({
    prefix: title,
    bar,
    count: `${done}/${total}`,
    elapsed: formatElapsed(coordinator.elapsedMs),
    tail,
    width,
  });
}

function formatWorkerRow(worker, width) {
  if (!worker || typeof worker !== "object") {
    return null;
  }
  const agent = cleanTitle(worker.agent);
  const target = cleanTitle(worker.target_id);
  const label = agent && target ? `${agent} (${target})` : agent || target;
  if (!label) {
    return null;
  }
  const elapsed = formatElapsed(worker.elapsedMs);
  const steps = worker.steps;
  if (
    !steps ||
    typeof steps !== "object" ||
    typeof steps.total !== "number" ||
    !Number.isFinite(steps.total) ||
    steps.total <= 0
  ) {
    return composeRow({
      prefix: label,
      bar: "",
      count: "",
      elapsed,
      tail: "running",
      width,
    });
  }
  const total = Math.floor(steps.total);
  const done =
    typeof steps.done === "number" && Number.isFinite(steps.done)
      ? Math.max(0, Math.floor(steps.done))
      : 0;
  const bar = width >= BAR_MIN_COLUMNS ? buildBar(done, total) : "";
  const current = typeof steps.current === "string" ? cleanTitle(steps.current) : "";
  return composeRow({
    prefix: label,
    bar,
    count: `${done}/${total}`,
    elapsed,
    tail: current,
    width,
  });
}

function resolveWidth(width) {
  if (typeof width !== "number" || !Number.isFinite(width)) {
    return DEFAULT_WIDTH;
  }
  return Math.floor(width);
}

/**
 * Formats Coordinator and active worker state into at most 4 terminal row strings:
 * 1 Coordinator row and up to 3 worker rows. A row shows its optional elapsedMs after the count.
 */
export function formatProgressRows({ coordinator = null, workers = [], width = DEFAULT_WIDTH } = {}) {
  const safeWidth = resolveWidth(width);
  if (safeWidth <= 0) {
    return [];
  }
  const rows = [];
  const coordinatorRow = formatCoordinatorRow(coordinator, safeWidth);
  if (coordinatorRow !== null && coordinatorRow.length > 0) {
    rows.push(coordinatorRow);
  }
  if (Array.isArray(workers)) {
    let added = 0;
    for (const worker of workers) {
      if (added >= MAX_WORKER_ROWS) {
        break;
      }
      const row = formatWorkerRow(worker, safeWidth);
      if (row !== null && row.length > 0) {
        rows.push(row);
        added += 1;
      }
    }
  }
  return rows;
}
