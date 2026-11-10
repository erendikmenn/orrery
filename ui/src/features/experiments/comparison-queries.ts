import { useInfiniteQuery, useQueries, useQuery } from "@tanstack/react-query";
import { useMemo } from "react";

import { inWorkspace } from "../../api/client.ts";
import { ApiError } from "../../api/errors.ts";
import { exactMember, parseExact } from "../../api/json-text.ts";
import { workspaceKey } from "../../api/query-client.ts";
import type { components } from "../../api/schema.gen.ts";
import { experimentKeys } from "./comparison-view.ts";
import type { ComparisonRow, Experiment } from "./queries.ts";

type Schemas = components["schemas"];
type Feedback = Schemas["Feedback"];

const PAGE_SIZE = 50;

const comparisonKey = (workspaceId: string) => workspaceKey(workspaceId, "comparison");

/**
 * The comparison, per example. Pages may be short, since one stops before 2,000 runs.
 * Rows do not poll, so a row does not change under the reader: docs/ui.md section 7.13.
 */
export function useComparison(workspaceId: string, ids: string[], keys: string[]) {
  const query = useInfiniteQuery({
    queryKey: [...comparisonKey(workspaceId), ids, keys] as const,
    queryFn: ({ pageParam, signal }) =>
      inWorkspace(workspaceId).post("/experiments/compare", {
        body: {
          experiment_ids: ids,
          feedback_keys: keys.length > 0 ? keys : undefined,
          cursor: pageParam,
          limit: PAGE_SIZE,
        },
        signal,
      }),
    initialPageParam: null as string | null,
    getNextPageParam: (last) => last.next_cursor ?? undefined,
    placeholderData: (previous, previousQuery) =>
      previousQuery?.queryKey[0] === workspaceId ? previous : undefined,
  });
  const rows = useMemo<ComparisonRow[]>(
    () => query.data?.pages.flatMap((page) => page.rows) ?? [],
    [query.data],
  );
  const first = query.data?.pages[0];
  const experiments: Experiment[] = first?.experiments ?? [];
  return {
    comparison: query,
    rows,
    experiments,
    datasetId: first?.dataset_id,
    datasetVersion: first?.dataset_version ?? null,
    feedbackTruncated: query.data?.pages.some((page) => page.feedback_truncated) ?? false,
  };
}

/**
 * Every feedback key of the compared experiments. `feedback_keys` narrows the comparison's
 * aggregates too, so a key that was turned off is no longer in the answer that narrowed it.
 * One row is enough: only the aggregates are read here.
 */
export function useAllFeedbackKeys(workspaceId: string, ids: string[], enabled: boolean) {
  return useQuery({
    queryKey: [...comparisonKey(workspaceId), "all-keys", ids] as const,
    enabled,
    queryFn: ({ signal }) =>
      inWorkspace(workspaceId).post("/experiments/compare", {
        body: { experiment_ids: ids, limit: 1 },
        signal,
      }),
    select: (reply) => experimentKeys(reply.experiments),
  });
}

/**
 * Which feedback keys a lower score is better for. `undefined` until it is known: a
 * score must not read as worse by a direction nobody has checked.
 */
export function useLowerIsBetter(workspaceId: string) {
  const query = useQuery({
    queryKey: workspaceKey(workspaceId, "feedback-configs"),
    queryFn: ({ signal }) => inWorkspace(workspaceId).get("/feedback-configs", { signal }),
  });
  const items = query.data?.items;
  const lowerIsBetter = useMemo(() => {
    if (!items) {
      return undefined;
    }
    return new Set(
      items.filter((item) => item.is_lower_score_better === true).map((item) => item.feedback_key),
    );
  }, [items]);
  return { lowerIsBetter, configs: query };
}

/** One entry the comparison cut short, read whole only when the reader asks. */
export function useFullFeedback(workspaceId: string, feedbackId: string, enabled: boolean) {
  return useQuery({
    queryKey: workspaceKey(workspaceId, "feedback", feedbackId),
    enabled,
    queryFn: async ({ signal }) => {
      const exact = parseExact<Feedback>(
        await inWorkspace(workspaceId).getText("/feedback/{feedback_id}", {
          path: { feedback_id: feedbackId },
          signal,
        }),
      );
      return { feedback: exact.value, valueText: exactMember(exact, "value") };
    },
  });
}

/** Which of `ids` are gone, after the comparison answered 404: it does not say which. */
export function useGoneExperiments(workspaceId: string, ids: string[], enabled: boolean) {
  const lookups = useQueries({
    queries: ids.map((id) => ({
      queryKey: [...workspaceKey(workspaceId, "experiment-exists"), id] as const,
      enabled,
      queryFn: ({ signal }: { signal: AbortSignal }) =>
        inWorkspace(workspaceId).get("/experiments/{experiment_id}", {
          path: { experiment_id: id },
          signal,
        }),
    })),
  });
  const known = lookups.every((lookup) => !lookup.isPending);
  const gone = ids.filter((_, index) => {
    const { error } = lookups[index] ?? {};
    return error instanceof ApiError && error.status === 404;
  });
  return { known, gone };
}
