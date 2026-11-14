import type { components } from "../../api/schema.gen.ts";
import { statusOf } from "../../design/status-text.tsx";

type RunSummary = components["schemas"]["RunSummary"];
type TraceSummary = components["schemas"]["TraceSummary"];
export type RootState = components["schemas"]["RootState"];

/** One row of the table, from queryTraces or queryRuns: the table does not care which. */
export type TraceRow = {
  /** What the table keys by: the trace in the traces view, else the run. */
  id: string;
  /**
   * The run a tick and a bulk action act on and a step link opens: for a trace, its head
   * run. A root is the same run from either source, so its tick survives a change of them.
   */
  runId: string;
  traceId: string;
  name: string | null;
  /** Null when the trace has no root: unknown, never ok. */
  status: string | null;
  startedAt: string;
  latencyMs: number | null;
  tokens: number | null;
  costUsd: number | null;
  /** Only queryTraces knows this; null for a row read from queryRuns. */
  rootState: RootState | null;
  /** Runs of the trace with status error; 0 for a row read from queryRuns. */
  failedRuns: number;
  /** A root-only list holds this run because its parent never arrived (ADR 0041). */
  parentMissing: boolean;
};

export function rowFromRun(run: RunSummary): TraceRow {
  return {
    id: run.id,
    runId: run.id,
    traceId: run.trace_id,
    name: run.name ?? null,
    status: run.status,
    startedAt: run.start_time,
    latencyMs: run.latency_ms ?? null,
    tokens: run.total_tokens ?? null,
    costUsd: run.total_cost ?? null,
    rootState: null,
    failedRuns: 0,
    parentMissing: run.parent_missing === true,
  };
}

export function rowFromTrace(trace: TraceSummary): TraceRow {
  return {
    id: trace.trace_id,
    runId: trace.head_run_id,
    traceId: trace.trace_id,
    name: trace.name ?? null,
    status: trace.status ?? null,
    startedAt: trace.start_time,
    latencyMs: trace.latency_ms ?? null,
    tokens: trace.total_tokens ?? null,
    costUsd: trace.total_cost ?? null,
    rootState: trace.root_state,
    failedRuns: trace.error_run_count,
    parentMissing: false,
  };
}

/** Pages can overlap when rows move between reads, and a row must appear once. */
export function uniqueRows(rows: TraceRow[]): TraceRow[] {
  const seen = new Set<string>();
  return rows.filter((row) => {
    if (seen.has(row.id)) {
      return false;
    }
    seen.add(row.id);
    return true;
  });
}

/** Whether the row is a trace without a delivered root: its head is not its outcome. */
export const isRootless = (row: TraceRow): boolean =>
  row.rootState !== null && row.rootState !== "present";

/** docs/ui.md section 7.3. `absent` says only that no root arrived, so never in accent. */
export function rootStateWord(state: RootState | null | undefined): string | null {
  if (state === "awaiting") {
    return "root not received yet";
  }
  return state === "absent" ? "no root received" : null;
}

export const rowHasAttention = (row: TraceRow): boolean =>
  statusOf(row.status).attention || row.failedRuns > 0;
