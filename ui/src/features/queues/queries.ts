import {
  type InfiniteData,
  useInfiniteQuery,
  useQuery,
  useQueryClient,
} from "@tanstack/react-query";
import { useMemo } from "react";

import { inWorkspace } from "../../api/client.ts";
import { describeError } from "../../api/errors.ts";
import { parseExact } from "../../api/json-text.ts";
import { workspaceKey } from "../../api/query-client.ts";
import type { components } from "../../api/schema.gen.ts";

type Schemas = components["schemas"];
export type Queue = Schemas["AnnotationQueue"];
export type QueueWrite = Schemas["AnnotationQueueWrite"];
export type QueueItem = Schemas["AnnotationQueueItem"];
export type ItemStatus = Schemas["AnnotationItemStatus"];
export type RubricItem = Schemas["RubricItem"];
export type FeedbackConfig = Schemas["FeedbackConfig"];
export type Submission = Schemas["AnnotationSubmission"];
export type RunDetail = Schemas["RunDetail"];
type ThreadDetail = Schemas["ThreadDetail"];
export type PayloadField = Schemas["PayloadFieldName"];

const PAGE_SIZE = 50;
/** Docs/ui.md section 4.6: the selected step of an open run. */
const OPEN_RUN_POLL_MS = 3000;
/** Docs/ui.md section 4.6: a thread's latest turn is pending. */
const OPEN_THREAD_POLL_MS = 5000;
/** A row's name changes rarely, and scrolling back must not read it again. */
const ROW_NAME_STALE_MS = 5 * 60_000;

export const queuesKey = (workspaceId: string) => workspaceKey(workspaceId, "queues");
export const queueKey = (workspaceId: string, queueId: string) =>
  workspaceKey(workspaceId, "queue", queueId);
export const itemsKey = (workspaceId: string, queueId: string) =>
  [...queueKey(workspaceId, queueId), "items"] as const;

export function useQueueList(workspaceId: string) {
  const query = useInfiniteQuery({
    queryKey: queuesKey(workspaceId),
    queryFn: ({ pageParam, signal }) =>
      inWorkspace(workspaceId).get("/annotation-queues", {
        query: { cursor: pageParam ?? undefined, limit: PAGE_SIZE },
        signal,
      }),
    initialPageParam: null as string | null,
    getNextPageParam: (last) => last.next_cursor ?? undefined,
  });
  const rows = useMemo(() => query.data?.pages.flatMap((page) => page.items) ?? [], [query.data]);
  return { queues: query, rows };
}

export function useQueue(workspaceId: string, queueId: string) {
  return useQuery({
    queryKey: queueKey(workspaceId, queueId),
    queryFn: ({ signal }) =>
      inWorkspace(workspaceId).get("/annotation-queues/{queue_id}", {
        path: { queue_id: queueId },
        signal,
      }),
  });
}

/** Items page oldest first and carry ids only: gap L7 of docs/ui.md. */
export function useQueueItems(
  workspaceId: string,
  queueId: string,
  status: ItemStatus | undefined,
) {
  const query = useInfiniteQuery({
    queryKey: [...itemsKey(workspaceId, queueId), status ?? "all"] as const,
    queryFn: ({ pageParam, signal }) =>
      inWorkspace(workspaceId).get("/annotation-queues/{queue_id}/items", {
        path: { queue_id: queueId },
        query: { status, cursor: pageParam ?? undefined, limit: PAGE_SIZE },
        signal,
      }),
    initialPageParam: null as string | null,
    getNextPageParam: (last) => last.next_cursor ?? undefined,
    // The rows stay while a filter changes. Another queue's rows are not this queue's.
    placeholderData: (previous, previousQuery) =>
      previousQuery?.queryKey[0] === workspaceId && previousQuery.queryKey[2] === queueId
        ? previous
        : undefined,
  });
  const rows = useMemo(() => query.data?.pages.flatMap((page) => page.items) ?? [], [query.data]);
  return { items: query, rows };
}

/** One read per row the table has on the page, which virtualizing keeps bounded. */
export function useItemRunName(workspaceId: string, item: QueueItem) {
  const runId = item.run_id ?? null;
  const traceId = item.trace_id ?? undefined;
  return useQuery({
    queryKey: workspaceKey(workspaceId, "queue-item-run", runId),
    queryFn: ({ signal }) =>
      inWorkspace(workspaceId).get("/runs/{run_id}", {
        path: { run_id: runId as string },
        query: { trace_id: traceId },
        signal,
      }),
    enabled: runId !== null,
    staleTime: ROW_NAME_STALE_MS,
    select: (run) => run.name,
  });
}

