import { useMutation, useQueryClient } from "@tanstack/react-query";
import { Link, useNavigate, useParams, useSearch } from "@tanstack/react-router";
import { useEffect, useMemo, useRef, useState } from "react";

import { inWorkspace } from "../../api/client.ts";
import { Button, STANDALONE_LINK } from "../../design/button.tsx";
import { ConfirmDialog } from "../../design/dialog.tsx";
import { type DataColumn, DataTable, ROW_LINK } from "../../design/data-table.tsx";
import { SelectField } from "../../design/field.tsx";
import { MISSING } from "../../design/format.ts";
import { PageHeader } from "../../design/page-header.tsx";
import { StaleNote, StateView } from "../../design/state-view.tsx";
import { MonoValue, TimeAgo } from "../../design/values.tsx";
import { Fact } from "../datasets/fact.tsx";
import { LiveNote } from "../datasets/live-note.tsx";
import { useRetryFocus } from "../rules/retry-focus.ts";
import { draftFromQueue } from "./draft.ts";
import {
  type ItemStatus,
  type Queue,
  type QueueItem,
  type QueueWrite,
  itemsKey,
  queueKey,
  queuesKey,
  useFeedbackConfigs,
  useItemRunName,
  useQueue,
  useQueueItems,
} from "./queries.ts";
import { QueueForm } from "./queue-form.tsx";
import { ITEM_STATUSES } from "./search.ts";
import { clockTime, isReserved } from "./view.ts";

const GRID = "minmax(180px, 2fr) 70px 90px minmax(140px, 1fr) 100px 90px";
const MIN_WIDTH = 720;
const FROM = "/w/$workspaceId/queues/$queueId";

/** A row names its target by reading it, and falls back to the id: gap L7 of docs/ui.md. */
function TargetName({ workspaceId, item }: { workspaceId: string; item: QueueItem }) {
  const name = useItemRunName(workspaceId, item);
  return <>{name.data ?? <MonoValue>{item.run_id ?? item.thread_id ?? item.id}</MonoValue>}</>;
}

/** Corrections go through feedback, which the run or thread's page shows. */
function TargetLink({ workspaceId, item }: { workspaceId: string; item: QueueItem }) {
  if (item.target_kind === "thread" && item.thread_id) {
    return (
      <Link
        to="/w/$workspaceId/p/$projectId/threads/$threadId"
        params={{ workspaceId, projectId: item.project_id, threadId: item.thread_id }}
        className={ROW_LINK}
      >
        <MonoValue>{item.thread_id}</MonoValue>
      </Link>
    );
  }
  if (item.run_id && item.trace_id) {
    return (
      <Link
        to="/w/$workspaceId/traces/$traceId"
        params={{ workspaceId, traceId: item.trace_id }}
        search={{ step: item.run_id }}
        className={ROW_LINK}
      >
        <TargetName workspaceId={workspaceId} item={item} />
      </Link>
    );
  }
  return <TargetName workspaceId={workspaceId} item={item} />;
}

/** Who holds or reviewed an item, as far as the API says. */
function holderOf(item: QueueItem, now: number): { who: string; when: string | null } {
  if (item.status !== "pending") {
    return { who: item.reviewed_by ?? MISSING, when: null };
  }
  if (isReserved(item.reserved_until, now)) {
    return {
      who: item.reserved_by ?? MISSING,
      when: item.reserved_until ? `until ${clockTime(item.reserved_until)}` : null,
    };
  }
  return { who: MISSING, when: null };
}

function columnsFor(
  workspaceId: string,
  now: number,
  onRemove: (item: QueueItem) => void,
): DataColumn<QueueItem>[] {
  return [
    {
      id: "target",
      header: "Target",
      opensRow: true,
      cell: (row) => <TargetLink workspaceId={workspaceId} item={row} />,
    },
    { id: "kind", header: "Kind", cell: (row) => <MonoValue>{row.target_kind}</MonoValue> },
    {
      id: "status",
      header: "Status",
      cell: (row) => <span className="text-muted">{row.status}</span>,
    },
    {
      id: "holder",
      header: "Reviewer",
      cell: (row) => {
        const { who, when } = holderOf(row, now);
        const text = when ? `${who} ${when}` : who;
        return (
          <span title={text} className="block truncate text-muted">
            {text}
          </span>
        );
      },
    },
    {
      id: "added",
      header: "Added",
      cell: (row) => (
        <span className="text-muted">
          <TimeAgo value={row.added_at} now={now} />
        </span>
      ),
    },
    {
      id: "remove",
      header: "Remove",
      cell: (row) => (
        <Button
          className="relative z-10"
          aria-label={`Remove ${row.run_id ?? row.thread_id ?? row.id}`}
          onClick={() => onRemove(row)}
        >
          Remove
        </Button>
      ),
    },
  ];
}

