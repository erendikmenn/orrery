import {
  type InfiniteData,
  type QueryClient,
  useInfiniteQuery,
  useQueryClient,
} from "@tanstack/react-query";
import { useCallback, useMemo, useState } from "react";

const PAGE_SIZE = 50;

type Page<Item> = { items: Item[]; next_cursor: string | null };
/** `readAt` travels with the rows, so rows kept on screen keep the time they were read. */
type ReadPage<Item> = Page<Item> & { readAt: number };

/**
 * A refetch reads every loaded page in turn, and rows move: only one page refreshes by itself.
 * docs/ui.md section 6.
 */
const onlyOnePage = (query: { state: { data?: { pages: unknown[] } } }): boolean =>
  (query.state.data?.pages.length ?? 0) <= 1;

const firstPageOf = (data: InfiniteData<unknown, unknown>) => ({
  pages: data.pages.slice(0, 1),
  pageParams: [undefined],
});

/**
 * After a write from elsewhere: each cached list under `queryKey` keeps its first page only, so
 * it reads itself again when it next mounts, which a list of more pages does not do.
 */
export function keepFirstPages(queryClient: QueryClient, queryKey: readonly unknown[]): void {
  queryClient.setQueriesData<InfiniteData<unknown, unknown>>({ queryKey }, (data) =>
    data ? firstPageOf(data) : data,
  );
}

type Options<Item> = {
  /** Starts with the workspace and the name of the list: docs/ui.md section 3.3. */
  queryKey: readonly unknown[];
  fetchPage: (
    cursor: string | undefined,
    signal: AbortSignal,
    limit: number,
  ) => Promise<Page<Item>>;
  /** While the first page holds rows that are still changing, how often to read it again. */
  pollMs?: (rows: Item[]) => number | false;
};

/** A list that pages by cursor, newest first, in the order the server gives. */
export function useCursorList<Item extends { id: string }>({
  queryKey,
  fetchPage,
  pollMs,
}: Options<Item>) {
  const queryClient = useQueryClient();
  const list = useInfiniteQuery({
    queryKey,
    queryFn: async ({ pageParam, signal }): Promise<ReadPage<Item>> => {
      const page = await fetchPage(pageParam, signal, PAGE_SIZE);
      return { ...page, readAt: Date.now() };
    },
    initialPageParam: undefined as string | undefined,
    getNextPageParam: (last): string | undefined => last.next_cursor ?? undefined,
    // The rows stay while a filter changes. Another workspace's rows are not this one's.
    placeholderData: (previous, previousQuery) =>
      previousQuery?.queryKey[0] === queryKey[0] && previousQuery?.queryKey[1] === queryKey[1]
        ? previous
        : undefined,
    refetchOnMount: onlyOnePage,
    refetchOnReconnect: onlyOnePage,
    refetchInterval: (query) => {
      const pages = query.state.data?.pages;
      // A read that gave up stops until Try again or Refresh: section 4.6.
      if (pollMs === undefined || query.state.status === "error" || pages?.length !== 1) {
        return false;
      }
      return pollMs(pages[0]?.items ?? []);
    },
  });

  const rows = useMemo(() => {
    const seen = new Set<string>();
    return (list.data?.pages ?? [])
      .flatMap((page) => page.items)
      .filter((item) => {
        // A page read after the first can repeat a row that a later write has moved.
        const fresh = !seen.has(item.id);
        seen.add(item.id);
        return fresh;
      });
  }, [list.data]);

  const [refreshes, setRefreshes] = useState(0);

  /** Back to a fresh first page, which also starts polling again. */
  const refresh = useCallback(() => {
    setRefreshes((count) => count + 1);
    keepFirstPages(queryClient, queryKey);
    void list.refetch();
  }, [queryClient, queryKey, list]);

  const readAt = list.data?.pages.at(-1)?.readAt ?? 0;

  /** Names the list on screen: a new query or a refresh is another list. */
  const listKey = `${JSON.stringify(queryKey)}:${refreshes}`;

  return { list, rows, readAt, refresh, listKey };
}

/** The count shown in a live region. L2 of docs/ui.md: no total exists, so it says loaded. */
export function loadedCount(count: number, noun: string, hasMore: boolean): string {
  const word = count === 1 ? noun : `${noun}s`;
  return hasMore ? `${count} ${word} loaded` : `${count} ${word}`;
}
