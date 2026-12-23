/** The steps of a trace from the edited one on, and what a replay did with each. */
import type { StepRow } from "../trace/trace-model.ts";
import type { StepGist } from "../trace/use-trace.ts";

type Gists = ReadonlyMap<string, StepGist> | undefined;

/** How the helper signs a step of the trace it writes. */
export type Mark = "recorded" | "edited" | "ran" | "stopped";
export const MARK_WORDS: Record<Mark, string> = {
  recorded: "answered from the trace",
  edited: "changed",
  ran: "ran",
  stopped: "stopped here",
};

export function markOf(gists: Gists, id: string): Mark | null {
  const mark = gists?.get(id)?.metadata.orrery_replay;
  return typeof mark === "string" && mark in MARK_WORDS ? (mark as Mark) : null;
}

/** Where a replay stopped, and why. */
export function stopOf(rows: readonly StepRow[], gists: Gists) {
  const row = rows.find(({ id }) => markOf(gists, id) === "stopped");
  const reason = row && gists?.get(row.id)?.metadata.orrery_replay_reason;
  return row
    ? { name: row.name ?? "unnamed", reason: typeof reason === "string" ? reason : null }
    : null;
}

export const editedIn = (rows: readonly StepRow[], gists: Gists): string | null =>
  rows.find(({ id }) => markOf(gists, id) === "edited")?.id ?? null;

/**
 * The steps that began with the edited one or after it, in that order. A function that only
 * held other steps says nothing its steps do not, so it is left out. Without an edited step
 * the replay never got there, and everything it did is shown.
 */
export function stepsFrom(rows: readonly StepRow[], editedId: string | null): StepRow[] {
  const edited = rows.find(({ id }) => id === editedId);
  return rows
    .filter(
      (row) =>
        !row.placeholder &&
        row.depth > 0 &&
        !(row.runType === "chain" && row.hasChildren && row.id !== editedId) &&
        (edited === undefined || row === edited || row.startMs >= edited.startMs),
    )
    .sort((a, b) => a.startMs - b.startMs);
}
