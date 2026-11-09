import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useParams } from "@tanstack/react-router";
import { useCallback, useMemo, useRef, useState } from "react";

import { inWorkspace } from "../../api/client.ts";
import { ApiError } from "../../api/errors.ts";
import { Button } from "../../design/button.tsx";
import { DataTable, type DataColumn } from "../../design/data-table.tsx";
import { ConfirmDialog } from "../../design/dialog.tsx";
import { MISSING } from "../../design/format.ts";
import { StaleNote, StateView } from "../../design/state-view.tsx";
import { MonoValue, TimeAgo } from "../../design/values.tsx";
import { type FeedbackKey, FeedbackKeyDialog, feedbackKeysKey } from "./feedback-key-form.tsx";
import { SettingsFrame } from "./frame.tsx";

// A table's minimum width is its tracks, the 12 px gaps and 24 px of row padding.
const GRID = "minmax(180px, 2fr) 100px minmax(160px, 1fr) 110px 100px 130px";
const MIN_WIDTH = 864;

/** A pick from the list, or the dialog for a new key. */
type Editing = { key: FeedbackKey | null };

function scaleOf(key: FeedbackKey): string {
  const { type, min, max, categories } = key.config;
  const points = categories?.length ?? 0;
  if (type === "freeform") {
    return MISSING;
  }
  if (type === "categorical") {
    return `${points} categories`;
  }
  const bounds =
    min === null || min === undefined
      ? max === null || max === undefined
        ? "any number"
        : `up to ${max}`
      : max === null || max === undefined
        ? `from ${min}`
        : `${min} to ${max}`;
  return points > 0 ? `${bounds}, ${points} labelled` : bounds;
}

function keyColumns(
  now: number,
  onEdit: (item: FeedbackKey) => void,
  onDelete: (item: FeedbackKey) => void,
): DataColumn<FeedbackKey>[] {
  return [
    {
      id: "key",
      header: "Key",
      cell: (item) => (
        <span title={item.feedback_key}>
          <MonoValue>{item.feedback_key}</MonoValue>
        </span>
      ),
    },
    { id: "type", header: "Type", cell: (item) => item.config.type },
    {
      id: "scale",
      header: "Scale",
      cell: (item) => <span title={scaleOf(item)}>{scaleOf(item)}</span>,
    },
    {
      id: "lower",
      header: "Lower is better",
      cell: (item) => (item.is_lower_score_better ? "yes" : "no"),
    },
    {
      id: "modified",
      header: "Modified",
      cell: (item) => <TimeAgo value={item.modified_at} now={now} />,
    },
    {
      id: "actions",
      header: "Actions",
      cell: (item) => (
        <span className="flex gap-1">
          <Button onClick={() => onEdit(item)} aria-label={`Edit ${item.feedback_key}`}>
            Edit
          </Button>
          <Button onClick={() => onDelete(item)} aria-label={`Delete ${item.feedback_key}`}>
            Delete
          </Button>
        </span>
      ),
    },
  ];
}

function KeysTable({
  items,
  now,
  onEdit,
  onDelete,
}: {
  items: FeedbackKey[];
  now: number;
  onEdit: (item: FeedbackKey) => void;
  onDelete: (item: FeedbackKey) => void;
}) {
  const columns = useMemo(() => keyColumns(now, onEdit, onDelete), [now, onEdit, onDelete]);
  return (
    <DataTable
      label="Feedback keys"
      columns={columns}
      data={items}
      getRowId={(item) => item.feedback_key}
      template={GRID}
      minWidth={MIN_WIDTH}
    />
  );
}

/** A 409 here means a rubric uses the key. docs/ui.md section 7.8. */
function deleteFailure(error: unknown): unknown {
  if (error instanceof ApiError && error.status === 409) {
    return new ApiError(
      409,
      error.code,
      `A review queue's rubric uses this key. Remove it from the rubric, then delete this one. (${error.message})`,
      error.requestId,
      error.details,
    );
  }
  return error;
}

