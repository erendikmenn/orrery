import { type QueryClient, useInfiniteQuery, useQuery } from "@tanstack/react-query";
import { useMemo } from "react";

import { inWorkspace } from "../../api/client.ts";
import { workspaceKey } from "../../api/query-client.ts";
import type { components } from "../../api/schema.gen.ts";
import { text } from "../traces/search.ts";
import { projectKey } from "../traces/use-runs.ts";

export type Project = components["schemas"]["Project"];

const PAGE_SIZE = 50;

export type ProjectsSearch = { q?: string };

/** The router keeps a raw param the validator leaves out, so a dropped `q` is set to undefined. */
export function parseProjectsSearch(search: Record<string, unknown>): ProjectsSearch {
  return { q: text(search.q) };
}

export function useProjects(workspaceId: string, q: string | undefined) {
  const projects = useInfiniteQuery({
    queryKey: workspaceKey(workspaceId, "projects", "list", q ?? null),
    queryFn: async ({ pageParam, signal }) => {
      const page = await inWorkspace(workspaceId).get("/projects", {
        query: {
          kind: "tracing",
          name_contains: q,
          cursor: pageParam ?? undefined,
          limit: PAGE_SIZE,
        },
        signal,
      });
      return { ...page, readAt: Date.now() };
    },
    initialPageParam: null as string | null,
    getNextPageParam: (page) => page.next_cursor,
    // The rows stay while the search changes. Another workspace's rows are not this one's.
    placeholderData: (previous, previousQuery) =>
      previousQuery?.queryKey[0] === workspaceId ? previous : undefined,
  });

  const rows = useMemo(
    () => projects.data?.pages.flatMap((page) => page.items) ?? [],
    [projects.data],
  );
  const readAt = projects.data?.pages.at(-1)?.readAt ?? 0;

  return { projects, rows, readAt };
}

/** The current state of one project, read when it is opened for editing. */
export function useProject(workspaceId: string, projectId: string) {
  return useQuery({
    queryKey: projectKey(workspaceId, projectId),
    queryFn: ({ signal }) =>
      inWorkspace(workspaceId).get("/projects/{project_id}", {
        path: { project_id: projectId },
        signal,
      }),
    refetchOnMount: "always",
  });
}

/** Every write of this screen carries this key, so the page can tell one is under way. */
export const projectWriteKey = (workspaceId: string) =>
  workspaceKey(workspaceId, "projects", "write");

/**
 * After any write, success or not (a name may be taken, a project may be gone), every
 * list that shows projects reads again: this page, the switcher and the sidebar.
 */
export function refreshProjects(queryClient: QueryClient, workspaceId: string): void {
  for (const prefix of ["projects", "project", "current-project"]) {
    void queryClient.invalidateQueries({ queryKey: workspaceKey(workspaceId, prefix) });
  }
}
