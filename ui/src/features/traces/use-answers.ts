import { useQueries } from "@tanstack/react-query";
import { useMemo } from "react";

import { inWorkspace } from "../../api/client.ts";
import { workspaceKey } from "../../api/query-client.ts";
import type { components } from "../../api/schema.gen.ts";
import { type AnswerWord, VERDICT_KEY, answerWords } from "../trace/verdict.ts";
import type { TraceRow } from "./trace-row.ts";

type Feedback = components["schemas"]["Feedback"];

/** Runs asked about at once: their ids go in the address, which has room for about this many. */
const RUNS_PER_READ = 50;
const ENTRIES = 200;
const LIVE_MS = 30_000;

export const answersKey = (workspaceId: string) => workspaceKey(workspaceId, "feedback", "answers");

/**
 * What was said of the answers on the page. Read beside the rows and never before them: a
 * list without these words is still the list. docs/ui.md section 7.3.
 */
export function useAnswers(
  workspaceId: string,
  rows: TraceRow[],
  /** The list reads itself again, so an evaluator's score can still arrive. */
  live: boolean,
): ReadonlyMap<string, AnswerWord> {
  const reads = useMemo(() => {
    const ids = rows.map((row) => row.runId);
    return Array.from({ length: Math.ceil(ids.length / RUNS_PER_READ) }, (_, index) =>
      ids.slice(index * RUNS_PER_READ, (index + 1) * RUNS_PER_READ),
    );
  }, [rows]);
  const pages = useQueries({
    queries: reads.map((ids) => ({
      queryKey: [...answersKey(workspaceId), ids],
      queryFn: async ({ signal }: { signal: AbortSignal }): Promise<Feedback[]> => {
        const page = await inWorkspace(workspaceId).get("/feedback", {
          query: { run_id: ids, key: [VERDICT_KEY], limit: ENTRIES },
          signal,
        });
        return page.items;
      },
      refetchInterval: live ? LIVE_MS : (false as const),
      retry: false,
    })),
    combine: (results) => results.flatMap((result) => result.data ?? []),
  });
  return useMemo(() => answerWords(pages), [pages]);
}