function FeedbackKeysScreen({ workspaceId }: { workspaceId: string }) {
  const queryClient = useQueryClient();
  const queryKey = feedbackKeysKey(workspaceId);
  const keys = useQuery({
    queryKey,
    queryFn: () => inWorkspace(workspaceId).get("/feedback-configs"),
  });

  const [editing, setEditing] = useState<Editing | null>(null);
  const [deleting, setDeleting] = useState<FeedbackKey | null>(null);
  const [note, setNote] = useState<string | null>(null);
  const newButton = useRef<HTMLButtonElement>(null);
  // Where focus goes after a delete: the row and its buttons are gone from the list.
  const afterDelete = useRef<HTMLElement | null>(null);

  const remove = useMutation({
    mutationFn: (item: FeedbackKey) =>
      inWorkspace(workspaceId).delete("/feedback-configs/{feedback_key}", {
        path: { feedback_key: item.feedback_key },
      }),
    onSuccess: (_, item) => {
      afterDelete.current = newButton.current;
      setDeleting(null);
      setNote(`Key ${item.feedback_key} deleted.`);
      void queryClient.invalidateQueries({ queryKey });
    },
    onError: () => {
      void queryClient.invalidateQueries({ queryKey });
    },
  });

  const items = keys.data?.items;
  const knownKeys = useMemo(() => new Set(items?.map((item) => item.feedback_key)), [items]);
  const now = keys.dataUpdatedAt;

  const askEdit = useCallback((item: FeedbackKey) => setEditing({ key: item }), []);
  const resetRemove = remove.reset;
  const askDelete = useCallback(
    (item: FeedbackKey) => {
      resetRemove();
      afterDelete.current = null;
      setDeleting(item);
    },
    [resetRemove],
  );

  return (
    <SettingsFrame title="Feedback keys">
      <div className="flex flex-1 flex-col gap-4 pt-4">
        <div className="flex flex-wrap items-center gap-3 px-5">
          {/* The check against existing keys needs the list: a PUT would replace one silently. */}
          <Button
            ref={newButton}
            strong
            aria-disabled={items === undefined}
            onClick={() => items !== undefined && setEditing({ key: null })}
          >
            New feedback key
          </Button>
          <output className="min-w-0 text-muted">
            {items ? `${items.length} ${items.length === 1 ? "key" : "keys"}` : null}
          </output>
          <output className="min-w-0 wrap-anywhere text-muted">{note}</output>
        </div>
        {keys.isPending ? <StateView kind="loading" /> : null}
        {keys.isError && items === undefined ? (
          <StateView
            kind="error"
            error={keys.error}
            focusOnRetry={newButton}
            onRetry={() => void keys.refetch()}
          />
        ) : null}
        {keys.isError && items !== undefined ? (
          <StaleNote
            error={keys.error}
            focusOnRetry={newButton}
            onRetry={() => void keys.refetch()}
          />
        ) : null}
        {items !== undefined && items.length === 0 ? (
          <StateView kind="empty" title="No feedback keys yet">
            A key names one kind of score, such as correctness. Add one to set the scores it takes,
            or send feedback and name a key there.
          </StateView>
        ) : null}
        {items !== undefined && items.length > 0 ? (
          <KeysTable items={items} now={now} onEdit={askEdit} onDelete={askDelete} />
        ) : null}
      </div>
      {editing ? (
        <FeedbackKeyDialog
          workspaceId={workspaceId}
          existing={editing.key}
          knownKeys={knownKeys}
          onClose={() => setEditing(null)}
          onSaved={(key, created) => {
            setEditing(null);
            setNote(`Key ${key} ${created ? "added" : "saved"}.`);
          }}
        />
      ) : null}
      {deleting ? (
        <ConfirmDialog
          title="Delete this key?"
          confirmLabel="Delete key"
          busyLabel="Deleting ..."
          busy={remove.isPending}
          error={deleteFailure(remove.error)}
          onConfirm={() => remove.mutate(deleting)}
          onClose={() => setDeleting(null)}
          focusAfterClose={afterDelete}
        >
          <p>
            The config of <MonoValue>{deleting.feedback_key}</MonoValue> is removed. Feedback
            already stored keeps its values. This is refused while a review queue&apos;s rubric uses
            it.
          </p>
        </ConfirmDialog>
      ) : null}
    </SettingsFrame>
  );
}

/** The workspace's feedback keys. docs/ui.md section 7.8. */
export function FeedbackKeysPage() {
  const { workspaceId } = useParams({ from: "/w/$workspaceId/settings/feedback-keys" });
  return <FeedbackKeysScreen key={workspaceId} workspaceId={workspaceId} />;
}
