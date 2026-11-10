import {
  type InfiniteData,
  type QueryClient,
  useInfiniteQuery,
  useQuery,
} from "@tanstack/react-query";
import { useMemo, useState } from "react";

import { inWorkspace } from "../../api/client.ts";
import { exactMember, parseExact } from "../../api/json-text.ts";
import { workspaceKey } from "../../api/query-client.ts";
import type { components } from "../../api/schema.gen.ts";
import { type DatasetSearch, type VersionPin, pinOf } from "./search.ts";

type Schemas = components["schemas"];
export type Dataset = Schemas["Dataset"];
export type Example = Schemas["Example"];
export type DatasetVersion = Schemas["DatasetVersion"];
export type Experiment = Schemas["Experiment"];

export const PAGE_SIZE = 50;

export const datasetKey = (workspaceId: string, datasetId: string) =>
  workspaceKey(workspaceId, "dataset", datasetId);
export const datasetsKey = (workspaceId: string) => workspaceKey(workspaceId, "datasets");
const examplesKey = (workspaceId: string, datasetId: string) =>
  workspaceKey(workspaceId, "examples", datasetId);
const versionsKey = (workspaceId: string, datasetId: string) =>
  workspaceKey(workspaceId, "versions", datasetId);

/** Only the first page stays, and it is read again: a write moves what the others held. */
function backToFirstPage(data: InfiniteData<unknown> | undefined) {
  return data && { pages: data.pages.slice(0, 1), pageParams: data.pageParams.slice(0, 1) };
}

/** What a write to a dataset changes: everything read about it. */
export function afterDatasetWrite(
  queryClient: QueryClient,
  workspaceId: string,
  datasetId: string,
): void {
  const key = examplesKey(workspaceId, datasetId);
  queryClient.setQueriesData<InfiniteData<unknown>>({ queryKey: key }, backToFirstPage);
  void queryClient.invalidateQueries({ queryKey: key });
  void queryClient.invalidateQueries({ queryKey: versionsKey(workspaceId, datasetId) });
  void queryClient.invalidateQueries({ queryKey: datasetKey(workspaceId, datasetId) });
  void queryClient.invalidateQueries({ queryKey: datasetsKey(workspaceId) });
  void queryClient.invalidateQueries({ queryKey: exampleScope(workspaceId, datasetId) });
}

export function afterTagWrite(
  queryClient: QueryClient,
  workspaceId: string,
  datasetId: string,
): void {
  void queryClient.invalidateQueries({ queryKey: versionsKey(workspaceId, datasetId) });
  void queryClient.invalidateQueries({ queryKey: examplesKey(workspaceId, datasetId) });
}

export function useDatasetList(workspaceId: string, q: string | undefined) {
  const query = useInfiniteQuery({
    queryKey: [...datasetsKey(workspaceId), { q }],
    queryFn: ({ pageParam, signal }) =>
      inWorkspace(workspaceId).get("/datasets", {
        query: { name_contains: q, cursor: pageParam ?? undefined, limit: PAGE_SIZE },
        signal,
      }),
    initialPageParam: null as string | null,
    getNextPageParam: (last) => last.next_cursor ?? undefined,
    placeholderData: (previous, previousQuery) =>
      previousQuery?.queryKey[0] === workspaceId ? previous : undefined,
  });
  const rows = useMemo(() => query.data?.pages.flatMap((page) => page.items) ?? [], [query.data]);
  return { datasets: query, rows };
}

export function useDataset(workspaceId: string, datasetId: string, enabled = true) {
  return useQuery({
    queryKey: datasetKey(workspaceId, datasetId),
    queryFn: async ({ signal }) =>
      parseExact<Dataset>(
        await inWorkspace(workspaceId).getText("/datasets/{dataset_id}", {
          path: { dataset_id: datasetId },
          signal,
        }),
      ),
    enabled,
  });
}

/** An example, and the exact text of what a user can edit in it. */
export type ExampleView = {
  example: Example;
  inputs: string;
  outputs: string | null;
  metadata: string | null;
};

function examplePage(text: string, pinKey: string) {
  const exact = parseExact<Schemas["ExamplePage"]>(text);
  const nodes = exact.root.kind === "object" ? exact.root.members : [];
  const itemsNode = nodes.findLast((member) => member.key === "items")?.value;
  const items: ExampleView[] =
    itemsNode?.kind === "array"
      ? itemsNode.items.flatMap((node, index) => {
          const example = exact.value.items[index];
          return example === undefined
            ? []
            : [
                {
                  example,
                  inputs: exactMember(exact, "inputs", node) ?? "{}",
                  outputs: exactMember(exact, "outputs", node),
                  metadata: exactMember(exact, "metadata", node),
                },
              ];
        })
      : [];
  return { items, version: exact.value.version, next_cursor: exact.value.next_cursor, pinKey };
}

