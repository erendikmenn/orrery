import { describe, expect, it } from "vitest";

import { ROOTED_TRACE, TRACE_ID, skeleton } from "../../test/fixtures.ts";
import {
  type StepRow,
  axisTicks,
  barGeometry,
  prepareTrace,
  timeAxis,
  timeMs,
  visibleRowIndexes,
} from "./trace-model.ts";

const trace = (runs: Parameters<typeof prepareTrace>[0]["runs"], runCount = runs.length) => ({
  trace_id: TRACE_ID,
  ...ROOTED_TRACE,
  runs,
  run_count: runCount,
  start_time: "2026-11-07T11:58:00.000000Z",
  end_time: "2026-11-07T11:58:08.000000Z",
  total_tokens: 3118,
  total_cost: 0.0021,
});

describe("timeMs", () => {
  it("reads the microseconds of an API timestamp", () => {
    expect(timeMs("2026-11-07T11:58:00.000250Z")).toBe(Date.parse("2026-11-07T11:58:00Z") + 0.25);
    expect(timeMs("2026-11-07T11:58:00Z")).toBe(Date.parse("2026-11-07T11:58:00Z"));
  });
});

describe("prepareTrace", () => {
  const root = skeleton({ id: "a", depth: 0, name: "root" });
  const childOne = skeleton({ id: "b", depth: 1 });
  const grandchild = skeleton({ id: "c", depth: 2, status: "error" });
  const childTwo = skeleton({
    id: "d",
    depth: 1,
    end_time: null,
    latency_ms: null,
    status: "pending",
  });
  const secondRoot = skeleton({ id: "e", depth: 0 });

  it("finds subtree ends and parents in one pass", () => {
    const { rows } = prepareTrace(trace([root, childOne, grandchild, childTwo, secondRoot]));
    expect(rows.map((row) => [row.id, row.hasChildren, row.subtreeEnd])).toEqual([
      ["a", true, 4],
      ["b", true, 3],
      ["c", false, 3],
      ["d", false, 4],
      ["e", false, 5],
    ]);
  });

  it("counts failures, sees an open run, and takes the head and default step", () => {
    const model = prepareTrace(trace([root, childOne, grandchild, childTwo]));
    expect(model.failedCount).toBe(1);
    expect(model.open).toBe(true);
    expect(model.defaultStepId).toBe("c");
    expect(model.headId).toBe("a");
    expect(model.headName).toBe("root");
  });

  it("opens the first real run when nothing failed", () => {
    const placeholder = skeleton({
      id: "p",
      placeholder: true,
      status: "pending",
      name: null,
      end_time: null,
    });
    const model = prepareTrace(trace([placeholder, skeleton({ id: "x", depth: 1 })]));
    expect(model.defaultStepId).toBe("x");
    expect(model.headId).toBe("x");
    expect(model.open).toBe(false);
    expect(model.failedCount).toBe(0);
  });

  it("does not read a placeholder's pending as open, or as a head", () => {
    const placeholder = skeleton({
      id: "p",
      placeholder: true,
      status: "pending",
      name: null,
      end_time: null,
      latency_ms: null,
    });
    const model = prepareTrace(trace([placeholder]));
    expect(model.open).toBe(false);
    expect(model.headId).toBeNull();
    expect(model.defaultStepId).toBeNull();
    expect(model.rows[0]?.placeholder).toBe(true);
  });

  it("writes a note for a stored cycle and for conflicting identities", () => {
    const model = prepareTrace(
      trace([skeleton({ id: "x", cycle: true }), skeleton({ id: "y", identity_conflict: true })]),
    );
    expect(model.rows[0]?.note).toBe("Cycle: displayed edge repaired");
    expect(model.rows[1]?.note).toBe("Identity conflict: displayed edge repaired");
  });

  it("marks a run under a placeholder: its parent was never received", () => {
    const model = prepareTrace(
      trace([
        skeleton({ id: "p", depth: 0, placeholder: true, name: null }),
        skeleton({ id: "kid", depth: 1, name: "tool" }),
        skeleton({ id: "grandkid", depth: 2, name: "inner" }),
      ]),
    );
    expect(model.rows[0]?.note).toBeNull();
    expect(model.rows[1]?.note).toBe("Parent missing");
    expect(model.rows[2]?.note).toBeNull();
  });

  it("finds the head at the lowest depth when a deeper run comes first", () => {
    const model = prepareTrace(
      trace([
        skeleton({ id: "deep", name: "deep", depth: 2 }),
        skeleton({ id: "top", name: "top", depth: 1 }),
      ]),
    );
    expect(model.headName).toBe("top");
    expect(model.headId).toBe("top");
  });

  it("takes the head from head_run_id, not the shallowest run", () => {
    const model = prepareTrace({
      ...trace([
        skeleton({ id: "shallow", name: "shallow", depth: 0 }),
        skeleton({ id: "named", name: "named", depth: 2 }),
      ]),
      head_run_id: "named",
      root_state: "awaiting",
    });
    expect(model.headName).toBe("named");
    expect(model.headId).toBe("named");
    expect(model.rootState).toBe("awaiting");
  });

  it("reads remote_parent from the tree", () => {
    const model = prepareTrace({
      ...trace([skeleton({ id: "a" })]),
      root_state: "absent",
      remote_parent: true,
    });
    expect(model.remoteParent).toBe(true);
  });

  it("keeps the stored count when the trace is capped", () => {
    expect(prepareTrace(trace([root, childOne], 61_200)).runCount).toBe(61_200);
  });

  it("prepares fifty thousand rows", () => {
    const runs = Array.from({ length: 50_000 }, (_, index) =>
      skeleton({ id: String(index), depth: index === 0 ? 0 : 1 }),
    );
    const model = prepareTrace(trace(runs));
    expect(model.rows).toHaveLength(50_000);
    expect(model.rows[0]?.subtreeEnd).toBe(50_000);
    expect(visibleRowIndexes(model.rows, new Set(["0"]))).toEqual([0]);
  });
});

