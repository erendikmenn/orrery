import type { components } from "../../api/schema.gen.ts";
import { statusOf } from "../../design/status-text.tsx";

type RunSummary = components["schemas"]["RunSummary"];

/**
 * One row of the table, whatever feeds it. Today that is a run: docs/ui.md section 8
 * adds a second source here once queryTraces is merged, and leaves the table alone.
 */
export type TraceRow = {
  id: string;
  traceId: string;
  name: string | null;
  status: string | null;
  startedAt: string;
  latencyMs: number | null;
  tokens: number | null;
  costUsd: number | null;
};

export function rowFromRun(run: RunSummary): TraceRow {
  return {
    id: run.id,
    traceId: run.trace_id,
    name: run.name ?? null,
    status: run.status,
    startedAt: run.start_time,
    latencyMs: run.latency_ms ?? null,
    tokens: run.total_tokens ?? null,
    costUsd: run.total_cost ?? null,
  };
}

/** Pages can overlap when rows move between reads, and a row must appear once. */
export function uniqueRows(runs: RunSummary[]): TraceRow[] {
  const seen = new Set<string>();
  const rows: TraceRow[] = [];
  for (const run of runs) {
    if (!seen.has(run.id)) {
      seen.add(run.id);
      rows.push(rowFromRun(run));
    }
  }
  return rows;
}

export const rowHasAttention = (row: TraceRow): boolean => statusOf(row.status).attention;
