import { useQuery } from "@tanstack/react-query";

import { inWorkspace } from "../../api/client.ts";
import { ApiError } from "../../api/errors.ts";
import { workspaceKey } from "../../api/query-client.ts";
import { decodeTrace } from "../../workers/decode.ts";
import { projectKey } from "../traces/use-runs.ts";
import type { TraceModel } from "./trace-model.ts";

/** docs/ui.md section 4.6: while a real run of the trace is open. */
const TREE_POLL_MS = 3000;
const LARGE_TREE_POLL_MS = 15_000;
const LARGE_TREE_RUNS = 5000;

export type LoadedTrace = TraceModel & { readAt: number };

export const traceKey = (workspaceId: string, traceId: string) =>
  workspaceKey(workspaceId, "trace", traceId);

/** How long to wait after a refused read: polling never comes back sooner than Retry-After. */
export function waitingOut(error: unknown, intervalMs: number): number {
  const seconds = error instanceof ApiError ? error.retryAfterSeconds : null;
  return seconds === null ? intervalMs : Math.max(intervalMs, seconds * 1000);
}

export function treePollMs(model: TraceModel | undefined): number | false {
  if (!model?.open) {
    return false;
  }
  return model.runCount > LARGE_TREE_RUNS ? LARGE_TREE_POLL_MS : TREE_POLL_MS;
}

export function useTrace(workspaceId: string, traceId: string) {
  return useQuery({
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