export function useFeedbackConfigs(workspaceId: string) {
  return useQuery({
    queryKey: workspaceKey(workspaceId, "feedback-configs"),
    queryFn: ({ signal }) => inWorkspace(workspaceId).get("/feedback-configs", { signal }),
  });
}

/** One visit's place in the review loop: which reservation, and under what name. */
export type ReviewRound = { number: number; reviewer: string };

/**
 * The item being reviewed, or null for a 204. Reserving is a POST, but the contract makes
 * it safe to repeat: the same reviewer gets the same item back, renewed. So it is a query,
 * and refetching it is how a reservation is renewed.
 */
export function useReservation(
  workspaceId: string,
  queueId: string,
  round: ReviewRound,
  enabled: boolean,
) {
  return useQuery({
    // Not under queueKey: a write invalidates that prefix, and reserving again is a POST.
    queryKey: workspaceKey(workspaceId, "queue-reservation", queueId, round.number),
    queryFn: async () =>
      (await inWorkspace(workspaceId).post("/annotation-queues/{queue_id}/items/next", {
        path: { queue_id: queueId },
        body: round.reviewer === "" ? {} : { reviewer: round.reviewer },
      })) ?? null,
    enabled,
    staleTime: Number.POSITIVE_INFINITY,
    gcTime: 0,
    refetchOnMount: false,
    refetchOnReconnect: false,
  });
}

/** The run under review, with the exact text of its payloads: docs/ui.md section 4.7. */
export function useTargetRun(workspaceId: string, runId: string, traceId: string | undefined) {
  return useQuery({
    queryKey: workspaceKey(workspaceId, "queue-target-run", runId),
    queryFn: async ({ signal }) =>
      parseExact<RunDetail>(
        await inWorkspace(workspaceId).getText("/runs/{run_id}", {
          path: { run_id: runId },
          query: { trace_id: traceId },
          signal,
        }),
      ),
    structuralSharing: false,
    refetchInterval: (query) =>
      query.state.data?.value.status === "pending" &&
      (query.state.error === null || describeError(query.state.error).canRetry)
        ? OPEN_RUN_POLL_MS
        : false,
  });
}

/** A full offloaded value, read only when the user asks. */
export function useFullPayload(
  workspaceId: string,
  runId: string,
  traceId: string | undefined,
  field: PayloadField,
  asked: boolean,
) {
  return useQuery({
    queryKey: workspaceKey(workspaceId, "queue-target-run", runId, "payload", field),
    queryFn: ({ signal }) =>
      inWorkspace(workspaceId).getText("/runs/{run_id}/payloads/{field}", {
        path: { run_id: runId, field },
        query: { trace_id: traceId },
        signal,
      }),
    enabled: asked,
    staleTime: Number.POSITIVE_INFINITY,
  });
}

export function useTargetThread(workspaceId: string, projectId: string, threadId: string) {
  const queryClient = useQueryClient();
  const queryKey = workspaceKey(workspaceId, "queue-target-thread", projectId, threadId);
  const query = useInfiniteQuery({
    queryKey,
    queryFn: ({ pageParam, signal }) => {
      // A poll reaches here for every loaded page, and only the last holds the latest turn.
      const loaded = queryClient.getQueryData<InfiniteData<ThreadDetail, string | null>>(queryKey);
      const earlier = loaded?.pageParams.indexOf(pageParam) ?? -1;
      if (loaded && earlier !== -1 && earlier < loaded.pages.length - 1) {
        return loaded.pages[earlier] as ThreadDetail;
      }
      return inWorkspace(workspaceId).get("/projects/{project_id}/threads/{thread_id}", {
        path: { project_id: projectId, thread_id: threadId },
        query: { cursor: pageParam ?? undefined, limit: PAGE_SIZE },
        signal,
      });
    },
    initialPageParam: null as string | null,
    getNextPageParam: (last) => last.next_cursor ?? undefined,
    refetchInterval: (state) => {
      // Turns are in start order: the latest is the last of the last page, once it is read.
      const last = state.state.data?.pages.at(-1);
      return last?.next_cursor === null &&
        last.turns.at(-1)?.status === "pending" &&
        (state.state.error === null || describeError(state.state.error).canRetry)
        ? OPEN_THREAD_POLL_MS
        : false;
    },
  });
  const turns = useMemo(() => query.data?.pages.flatMap((page) => page.turns) ?? [], [query.data]);
  return { thread: query, turns, summary: query.data?.pages[0]?.thread };
}
