import { useInfiniteQuery, useQueryClient } from "@tanstack/react-query";
import { useCallback, useMemo, useState } from "react";

import { inWorkspace } from "../../api/client.ts";
import { workspaceKey } from "../../api/query-client.ts";
import type { components } from "../../api/schema.gen.ts";
import type { TimeWindow } from "../../design/time-range.tsx";
import { onlyOnePage } from "../traces/use-runs.ts";
import { type ThreadsSearch, threadsWindow } from "./search.ts";

type ThreadPage = components["schemas"]["ThreadPage"];
export type ThreadSummary = components["schemas"]["ThreadSummary"];

type PageParam = { cursor: string | null; window: TimeWindow | null };
type WindowedPage = ThreadPage & { window: TimeWindow; readAt: number };

const PAGE_SIZE = 50;

/** Threads can move between pages when a new turn arrives, and a row must appear once. */
function uniqueThreads(threads: ThreadSummary[]): ThreadSummary[] {
  const seen = new Set<string>();
  return threads.filter((thread) => {
    const fresh = !seen.has(thread.thread_id);
    seen.add(thread.thread_id);
    return fresh;
  });
}

/** The list does not poll: docs/ui.md section 4.6 has no entry for it, so Refresh re-reads. */
export function useThreads(workspaceId: string, projectId: string, search: ThreadsSearch) {
  const queryClient = useQueryClient();
  const { q } = search;
  const queryKey = workspaceKey(workspaceId, "threads", projectId, {
    q,
    range: search.range,
    from: search.from,
    to: search.to,
  });

  const threads = useInfiniteQuery({
    queryKey,
    queryFn: async ({ pageParam, signal }): Promise<WindowedPage> => {
      const window = pageParam.window ?? threadsWindow(search, Date.now());
      const page = await inWorkspace(workspaceId).post("/projects/{project_id}/threads/query", {
        path: { project_id: projectId },
        body: {
          time_range: window,
          search: q ?? null,
          cursor: pageParam.cursor,
          limit: PAGE_SIZE,
        },
        signal,
      });
      return { ...page, window, readAt: Date.now() };
    },
    initialPageParam: { cursor: null, window: null } as PageParam,
    getNextPageParam: (last): PageParam | undefined =>
      last.next_cursor === null ? undefined : { cursor: last.next_cursor, window: last.window },
    // The rows stay while a filter changes. Another project's rows are not this project's.
    placeholderData: (previous, previousQuery) =>
      previousQuery?.queryKey[0] === workspaceId && previousQuery.queryKey[2] === projectId
        ? previous
        : undefined,
    refetchOnMount: onlyOnePage,
    refetchOnReconnect: onlyOnePage,
  });

  const rows = useMemo(
    () => uniqueThreads(threads.data?.pages.flatMap((page) => page.items) ?? []),
    [threads.data],
  );

  const [refreshes, setRefreshes] = useState(0);

  /** Back to a fresh first page. */
  const refresh = useCallback(() => {
    setRefreshes((count) => count + 1);
    queryClient.setQueryData<typeof threads.data>(queryKey, (data) =>
      data ? { pages: data.pages.slice(0, 1), pageParams: [{ cursor: null, window: null }] } : data,
    );
    void threads.refetch();
  }, [queryClient, queryKey, threads]);

  const readAt = threads.data?.pages.at(-1)?.readAt ?? 0;

  /** Names the list on screen: a new query or a refresh is another list. */
  const listKey = `${JSON.stringify(queryKey)}:${refreshes}`;

  return { threads, rows, readAt, refresh, listKey };
}
