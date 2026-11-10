import { type QueryClient, useInfiniteQuery, useQuery } from "@tanstack/react-query";
import { useEffect, useMemo, useRef } from "react";

import { inWorkspace } from "../../api/client.ts";
import { describeError } from "../../api/errors.ts";
import { parseExact } from "../../api/json-text.ts";
import { workspaceKey } from "../../api/query-client.ts";
import type { components } from "../../api/schema.gen.ts";
import { datasetsKey } from "../datasets/queries.ts";

type Schemas = components["schemas"];
export type Experiment = Schemas["Experiment"];
export type ExperimentCreate = Schemas["ExperimentCreate"];
export type ExperimentJobCounts = Schemas["ExperimentJobCounts"];
export type ComparisonRow = Schemas["ComparisonRow"];
export type ComparisonRun = Schemas["ComparisonRun"];
export type ComparisonFeedback = Schemas["ComparisonFeedback"];

const PAGE_SIZE = 50;
const POLL_MS = 5000;

export const experimentsKey = (workspaceId: string) => workspaceKey(workspaceId, "experiments");
export const experimentKey = (workspaceId: string, experimentId: string) =>
  workspaceKey(workspaceId, "experiment", experimentId);

/** What starting or deleting an experiment changes in the other screens' lists. */
export function afterExperimentWrite(queryClient: QueryClient, workspaceId: string): void {
  for (const key of [
    experimentsKey(workspaceId),
    workspaceKey(workspaceId, "dataset-experiments"),
    workspaceKey(workspaceId, "rule-options", "experiments"),
    datasetsKey(workspaceId),
  ]) {
    void queryClient.invalidateQueries({ queryKey: key });
  }
}

export function useExperimentList(workspaceId: string, datasetId: string | undefined) {
  const query = useInfiniteQuery({
    queryKey: [...experimentsKey(workspaceId), { datasetId }],
    queryFn: ({ pageParam, signal }) =>
      inWorkspace(workspaceId).get("/experiments", {
        query: { dataset_id: datasetId, cursor: pageParam ?? undefined, limit: PAGE_SIZE },
        signal,
      }),
    initialPageParam: null as string | null,
    getNextPageParam: (last) => last.next_cursor ?? undefined,
    placeholderData: (previous, previousQuery) =>
      previousQuery?.queryKey[0] === workspaceId ? previous : undefined,
  });
  const rows = useMemo(() => query.data?.pages.flatMap((page) => page.items) ?? [], [query.data]);
  return { experiments: query, rows };
}

/**
 * Docs/ui.md section 4.6: every 5 s while it runs. A failure that retrying cannot help,
 * such as an experiment deleted elsewhere, ends the polling.
 */
export function experimentPollInterval(
  experiment: Experiment | undefined,
  error: unknown = null,
): number | false {
  if (experiment === undefined || (error !== null && !describeError(error).canRetry)) {
    return false;
  }
  return experiment.status === "running" ? POLL_MS : false;
}

/** The experiment, and the exact text of its target, whose numbers matter. */
export function useExperiment(
  workspaceId: string,
  experimentId: string,
  enabled = true,
  /** The experiment as another read has it, so a poll that fails first keeps its running. */
  known?: Experiment,
) {
  return useQuery({
    queryKey: experimentKey(workspaceId, experimentId),
    enabled,
    queryFn: async ({ signal }) =>
      parseExact<Experiment>(
        await inWorkspace(workspaceId).getText("/experiments/{experiment_id}", {
          path: { experiment_id: experimentId },
          signal,
        }),
      ),
    refetchInterval: (query) =>
      experimentPollInterval(query.state.data?.value ?? known, query.state.error),
  });
}

/** One line of the results table: a run of an example, or an example without one. */
export type ResultLine = {
  id: string;
  row: ComparisonRow;
  run: ComparisonRun | null;
  /** Which repetition this is, from 1, and of how many. */
  repetition: number;
  repetitions: number;
};

export function resultLines(rows: ComparisonRow[], experimentId: string): ResultLine[] {
  return rows.flatMap((row): ResultLine[] => {
    const runs = row.results[experimentId] ?? [];
    if (runs.length === 0) {
      return [{ id: row.example_id, row, run: null, repetition: 0, repetitions: 0 }];
    }
    return runs.map((run, index) => ({
      id: run.run_id,
      row,
      run,
      repetition: index + 1,
      repetitions: runs.length,
    }));
  });
}

/**
 * The per-example results: compareExperiments with this one id, which needs no time range
 * and already carries outputs and feedback. Pages may be short, since one stops before
 * 2,000 runs. Rows stay still while the reader looks at them, so only a table that is
 * still empty polls. `watching` says the experiment is running; when it stops, an empty
 * table is read once more, since a short run can end before the first poll sees a row.
 */
export function useExperimentResults(workspaceId: string, experimentId: string, watching: boolean) {
  const query = useInfiniteQuery({
    queryKey: [...experimentKey(workspaceId, experimentId), "results"] as const,
    queryFn: ({ pageParam, signal }) =>
      inWorkspace(workspaceId).post("/experiments/compare", {
        body: { experiment_ids: [experimentId], cursor: pageParam, limit: PAGE_SIZE },
        signal,
      }),
    initialPageParam: null as string | null,
    getNextPageParam: (last) => last.next_cursor ?? undefined,
    refetchInterval: (state) => {
      const empty = state.state.data?.pages.every((page) => page.rows.length === 0) ?? false;
      const failedForGood =
        state.state.error !== null && !describeError(state.state.error).canRetry;
      return watching && empty && !failedForGood ? POLL_MS : false;
    },
  });
  const lines = useMemo(
    () => resultLines(query.data?.pages.flatMap((page) => page.rows) ?? [], experimentId),
    [query.data, experimentId],
  );
  const wasWatching = useRef(watching);
  const noLines = lines.length === 0;
  const { refetch } = query;
  useEffect(() => {
    const ended = wasWatching.current && !watching;
    wasWatching.current = watching;
    if (ended && noLines) {
      void refetch();
    }
  }, [watching, noLines, refetch]);
  const feedbackTruncated = query.data?.pages.some((page) => page.feedback_truncated) ?? false;
  return { results: query, lines, feedbackTruncated };
}