describe("visibleRowIndexes", () => {
  const rows = prepareTrace(
    trace([
      skeleton({ id: "a", depth: 0 }),
      skeleton({ id: "b", depth: 1 }),
      skeleton({ id: "c", depth: 2 }),
      skeleton({ id: "d", depth: 1 }),
    ]),
  ).rows;

  it("walks past each collapsed subtree", () => {
    expect(visibleRowIndexes(rows, new Set())).toEqual([0, 1, 2, 3]);
    expect(visibleRowIndexes(rows, new Set(["b"]))).toEqual([0, 1, 3]);
    expect(visibleRowIndexes(rows, new Set(["a"]))).toEqual([0]);
  });

  it("ignores a collapse of a row without children", () => {
    expect(visibleRowIndexes(rows, new Set(["c"]))).toEqual([0, 1, 2, 3]);
  });
});

describe("the time axis", () => {
  const closed = prepareTrace(trace([skeleton({ id: "a" })]));

  it("runs from the trace's start to its end when closed", () => {
    const axis = timeAxis(closed, Date.parse("2030-01-01T00:00:00Z"));
    expect(axis.spanMs).toBe(8000);
  });

  it("runs to the last poll while open", () => {
    const open = prepareTrace({
      ...trace([skeleton({ id: "a", end_time: null, latency_ms: null, status: "pending" })]),
      end_time: null,
    });
    const readAt = Date.parse("2026-11-07T11:58:12Z");
    expect(timeAxis(open, readAt).spanMs).toBe(12_000);
  });

  it("does not move before what it has already seen, and never collapses", () => {
    const open = prepareTrace({
      ...trace([skeleton({ id: "a", end_time: null, latency_ms: null, status: "pending" })]),
      end_time: null,
    });
    const spanned = timeAxis(open, Date.parse("2026-11-07T11:57:00Z"));
    expect(spanned.spanMs).toBeGreaterThan(0);
    const clockBehind = timeAxis(
      prepareTrace({
        ...trace([
          skeleton({
            id: "z",
            start_time: "2026-11-07T11:59:00Z",
            end_time: null,
            latency_ms: null,
          }),
        ]),
        end_time: null,
        start_time: "2026-11-07T11:59:00Z",
      }),
      Date.parse("2026-11-07T11:58:00Z"),
    );
    expect(clockBehind.spanMs).toBeGreaterThan(0);
  });

  it("places a bar in percent, and extends an open run to the axis end", () => {
    const axis = { startMs: 0, spanMs: 1000 };
    const row = (fields: Partial<StepRow>): StepRow => ({
      id: "r",
      name: null,
      runType: null,
      status: "success",
      placeholder: false,
      depth: 0,
      startMs: 250,
      endMs: 500,
      latencyMs: 250,
      hasChildren: false,
      subtreeEnd: 1,
      note: null,
      ...fields,
    });
    expect(barGeometry(row({}), axis)).toEqual({ leftPercent: 25, widthPercent: 25 });
    expect(barGeometry(row({ endMs: null }), axis)).toEqual({ leftPercent: 25, widthPercent: 75 });
    expect(barGeometry(row({ placeholder: true }), axis)).toBeNull();
    // Times outside the axis, from clock skew, stay inside the track.
    expect(barGeometry(row({ startMs: -100, endMs: 2000 }), axis)).toEqual({
      leftPercent: 0,
      widthPercent: 100,
    });
  });

  it("labels five ticks", () => {
    expect(axisTicks(8420)).toEqual(["0s", "2.1s", "4.2s", "6.3s", "8.4s"]);
    expect(axisTicks(0.2)).toEqual(["0s", "0.05ms", "0.10ms", "0.15ms", "0.20ms"]);
    expect(axisTicks(90 * 60_000)[4]).toBe("1.5h");
    expect(axisTicks(90_000)[2]).toBe("45.0s");
    expect(axisTicks(120_000)[4]).toBe("2.0m");
  });
});
