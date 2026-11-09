import { useInfiniteQuery, useQuery } from "@tanstack/react-query";
import { useMemo } from "react";

import { inWorkspace } from "../../api/client.ts";
import { parseExact } from "../../api/json-text.ts";
import { workspaceKey } from "../../api/query-client.ts";
import type { components } from "../../api/schema.gen.ts";

type Schemas = components["schemas"];
export type Evaluator = Schemas["Evaluator"];
export type EvaluatorRevision = Schemas["EvaluatorRevision"];
export type EvaluatorWrite = Schemas["EvaluatorWrite"];
export type EvaluatorRule = Schemas["EvaluatorRule"];
export type Credential = Schemas["ProviderCredential"];
export type Job = Schemas["Job"];

const PAGE_SIZE = 50;

export const evaluatorsKey = (workspaceId: string) => workspaceKey(workspaceId, "evaluators");
export const evaluatorKey = (workspaceId: string, evaluatorId: string) =>
  workspaceKey(workspaceId, "evaluator", evaluatorId);
/** Every evaluator's rule list, for what changes a rule. */
export const evaluatorRulesKey = (workspaceId: string) =>
  workspaceKey(workspaceId, "evaluator-rules");
const rulesKey = (workspaceId: string, evaluatorId: string) =>
  [...evaluatorRulesKey(workspaceId), evaluatorId] as const;

export function useEvaluatorList(workspaceId: string) {
  const query = useInfiniteQuery({
    queryKey: evaluatorsKey(workspaceId),
    queryFn: ({ pageParam, signal }) =>
      inWorkspace(workspaceId).get("/evaluators", {
        query: { cursor: pageParam ?? undefined, limit: PAGE_SIZE },
        signal,
      }),
    initialPageParam: null as string | null,
    getNextPageParam: (last) => last.next_cursor ?? undefined,
  });
  const rows = useMemo(() => query.data?.pages.flatMap((page) => page.items) ?? [], [query.data]);
  return { evaluators: query, rows };
}

/** The evaluator, and the exact text of its config, whose numbers and key order matter. */
export function useEvaluator(workspaceId: string, evaluatorId: string) {
  return useQuery({
    queryKey: evaluatorKey(workspaceId, evaluatorId),
    queryFn: async ({ signal }) =>
      parseExact<Evaluator>(
        await inWorkspace(workspaceId).getText("/evaluators/{evaluator_id}", {
          path: { evaluator_id: evaluatorId },
          signal,
        }),
      ),
  });
}

/** One earlier definition, read on demand. A revision never changes. */
export function useEvaluatorRevision(
  workspaceId: string,
  evaluatorId: string,
  revision: number | undefined,
) {
  return useQuery({
    queryKey: [...evaluatorKey(workspaceId, evaluatorId), "revision", revision] as const,
    queryFn: async ({ signal }) =>
      parseExact<EvaluatorRevision>(
        await inWorkspace(workspaceId).getText("/evaluators/{evaluator_id}/revisions/{revision}", {
          path: { evaluator_id: evaluatorId, revision: revision as number },
          signal,
        }),
      ),
    enabled: revision !== undefined,
    staleTime: Number.POSITIVE_INFINITY,
  });
}

/** The credentials a judge can use, under the key the settings screen uses for the same read. */
export function useCredentials(workspaceId: string, options: { enabled?: boolean } = {}) {
  return useQuery({
    queryKey: workspaceKey(workspaceId, "provider-credentials"),
    queryFn: ({ signal }) => inWorkspace(workspaceId).get("/provider-credentials", { signal }),
    enabled: options.enabled ?? true,
  });
}

export function useEvaluatorRules(workspaceId: string, evaluatorId: string) {
  const query = useInfiniteQuery({
    queryKey: rulesKey(workspaceId, evaluatorId),
    queryFn: ({ pageParam, signal }) =>
      inWorkspace(workspaceId).get("/evaluator-rules", {
        query: { evaluator_id: evaluatorId, cursor: pageParam ?? undefined, limit: PAGE_SIZE },
        signal,
      }),
    initialPageParam: null as string | null,
    getNextPageParam: (last) => last.next_cursor ?? undefined,
  });
  const rows = useMemo(() => query.data?.pages.flatMap((page) => page.items) ?? [], [query.data]);
  return { rules: query, rows };
}
