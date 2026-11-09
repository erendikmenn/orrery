import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link, useNavigate, useParams } from "@tanstack/react-router";
import { type FormEvent, useMemo, useRef, useState } from "react";

import { clearApiKey, storedApiKey } from "../../api/auth.ts";
import { unscoped } from "../../api/client.ts";
import { ApiError } from "../../api/errors.ts";
import { workspaceKey } from "../../api/query-client.ts";
import { Button } from "../../design/button.tsx";
import { DataTable, type DataColumn, ROW_LINK } from "../../design/data-table.tsx";
import { FormFailure, TextField, fieldError } from "../../design/field.tsx";
import { ThemeControl } from "../../design/theme-control.tsx";
import { StaleNote, StateView } from "../../design/state-view.tsx";
import { TimeAgo } from "../../design/values.tsx";
import { resetSession, type Workspace, useWorkspaces, workspacesQuery } from "../shell/session.ts";
import { SettingsFrame } from "./frame.tsx";

const WORKSPACES_GRID = "minmax(160px, 2fr) 110px";
const WORKSPACES_MIN_WIDTH = 306;

const SECTION_HEAD = "text-label font-medium text-muted";

function RenameForm({ workspace }: { workspace: Workspace }) {
  const queryClient = useQueryClient();
  const [name, setName] = useState(workspace.name);
  const [saved, setSaved] = useState(false);

  const saveButton = useRef<HTMLButtonElement>(null);
  const rename = useMutation({
    mutationFn: (next: string) =>
      unscoped().patch("/workspaces/{workspace_id}", {
        path: { workspace_id: workspace.id },
        body: { name: next },
      }),
    onSuccess: (updated) => {
      queryClient.setQueryData(workspaceKey(workspace.id, "workspace"), updated);
      setSaved(true);
      void queryClient.invalidateQueries({ queryKey: workspacesQuery().queryKey });
    },
    onError: (error) => {
      setSaved(false);
      if (error instanceof ApiError && error.status === 409) {
        void queryClient.invalidateQueries({ queryKey: workspaceKey(workspace.id, "workspace") });
      }
    },
  });

  const submit = (event: FormEvent) => {
    event.preventDefault();
    if (!rename.isPending) {
      rename.mutate(name.trim());
    }
  };

  return (
    <form onSubmit={submit} className="flex flex-col gap-3">
      <div className="flex flex-wrap items-end gap-3">
        <TextField
          label="Workspace name"
          required
          value={name}
          onChange={(event) => {
            setName(event.target.value);
            setSaved(false);
          }}
          error={fieldError(rename.error, "name")}
          className="min-w-0 flex-[1_1_240px]"
        />
        <Button ref={saveButton} type="submit" strong aria-disabled={rename.isPending}>
          {rename.isPending ? "Saving ..." : "Save name"}
        </Button>
      </div>
      <FormFailure
        error={rename.error}
        fields={["name"]}
        onRetry={() => rename.mutate(name.trim())}
        focusOnRetry={saveButton}
      />
      <output className="text-muted">{saved ? "Name saved." : null}</output>
    </form>
  );
}

function WorkspaceSection({ workspaceId }: { workspaceId: string }) {
  const workspace = useQuery({
    queryKey: workspaceKey(workspaceId, "workspace"),
    queryFn: () =>
      unscoped().get("/workspaces/{workspace_id}", { path: { workspace_id: workspaceId } }),
  });

  return (
    <section aria-labelledby="settings-workspace" className="flex flex-col gap-3 px-5">
      <h2 id="settings-workspace" className={SECTION_HEAD}>
        This workspace
      </h2>
      {workspace.isPending ? <StateView kind="loading" /> : null}
      {workspace.isError && workspace.data === undefined ? (
        <StateView kind="error" error={workspace.error} onRetry={() => void workspace.refetch()} />
      ) : null}
      {workspace.isError && workspace.data !== undefined ? (
        <StaleNote error={workspace.error} onRetry={() => void workspace.refetch()} />
      ) : null}
      {workspace.data ? <RenameForm key={workspace.data.id} workspace={workspace.data} /> : null}
    </section>
  );
}

