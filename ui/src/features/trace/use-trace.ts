import { keepPreviousData, useInfiniteQuery, useQuery } from "@tanstack/react-query";

import { inWorkspace } from "../../api/client.ts";
import { ApiError } from "../../api/errors.ts";
import { workspaceKey } from "../../api/query-client.ts";
import type { components } from "../../api/schema.gen.ts";
import { type JsonNode, parseJson } from "../../api/json-lossless.ts";
import { decodePayload, decodeRun, decodeTrace } from "../../workers/decode.ts";
import type { DecodedRun, PayloadField } from "../../workers/decoders.ts";
import { projectKey } from "../traces/use-runs.ts";
import { previewGist } from "./readable.ts";
import type { TraceModel } from "./trace-model.ts";

/** docs/ui.md section 4.6: while a real run of the trace is open, or its root is awaited. */
const TREE_POLL_MS = 3000;
const LARGE_TREE_POLL_MS = 15_000;
const LARGE_TREE_RUNS = 5000;
const STEP_POLL_MS = 3000;

export type LoadedTrace = TraceModel & { readAt: number };

export const traceKey = (workspaceId: string, traceId: string) =>
  workspaceKey(workspaceId, "trace", traceId);

/** How long to wait after a refused read: polling never comes back sooner than Retry-After. */
export function waitingOut(error: unknown, intervalMs: number): number {
  const seconds = error instanceof ApiError ? error.retryAfterSeconds : null;
  return seconds === null ? intervalMs : Math.max(intervalMs, seconds * 1000);
}

export function treePollMs(model: TraceModel | undefined): number | false {
  // A parent span exports last, so every delivered run can have ended with the root to come.
  if (!model || (!model.open && model.rootState !== "awaiting")) {
    return false;
  }
  return model.runCount > LARGE_TREE_RUNS ? LARGE_TREE_POLL_MS : TREE_POLL_MS;
}

export function useTrace(workspaceId: string, traceId: string, enabled = true) {
  return useQuery({
    enabled,
    queryKey: traceKey(workspaceId, traceId),
    queryFn: async ({ signal }): Promise<LoadedTrace> => {
      const text = await inWorkspace(workspaceId).getText("/traces/{trace_id}", {
        path: { trace_id: traceId },
        signal,
      });
      return { ...(await decodeTrace(text)), readAt: Date.now() };
    },
    // Rows are compared by id where it matters; a deep compare of 50,000 is not worth it.
    structuralSharing: false,
    refetchInterval: (query) => {
      const interval = treePollMs(query.state.data);
      return interval === false ? false : waitingOut(query.state.error, interval);
    },
  });
}

export function useTraceProject(workspaceId: string, projectId: string | null | undefined) {
  return useQuery({
    queryKey: projectKey(workspaceId, projectId ?? ""),
    queryFn: ({ signal }) =>
      inWorkspace(workspaceId).get("/projects/{project_id}", {
        path: { project_id: projectId ?? "" },
        signal,
      }),
    enabled: Boolean(projectId),
  });
}

export const runKey = (workspaceId: string, traceId: string, runId: string) =>
  workspaceKey(workspaceId, "run", traceId, runId);

/** One step, read as text so its payload numbers stay exact. */
export function useRun(
  workspaceId: string,
  traceId: string,
  runId: string | null,
  enabled: boolean,
) {
  return useQuery({
    queryKey: runKey(workspaceId, traceId, runId ?? ""),
    queryFn: async ({ signal }) => {
      const text = await inWorkspace(workspaceId).getText("/runs/{run_id}", {
        path: { run_id: runId ?? "" },
        query: { trace_id: traceId },
        signal,
      });
      return { run: await decodeRun(text), readAt: Date.now() };
    },
    enabled: enabled && runId !== null,
    structuralSharing: false,
    refetchInterval: (query) =>
      query.state.data?.run.status === "pending"
        ? waitingOut(query.state.error, STEP_POLL_MS)
        : false,
  });
}

/** A full offloaded value. The caller says when it was asked for. */
export function useFullPayload(
  workspaceId: string,
  traceId: string,
  runId: string,
  field: PayloadField,
  asked: boolean,
) {
  return useQuery({
    queryKey: [...runKey(workspaceId, traceId, runId), "payload", field],
    queryFn: async ({ signal }) => {
      const text = await inWorkspace(workspaceId).getText("/runs/{run_id}/payloads/{field}", {
        path: { run_id: runId, field },
        query: { trace_id: traceId },
        signal,
      });
      return decodePayload(text);
    },
    enabled: asked,
    structuralSharing: false,
    staleTime: Infinity,
  });
}

