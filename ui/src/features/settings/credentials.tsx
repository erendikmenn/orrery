import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link, useParams } from "@tanstack/react-router";
import { useCallback, useMemo, useRef, useState } from "react";

import { inWorkspace } from "../../api/client.ts";
import { ApiError } from "../../api/errors.ts";
import { Button, STANDALONE_LINK } from "../../design/button.tsx";
import { DataTable, type DataColumn } from "../../design/data-table.tsx";
import { ConfirmDialog } from "../../design/dialog.tsx";
import { MISSING, formatTokens } from "../../design/format.ts";
import { StaleNote, StateView } from "../../design/state-view.tsx";
import { MonoValue, TimeAgo } from "../../design/values.tsx";
import {
  type Credential,
  CredentialDialog,
  type SaveOutcome,
  credentialsKey,
} from "./credential-form.tsx";
import { TestCredentialDialog } from "./credential-test.tsx";
import { SettingsFrame } from "./frame.tsx";

// A table's minimum width is its tracks, the 12 px gaps and 24 px of row padding.
const GRID = "minmax(140px, 2fr) minmax(180px, 2fr) 140px 90px 110px 90px 172px";
const MIN_WIDTH = 1018;

/** A pick from the list, or the dialog for a new one. */
type Editing = { credentialId: string | null };

function credentialColumns(
  now: number,
  actions: {
    onTest: (item: Credential) => void;
    onEdit: (item: Credential) => void;
    onDelete: (item: Credential) => void;
  },
): DataColumn<Credential>[] {
  return [
    {
      id: "name",
      header: "Name",
      cell: (item) => <span title={item.name}>{item.name}</span>,
    },
    {
      id: "base_url",
      header: "Base URL",
      cell: (item) => (
        <span title={item.base_url}>
          <MonoValue>{item.base_url}</MonoValue>
        </span>
      ),
    },
    {
      id: "model",
      header: "Default model",
      cell: (item) =>
        item.default_model ? (
          <span title={item.default_model}>
            <MonoValue>{item.default_model}</MonoValue>
          </span>
        ) : (
          <span>{MISSING}</span>
        ),
    },
    {
      id: "rpm",
      header: "Requests / min",
      align: "right",
      cell: (item) => <MonoValue>{formatTokens(item.requests_per_minute)}</MonoValue>,
    },
    {
      id: "tpm",
      header: "Tokens / min",
      align: "right",
      cell: (item) => <MonoValue>{formatTokens(item.tokens_per_minute)}</MonoValue>,
    },
    {
      id: "used",
      header: "Last used",
      cell: (item) => <TimeAgo value={item.last_used_at} now={now} />,
    },
    {
      id: "actions",
      header: "Actions",
      cell: (item) => (
        <span className="flex gap-1">
          <Button onClick={() => actions.onTest(item)} aria-label={`Test ${item.name}`}>
            Test
          </Button>
          <Button onClick={() => actions.onEdit(item)} aria-label={`Edit ${item.name}`}>
            Edit
          </Button>
          <Button onClick={() => actions.onDelete(item)} aria-label={`Delete ${item.name}`}>
            Delete
          </Button>
        </span>
      ),
    },
  ];
}

/** The running experiments the server names on a delete it refused: up to ten of them. */
function blockingExperiments(error: unknown): string[] {
  if (!(error instanceof ApiError) || error.status !== 409) {
    return [];
  }
  const ids = error.details?.experiment_ids;
  return Array.isArray(ids) ? ids.filter((id): id is string => typeof id === "string") : [];
}

/** The 10 of `details.experiment_ids`: at that length there may be more. */
const BLOCKERS_SHOWN = 10;

/** A 409 here means something still uses the credential. docs/ui.md section 7.8. */
function deleteFailure(error: unknown): unknown {
  if (error instanceof ApiError && error.status === 409) {
    return new ApiError(
      409,
      error.code,
      `A live evaluator or running experiment uses this credential. Point it at another credential or let it finish, then delete this one. (${error.message})`,
      error.requestId,
      error.details,
    );
  }
  return error;
}

const OUTCOME_WORDS: Record<SaveOutcome, string> = {
  created: "added",
  saved: "saved",
  rotated: "saved, and its key replaced",
  unchanged: "not changed",
};

function CredentialsTable({
  items,
  now,
  onTest,
  onEdit,
  onDelete,
}: {
  items: Credential[];
  now: number;
  onTest: (item: Credential) => void;
  onEdit: (item: Credential) => void;
  onDelete: (item: Credential) => void;
}) {
  const columns = useMemo(
    () => credentialColumns(now, { onTest, onEdit, onDelete }),
    [now, onTest, onEdit, onDelete],
  );
  return (
    <DataTable
      label="Provider credentials"
      columns={columns}
      data={items}
      getRowId={(item) => item.id}
      template={GRID}
      minWidth={MIN_WIDTH}
    />
  );
}