const getRowId = (row: QueueItem) => row.id;

function ItemsSection({
  workspaceId,
  queue,
  status,
}: {
  workspaceId: string;
  queue: Queue;
  status: ItemStatus | undefined;
}) {
  const navigate = useNavigate({ from: FROM });
  const queryClient = useQueryClient();
  const queueId = queue.id;
  const { items, rows } = useQueueItems(workspaceId, queueId, status);
  const [now] = useState(() => Date.now());
  const [removing, setRemoving] = useState<QueueItem | null>(null);
  const statusField = useRef<HTMLSelectElement>(null);
  // Set only once a removal worked: the row and its button go, and cancelling keeps them.
  const afterRemoved = useRef<HTMLElement | null>(null);
  const hasRows = rows.length > 0;
  const retrying = useRetryFocus(!items.isFetching, () => statusField.current);

  const remove = useMutation({
    mutationFn: (item: QueueItem) =>
      inWorkspace(workspaceId).delete("/annotation-queues/{queue_id}/items/{item_id}", {
        path: { queue_id: queueId, item_id: item.id },
      }),
    onSuccess: () => {
      void queryClient.invalidateQueries({ queryKey: itemsKey(workspaceId, queueId) });
      void queryClient.invalidateQueries({ queryKey: queueKey(workspaceId, queueId) });
      void queryClient.invalidateQueries({ queryKey: queuesKey(workspaceId) });
      // The row, and the button that opened this, go with it: section 2.6.
      afterRemoved.current = statusField.current;
      setRemoving(null);
    },
  });

  const columns = useMemo(
    () =>
      columnsFor(workspaceId, now, (item) => {
        afterRemoved.current = null;
        remove.reset();
        setRemoving(item);
      }),
    // `remove.reset` is stable.
    // oxlint-disable-next-line react-hooks/exhaustive-deps
    [workspaceId, now],
  );

  return (
    <section aria-label="Items" className="flex min-w-0 flex-col gap-2">
      <h2 className="px-5 text-label font-medium text-muted">Items</h2>
      <div className="flex flex-wrap items-end gap-x-3 gap-y-1 px-5">
        <SelectField
          ref={statusField}
          label="Status"
          value={status ?? ""}
          className="w-44"
          onChange={(event) => {
            const value = ITEM_STATUSES.find((item) => item === event.target.value);
            void navigate({ search: value ? { status: value } : {}, replace: true });
          }}
        >
          <option value="">All</option>
          {ITEM_STATUSES.map((value) => (
            <option key={value} value={value}>
              {value}
            </option>
          ))}
        </SelectField>
        <output className="min-h-11 content-center text-muted">
          {(items.isSuccess && !items.isPlaceholderData) || hasRows ? (
            <>
              <MonoValue>{rows.length.toLocaleString("en-US")}</MonoValue> loaded
              {items.hasNextPage ? ", more to load" : ""}
            </>
          ) : null}
        </output>
      </div>
      <LiveNote className="pt-2">
        {items.isError && hasRows ? (
          <StaleNote
            error={items.error}
            onRetry={retrying(() =>
              items.isFetchNextPageError ? items.fetchNextPage() : items.refetch(),
            )}
          />
        ) : null}
      </LiveNote>
      {hasRows ? (
        <DataTable
          label="Items"
          columns={columns}
          data={rows}
          getRowId={getRowId}
          template={GRID}
          minWidth={MIN_WIDTH}
          hasMore={items.hasNextPage}
          loadingMore={items.isFetchingNextPage}
          onLoadMore={items.isFetchNextPageError ? undefined : items.fetchNextPage}
          listKey={status ?? "all"}
        />
      ) : items.isPending || items.isPlaceholderData ? (
        // An empty previous answer is still no answer for this filter: section 6.
        <StateView kind="loading" />
      ) : items.isError ? (
        <StateView kind="error" error={items.error} onRetry={retrying(() => items.refetch())} />
      ) : status !== undefined ? (
        <StateView kind="empty" title={`No ${status} items`}>
          <p>Another status may have some.</p>
          <Button
            strong
            className="-ml-2.5"
            onClick={() => {
              void navigate({ search: {}, replace: true });
              // Clear filters goes away once pressed: section 2.6 of docs/ui.md.
              statusField.current?.focus();
            }}
          >
            Clear filters
          </Button>
        </StateView>
      ) : (
        <StateView kind="empty" title="No items yet">
          <p>Add runs from Traces or a trace's steps, and threads from Threads.</p>
        </StateView>
      )}
      {removing ? (
        <ConfirmDialog
          title="Remove this item?"
          confirmLabel="Remove"
          busyLabel="Removing ..."
          dismissLabel="Keep item"
          busy={remove.isPending}
          error={remove.error}
          onConfirm={() => remove.mutate(removing)}
          onClose={() => setRemoving(null)}
          focusAfterClose={afterRemoved}
        >
          <p>Any feedback it already produced is kept.</p>
        </ConfirmDialog>
      ) : null}
    </section>
  );
}

