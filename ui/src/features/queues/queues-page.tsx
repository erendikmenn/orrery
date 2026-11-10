import { useMutation, useQueryClient } from "@tanstack/react-query";
import { Link, useNavigate, useParams, useSearch } from "@tanstack/react-router";
import { useEffect, useMemo, useRef, useState } from "react";

import { inWorkspace } from "../../api/client.ts";
import { STANDALONE_LINK } from "../../design/button.tsx";
import { type DataColumn, DataTable, ROW_LINK } from "../../design/data-table.tsx";
import { PageHeader } from "../../design/page-header.tsx";
import { StaleNote, StateView } from "../../design/state-view.tsx";
import { MonoValue, TimeAgo } from "../../design/values.tsx";
import { LiveNote } from "../datasets/live-note.tsx";
import { useRetryFocus } from "../rules/retry-focus.ts";
import { emptyDraft } from "./draft.ts";
import { type Queue, type QueueWrite, queuesKey, useQueueList } from "./queries.ts";
import { QueueForm } from "./queue-form.tsx";

const GRID = "minmax(180px, 2fr) 70px 70px 80px 70px 100px";
const MIN_WIDTH = 640;
const FROM = "/w/$workspaceId/queues";

const count = (value: number) => <MonoValue>{value.toLocaleString("en-US")}</MonoValue>;

function columnsFor(workspaceId: string, now: number): DataColumn<Queue>[] {
  return [
    {
      id: "name",
      header: "Name",
      opensRow: true,
      cell: (row) => (
        <Link
          to="/w/$workspaceId/queues/$queueId"
          params={{ workspaceId, queueId: row.id }}
          search={{}}
          className={ROW_LINK}
        >
          {row.name}
        </Link>
      ),
    },
    {
      id: "pending",
      header: "Pending",
      align: "right",
      cell: (row) => count(row.item_counts.pending),
    },
    {
      id: "reserved",
      header: "Reserved",
      align: "right",
      cell: (row) => count(row.item_counts.reserved),
    },
    {
      id: "completed",
      header: "Completed",
      align: "right",
      cell: (row) => count(row.item_counts.completed),
    },
    {
      id: "skipped",
      header: "Skipped",
      align: "right",
      cell: (row) => count(row.item_counts.skipped),
    },
    {
      id: "updated",
      header: "Updated",
      cell: (row) => (
        <span className="text-muted">
          <TimeAgo value={row.updated_at} now={now} />
        </span>
      ),
    },
  ];
}

const getRowId = (row: Queue) => row.id;

export function QueuesPage() {
  const { workspaceId } = useParams({ from: FROM });
  const search = useSearch({ from: FROM });
  const navigate = useNavigate({ from: FROM });
  const queryClient = useQueryClient();
  const { queues, rows } = useQueueList(workspaceId);
  const [now] = useState(() => Date.now());
  const columns = useMemo(() => columnsFor(workspaceId, now), [workspaceId, now]);
  const hasRows = rows.length > 0;
  const creating = search.create === true;

  const newLink = useRef<HTMLAnchorElement>(null);
  const nameField = useRef<HTMLInputElement>(null);
  const focusForm = useRef(false);
  const focusLink = useRef(false);
  const retrying = useRetryFocus(!queues.isFetching, () => newLink.current);

  // The link that opens the form goes away, and so does the form: section 2.6.
  useEffect(() => {
    if (creating && focusForm.current) {
      focusForm.current = false;
      nameField.current?.focus();
    } else if (!creating && focusLink.current) {
      focusLink.current = false;
      newLink.current?.focus();
    }
  }, [creating]);

  const create = useMutation({
    mutationFn: (body: QueueWrite) => inWorkspace(workspaceId).post("/annotation-queues", { body }),
    onSuccess: (queue) => {
      void queryClient.invalidateQueries({ queryKey: queuesKey(workspaceId) });
      void navigate({
        to: "/w/$workspaceId/queues/$queueId",
        params: { workspaceId, queueId: queue.id },
        search: {},
      });
    },
  });

  // The mutation outlives the form, and a refusal must not reopen with the next one.
  const resetCreate = create.reset;
  useEffect(() => {
    if (!creating) {
      resetCreate();
    }
  }, [creating, resetCreate]);

  const initial = useMemo(() => emptyDraft(), []);
  const open = () => {
    focusForm.current = true;
  };

  if (creating) {
    return (
      <>
        <PageHeader title="New review queue">
          <Link
            to={FROM}
            params={{ workspaceId }}
            search={{}}
            onClick={() => {
              focusLink.current = true;
            }}
            className={`${STANDALONE_LINK} ml-auto`}
          >
            All review queues
          </Link>
        </PageHeader>
        <QueueForm
          workspaceId={workspaceId}
          initial={initial}
          save={create}
          formLabel="New review queue"
          saveLabel="Create queue"
          savingLabel="Creating ..."
          nameRef={nameField}
          onCancel={() => {
            focusLink.current = true;
            void navigate({ to: FROM, params: { workspaceId }, search: {} });
          }}
        />
      </>
    );
  }

  return (
    <>
      <PageHeader title="Review queues" />
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1 px-5 pt-3 text-muted">
        <output>
          {queues.isSuccess || hasRows ? (
            <>
              <MonoValue>{rows.length.toLocaleString("en-US")}</MonoValue> loaded
              {queues.hasNextPage ? ", more to load" : ""}
            </>
          ) : null}
        </output>
        <Link
          ref={newLink}
          to={FROM}
          params={{ workspaceId }}
          search={{ create: true }}
          onClick={open}
          className={STANDALONE_LINK}
        >
          New review queue
        </Link>
      </div>
      <LiveNote className="pt-2">
        {queues.isError && hasRows ? (
          <StaleNote
            error={queues.error}
            onRetry={retrying(() =>
              queues.isFetchNextPageError ? queues.fetchNextPage() : queues.refetch(),
            )}
          />
        ) : null}
      </LiveNote>
      {hasRows ? (
        <DataTable
          label="Review queues"
          columns={columns}
          data={rows}
          getRowId={getRowId}
          template={GRID}
          minWidth={MIN_WIDTH}
          hasMore={queues.hasNextPage}
          loadingMore={queues.isFetchingNextPage}
          onLoadMore={queues.isFetchNextPageError ? undefined : queues.fetchNextPage}
        />
      ) : queues.isPending ? (
        <StateView kind="loading" />
      ) : queues.isError ? (
        <StateView kind="error" error={queues.error} onRetry={retrying(() => queues.refetch())} />
      ) : (
        <StateView kind="empty" title="No review queues yet">
          <p>A queue holds runs and threads for people to score against a rubric.</p>
          <Link
            to={FROM}
            params={{ workspaceId }}
            search={{ create: true }}
            onClick={open}
            className={STANDALONE_LINK}
          >
            Create a review queue
          </Link>
        </StateView>
      )}
    </>
  );
}
