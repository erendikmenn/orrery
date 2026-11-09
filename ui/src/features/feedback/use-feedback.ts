import { useInfiniteQuery, useQuery, useQueryClient } from "@tanstack/react-query";
import { useCallback, useMemo, useState } from "react";

import { inWorkspace } from "../../api/client.ts";
import {
  type JsonLine,
  type JsonNode,
  parseJson,
  prettyLines,
  toPlain,
} from "../../api/json-lossless.ts";
import { workspaceKey } from "../../api/query-client.ts";
import type { components } from "../../api/schema.gen.ts";
import { onlyOnePage } from "../traces/use-runs.ts";
import type { FeedbackSearch } from "./search.ts";

type Feedback = components["schemas"]["Feedback"];
type FeedbackPage = components["schemas"]["FeedbackPage"];

const PAGE_SIZE = 50;
const THIRTY_DAYS_MS = 2_592_000_000;

/** Every feedback read of the workspace: what a write on this screen makes stale. */
export const allFeedbackKey = (workspaceId: string) => workspaceKey(workspaceId, "feedback");

/** An entry deleted while another page was being read could show up twice. */
function uniqueEntries(entries: Feedback[]): Feedback[] {
  const seen = new Set<string>();
  return entries.filter((entry) => {
    const fresh = !seen.has(entry.id);
    seen.add(entry.id);
    return fresh;
  });
}

type WindowedPage = FeedbackPage & { readAt: number };

/** The project's feedback, newest first. It does not poll: docs/ui.md section 4.6. */
export function useProjectFeedback(workspaceId: string, projectId: string, search: FeedbackSearch) {
  const queryClient = useQueryClient();
  const { key, source } = search;
  const queryKey = workspaceKey(workspaceId, "feedback", "project", projectId, { key, source });

  const feedback = useInfiniteQuery({
    queryKey,
    queryFn: async ({ pageParam, signal }): Promise<WindowedPage> => {
      const page = await inWorkspace(workspaceId).get("/feedback", {
        query: {
          project_id: projectId,
          key: key === undefined ? undefined : [key],
          source_type: source === undefined ? undefined : [source],
          cursor: pageParam ?? undefined,
          limit: PAGE_SIZE,
        },
        signal,
      });
      return { ...page, readAt: Date.now() };
    },
    initialPageParam: null as string | null,
    getNextPageParam: (page) => page.next_cursor,
    // The rows stay while a filter changes. Another project's rows are not this project's.
    placeholderData: (previous, previousQuery) =>
      previousQuery?.queryKey[0] === workspaceId && previousQuery.queryKey[3] === projectId
        ? previous
        : undefined,
    refetchOnMount: onlyOnePage,
    refetchOnReconnect: onlyOnePage,
  });

  const rows = useMemo(
    () => uniqueEntries(feedback.data?.pages.flatMap((page) => page.items) ?? []),
    [feedback.data],
  );

  const [refreshes, setRefreshes] = useState(0);

  /** Back to a fresh first page. */
  const refresh = useCallback(() => {
    setRefreshes((count) => count + 1);
    queryClient.setQueryData<typeof feedback.data>(queryKey, (data) =>
      data ? { pages: data.pages.slice(0, 1), pageParams: [null] } : data,
    );
    void feedback.refetch();
  }, [queryClient, queryKey, feedback]);

  const readAt = feedback.data?.pages.at(-1)?.readAt ?? 0;

  /** Names the list on screen: a new query or a refresh is another list. */
  const listKey = `${JSON.stringify(queryKey)}:${refreshes}`;

  return { feedback, rows, readAt, refresh, listKey };
}

/** One entry as read now, with `value` and `correction` as sent: their numbers stay exact. */
export type ReadEntry = {
  entry: Feedback;
  valueLines?: JsonLine[];
  correctionLines?: JsonLine[];
};

const linesOf = (root: JsonNode, name: string): JsonLine[] | undefined => {
  const node = root.type === "object" ? root.entries.find(([key]) => key === name)?.[1] : undefined;
  return node === undefined || node.type === "null" ? undefined : prettyLines(node);
};

export function useFeedbackEntry(workspaceId: string, feedbackId: string) {
  return useQuery({
    queryKey: workspaceKey(workspaceId, "feedback", "entry", feedbackId),
    queryFn: async ({ signal }): Promise<ReadEntry> => {
      const text = await inWorkspace(workspaceId).getText("/feedback/{feedback_id}", {
        path: { feedback_id: feedbackId },
        signal,
      });
      const root = parseJson(text);
      return {
        entry: toPlain(root) as Feedback,
        valueLines: linesOf(root, "value"),
        correctionLines: linesOf(root, "correction"),
      };
    },
  });
}

/**
 * The feedback keys seen in the last 30 days, to suggest in the filter and the form. Only
 * a suggestion, so a read that fails leaves the list empty and the screen as it was.
 */
export function useFeedbackKeySuggestions(workspaceId: string, projectId: string) {
  const stats = useQuery({
    queryKey: workspaceKey(workspaceId, "feedback-keys", projectId),
    queryFn: async ({ signal }) => {
      const to = new Date();
      const from = new Date(to.getTime() - THIRTY_DAYS_MS);
      const read = await inWorkspace(workspaceId).get("/projects/{project_id}/stats", {
        path: { project_id: projectId },
        query: { from: from.toISOString(), to: to.toISOString(), interval: "1d" },
        signal,
      });
      return [
        ...new Set([
          ...Object.keys(read.feedback_stats ?? {}),
          ...Object.keys(read.project_feedback_stats ?? {}),
        ]),
      ].sort();
    },
    // A heavy read, for a hint: once on arrival, as Stats reads once.
    staleTime: 300_000,
  });
  return stats.data ?? [];
}
