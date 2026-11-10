import { type InfiniteData, useInfiniteQuery, useQuery } from "@tanstack/react-query";
import { useMemo } from "react";

import { inWorkspace } from "../../api/client.ts";
import { describeError } from "../../api/errors.ts";
import { parseExact } from "../../api/json-text.ts";
import { workspaceKey } from "../../api/query-client.ts";
import type { components } from "../../api/schema.gen.ts";

type Schemas = components["schemas"];
export type Rule = Schemas["EvaluatorRule"];
export type RuleWrite = Schemas["EvaluatorRuleWrite"];
export type RuleStats = Schemas["EvaluatorRuleStats"];
export type RuleBackfill = Schemas["RuleBackfill"];
export type RuleTargetKind = Schemas["RuleTargetKind"];

const PAGE_SIZE = 50;
const POLL_MS = 5000;

export const rulesKey = (workspaceId: string) => workspaceKey(workspaceId, "rules");
export const ruleKey = (workspaceId: string, ruleId: string) =>
  workspaceKey(workspaceId, "rule", ruleId);

export function useRuleList(workspaceId: string) {
  const query = useInfiniteQuery({
    queryKey: rulesKey(workspaceId),
    queryFn: ({ pageParam, signal }) =>
      inWorkspace(workspaceId).get("/evaluator-rules", {
        query: { cursor: pageParam ?? undefined, limit: PAGE_SIZE },
        signal,
      }),
    initialPageParam: null as string | null,
    getNextPageParam: (last) => last.next_cursor ?? undefined,
  });
  const rows = useMemo(() => query.data?.pages.flatMap((page) => page.items) ?? [], [query.data]);
  return { rules: query, rows };
}

/** The rule, and the exact text of its filter, whose numbers and key order matter. */
export function useRule(workspaceId: string, ruleId: string) {
  return useQuery({
    queryKey: ruleKey(workspaceId, ruleId),
    queryFn: async ({ signal }) =>
      parseExact<Rule>(
        await inWorkspace(workspaceId).getText("/evaluator-rules/{rule_id}", {
          path: { rule_id: ruleId },
          signal,
        }),
      ),
  });
}

/**
 * Docs/ui.md section 4.6: every 5 s while a backfill runs or jobs are queued. A failure
 * that retrying cannot help, such as a rule deleted elsewhere, ends the polling.
 */
export function statsPollInterval(
  stats: RuleStats | undefined,
  error: unknown = null,
): number | false {
  if (stats === undefined || (error !== null && !describeError(error).canRetry)) {
    return false;
  }
  const working =
    stats.backfill?.status === "running" || stats.jobs.queued > 0 || stats.queued_backfill_jobs > 0;
  return working ? POLL_MS : false;
}

export function useRuleStats(workspaceId: string, ruleId: string) {
  return useQuery({
    queryKey: [...ruleKey(workspaceId, ruleId), "stats"] as const,
    queryFn: ({ signal }) =>
      inWorkspace(workspaceId).get("/evaluator-rules/{rule_id}/stats", {
        path: { rule_id: ruleId },
        signal,
      }),
    refetchInterval: (query) => statsPollInterval(query.state.data, query.state.error),
  });
}

export type Option = { id: string; name: string };
type OptionPage = { items: Option[]; next_cursor?: string | null };

/** What a picker needs of a list: its options so far and how to read more. */
export type OptionList = ReturnType<typeof useOptionList>;

function useOptionList(
  key: readonly unknown[],
  readPage: (cursor: string | undefined, signal: AbortSignal) => Promise<OptionPage>,
  enabled: boolean,
) {
  const query = useInfiniteQuery<
    OptionPage,
    Error,
    InfiniteData<OptionPage, string | null>,
    readonly unknown[],
    string | null
  >({
    queryKey: key,
    queryFn: ({ pageParam, signal }) => readPage(pageParam ?? undefined, signal),
    initialPageParam: null,
    getNextPageParam: (last) => last.next_cursor ?? undefined,
    enabled,
  });
  const options = useMemo(
    () => query.data?.pages.flatMap((page) => page.items) ?? [],
    [query.data],
  );
  return { query, options };
}

export function useEvaluatorOptions(workspaceId: string) {
  return useOptionList(
    workspaceKey(workspaceId, "rule-options", "evaluators"),
    (cursor, signal) =>
      inWorkspace(workspaceId).get("/evaluators", {
        query: { cursor, limit: PAGE_SIZE },
        signal,
      }),
    true,
  );
}

export function useProjectOptions(workspaceId: string, enabled: boolean) {
  return useOptionList(
    workspaceKey(workspaceId, "rule-options", "projects"),
    (cursor, signal) =>
      inWorkspace(workspaceId).get("/projects", {
        query: { kind: "tracing", cursor, limit: PAGE_SIZE },
        signal,
      }),
    enabled,
  );
}

export const datasetOptionsKey = (workspaceId: string) =>
  workspaceKey(workspaceId, "rule-options", "datasets");

export function useDatasetOptions(workspaceId: string, enabled: boolean) {
  return useOptionList(
    datasetOptionsKey(workspaceId),
    (cursor, signal) =>
      inWorkspace(workspaceId).get("/datasets", {
        query: { cursor, limit: PAGE_SIZE },
        signal,
      }),
    enabled,
  );
}

export function useQueueOptions(workspaceId: string, enabled: boolean) {
  return useOptionList(
    workspaceKey(workspaceId, "rule-options", "queues"),
    (cursor, signal) =>
      inWorkspace(workspaceId).get("/annotation-queues", {
        query: { cursor, limit: PAGE_SIZE },
        signal,
      }),
    enabled,
  );
}

export function useExperimentOptions(workspaceId: string, enabled: boolean) {
  return useOptionList(
    workspaceKey(workspaceId, "rule-options", "experiments"),
    (cursor, signal) =>
      inWorkspace(workspaceId).get("/experiments", {
        query: { cursor, limit: PAGE_SIZE },
        signal,
      }),
    enabled,
  );
}

/** The name of what a rule points at: a project or experiment (a project too), or a dataset. */
export function useTarget(workspaceId: string, rule: Rule | undefined) {
  const isDataset = rule?.target_kind === "dataset";
  const id = (isDataset ? rule.dataset_id : rule?.project_id) ?? null;
  return useQuery({
    queryKey: workspaceKey(workspaceId, "rule-target", isDataset, id),
    queryFn: async ({ signal }): Promise<Option> =>
      isDataset
        ? inWorkspace(workspaceId).get("/datasets/{dataset_id}", {
            path: { dataset_id: id as string },
            signal,
          })
        : inWorkspace(workspaceId).get("/projects/{project_id}", {
            path: { project_id: id as string },
            signal,
          }),
    enabled: id !== null,
  });
}
