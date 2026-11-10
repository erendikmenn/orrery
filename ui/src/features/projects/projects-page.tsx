import { useIsMutating } from "@tanstack/react-query";
import { Link, useNavigate, useParams, useSearch } from "@tanstack/react-router";
import { createContext, useCallback, useContext, useMemo, useRef, useState } from "react";

import { Button } from "../../design/button.tsx";
import { DataTable, type DataColumn, ROW_LINK } from "../../design/data-table.tsx";
import { MISSING } from "../../design/format.ts";
import { PageHeader } from "../../design/page-header.tsx";
import { SearchBox } from "../../design/search-box.tsx";
import { StaleNote, StateView } from "../../design/state-view.tsx";
import { MonoValue, TimeAgo } from "../../design/values.tsx";
import { CreatePanel, DeletePanel, EditPanel } from "./project-panels.tsx";
import { type Project, projectWriteKey, useProjects } from "./use-projects.ts";

const FROM = "/w/$workspaceId/projects";

/** Name, description, last run, created, then Edit and Delete: docs/ui.md section 7.2. */
const GRID = "minmax(180px, 2fr) minmax(160px, 3fr) 100px 100px 134px";
const MIN_WIDTH = 760;

type PanelOf = { kind: "create" } | { kind: "edit" | "delete"; project: Project };
/** `from` is the control that opened the panel, where Cancel returns the focus. */
type Panel = PanelOf & { from: HTMLElement };

type OpenPanel = (panel: Panel) => void;

/** When the rows were read. As on Traces, it does not go through the columns. */
const ReadAt = createContext(0);

/** Whether a write is under way. A sent write cannot be called back, so its panel stays. */
const Writing = createContext(false);

function When({ value }: { value: string | null | undefined }) {
  return (
    <span className="text-muted">
      <TimeAgo value={value} now={useContext(ReadAt)} />
    </span>
  );
}

function RowActions({ project, open }: { project: Project; open: OpenPanel }) {
  const writing = useContext(Writing);
  return (
    <>
      <Button
        className="align-top"
        waiting={writing}
        onClick={(event) => open({ kind: "edit", project, from: event.currentTarget })}
      >
        Edit<span className="sr-only"> {project.name}</span>
      </Button>
      <Button
        className="align-top"
        waiting={writing}
        onClick={(event) => open({ kind: "delete", project, from: event.currentTarget })}
      >
        Delete<span className="sr-only"> {project.name}</span>
      </Button>
    </>
  );
}

function columnsFor(workspaceId: string, open: OpenPanel): DataColumn<Project>[] {
  return [
    {
      id: "name",
      header: "Name",
      opensRow: true,
      cell: (project) => (
        <Link
          to="/w/$workspaceId/p/$projectId/traces"
          params={{ workspaceId, projectId: project.id }}
          title={project.name}
          className={ROW_LINK}
        >
          {project.name}
        </Link>
      ),
    },
    {
      id: "description",
      header: "Description",
      cell: (project) =>
        project.description ? (
          <span title={project.description} className="text-muted">
            {project.description}
          </span>
        ) : (
          <span className="text-muted">{MISSING}</span>
        ),
    },
    {
      id: "last-run",
      header: "Last run",
      cell: (project) => <When value={project.last_run_start_time} />,
    },
    {
      id: "created",
      header: "Created",
      cell: (project) => <When value={project.created_at} />,
    },
    {
      id: "actions",
      header: "Actions",
      cell: (project) => <RowActions project={project} open={open} />,
    },
  ];
}

const getRowId = (project: Project) => project.id;

