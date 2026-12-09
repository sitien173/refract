import assert from "node:assert/strict";
import { describe, it } from "node:test";
import { cleanTitle, formatProgressRows } from "../hooks/progress-rows.mjs";

const BLOCK_CHAR_RE = /[█░]/;
const CONTROL_CHAR_RE = /[\p{Cc}\p{Zl}\p{Zp}]/u;
const ZERO_WIDTH_RE = /[\p{Mn}\p{Me}\p{Cf}\p{Cs}]/u;

function assertAllWidth1Bmp(row) {
  assert.equal(CONTROL_CHAR_RE.test(row), false, `control char in ${JSON.stringify(row)}`);
  assert.equal(ZERO_WIDTH_RE.test(row), false, `zero-width char in ${JSON.stringify(row)}`);
  for (const ch of row) {
    const cp = ch.codePointAt(0);
    assert.ok(cp !== undefined && cp <= 0xffff, `non-BMP char U+${cp?.toString(16)} in ${JSON.stringify(row)}`);
    assert.equal(ch.length, 1, `surrogate pair in ${JSON.stringify(row)}`);
    assert.equal(/\p{Emoji_Presentation}/u.test(ch), false, `wide emoji in ${JSON.stringify(row)}`);
  }
}

describe("cleanTitle", () => {
  it("strips control characters without replacing them with question marks", () => {
    assert.equal(cleanTitle("Plan\x00\t\n\r\x1b[31m\x7f\x85\u2028\u2029Run"), "Plan[31mRun");
  });

  it("replaces non-BMP, wide BMP, zero-width, and lone surrogate chars with ?", () => {
    assert.equal(cleanTitle("Ship 🚀😀 now"), "Ship ?? now");
    assert.equal(cleanTitle("中文 Ａ ⚡\u3000ok"), "?? ? ??ok");
    assert.equal(cleanTitle("e\u0301\u200b\u202e\ufeff"), "e????");
    assert.equal(cleanTitle(`a\uD800b`), "a?b");
  });

  it("preserves ASCII and width-1 BMP characters", () => {
    assert.equal(cleanTitle("Phase 2: cafe\u00e9 \u1ebf - ok"), "Phase 2: cafe\u00e9 \u1ebf - ok");
  });
});

