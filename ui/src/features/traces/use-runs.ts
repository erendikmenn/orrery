import { useInfiniteQuery, useQueryClient } from "@tanstack/react-query";
import { useCallback, useMemo, useState } from "react";

import { inWorkspace } from "../../api/client.ts";
import { isNotFound } from "../../api/errors.ts";
import { workspaceKey } from "../../api/query-client.ts";
import type { components } from "../../api/schema.gen.ts";
import type { TimeWindow } from "../../design/time-range.tsx";
import { type TracesSearch, buildFilter, endsAtNow, timeWindow } from "./search.ts";
import { type TraceRow, rowFromRun, rowFromTrace, uniqueRows } from "./trace-row.ts";

type RunQuery = components["schemas"]["RunQuery"];
type PageParam = { cursor: string | null; window: TimeWindow | null };
/** `readAt` travels with the rows, so rows kept on screen keep the time they were read. */
type WindowedPage = {
  rows: TraceRow[];
  next_cursor: string | null;
  window: TimeWindow;
  readAt: number;
};

/**
 * Which read feeds the table. docs/ui.md section 7.3: the traces view sorted by time reads
 * queryTraces; any other sort of it stays on queryRuns with root_only, and the runs view is
 * queryRuns. The two reads differ in what a filter matches, so the page says which it is.
 */
export type ListSource = "traces" | "runs";

export const listSourceOf = (search: Pick<TracesSearch, "view" | "sort">): ListSource =>
  search.view !== "runs" && (search.sort ?? "start_time") === "start_time" ? "traces" : "runs";

export const projectKey = (workspaceId: string, projectId: string) =>
  workspaceKey(workspaceId, "project", projectId);

const PAGE_SIZE = 50;
const POLL_MS = 5000;

/**
 * Traces poll while only the first page is loaded and the range ends at now. Once a
 * second page is in, rows must not move under the reader: docs/ui.md section 7.3.
 */
export function pollInterval(pagesLoaded: number, search: TracesSearch): number | false {
  return pagesLoaded === 1 && endsAtNow(search) ? POLL_MS : false;
}

/**
 * A poll starts a new fetch, which hides that the next page failed: the table would ask
 * for it again on every tick. So polling waits for Try again or Refresh.
 */
function nextPageFailed(state: {
  status: string;
  fetchMeta: { fetchMore?: { direction: string } } | null;
}): boolean {
  return state.status === "error" && state.fetchMeta?.fetchMore?.direction === "forward";
}

/** A refetch reads every loaded page in turn, and rows move: Refresh is how that is asked for. */
export const onlyOnePage = (query: { state: { data?: { pages: unknown[] } } }): boolean =>
  (query.state.data?.pages.length ?? 0) <= 1;

export function useRuns(
  workspaceId: string,
  projectId: string,
  search: TracesSearch,
  /** The reader is picking rows: nothing moves until they refresh or stop. */
  held = false,
) {
  const queryClient = useQueryClient();
  const { view, q, sort, dir } = search;
  const filter = useMemo(() => buildFilter(search), [search]);
  const queryKey = workspaceKey(workspaceId, "runs", projectId, {
    view,
    q,
    sort,
    dir,
    filter,
    range: search.range,
    from: search.from,
    to: search.to,
  });

  const source = listSourceOf(search);

  /** The run query of this list: what its pages are when it is on queryRuns, and "all matching". */
  const queryOver = (window: TimeWindow): RunQuery => ({
    project_ids: [projectId],
    time_range: window,
    filter,
    search: q ?? null,
    root_only: view !== "runs",
    sort: { field: sort ?? "start_time", direction: dir ?? "desc" },
    include_feedback_stats: false,
    limit: PAGE_SIZE,
  });

  const runs = useInfiniteQuery({
    queryKey,
    queryFn: async ({ pageParam, signal }): Promise<WindowedPage> => {
      const window = pageParam.window ?? timeWindow(search, Date.now());
      if (source === "traces") {
        const page = await inWorkspace(workspaceId).post("/traces/query", {
          body: {
            project_ids: [projectId],
            time_range: window,
            filter,
            search: q ?? null,
            sort: { field: "start_time", direction: dir ?? "desc" },
            limit: PAGE_SIZE,
            cursor: pageParam.cursor,
          },
          signal,
        });
        return {
          rows: page.items.map(rowFromTrace),
          next_cursor: page.next_cursor,
          window,
          readAt: Date.now(),
        };
      }
      const page = await inWorkspace(workspaceId).post("/runs/query", {
        body: { ...queryOver(window), cursor: pageParam.cursor },
        signal,
      });
      return {
        rows: page.items.map(rowFromRun),
        next_cursor: page.next_cursor,
        window,
        readAt: Date.now(),
      };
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
    refetchOnReconnect: (query) => !held && onlyOnePage(query),
    refetchInterval: (query) =>
      held ||
      nextPageFailed(query.state) ||
      isNotFound(queryClient.getQueryState(projectKey(workspaceId, projectId))?.error)
        ? false
        : pollInterval(query.state.data?.pages.length ?? 0, search),
  });

  const rows = useMemo(
    () => uniqueRows(runs.data?.pages.flatMap((page) => page.rows) ?? []),
    [runs.data],
  );

  const [refreshes, setRefreshes] = useState(0);

  /** Back to a fresh first page, which also starts polling again. */
  const refresh = useCallback(() => {
    setRefreshes((count) => count + 1);
    queryClient.setQueryData<typeof runs.data>(queryKey, (data) =>
      data ? { pages: data.pages.slice(0, 1), pageParams: [{ cursor: null, window: null }] } : data,
    );
    void runs.refetch();
  }, [queryClient, queryKey, runs]);

  const readAt = runs.data?.pages.at(-1)?.readAt ?? 0;

  /** Names the list on screen: a new query or a refresh is another list. */
  const listKey = `${JSON.stringify(queryKey)}:${refreshes}`;

  /**
   * The list on screen as one run query, over the same window its rows were read from.
   * On queryTraces that is the root runs alone that match, which the dialog says, and
   * never a rootless trace's head: docs/ui.md section 8.
   */
  const matching = (): RunQuery =>
    queryOver(
      (runs.isPlaceholderData ? undefined : runs.data?.pages[0]?.window) ??
        timeWindow(search, Date.now()),
    );

  return { runs, rows, readAt, refresh, listKey, matching, source };
}