function RubricSummary({ workspaceId, queue }: { workspaceId: string; queue: Queue }) {
  const configs = useFeedbackConfigs(workspaceId);
  const types = useMemo(
    () => new Map(configs.data?.items.map((item) => [item.feedback_key, item.config.type])),
    [configs.data],
  );
  const rubric = queue.rubric_items ?? [];
  if (rubric.length === 0) {
    return <p className="text-muted">No rubric yet: an item can only be skipped or completed.</p>;
  }
  return (
    <ul className="flex flex-col gap-2">
      {rubric.map((item) => (
        <li key={item.feedback_key} className="flex flex-col gap-0.5">
          <span className="wrap-anywhere">
            <MonoValue>{item.feedback_key}</MonoValue>{" "}
            <span className="text-muted">
              {types.get(item.feedback_key) ?? "no config"}
              {item.is_required ? ", required" : ""}
            </span>
          </span>
          {item.description ? (
            <span className="text-muted wrap-anywhere">{item.description}</span>
          ) : null}
        </li>
      ))}
    </ul>
  );
}

function DefaultDataset({ workspaceId, id }: { workspaceId: string; id: string }) {
  return (
    <Link
      to="/w/$workspaceId/datasets/$datasetId"
      params={{ workspaceId, datasetId: id }}
      search={{}}
      className={STANDALONE_LINK}
    >
      <MonoValue>{id}</MonoValue>
    </Link>
  );
}