describe("formatProgressRows coordinator statuses", () => {
  it("formats in_progress status with title, block bar, done/total, and current step", () => {
    const rows = formatProgressRows({
      coordinator: {
        title: "Phase 2",
        steps: [
          { title: "Read design", status: "done" },
          { title: "Write tests", status: "done" },
          { title: "Run phase review", status: "in_progress" },
          { title: "Fix findings", status: "pending" },
          { title: "Report", status: "pending" },
        ],
      },
      workers: [],
      width: 80,
    });

    assert.equal(rows.length, 1);
    assert.match(rows[0], /^Phase 2 /);
    assert.match(rows[0], /████░░░░░░/);
    assert.match(rows[0], /\b2\/5\b/);
    assert.match(rows[0], /Run phase review$/);
    assert.ok(rows[0].length <= 80);
    assertAllWidth1Bmp(rows[0]);
  });

  it("formats failed, pending, done, skipped, and mixed done/skipped coordinator states", () => {
    const failedRows = formatProgressRows({
      coordinator: {
        title: "Deploy",
        steps: [
          { title: "Build", status: "done" },
          { title: "Smoke test", status: "failed" },
          { title: "Promote", status: "pending" },
        ],
      },
      workers: [],
      width: 80,
    });
    assert.equal(failedRows.length, 1);
    assert.match(failedRows[0], BLOCK_CHAR_RE);
    assert.match(failedRows[0], /\b1\/3\b/);
    assert.match(failedRows[0], /failed: Smoke test/);
    assertAllWidth1Bmp(failedRows[0]);

    const pendingRows = formatProgressRows({
      coordinator: {
        title: "Plan",
        steps: [
          { title: "Prepare", status: "pending" },
          { title: "Execute", status: "pending" },
        ],
      },
      workers: [],
      width: 80,
    });
    assert.equal(pendingRows.length, 1);
    assert.match(pendingRows[0], /░░░░░░░░░░/);
    assert.match(pendingRows[0], /\b0\/2\b/);
    assert.match(pendingRows[0], /pending: Prepare/);
    assertAllWidth1Bmp(pendingRows[0]);

    const doneRows = formatProgressRows({
      coordinator: {
        title: "Plan",
        steps: [
          { title: "Step A", status: "done" },
          { title: "Step B", status: "done" },
        ],
      },
      workers: [],
      width: 80,
    });
    assert.equal(doneRows.length, 1);
    assert.match(doneRows[0], /██████████/);
    assert.match(doneRows[0], /\b2\/2\b/);
    assert.match(doneRows[0], /\bdone$/);
    assertAllWidth1Bmp(doneRows[0]);

    const skippedRows = formatProgressRows({
      coordinator: {
        title: "Plan",
        steps: [
          { title: "Optional A", status: "skipped" },
          { title: "Optional B", status: "skipped" },
        ],
      },
      workers: [],
      width: 80,
    });
    assert.equal(skippedRows.length, 1);
    assert.match(skippedRows[0], /░░░░░░░░░░/);
    assert.match(skippedRows[0], /\b0\/2\b/);
    assert.match(skippedRows[0], /\bskipped$/);
    assertAllWidth1Bmp(skippedRows[0]);

    const mixedDoneRows = formatProgressRows({
      coordinator: {
        title: "Plan",
        steps: [
          { title: "Required", status: "done" },
          { title: "Optional", status: "skipped" },
        ],
      },
      workers: [],
      width: 80,
    });
    assert.equal(mixedDoneRows.length, 1);
    assert.match(mixedDoneRows[0], /█████░░░░░/);
    assert.match(mixedDoneRows[0], /\b1\/2\b/);
    assert.match(mixedDoneRows[0], /\bdone$/);
    assertAllWidth1Bmp(mixedDoneRows[0]);
  });
});

describe("formatProgressRows workers", () => {
  it("formats worker row with steps using agent, target, bar, done/total, and current step", () => {
    const rows = formatProgressRows({
      coordinator: null,
      workers: [
        {
          agent: "worker-implement",
          target_id: "cc/claude-sonnet",
          steps: { done: 2, total: 5, current: "Run unit tests" },
        },
      ],
      width: 90,
    });

    assert.equal(rows.length, 1);
    assert.match(rows[0], /worker-implement/);
    assert.match(rows[0], /cc\/claude-sonnet/);
    assert.match(rows[0], /████░░░░░░/);
    assert.match(rows[0], /\b2\/5\b/);
    assert.match(rows[0], /Run unit tests$/);
    assert.ok(rows[0].length <= 90);
    assertAllWidth1Bmp(rows[0]);
  });

  it("formats worker row with steps and null current without trailing junk", () => {
    const rows = formatProgressRows({
      coordinator: null,
      workers: [
        {
          agent: "code-review",
          target_id: "codex-high",
          steps: { done: 3, total: 3, current: null },
        },
      ],
      width: 80,
    });

    assert.equal(rows.length, 1);
    assert.match(rows[0], /code-review/);
    assert.match(rows[0], /codex-high/);
    assert.match(rows[0], /██████████/);
    assert.match(rows[0], /\b3\/3$/);
    assertAllWidth1Bmp(rows[0]);
  });

  it("shows running and no bar for a worker without steps", () => {
    const rows = formatProgressRows({
      coordinator: null,
      workers: [
        {
          agent: "worker-implement",
          target_id: "agy-gemini",
          steps: null,
        },
      ],
      width: 80,
    });

    assert.equal(rows.length, 1);
    assert.match(rows[0], /worker-implement/);
    assert.match(rows[0], /agy-gemini/);
    assert.match(rows[0], /\brunning$/);
    assert.equal(BLOCK_CHAR_RE.test(rows[0]), false);
    assertAllWidth1Bmp(rows[0]);
  });

  it("handles a queued worker with an empty target_id", () => {
    const rows = formatProgressRows({
      coordinator: null,
      workers: [
        {
          agent: "worker-implement",
          target_id: "",
          steps: null,
        },
      ],
      width: 80,
    });

    assert.equal(rows.length, 1);
    assert.equal(rows[0], "worker-implement running");
    assertAllWidth1Bmp(rows[0]);
  });
});

