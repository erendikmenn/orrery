import { useInfiniteQuery, useQuery } from "@tanstack/react-query";
import { useMemo } from "react";

import { inWorkspace } from "../../api/client.ts";
import { workspaceKey } from "../../api/query-client.ts";
import type { components } from "../../api/schema.gen.ts";

type Schemas = components["schemas"];
export type Evaluator = Schemas["Evaluator"];
export type EvaluatorWrite = Schemas["EvaluatorWrite"];
export type Credential = Schemas["ProviderCredential"];
export type Job = Schemas["Job"];

const PAGE_SIZE = 50;

export const evaluatorsKey = (workspaceId: string) => workspaceKey(workspaceId, "evaluators");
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

/** The credentials a judge can use, under the key the settings screen uses for the same read. */
export function useCredentials(workspaceId: string, options: { enabled?: boolean } = {}) {
  return useQuery({
    queryKey: workspaceKey(workspaceId, "provider-credentials"),
    queryFn: ({ signal }) => inWorkspace(workspaceId).get("/provider-credentials", { signal }),
    enabled: options.enabled ?? true,
  });
}