function CreateWorkspaceForm() {
  const queryClient = useQueryClient();
  const [name, setName] = useState("");
  const [created, setCreated] = useState<string | null>(null);

  const createButton = useRef<HTMLButtonElement>(null);
  const create = useMutation({
    mutationFn: (next: string) => unscoped().post("/workspaces", { body: { name: next } }),
    onSuccess: (workspace) => {
      setCreated(workspace.name);
      setName("");
      void queryClient.invalidateQueries({ queryKey: workspacesQuery().queryKey });
    },
    onError: (error) => {
      setCreated(null);
      if (error instanceof ApiError && error.status === 409) {
        void queryClient.invalidateQueries({ queryKey: workspacesQuery().queryKey });
      }
    },
  });

  const submit = (event: FormEvent) => {
    event.preventDefault();
    if (!create.isPending) {
      create.mutate(name.trim());
    }
  };

  return (
    <form onSubmit={submit} className="flex flex-col gap-3">
      <div className="flex flex-wrap items-end gap-3">
        <TextField
          label="New workspace name"
          required
          value={name}
          onChange={(event) => setName(event.target.value)}
          error={fieldError(create.error, "name")}
          className="min-w-0 flex-[1_1_240px]"
        />
        <Button ref={createButton} type="submit" strong aria-disabled={create.isPending}>
          {create.isPending ? "Creating ..." : "Create workspace"}
        </Button>
      </div>
      <FormFailure
        error={create.error}
        fields={["name"]}
        onRetry={() => create.mutate(name.trim())}
        focusOnRetry={createButton}
      />
      <output className="wrap-anywhere text-muted">
        {created === null ? null : `Workspace ${created} created.`}
      </output>
    </form>
  );
}

function workspaceColumns(currentId: string, now: number): DataColumn<Workspace>[] {
  return [
    {
      id: "name",
      header: "Name",
      opensRow: true,
      cell: (workspace) => (
        <Link
          to="/w/$workspaceId"
          params={{ workspaceId: workspace.id }}
          className={ROW_LINK}
          title={workspace.name}
        >
          {workspace.name}
          {workspace.id === currentId ? (
            <span className="ml-2 font-normal text-muted">current</span>
          ) : null}
        </Link>
      ),
    },
    {
      id: "created",
      header: "Created",
      cell: (workspace) => <TimeAgo value={workspace.created_at} now={now} />,
    },
  ];
}

function WorkspacesSection({ workspaceId }: { workspaceId: string }) {
  const workspaces = useWorkspaces();
  // A key is scoped to one workspace, and only local mode may create one.
  const canCreate = storedApiKey() === null;
  const now = workspaces.dataUpdatedAt;
  const columns = useMemo(() => workspaceColumns(workspaceId, now), [workspaceId, now]);

  return (
    <section aria-labelledby="settings-workspaces" className="flex min-h-72 flex-1 flex-col gap-3">
      <div className="flex flex-col gap-3 px-5">
        <h2 id="settings-workspaces" className={SECTION_HEAD}>
          Workspaces
        </h2>
        {canCreate ? <CreateWorkspaceForm /> : null}
      </div>
      {workspaces.isError ? (
        <StaleNote error={workspaces.error} onRetry={() => void workspaces.refetch()} />
      ) : null}
      {workspaces.data && workspaces.data.items.length > 0 ? (
        <DataTable
          label="Workspaces"
          columns={columns}
          data={workspaces.data.items}
          getRowId={(workspace) => workspace.id}
          template={WORKSPACES_GRID}
          minWidth={WORKSPACES_MIN_WIDTH}
          selectedRowId={workspaceId}
        />
      ) : null}
    </section>
  );
}

function Session() {
  const navigate = useNavigate();
  const queryClient = useQueryClient();

  const signOut = () => {
    clearApiKey();
    resetSession(queryClient);
    void navigate({ to: "/sign-in" });
  };

  return (
    <div className="flex flex-col items-start gap-4 px-5">
      <ThemeControl />
      {storedApiKey() !== null ? <Button onClick={signOut}>Sign out</Button> : null}
    </div>
  );
}

/** The workspace's name, the theme, and the other workspaces of this organization. */
export function GeneralSettingsPage() {
  const { workspaceId } = useParams({ from: "/w/$workspaceId/settings/general" });
  return (
    <SettingsFrame title="Settings">
      <div className="flex flex-1 flex-col gap-6 pt-4">
        <WorkspaceSection workspaceId={workspaceId} />
        <Session />
        <WorkspacesSection workspaceId={workspaceId} />
      </div>
    </SettingsFrame>
  );
}
