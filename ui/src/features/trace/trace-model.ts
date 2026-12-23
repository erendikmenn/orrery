import type { components } from "../../api/schema.gen.ts";

type TraceTree = components["schemas"]["TraceTree"];
type RootState = components["schemas"]["RootState"];

/** One row of the tree and waterfall. */
export type StepRow = {
  id: string;
  name: string | null;
  runType: string | null;
  status: string;
  placeholder: boolean;
  depth: number;
  startMs: number;
  endMs: number | null;
  latencyMs: number | null;
  hasChildren: boolean;
  /** The first row after this one's subtree. */
  subtreeEnd: number;
  /** What is wrong with the stored data of this row, if anything. */
  note: string | null;
};

export type TraceModel = {
  traceId: string;
  rows: StepRow[];
  runCount: number;
  /** The API stopped short: the stored runs outnumber the real ones returned. */
  capped: boolean;
  totalTokens: number | null;
  totalCost: number | null;
  /** Where the time axis starts. */
  axisStartMs: number;
  /** The trace's end, or the latest time seen in it while no end is known. */
  latestMs: number;
  /** A real run has no end yet, so the trace is polled. */
  open: boolean;
  failedCount: number;
  /** Where the first failure began: see `originOf`. */
  originId: string | null;
  /** Which step opens first: where the first failure began, else the first real run. */
  defaultStepId: string | null;
  /**
   * The head's id from `head_run_id`. The server names a head even when it is past the
   * 50,000 runs returned; then the head names the page from the earliest run it did return.
   */
  headId: string | null;
  headName: string | null;
  headProjectId: string | null;
  /** The projects its runs are in: a trace can span more than one. */
  projectIds: string[];
  /** Whether the trace's root was delivered. */
  rootState: RootState;
  /** The trace has no root and its unstored parents are known to be in another process. */
  remoteParent: boolean;
};

/** An API timestamp in milliseconds since the epoch, to the microsecond. */
export function timeMs(timestamp: string): number {
  const dot = timestamp.indexOf(".");
  if (dot < 0) {
    return Date.parse(timestamp);
  }
  let end = dot + 1;
  while (end < timestamp.length && /\d/.test(timestamp.charAt(end))) {
    end += 1;
  }
  const whole = Date.parse(timestamp.slice(0, dot) + timestamp.slice(end));
  return whole + Number(`0.${timestamp.slice(dot + 1, end)}`) * 1000;
}

/** The note on a row whose stored data is what is wrong (ADR 0025). */
/** The word a run under a placeholder carries: its parent was never received (ADR 0041). */
export const PARENT_MISSING_NOTE = "Parent missing";

function noteOf(run: TraceTree["runs"][number], underPlaceholder: boolean): string | null {
  if (underPlaceholder && !run.placeholder && !run.cycle && !run.identity_conflict) {
    return PARENT_MISSING_NOTE;
  }
  const problems: string[] = [];
  if (run.cycle) {
    problems.push("Cycle");
  }
  if (run.identity_conflict) {
    problems.push("Identity conflict");
  }
  return problems.length > 0 ? `${problems.join(" and ")}: displayed edge repaired` : null;
}

/**
 * Where a failure began: the first failed step with no failed step inside it. An error
 * travels up through its parents, so the outermost failed step only repeats it.
 */
export function originOf(rows: StepRow[]): string | null {
  let origin: StepRow | null = null;
  for (let index = 0; index < rows.length; index += 1) {
    const row = rows[index] as StepRow;
    if (origin !== null && index >= origin.subtreeEnd) {
      break;
    }
    if (row.status === "error" && !row.placeholder) {
      origin = row;
    }
  }
  return origin?.id ?? null;
}