export function useExamples(workspaceId: string, datasetId: string, search: DatasetSearch) {
  const pin = pinOf(search);
  const pinKey = JSON.stringify(pin);
  const split = search.split;
  const queryKey = [...examplesKey(workspaceId, datasetId), { ...pin, split }] as const;
  const [refreshes, setRefreshes] = useState(0);

  const examples = useInfiniteQuery({
    queryKey,
    queryFn: async ({ pageParam, signal }) =>
      examplePage(
        await inWorkspace(workspaceId).getText("/datasets/{dataset_id}/examples", {
          path: { dataset_id: datasetId },
          query: {
            ...pin,
            split,
            cursor: pageParam ?? undefined,
            limit: PAGE_SIZE,
          },
          signal,
        }),
        pinKey,
      ),
    initialPageParam: null as string | null,
    getNextPageParam: (last) => last.next_cursor ?? undefined,
    // Rows stay while a filter or version changes, within this one dataset.
    placeholderData: (previous, previousQuery) =>
      previousQuery?.queryKey[0] === workspaceId && previousQuery.queryKey[2] === datasetId
        ? previous
        : undefined,
  });

  const rows = useMemo(() => {
    const seen = new Set<string>();
    return (examples.data?.pages ?? [])
      .flatMap((page) => page.items)
      .filter(({ example }) => {
        const fresh = !seen.has(example.id);
        seen.add(example.id);
        return fresh;
      });
  }, [examples.data]);

  const pages = examples.data?.pages ?? [];
  // Rows of another pin may stay while this one loads, but they do not say its version.
  const pinRead = pages.at(-1)?.pinKey === pinKey;
  const versions = pinRead ? pages.map((page) => page.version) : [];
  /** The version read: a write committing during a read may be in it. */
  const version = versions.at(-1);
  /** A write landed between two loaded pages of the latest version. */
  const drifted = new Set(versions).size > 1;

  const refresh = () => {
    setRefreshes((count) => count + 1);
    void examples.refetch();
  };

  const listKey = `${JSON.stringify({ ...pin, split })}:${refreshes}`;

  return { examples, rows, version, drifted, listKey, refresh };
}

export function useVersions(workspaceId: string, datasetId: string) {
  const query = useInfiniteQuery({
    queryKey: versionsKey(workspaceId, datasetId),
    queryFn: ({ pageParam, signal }) =>
      inWorkspace(workspaceId).get("/datasets/{dataset_id}/versions", {
        path: { dataset_id: datasetId },
        query: { cursor: pageParam ?? undefined, limit: PAGE_SIZE },
        signal,
      }),
    initialPageParam: null as string | null,
    getNextPageParam: (last) => last.next_cursor ?? undefined,
  });
  const rows = useMemo(() => query.data?.pages.flatMap((page) => page.items) ?? [], [query.data]);
  return { versions: query, rows };
}

export function useDatasetExperiments(workspaceId: string, datasetId: string) {
  const query = useInfiniteQuery({
    queryKey: workspaceKey(workspaceId, "dataset-experiments", datasetId),
    queryFn: ({ pageParam, signal }) =>
      inWorkspace(workspaceId).get("/experiments", {
        query: { dataset_id: datasetId, cursor: pageParam ?? undefined, limit: PAGE_SIZE },
        signal,
      }),
    initialPageParam: null as string | null,
    getNextPageParam: (last) => last.next_cursor ?? undefined,
  });
  const rows = useMemo(() => query.data?.pages.flatMap((page) => page.items) ?? [], [query.data]);
  return { experiments: query, rows };
}

const exampleScope = (workspaceId: string, datasetId: string) =>
  workspaceKey(workspaceId, "example", datasetId);

export const exampleKey = (
  workspaceId: string,
  datasetId: string,
  exampleId: string,
  pin: VersionPin,
) => [...exampleScope(workspaceId, datasetId), exampleId, pin] as const;

export function useExample(
  workspaceId: string,
  datasetId: string,
  exampleId: string,
  pin: VersionPin,
) {
  return useQuery({
    queryKey: exampleKey(workspaceId, datasetId, exampleId, pin),
    queryFn: async ({ signal }) => {
      const exact = parseExact<Example>(
        await inWorkspace(workspaceId).getText("/datasets/{dataset_id}/examples/{example_id}", {
          path: { dataset_id: datasetId, example_id: exampleId },
          query: { ...pin },
          signal,
        }),
      );
      return {
        example: exact.value,
        inputs: exactMember(exact, "inputs") ?? "{}",
        outputs: exactMember(exact, "outputs"),
        metadata: exactMember(exact, "metadata"),
      } satisfies ExampleView;
    },
  });
}