/** A payload to work with: at hand, or stored apart and read once it is wanted. */
export function useStepValue(
  run: DecodedRun,
  { workspaceId, traceId, runId }: { workspaceId: string; traceId: string; runId: string },
  field: PayloadField,
  wanted: boolean,
) {
  const source = run.payloads[field];
  const stored = useQuery({
    queryKey: [...runKey(workspaceId, traceId, runId), "payload", field, "value"],
    queryFn: async ({ signal }) =>
      parseJson(
        await inWorkspace(workspaceId).getText("/runs/{run_id}/payloads/{field}", {
          path: { run_id: runId, field },
          query: { trace_id: traceId },
          signal,
        }),
      ),
    enabled: wanted && source?.kind === "offloaded",
    structuralSharing: false,
    staleTime: Infinity,
  });
  const value: JsonNode | undefined = source?.kind === "inline" ? source.value : stored.data;
  return { value, stored };
}

/** What one step was given and gave back, each in one line. */
export type StepGist = {
  input: string | null;
  output: string | null;
  error: string | null;
  metadata: Record<string, unknown>;
};

const GIST_PAGE = 200;
/** Five requests at most: past this many steps, a card shows no text. */
const GIST_STEPS = 1000;
const GIST_PROJECTS = 50;

/**
 * The one line each step has to say, for the flow. Listing the trace's runs answers with
 * the start of their payloads, so this is one request for up to 200 steps.
 */
export function useStepGists(workspaceId: string, trace: LoadedTrace | undefined) {
  const projectIds = (trace?.projectIds ?? []).slice(0, GIST_PROJECTS);
  return useQuery({
    queryKey: [
      ...traceKey(workspaceId, trace?.traceId ?? ""),
      "gists",
      trace?.runCount ?? 0,
      trace?.open ?? false,
    ],
    queryFn: async ({ signal }): Promise<Map<string, StepGist>> => {
      const gists = new Map<string, StepGist>();
      const { traceId, axisStartMs, latestMs } = trace as LoadedTrace;
      let cursor: string | null = null;
      do {
        const page: components["schemas"]["RunPage"] = await inWorkspace(workspaceId).post(
          "/runs/query",
          {
            body: {
              project_ids: projectIds,
              // A second either way: these are read to the microsecond, and `to` is excluded.
              time_range: {
                from: new Date(axisStartMs - 1000).toISOString(),
                to: new Date(latestMs + 1000).toISOString(),
              },
              filter: { op: "eq", field: "trace_id", value: traceId },
              sort: { field: "start_time", direction: "asc" },
              root_only: false,
              include_feedback_stats: false,
              limit: GIST_PAGE,
              cursor,
            },
            signal,
          },
        );
        for (const run of page.items) {
          gists.set(run.id, {
            input: previewGist(run.inputs_preview),
            output: previewGist(run.outputs_preview),
            error: previewGist(run.error_preview),
            metadata: run.metadata,
          });
        }
        cursor = page.next_cursor ?? null;
      } while (cursor !== null && gists.size < GIST_STEPS);
      return gists;
    },
    enabled: projectIds.length > 0,
    placeholderData: keepPreviousData,
    structuralSharing: false,
    refetchInterval: (query) => {
      const interval = trace?.open ? treePollMs(trace) : false;
      return interval === false ? false : waitingOut(query.state.error, interval);
    },
  });
}

const FEEDBACK_PAGE = 200;

export const feedbackKey = (workspaceId: string, traceId: string) =>
  workspaceKey(workspaceId, "feedback", "trace", traceId);

/** Feedback on every run of the trace, read once for the trace. docs/ui.md section 7.4. */
export function useTraceFeedback(workspaceId: string, traceId: string) {
  return useInfiniteQuery({
    queryKey: feedbackKey(workspaceId, traceId),
    queryFn: ({ pageParam, signal }) =>
      inWorkspace(workspaceId).get("/feedback", {
        query: { trace_id: traceId, cursor: pageParam ?? undefined, limit: FEEDBACK_PAGE },
        signal,
      }),
    initialPageParam: null as string | null,
    getNextPageParam: (page) => page.next_cursor,
  });
}

export const feedbackConfigsKey = (workspaceId: string) =>
  workspaceKey(workspaceId, "feedback-configs");

export function useFeedbackConfigs(workspaceId: string) {
  return useQuery({
    queryKey: feedbackConfigsKey(workspaceId),
    queryFn: ({ signal }) => inWorkspace(workspaceId).get("/feedback-configs", { signal }),
    staleTime: 30_000,
  });
}
