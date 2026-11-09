import { keepPreviousData, skipToken, useQuery } from "@tanstack/react-query";

import { inWorkspace } from "../../api/client.ts";
import { workspaceKey } from "../../api/query-client.ts";
import type { components } from "../../api/schema.gen.ts";
import type { TimeWindow } from "../../design/time-range.tsx";
import { type StatsInterval, type StatsSearch, statsWindow } from "./search.ts";

export type ProjectStats = components["schemas"]["ProjectStats"];
export type StatsBucket = components["schemas"]["StatsBucket"];
export type FeedbackStats = components["schemas"]["FeedbackStats"];
export type FeedbackKeyStats = components["schemas"]["FeedbackKeyStats"];

type WindowedStats = ProjectStats & { window: TimeWindow };

/**
 * Totals, buckets and feedback. It does not poll, because it is a heavy read that can
 * run to its deadline: docs/ui.md section 4.6.
 */
export function useStats(
  workspaceId: string,
  projectId: string,
  search: StatsSearch,
  interval: StatsInterval | null,
) {
  const rootOnly = search.root_only !== false;
  return useQuery({
    queryKey: workspaceKey(workspaceId, "stats", projectId, {
      range: search.range,
      from: search.from,
      to: search.to,
      interval,
      rootOnly,
    }),
    // A range no interval fits reads nothing, whoever asks: docs/ui.md section 7.6.
    queryFn:
      interval === null
        ? skipToken
        : async ({ signal }): Promise<WindowedStats> => {
            const window = statsWindow(search, Date.now());
            const stats = await inWorkspace(workspaceId).get("/projects/{project_id}/stats", {
              path: { project_id: projectId },
              query: {
                from: window.from,
                to: window.to,
                interval,
                root_only: rootOnly,
              },
              signal,
            });
            return { ...stats, window };
          },
    // Another project's numbers are not this project's.
    placeholderData: (previous, previousQuery) =>
      previousQuery?.queryKey[0] === workspaceId && previousQuery.queryKey[2] === projectId
        ? keepPreviousData(previous)
        : undefined,
  });
}
