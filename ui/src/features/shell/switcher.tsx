import { useInfiniteQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { useState } from "react";

import { inWorkspace } from "../../api/client.ts";
import { workspaceKey } from "../../api/query-client.ts";
import { Button } from "../../design/button.tsx";
import { StateView } from "../../design/state-view.tsx";
import { useDebounced } from "../../design/use-debounced.ts";
import type { Project, Workspace } from "./session.ts";

const PAGE_SIZE = 20;
const PICK = "flex min-h-11 items-center rounded-md px-2.5 hover:bg-hover";

function ProjectList({ workspaceId, onPicked }: { workspaceId: string; onPicked: () => void }) {
  const [text, setText] = useState("");
  const search = useDebounced(text.trim(), 200);
  const projects = useInfiniteQuery({
    queryKey: workspaceKey(workspaceId, "projects", "switcher", search),
    queryFn: ({ pageParam, signal }) =>
      inWorkspace(workspaceId).get("/projects", {
        query: {
          kind: "tracing",
          name_contains: search || undefined,
          cursor: pageParam ?? undefined,
          limit: PAGE_SIZE,
        },
        signal,
      }),
    initialPageParam: null as string | null,
    getNextPageParam: (page) => page.next_cursor,
  });
  const items = projects.data?.pages.flatMap((page) => page.items) ?? [];

  return (
    <div className="flex flex-col gap-1">
      <label className="flex flex-col gap-1 text-label text-muted">
        <span className="px-2.5">Find a project</span>
        <input
          type="search"
          value={text}
          onChange={(event) => setText(event.target.value)}
          className="h-11 rounded-md border border-muted bg-panel px-3 text-body text-ink"
        />
      </label>
      {projects.isError ? (
        <StateView kind="error" error={projects.error} onRetry={() => projects.refetch()} />
      ) : null}
      {projects.isSuccess && items.length === 0 ? (
        <p className="p-2.5 text-muted">No project matches.</p>
      ) : null}
      <ul className="flex flex-col">
        {items.map((project) => (
          <li key={project.id}>
            <Link
              to="/w/$workspaceId/p/$projectId/traces"
              params={{ workspaceId, projectId: project.id }}
              onClick={onPicked}
              title={project.name}
              className={PICK}
            >
              <span className="truncate">{project.name}</span>
            </Link>
          </li>
        ))}
      </ul>
      {projects.hasNextPage ? (
        <Button onClick={() => projects.fetchNextPage()}>More projects</Button>
      ) : null}
      <Link
        to="/w/$workspaceId/projects"
        params={{ workspaceId }}
        onClick={onPicked}
        className="flex min-h-11 items-center rounded-md px-2.5 text-muted hover:bg-hover"
      >
        All projects
      </Link>
    </div>
  );
}

type SwitcherProps = {
  workspaces: Workspace[];
  workspace: Workspace;
  project: Project | null | undefined;
  onPicked: () => void;
};

/** The workspace and project names, which open the way to change them. */
export function Switcher({ workspaces, workspace, project, onPicked }: SwitcherProps) {
  const [open, setOpen] = useState(false);
  const close = () => {
    setOpen(false);
    onPicked();
  };

  return (
    <div className="mt-auto flex flex-col gap-2 pt-4">
      {open ? (
        <div className="flex flex-col gap-2">
          {workspaces.length > 1 ? (
            <div className="flex flex-col gap-1">
              <span id="switcher-workspaces" className="px-2.5 text-label text-muted">
                Workspace
              </span>
              <ul aria-labelledby="switcher-workspaces" className="flex flex-col">
                {workspaces.map((item) => (
                  <li key={item.id}>
                    <Link
                      to="/w/$workspaceId"
                      params={{ workspaceId: item.id }}
                      onClick={close}
                      title={item.name}
                      className={`${PICK} data-[status=active]:font-medium`}
                    >
                      <span className="truncate">{item.name}</span>
                    </Link>
                  </li>
                ))}
              </ul>
            </div>
          ) : null}
          <ProjectList workspaceId={workspace.id} onPicked={close} />
        </div>
      ) : null}
      <button
        type="button"
        aria-expanded={open}
        aria-label={`Switch workspace or project. Now ${workspace.name}, ${project?.name ?? "no project"}`}
        onClick={() => setOpen(!open)}
        className="min-h-11 rounded-md px-2.5 py-1 text-left text-label text-muted hover:bg-hover"
      >
        <span className="block truncate">{workspace.name}</span>
        <span className="block truncate">{project?.name ?? "No project"}</span>
      </button>
    </div>
  );
}
