import { useInfiniteQuery } from "@tanstack/react-query";

import { inWorkspace } from "../../api/client.ts";
import { workspaceKey } from "../../api/query-client.ts";
import type { components } from "../../api/schema.gen.ts";
import { waitingOut } from "../trace/use-trace.ts";
import { onlyOnePage } from "../traces/use-runs.ts";

type ThreadDetail = components["schemas"]["ThreadDetail"];
type LoadedPage = ThreadDetail & { readAt: number };

const TURNS_PAGE = 50;
const FEEDBACK_PAGE = 200;
const POLL_MS = 5000;

export const threadKey = (workspaceId: string, projectId: string, threadId: string) =>
  workspaceKey(workspaceId, "thread", projectId, threadId);

export const threadFeedbackKey = (workspaceId: string, projectId: string, threadId: string) =>
  workspaceKey(workspaceId, "feedback", "thread", projectId, threadId);

/**
 * docs/ui.md section 4.6: while the latest turn is pending. Turns are in start order, so
 * the latest is the last of the last page, and with a next page it has not been read.
 */
export function threadPollMs(pages: ThreadDetail[] | undefined, error: unknown): number | false {
  const last = pages?.at(-1);
  if (!last || last.next_cursor !== null || last.turns.at(-1)?.status !== "pending") {
    return false;
  }
  return waitingOut(error, POLL_MS);
}

export function useThread(workspaceId: string, projectId: string, threadId: string) {
  return useInfiniteQuery({
    queryKey: threadKey(workspaceId, projectId, threadId),
    queryFn: async ({ pageParam, signal }): Promise<LoadedPage> => {
      const page = await inWorkspace(workspaceId).get(
        "/projects/{project_id}/threads/{thread_id}",
        {
          path: { project_id: projectId, thread_id: threadId },
          query: { cursor: pageParam ?? undefined, limit: TURNS_PAGE },
          signal,
        },
      );
      return { ...page, readAt: Date.now() };
    },
    initialPageParam: null as string | null,
    getNextPageParam: (page) => page.next_cursor,
    refetchOnMount: onlyOnePage,
    refetchOnReconnect: onlyOnePage,
    refetchInterval: (query) => threadPollMs(query.state.data?.pages, query.state.error),
  });
}

/** Feedback on the thread itself: `listFeedback` with `thread_id` leaves out its turns'. */
export function useThreadFeedback(workspaceId: string, projectId: string, threadId: string) {
  return useInfiniteQuery({
    queryKey: threadFeedbackKey(workspaceId, projectId, threadId),
    queryFn: ({ pageParam, signal }) =>
      inWorkspace(workspaceId).get("/feedback", {
        query: {
          project_id: projectId,
          thread_id: threadId,
          cursor: pageParam ?? undefined,
          limit: FEEDBACK_PAGE,
        },
        signal,
      }),
    initialPageParam: null as string | null,
    getNextPageParam: (page) => page.next_cursor,
  });
}
