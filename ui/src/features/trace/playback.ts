import type { StepRow } from "./trace-model.ts";

/** One thing that happened: a step started, or it ended. */
export type Moment = { row: number; kind: "start" | "end"; atMs: number };

export type Timeline = {
  moments: Moment[];
  /** For each row, the place of its start and end in `moments`; Infinity when there is none. */
  startAt: Float64Array;
  endAt: Float64Array;
};

/** What happened in a trace, in order. Of two things at one time, the tree says which came first. */
export function timelineOf(rows: StepRow[]): Timeline {
  const moments: (Moment & { order: number })[] = [];
  const open: number[] = [];
  let order = 0;
  const leave = (until: number) => {
    while (open.length > 0) {
      const index = open.at(-1) as number;
      const row = rows[index] as StepRow;
      if (row.subtreeEnd > until) {
        return;
      }
      open.pop();
      order += 1;
      if (!row.placeholder && row.endMs !== null) {
        moments.push({ row: index, kind: "end", atMs: Math.max(row.endMs, row.startMs), order });
      }
    }
  };
  rows.forEach((row, index) => {
    leave(index);
    order += 1;
    if (!row.placeholder) {
      moments.push({ row: index, kind: "start", atMs: row.startMs, order });
    }
    open.push(index);
  });
  leave(rows.length);
  moments.sort((a, b) => a.atMs - b.atMs || a.order - b.order);

  const startAt = new Float64Array(rows.length).fill(Infinity);
  const endAt = new Float64Array(rows.length).fill(Infinity);
  moments.forEach((moment, place) => {
    (moment.kind === "start" ? startAt : endAt)[moment.row] = place;
  });
  return {
    moments: moments.map(({ row, kind, atMs }) => ({ row, kind, atMs })),
    startAt,
    endAt,
  };
}

/** How a step stood at a moment. */
export type CallState = "waiting" | "running" | "done";

/** `at` null is now: how the step stands as last read. */
export function callState(
  timeline: Timeline,
  rows: StepRow[],
  row: number,
  at: number | null,
): CallState {
  if (at === null) {
    return (rows[row] as StepRow).endMs === null ? "running" : "done";
  }
  if ((timeline.startAt[row] as number) > at) {
    return "waiting";
  }
  return (timeline.endAt[row] as number) > at ? "running" : "done";
}

const WHOLE_MS = 20_000;
const SHORTEST_MS = 40;
const LONGEST_MS = 650;

/** How long a moment is on show, so any trace plays in about twenty seconds or less. */
export function dwellMs(moments: number): number {
  return Math.min(Math.max(WHOLE_MS / Math.max(moments, 1), SHORTEST_MS), LONGEST_MS);
}