function CredentialsScreen({ workspaceId }: { workspaceId: string }) {
  const queryClient = useQueryClient();
  const queryKey = credentialsKey(workspaceId);
  const credentials = useQuery({
    queryKey,
    queryFn: () => inWorkspace(workspaceId).get("/provider-credentials"),
  });

  const [editing, setEditing] = useState<Editing | null>(null);
  const [testing, setTesting] = useState<Credential | null>(null);
  const [deleting, setDeleting] = useState<Credential | null>(null);
  const [note, setNote] = useState<string | null>(null);
  const newButton = useRef<HTMLButtonElement>(null);
  // Where focus goes after a delete: the row and its buttons are gone from the list.
  const afterDelete = useRef<HTMLElement | null>(null);

  const remove = useMutation({
    mutationFn: (item: Credential) =>
      inWorkspace(workspaceId).delete("/provider-credentials/{credential_id}", {
        path: { credential_id: item.id },
      }),
    onSuccess: (_, item) => {
      afterDelete.current = newButton.current;
      setDeleting(null);
      setNote(`Credential ${item.name} deleted.`);
      void queryClient.invalidateQueries({ queryKey });
    },
    onError: () => {
      void queryClient.invalidateQueries({ queryKey });
    },
  });

  const blockers = blockingExperiments(remove.error);
  const items = credentials.data?.items;
  // When the list was read, so the times do not move between renders.
  const now = credentials.dataUpdatedAt;
  const askEdit = useCallback((item: Credential) => setEditing({ credentialId: item.id }), []);
  const resetRemove = remove.reset;
  const askDelete = useCallback(
    (item: Credential) => {
      resetRemove();
      afterDelete.current = null;
      setDeleting(item);
    },
    [resetRemove],
  );
  return (
    <SettingsFrame title="Provider credentials">
      <div className="flex flex-1 flex-col gap-4 pt-4">
        <div className="flex flex-wrap items-center gap-3 px-5">
          <Button
            ref={newButton}
            strong
            onClick={() => {
              setEditing({ credentialId: null });
            }}
          >
            New credential
          </Button>
          <output className="min-w-0 wrap-anywhere text-muted">{note}</output>
        </div>
        {credentials.isPending ? <StateView kind="loading" /> : null}
        {credentials.isError && items === undefined ? (
          <StateView
            kind="error"
            error={credentials.error}
            onRetry={() => void credentials.refetch()}
          />
        ) : null}
        {credentials.isError && items !== undefined ? (
          <StaleNote error={credentials.error} onRetry={() => void credentials.refetch()} />
        ) : null}
        {items !== undefined && items.length === 0 ? (
          <StateView kind="empty" title="No provider credentials yet">
            Evaluators and the experiment runner need one to call a model. Add one with New
            credential.
          </StateView>
        ) : null}
        {items !== undefined && items.length > 0 ? (
          <CredentialsTable
            items={items}
            now={now}
            onTest={setTesting}
            onEdit={askEdit}
            onDelete={askDelete}
          />
        ) : null}
      </div>
      {editing ? (
        <CredentialDialog
          workspaceId={workspaceId}
          credentialId={editing.credentialId}
          onClose={() => setEditing(null)}
          onSaved={(outcome, name) => {
            setEditing(null);
            setNote(`Credential ${name} ${OUTCOME_WORDS[outcome]}.`);
          }}
        />
      ) : null}
      {testing ? (
        <TestCredentialDialog
          workspaceId={workspaceId}
          credential={testing}
          onClose={() => setTesting(null)}
        />
      ) : null}
      {deleting ? (
        <ConfirmDialog
          title="Delete this credential?"
          confirmLabel="Delete credential"
          busyLabel="Deleting ..."
          busy={remove.isPending}
          error={deleteFailure(remove.error)}
          onConfirm={() => remove.mutate(deleting)}
          onClose={() => setDeleting(null)}
          focusAfterClose={afterDelete}
        >
          <p>
            <span className="font-medium">{deleting.name}</span> and its stored key are removed for
            good. This is refused while a live evaluator or a running experiment uses it.
          </p>
          {blockers.length > 0 ? (
            <div className="flex flex-col">
              <p>
                {blockers.length >= BLOCKERS_SHOWN
                  ? "The first ten of the running experiments that use it:"
                  : "Running experiments that use it:"}
              </p>
              <ul>
                {blockers.map((id) => (
                  <li key={id}>
                    <Link
                      to="/w/$workspaceId/experiments/$experimentId"
                      params={{ workspaceId, experimentId: id }}
                      className={STANDALONE_LINK}
                    >
                      <MonoValue>{id}</MonoValue>
                    </Link>
                  </li>
                ))}
              </ul>
            </div>
          ) : null}
        </ConfirmDialog>
      ) : null}
    </SettingsFrame>
  );
}

/** The workspace's provider credentials. docs/ui.md section 7.8. */
export function ProviderCredentialsPage() {
  const { workspaceId } = useParams({ from: "/w/$workspaceId/settings/credentials" });
  // Keyed, so nothing typed for one workspace outlives a move to another.
  return <CredentialsScreen key={workspaceId} workspaceId={workspaceId} />;
}
