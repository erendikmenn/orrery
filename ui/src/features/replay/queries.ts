import { useQuery } from "@tanstack/react-query";

import { inWorkspace } from "../../api/client.ts";
import { parseJson, toPlain } from "../../api/json-lossless.ts";
import { workspaceKey } from "../../api/query-client.ts";
import type { components } from "../../api/schema.gen.ts";
import { member } from "../trace/readable.ts";
import { waitingOut } from "../trace/use-trace.ts";

type Replay = components["schemas"]["Replay"];
type ReplaySummary = components["schemas"]["ReplaySummary"];

/** docs/ui.md section 4.6: the reader runs the command elsewhere and looks here for it. */
const RUNS_POLL_MS = 3000;
const LIST_LIMIT = 200;
const RUNS_LIMIT = 50;
const HOUR_MS = 3_600_000;

export const replaysKey = (workspaceId: string, traceId: string) =>
  workspaceKey(workspaceId, "replays", traceId);

/** The replays made from a trace, newest first. */
export function useReplays(workspaceId: string, traceId: string) {
  return useQuery({
    queryKey: replaysKey(workspaceId, traceId),
    queryFn: ({ signal }) =>
      inWorkspace(workspaceId).get("/replays", {
        query: { trace_id: traceId, limit: LIST_LIMIT },
        signal,
      }),
  });
}

/** One replay, with its edit as it was sent. */
export function useReplay(workspaceId: string, replayId: string) {
  return useQuery({
    queryKey: workspaceKey(workspaceId, "replay", replayId),
    queryFn: async ({ signal }) => {
      const text = await inWorkspace(workspaceId).getText("/replays/{replay_id}", {
        path: { replay_id: replayId },
        signal,
      });
      const node = parseJson(text);
      const plain = toPlain(node) as Replay;
      const summary: ReplaySummary = plain;
      return { ...summary, edit: member(node, plain.edited), readAt: Date.now() };
    },
    structuralSharing: false,
  });
}

export type LoadedReplay = NonNullable<ReturnType<typeof useReplay>["data"]>;

/** The traces the agent wrote for a replay, newest first, each by its root. */
export function useReplayRuns(workspaceId: string, replay: LoadedReplay | undefined) {
  return useQuery({
    queryKey: workspaceKey(workspaceId, "replay", replay?.id ?? "", "runs"),
    queryFn: ({ signal }) => {
      const made = Date.parse(replay?.created_at ?? "");
      return inWorkspace(workspaceId).post("/runs/query", {
        body: {
          project_ids: [replay?.project_id ?? ""],
          // The agent's machine has a clock of its own, so an hour is left at both ends.
          time_range: {
            from: new Date(made - HOUR_MS).toISOString(),
            to: new Date(Date.now() + HOUR_MS).toISOString(),
          },
          filter: { op: "metadata", key: "orrery_replay_id", value: replay?.id ?? "" },
          sort: { field: "start_time", direction: "desc" },
          root_only: true,
          include_feedback_stats: false,
          limit: RUNS_LIMIT,
        },
        signal,
      });
    },
    enabled: Boolean(replay?.project_id),
    refetchInterval: (query) => waitingOut(query.state.error, RUNS_POLL_MS),
  });
}