/** The rows of a tree, flattened in one pass: `runs` arrive depth first with their depth. */
export function prepareTrace(tree: TraceTree): TraceModel {
  const rows: StepRow[] = [];
  const openAncestors: number[] = [];
  let earliestMs = Infinity;
  let latestMs = -Infinity;
  let open = false;
  let failedCount = 0;
  let realCount = 0;
  let firstReal: string | null = null;
  const projectIds = new Set<string>();
  type HeadCandidate = { id: string; name: string | null; projectId: string; depth: number };
  let namedHead: HeadCandidate | null = null;
  let shallowest: HeadCandidate | null = null;

  const closeUntil = (index: number, depth: number) => {
    while (openAncestors.length > 0) {
      const top = rows[openAncestors.at(-1) as number] as StepRow;
      if (top.depth < depth) {
        return;
      }
      top.subtreeEnd = index;
      openAncestors.pop();
    }
  };

  tree.runs.forEach((run, index) => {
    closeUntil(index, run.depth);
    const parent = openAncestors.at(-1);
    if (parent !== undefined) {
      (rows[parent] as StepRow).hasChildren = true;
    }
    const startMs = timeMs(run.start_time);
    const endMs = run.end_time === null || run.end_time === undefined ? null : timeMs(run.end_time);
    if (!run.placeholder) {
      realCount += 1;
      projectIds.add(run.project_id);
      earliestMs = Math.min(earliestMs, startMs);
      latestMs = Math.max(latestMs, startMs, endMs ?? startMs);
      open ||= endMs === null;
      firstReal ??= run.id;
      if (run.status === "error") {
        failedCount += 1;
      }
      const here = {
        id: run.id,
        name: run.name ?? null,
        projectId: run.project_id,
        depth: run.depth,
      };
      if (run.id === tree.head_run_id) {
        namedHead = here;
      }
      if (shallowest === null || run.depth < shallowest.depth) {
        shallowest = here;
      }
    }
    rows.push({
      id: run.id,
      name: run.name ?? null,
      runType: run.run_type ?? null,
      status: run.status,
      placeholder: run.placeholder,
      depth: run.depth,
      startMs,
      endMs,
      latencyMs: run.latency_ms ?? null,
      hasChildren: false,
      subtreeEnd: index + 1,
      note: noteOf(run, parent !== undefined && (rows[parent] as StepRow).placeholder),
    });
    openAncestors.push(index);
  });
  closeUntil(rows.length, 0);

  const treeEndMs =
    tree.end_time === null || tree.end_time === undefined ? null : timeMs(tree.end_time);
  const treeStartMs =
    tree.start_time === null || tree.start_time === undefined ? null : timeMs(tree.start_time);
  const originId = originOf(rows);
  const finalHead = (namedHead ?? shallowest) as HeadCandidate | null;

  return {
    traceId: tree.trace_id,
    rows,
    runCount: tree.run_count,
    capped: tree.run_count > realCount,
    totalTokens: tree.total_tokens ?? null,
    totalCost: tree.total_cost ?? null,
    axisStartMs: Math.min(treeStartMs ?? earliestMs, earliestMs),
    latestMs: Math.max(treeEndMs ?? -Infinity, latestMs),
    open,
    failedCount,
    originId,
    defaultStepId: originId ?? firstReal,
    headId: finalHead?.id ?? null,
    headName: finalHead?.name ?? null,
    headProjectId: finalHead?.projectId ?? null,
    projectIds: [...projectIds],
    rootState: tree.root_state,
    remoteParent: tree.remote_parent,
  };
}

/** Which rows are on show, walking past each collapsed subtree. */
export function visibleRowIndexes(rows: StepRow[], collapsed: ReadonlySet<string>): number[] {
  const out: number[] = [];
  for (let index = 0; index < rows.length;) {
    out.push(index);
    const row = rows[index] as StepRow;
    index = row.hasChildren && collapsed.has(row.id) ? row.subtreeEnd : index + 1;
  }
  return out;
}

export type TimeAxis = { startMs: number; spanMs: number };

/** The axis of docs/ui.md section 7.4: trace start to its end or, while open, the last poll. */
export function timeAxis(model: TraceModel, readAtMs: number): TimeAxis {
  const startMs = Number.isFinite(model.axisStartMs) ? model.axisStartMs : readAtMs;
  const endMs = model.open ? Math.max(readAtMs, model.latestMs) : model.latestMs;
  return { startMs, spanMs: Math.max(endMs - startMs, 0.001) };
}

const clamp = (value: number, low: number, high: number) => Math.min(Math.max(value, low), high);

/** A bar's place in percent of the axis. An open run's bar runs to the end of the axis. */
export function barGeometry(
  row: StepRow,
  axis: TimeAxis,
): { leftPercent: number; widthPercent: number } | null {
  if (row.placeholder) {
    return null;
  }
  const left = clamp(((row.startMs - axis.startMs) / axis.spanMs) * 100, 0, 100);
  const endMs = row.endMs ?? axis.startMs + axis.spanMs;
  const width = clamp(((endMs - row.startMs) / axis.spanMs) * 100, 0, 100 - left);
  return { leftPercent: left, widthPercent: width };
}

function tickLabel(ms: number): string {
  if (ms === 0) {
    return "0s";
  }
  if (ms < 1) {
    return `${ms.toFixed(2)}ms`;
  }
  if (ms < 1000) {
    return `${ms.toFixed(0)}ms`;
  }
  if (ms < 60_000) {
    return `${(ms / 1000).toFixed(1)}s`;
  }
  if (ms < 3_600_000) {
    return `${(ms / 60_000).toFixed(1)}m`;
  }
  return `${(ms / 3_600_000).toFixed(1)}h`;
}

/** Five tick labels, at the start, quarters and end of the axis. */
export function axisTicks(spanMs: number): string[] {
  return [0, 0.25, 0.5, 0.75, 1].map((fraction) => tickLabel(fraction * spanMs));
}
