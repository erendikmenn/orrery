import { type QueryClient, queryOptions, useQuery } from "@tanstack/react-query";
import { useParams } from "@tanstack/react-router";

import { clearApiKey, storedApiKey } from "../../api/auth.ts";
import { inWorkspace, unscoped } from "../../api/client.ts";
import { ApiError } from "../../api/errors.ts";
import { workspaceKey } from "../../api/query-client.ts";
import type { components } from "../../api/schema.gen.ts";
import { lastProject } from "./last-used.ts";

export type Workspace = components["schemas"]["Workspace"];
export type Project = components["schemas"]["Project"];

/**
 * The first call of the app, which also tells how to authenticate: docs/ui.md section
 * 4.2. A refused stored key is cleared and the call tried once without it, because
 * local mode still checks keys it is given.
 */
async function startSession() {
  try {
    return await unscoped().get("/workspaces");
  } catch (error) {
    if (error instanceof ApiError && error.status === 401 && storedApiKey() !== null) {
      clearApiKey();
      return unscoped().get("/workspaces");
    }
    throw error;
  }
}

export const workspacesQuery = () =>
  queryOptions({ queryKey: ["workspaces"], queryFn: startSession });

export function useWorkspaces() {
  return useQuery(workspacesQuery());
}

/** Forgets everything that was read with the previous key. */
export function resetSession(queryClient: QueryClient): void {
  queryClient.clear();
}

/** The project every workspace is created with, else the first one listed. */
async function defaultProject(workspaceId: string): Promise<Project | null> {
  const client = inWorkspace(workspaceId);
  const named = await client.get("/projects", {
    query: { kind: "tracing", name_contains: "default", limit: 50 },
  });
  const project = named.items.find((item) => item.name === "default");
  if (project) {
    return project;
  }
  const first = await client.get("/projects", { query: { kind: "tracing", limit: 1 } });
  return first.items[0] ?? null;
}

async function resolveProject(workspaceId: string, wanted: string | null) {
  if (wanted !== null) {
    try {
      return await inWorkspace(workspaceId).get("/projects/{project_id}", {
        path: { project_id: wanted },
      });
    } catch (error) {
      // A stored project that no longer exists falls back to the default.
      if (!(error instanceof ApiError && error.status === 404)) {
        throw error;
      }
    }
  }
  return defaultProject(workspaceId);
}

/** The project of the URL, else the last one used here, else the default. */
export function useCurrentProject(workspaceId: string) {
  const { projectId } = useParams({ strict: false });
  const wanted = projectId ?? lastProject(workspaceId);
  return useQuery({
    queryKey: workspaceKey(workspaceId, "current-project", wanted),
    queryFn: () => resolveProject(workspaceId, wanted),
  });
}
