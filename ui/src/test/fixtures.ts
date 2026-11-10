import type { components } from "../api/schema.gen.ts";

export const WORKSPACE_ID = "00000000-0000-4000-8000-00000000000a";
export const OTHER_WORKSPACE_ID = "00000000-0000-4000-8000-00000000000b";
export const PROJECT_ID = "00000000-0000-4000-8000-0000000000a1";
export const OTHER_PROJECT_ID = "00000000-0000-4000-8000-0000000000a2";

const AT = "2026-11-01T00:00:00.000000Z";

export function workspace(
  id: string = WORKSPACE_ID,
  name = "Acme Support",
): components["schemas"]["Workspace"] {
  return {
    id,
    organization_id: "00000000-0000-4000-8000-0000000000ff",
    name,
    created_at: AT,
  };
}

export function project(
  id: string = PROJECT_ID,
  name = "default",
  fields: Partial<components["schemas"]["Project"]> = {},
): components["schemas"]["Project"] {
  return {
    id,
    workspace_id: WORKSPACE_ID,
    name,
    kind: "tracing",
    metadata: {},
    start_time: AT,
    created_at: AT,
    updated_at: AT,
    ...fields,
  };
}

let nextRun = 0;

/** A finished root run. */
export function run(
  fields: Partial<components["schemas"]["RunSummary"]> = {},
): components["schemas"]["RunSummary"] {
  nextRun += 1;
  const id = `00000000-0000-4000-8000-${String(nextRun).padStart(12, "0")}`;
  return {
    id,
    trace_id: id,
    project_id: PROJECT_ID,
    is_root: true,
    name: `answer_ticket #${nextRun}`,
    status: "success",
    start_time: "2026-11-07T11:58:00.000000Z",
    end_time: "2026-11-07T11:58:03.100000Z",
    latency_ms: 3100,
    total_tokens: 2874,
    total_cost: 0.0018,
    tags: [],
    metadata: {},
    event_count: 2,
    ...fields,
  };
}

type RunSkeleton = components["schemas"]["RunSkeleton"];

export const TRACE_ID = "00000000-0000-4000-8000-0000000000c1";

/** What a trace tree says of a trace whose root arrived. */
export const ROOTED_TRACE = {
  head_run_id: TRACE_ID,
  root_state: "present",
  remote_parent: false,
} as const;

let nextStep = 0;

/** One step of a trace tree, starting at the trace's first instant. */
export function skeleton(fields: Partial<RunSkeleton> = {}): RunSkeleton {
  nextStep += 1;
  return {
    id: `00000000-0000-4000-8000-1${String(nextStep).padStart(11, "0")}`,
    project_id: PROJECT_ID,
    name: `step ${nextStep}`,
    status: "success",
    start_time: "2026-11-07T11:58:00.000000Z",
    end_time: "2026-11-07T11:58:01.000000Z",
    latency_ms: 1000,
    dotted_order: `step-${nextStep}`,
    depth: 0,
    placeholder: false,
    ...fields,
  };
}