export function QueuePage() {
  const { workspaceId, queueId } = useParams({ from: FROM });
  const search = useSearch({ from: FROM });
  const navigate = useNavigate({ from: FROM });
  const queryClient = useQueryClient();
  const queue = useQueue(workspaceId, queueId);
  const [editing, setEditing] = useState(false);
  const [deleting, setDeleting] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);
  const allQueues = useRef<HTMLAnchorElement>(null);
  const editButton = useRef<HTMLButtonElement>(null);
  const nameField = useRef<HTMLInputElement>(null);
  const returnFocus = useRef(false);
  const retrying = useRetryFocus(!queue.isFetching, () => allQueues.current);

  const save = useMutation({
    mutationFn: (body: QueueWrite) =>
      inWorkspace(workspaceId).put("/annotation-queues/{queue_id}", {
        path: { queue_id: queueId },
        body,
      }),
    onSuccess: () => {
      void queryClient.invalidateQueries({ queryKey: queueKey(workspaceId, queueId) });
      void queryClient.invalidateQueries({ queryKey: queuesKey(workspaceId) });
      returnFocus.current = true;
      setEditing(false);
      setNotice("Saved.");
    },
  });

  const remove = useMutation({
    mutationFn: () =>
      inWorkspace(workspaceId).delete("/annotation-queues/{queue_id}", {
        path: { queue_id: queueId },
      }),
    onSuccess: () => {
      void queryClient.invalidateQueries({ queryKey: queuesKey(workspaceId) });
      void navigate({ to: "/w/$workspaceId/queues", params: { workspaceId }, search: {} });
    },
  });

  // Focus follows the control that went away, once the page has changed.
  useEffect(() => {
    if (editing) {
      nameField.current?.focus();
    } else if (returnFocus.current) {
      returnFocus.current = false;
      editButton.current?.focus();
    }
  }, [editing]);

  const value = queue.data;
  const draft = useMemo(() => (value && editing ? draftFromQueue(value) : null), [value, editing]);

  return (
    <>
      <PageHeader title={value?.name ?? "Review queue"}>
        <Link
          ref={allQueues}
          to="/w/$workspaceId/queues"
          params={{ workspaceId }}
          search={{}}
          className={`${STANDALONE_LINK} ml-auto`}
        >
          All review queues
        </Link>
      </PageHeader>
      <LiveNote className="px-5 pt-2 text-ink">{notice}</LiveNote>
      <LiveNote className="pt-2">
        {queue.isError && value ? (
          <StaleNote error={queue.error} onRetry={retrying(() => queue.refetch())} />
        ) : null}
      </LiveNote>
      {value === undefined ? (
        queue.isError ? (
          <StateView kind="error" error={queue.error} onRetry={retrying(() => queue.refetch())} />
        ) : (
          <StateView kind="loading" />
        )
      ) : draft ? (
        <QueueForm
          workspaceId={workspaceId}
          initial={draft}
          save={save}
          formLabel="Edit review queue"
          saveLabel="Save"
          savingLabel="Saving ..."
          nameRef={nameField}
          onCancel={() => {
            returnFocus.current = true;
            setEditing(false);
          }}
        />
      ) : (
        <div className="flex min-w-0 flex-col gap-5 py-4">
          <div className="flex max-w-3xl flex-col gap-5 px-5">
            <div className="-ml-2.5 flex flex-wrap items-center gap-2">
              <Link
                to="/w/$workspaceId/queues/$queueId/review"
                params={{ workspaceId, queueId }}
                className="inline-flex min-h-11 items-center rounded-md px-2.5 font-medium text-ink underline hover:bg-hover"
              >
                Start reviewing
              </Link>
              <Button
                ref={editButton}
                onClick={() => {
                  setNotice(null);
                  save.reset();
                  setEditing(true);
                }}
              >
                Edit
              </Button>
              <Button onClick={() => setDeleting(true)}>Delete</Button>
            </div>
            <dl className="flex flex-wrap gap-x-6 gap-y-3">
              <Fact label="Pending">
                <MonoValue>{value.item_counts.pending.toLocaleString("en-US")}</MonoValue>
              </Fact>
              <Fact label="Reserved">
                <MonoValue>{value.item_counts.reserved.toLocaleString("en-US")}</MonoValue>
              </Fact>
              <Fact label="Completed">
                <MonoValue>{value.item_counts.completed.toLocaleString("en-US")}</MonoValue>
              </Fact>
              <Fact label="Skipped">
                <MonoValue>{value.item_counts.skipped.toLocaleString("en-US")}</MonoValue>
              </Fact>
              <Fact label="Reservation">
                <MonoValue>{value.reservation_seconds ?? 900} s</MonoValue>
              </Fact>
              {value.default_dataset_id ? (
                <Fact label="Default dataset">
                  <DefaultDataset workspaceId={workspaceId} id={value.default_dataset_id} />
                </Fact>
              ) : null}
            </dl>
            {value.description ? <p className="wrap-anywhere">{value.description}</p> : null}
            {value.rubric_instructions ? (
              <section aria-label="Instructions for reviewers" className="flex flex-col gap-1">
                <h2 className="text-label font-medium text-muted">Instructions for reviewers</h2>
                <p className="wrap-anywhere whitespace-pre-wrap">{value.rubric_instructions}</p>
              </section>
            ) : null}
            <section aria-label="Rubric" className="flex flex-col gap-1">
              <h2 className="text-label font-medium text-muted">Rubric</h2>
              <RubricSummary workspaceId={workspaceId} queue={value} />
            </section>
          </div>
          <ItemsSection workspaceId={workspaceId} queue={value} status={search.status} />
        </div>
      )}
      {deleting ? (
        <ConfirmDialog
          title="Delete this review queue?"
          confirmLabel="Delete"
          busyLabel="Deleting ..."
          busy={remove.isPending}
          error={remove.error}
          onConfirm={() => remove.mutate()}
          onClose={() => setDeleting(false)}
        >
          <p>Feedback already submitted is kept.</p>
        </ConfirmDialog>
      ) : null}
    </>
  );
}