describe("formatProgressRows 40-column rule, clipping, cleanup, and 4-row limit", () => {
  it("includes the bar at 40 columns and drops it below 40 columns", () => {
    const input = {
      coordinator: {
        title: "Plan",
        steps: [
          { title: "One", status: "done" },
          { title: "Two", status: "in_progress" },
        ],
      },
      workers: [
        {
          agent: "impl",
          target_id: "t1",
          steps: { done: 1, total: 2, current: "Code" },
        },
      ],
    };

    const at40 = formatProgressRows({ ...input, width: 40 });
    assert.equal(at40.length, 2);
    for (const row of at40) {
      assert.match(row, BLOCK_CHAR_RE);
      assert.ok(row.length <= 40, `row length ${row.length} > 40: ${row}`);
      assertAllWidth1Bmp(row);
    }

    const at39 = formatProgressRows({ ...input, width: 39 });
    assert.equal(at39.length, 2);
    for (const row of at39) {
      assert.equal(BLOCK_CHAR_RE.test(row), false, `unexpected bar at width 39: ${row}`);
      assert.match(row, /\b1\/2\b/);
      assert.ok(row.length <= 39, `row length ${row.length} > 39: ${row}`);
      assertAllWidth1Bmp(row);
    }
  });

  it("clips long titles and steps to row width while keeping bar and counts when space permits", () => {
    const rows = formatProgressRows({
      coordinator: {
        title: "A".repeat(80),
        steps: [
          { title: "Done", status: "done" },
          { title: "B".repeat(80), status: "in_progress" },
        ],
      },
      workers: [
        {
          agent: "worker-implement-very-long-name",
          target_id: "provider/model-very-long-target-id",
          steps: { done: 1, total: 4, current: "C".repeat(80) },
        },
        {
          agent: "worker-implement-very-long-name",
          target_id: "provider/model-very-long-target-id",
          steps: null,
        },
      ],
      width: 60,
    });

    assert.equal(rows.length, 3);
    for (const row of rows) {
      assert.ok(row.length <= 60, `row length ${row.length} > 60: ${row}`);
      assertAllWidth1Bmp(row);
    }
    assert.match(rows[0], /█████░░░░░/);
    assert.match(rows[0], /\b1\/2\b/);
    assert.match(rows[1], /███░░░░░░░/);
    assert.match(rows[1], /\b1\/4\b/);
    assert.match(rows[2], /\brunning$/);

    const tiny = formatProgressRows({
      coordinator: {
        title: "Long Title Here",
        steps: [{ title: "Long Step Here", status: "in_progress" }],
      },
      workers: [],
      width: 12,
    });
    assert.equal(tiny.length, 1);
    assert.ok(tiny[0].length <= 12);
    assert.equal(BLOCK_CHAR_RE.test(tiny[0]), false);
    assertAllWidth1Bmp(tiny[0]);

    assert.deepEqual(
      formatProgressRows({
        coordinator: { title: "Plan", steps: [{ title: "Go", status: "in_progress" }] },
        workers: [],
        width: 0,
      }),
      [],
    );
  });

  it("cleans unsafe characters in every coordinator and worker field", () => {
    const rows = formatProgressRows({
      coordinator: {
        title: "Plan\x1b[31m🚀",
        steps: [{ title: "Fix\n中文\u200b", status: "in_progress" }],
      },
      workers: [
        {
          agent: "agent\t⚡",
          target_id: "tgt\r😀",
          steps: { done: 1, total: 2, current: "step\u202e\ufeff" },
        },
      ],
      width: 100,
    });

    assert.equal(rows.length, 2);
    for (const row of rows) {
      assertAllWidth1Bmp(row);
    }
    assert.match(rows[0], /Plan\[31m\?/);
    assert.match(rows[0], /Fix\?\?\?/);
    assert.match(rows[1], /agent\?/);
    assert.match(rows[1], /tgt\?/);
    assert.match(rows[1], /step\?\?/);
  });

  it("caps output at 4 rows (1 coordinator + up to 3 workers) and 3 workers without coordinator", () => {
    const workers = [1, 2, 3, 4, 5].map((i) => ({
      agent: `worker-${i}`,
      target_id: `target-${i}`,
      steps: null,
    }));

    const withCoord = formatProgressRows({
      coordinator: {
        title: "Plan",
        steps: [{ title: "Execute", status: "in_progress" }],
      },
      workers,
      width: 80,
    });
    assert.equal(withCoord.length, 4);
    assert.match(withCoord[0], /^Plan /);
    assert.match(withCoord[1], /^worker-1 /);
    assert.match(withCoord[2], /^worker-2 /);
    assert.match(withCoord[3], /^worker-3 /);

    const workersOnly = formatProgressRows({
      coordinator: null,
      workers,
      width: 80,
    });
    assert.equal(workersOnly.length, 3);
    assert.match(workersOnly[0], /^worker-1 /);
    assert.match(workersOnly[2], /^worker-3 /);

    assert.deepEqual(
      formatProgressRows({ coordinator: null, workers: [], width: 80 }),
      [],
    );
  });
});

describe("formatProgressRows elapsed time", () => {
  it("shows elapsed after the count for coordinator and worker rows", () => {
    const rows = formatProgressRows({
      coordinator: {
        title: "Phase 2",
        steps: [
          { title: "Build", status: "done" },
          { title: "Test", status: "in_progress" },
        ],
        elapsedMs: 65_400,
      },
      workers: [
        { agent: "impl", target_id: "t1", steps: { done: 1, total: 4, current: "Code" }, elapsedMs: 42_000 },
        { agent: "review", target_id: "t2", steps: null, elapsedMs: 3_725_000 },
        { agent: "queued", target_id: "", steps: null, elapsedMs: -5_000 },
      ],
      width: 80,
    });

    assert.equal(rows.length, 4);
    assert.match(rows[0], /\b1\/2 1m 05s Test$/);
    assert.match(rows[1], /\b1\/4 42s Code$/);
    assert.equal(rows[2], "review (t2) 1h 02m running");
    assert.equal(rows[3], "queued 0s running");
    for (const row of rows) {
      assertAllWidth1Bmp(row);
    }
  });

  it("omits elapsed when elapsedMs is missing or not finite", () => {
    const rows = formatProgressRows({
      coordinator: { title: "Plan", steps: [{ title: "Go", status: "done" }], elapsedMs: Number.NaN },
      workers: [{ agent: "impl", target_id: "", steps: null }],
      width: 80,
    });

    assert.match(rows[0], /\b1\/1 done$/);
    assert.equal(rows[1], "impl running");
  });

  it("keeps rows with elapsed within the width", () => {
    const rows = formatProgressRows({
      coordinator: {
        title: "A".repeat(80),
        steps: [{ title: "B".repeat(80), status: "in_progress" }],
        elapsedMs: 3_600_000,
      },
      workers: [{ agent: "worker", target_id: "target", steps: { done: 0, total: 2, current: "C".repeat(80) }, elapsedMs: 5_000 }],
      width: 40,
    });

    for (const row of rows) {
      assert.ok(row.length <= 40, `row length ${row.length} > 40: ${row}`);
    }
    assert.match(rows[0], /0\/1 1h 00m/);
    assert.match(rows[1], /0\/2 5s/);
  });
});