function ProjectsView({ workspaceId }: { workspaceId: string }) {
  const { q } = useSearch({ from: FROM });
  const navigate = useNavigate({ from: FROM });
  const [panel, setPanel] = useState<Panel | null>(null);
  const newButton = useRef<HTMLButtonElement>(null);
  const { projects, rows, readAt } = useProjects(workspaceId, q);
  const writing = useIsMutating({ mutationKey: projectWriteKey(workspaceId) }) > 0;

  const onSearch = useCallback(
    (text: string | undefined) =>
      void navigate({ search: (current) => ({ ...current, q: text }), replace: true }),
    [navigate],
  );

  const columns = useMemo(() => columnsFor(workspaceId, setPanel), [workspaceId]);

  // These controls go away once pressed, and the keyboard's place must not go with them.
  const cancel = () => {
    const place = panel?.from;
    setPanel(null);
    if (place?.isConnected) {
      place.focus();
    } else {
      newButton.current?.focus();
    }
  };
  const done = () => {
    setPanel(null);
    newButton.current?.focus();
  };
  const clearSearch = () => {
    void navigate({ search: (current) => ({ ...current, q: undefined }), replace: true });
    newButton.current?.focus();
  };

  const hasRows = rows.length > 0;
  const hasCount = hasRows || projects.isSuccess;
  const creating = panel?.kind === "create";

  return (
    <>
      <PageHeader title="Projects">
        <SearchBox label="Search projects" value={q} onSearch={onSearch} />
      </PageHeader>
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1 px-5 pt-3 text-muted">
        {/* Always there: a live region only speaks when text changes inside it. */}
        <output className="empty:-mr-3">
          {hasCount ? (
            <>
              <MonoValue>{rows.length.toLocaleString("en-US")}</MonoValue> loaded
              {projects.hasNextPage ? ", more to load" : ""}
            </>
          ) : null}
        </output>
        <Button
          strong
          ref={newButton}
          waiting={writing}
          aria-expanded={creating}
          onClick={(event) =>
            creating ? setPanel(null) : setPanel({ kind: "create", from: event.currentTarget })
          }
        >
          New project
        </Button>
      </div>
      {panel?.kind === "create" ? (
        <CreatePanel workspaceId={workspaceId} onDone={done} onCancel={cancel} />
      ) : panel?.kind === "edit" ? (
        <EditPanel
          key={panel.project.id}
          workspaceId={workspaceId}
          project={panel.project}
          onDone={done}
          onCancel={cancel}
        />
      ) : panel?.kind === "delete" ? (
        <DeletePanel
          key={panel.project.id}
          workspaceId={workspaceId}
          project={panel.project}
          onDone={done}
          onCancel={cancel}
        />
      ) : null}
      {projects.isError && hasRows ? (
        <div className="pt-2">
          <StaleNote
            error={projects.error}
            onRetry={() =>
              projects.isFetchNextPageError ? projects.fetchNextPage() : projects.refetch()
            }
          />
        </div>
      ) : null}
      {hasRows ? (
        <ReadAt value={readAt}>
          <Writing value={writing}>
            <DataTable
              label="Projects"
              columns={columns}
              data={rows}
              getRowId={getRowId}
              template={GRID}
              minWidth={MIN_WIDTH}
              hasMore={projects.hasNextPage}
              loadingMore={projects.isFetchingNextPage}
              onLoadMore={projects.isFetchNextPageError ? undefined : projects.fetchNextPage}
              listKey={`${workspaceId}:${q ?? ""}`}
            />
          </Writing>
        </ReadAt>
      ) : projects.isPending || projects.isPlaceholderData ? (
        <StateView kind="loading" />
      ) : projects.isError ? (
        <StateView kind="error" error={projects.error} onRetry={() => projects.refetch()} />
      ) : q !== undefined ? (
        <StateView kind="empty" title="No project matches this search">
          <Button strong onClick={clearSearch} className="-ml-2.5">
            Clear filters
          </Button>
        </StateView>
      ) : (
        <StateView kind="empty" title="This workspace has no tracing project yet">
          Create one with New project, or send a trace and name its project.
        </StateView>
      )}
    </>
  );
}

/** One view per workspace: nothing of another workspace may stay on screen. */
export function ProjectsPage() {
  const { workspaceId } = useParams({ from: FROM });
  return <ProjectsView key={workspaceId} workspaceId={workspaceId} />;
}
