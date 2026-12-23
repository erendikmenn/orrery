import { describe, expect, it } from "vitest";

import { ROOTED_TRACE, TRACE_ID, skeleton } from "../../test/fixtures.ts";
import { callState, dwellMs, timelineOf } from "./playback.ts";
import { prepareTrace } from "./trace-model.ts";

const START = Date.parse("2026-11-07T11:58:00Z");
const clock = (ms: number) => new Date(START + ms).toISOString();

const rowsOf = (steps: [id: string, depth: number, from: number, to: number | null][]) =>
  prepareTrace({
    trace_id: TRACE_ID,
    ...ROOTED_TRACE,
    runs: steps.map(([id, depth, from, to]) =>
      skeleton({
        id,
        depth,
        start_time: clock(from),
        end_time: to === null ? null : clock(to),
        placeholder: id === "missing",
      }),
    ),
    run_count: steps.length,
  } as Parameters<typeof prepareTrace>[0]).rows;

const said = (rows: ReturnType<typeof rowsOf>) =>
  timelineOf(rows).moments.map((moment) => `${rows[moment.row]?.id} ${moment.kind}`);

describe("timelineOf", () => {
  it("tells starts and ends in the order they happened", () => {
    expect(
      said(
        rowsOf([
          ["root", 0, 0, 30],
          ["a", 1, 1, 10],
          ["b", 1, 5, 20],
        ]),
      ),
    ).toEqual(["root start", "a start", "b start", "a end", "b end", "root end"]);
  });

  it("puts things of one instant in the order of the tree", () => {
    expect(
      said(
        rowsOf([
          ["root", 0, 0, 0],
          ["a", 1, 0, 0],
          ["b", 1, 0, 0],
        ]),
      ),
    ).toEqual(["root start", "a start", "a end", "b start", "b end", "root end"]);
  });

  it("has no end for a step that runs, and nothing for a parent that never arrived", () => {
    expect(
      said(
        rowsOf([
          ["missing", 0, 0, null],
          ["a", 1, 0, null],
        ]),
      ),
    ).toEqual(["a start"]);
  });
});

describe("callState", () => {
  const rows = rowsOf([
    ["root", 0, 0, 30],
    ["a", 1, 10, 20],
    ["b", 1, 20, null],
  ]);
  const timeline = timelineOf(rows);
  // root start, a start, a end, b start, root end
  const statesAt = (at: number | null) =>
    rows.map((_row, index) => callState(timeline, rows, index, at));

  it("follows each step from waiting to done", () => {
    expect(statesAt(0)).toEqual(["running", "waiting", "waiting"]);
    expect(statesAt(1)).toEqual(["running", "running", "waiting"]);
    expect(statesAt(2)).toEqual(["running", "done", "waiting"]);
    expect(statesAt(3)).toEqual(["running", "done", "running"]);
    expect(statesAt(4)).toEqual(["done", "done", "running"]);
  });

  it("reads the steps as they stand when nothing is played", () => {
    expect(statesAt(null)).toEqual(["done", "done", "running"]);
  });
});

describe("dwellMs", () => {
  it("plays a short trace slowly and a long one in about twenty seconds", () => {
    expect(dwellMs(4)).toBe(650);
    expect(dwellMs(100)).toBe(200);
    expect(dwellMs(100_000)).toBe(40);
    expect(dwellMs(0)).toBe(650);
  });
});
