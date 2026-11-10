import { Link, useNavigate, useParams, useSearch } from "@tanstack/react-router";
import { createContext, useCallback, useContext, useMemo, useRef } from "react";

import { Button } from "../../design/button.tsx";
import { DataTable, type DataColumn, ROW_LINK } from "../../design/data-table.tsx";
import { formatCost, formatTokens } from "../../design/format.ts";
import { PageHeader } from "../../design/page-header.tsx";
import { SearchBox } from "../../design/search-box.tsx";
import { StaleNote, StateView } from "../../design/state-view.tsx";
import { TimeRange, type TimeRangeValue } from "../../design/time-range.tsx";
import { MonoValue, TimeAgo } from "../../design/values.tsx";
import type { ThreadsSearch } from "./search.ts";
import { type ThreadSummary, useThreads } from "./use-threads.ts";

const GRID = "minmax(180px, 2fr) 80px 80px 110px 80px 80px";
const MIN_WIDTH = 694;

const FROM = "/w/$workspaceId/p/$projectId/threads";

/**
 * When the rows were read. It reaches the cells around the table and not through the
 * columns: a new column is a new component type, so a Refresh would drop the keyboard's
 * place in the table.
 */
const ReadAt = createContext(0);

function LastActive({ value }: { value: string }) {
  return (
    <span className="text-muted">
      <TimeAgo value={value} now={useContext(ReadAt)} />
    </span>
  );
}

/** Root turns that failed. A rootless turn with a failed run stands apart, never added in. */
function Errors({ thread }: { thread: ThreadSummary }) {
  const count = thread.error_count;
  return (
    <>
      <span className={count > 0 ? "font-medium text-accent" : "text-muted"}>
        <MonoValue>{count.toLocaleString("en-US")}</MonoValue>
      </span>
      {thread.rootless_error_turn_count > 0 ? (
        <>
          {" "}
          <span className="block text-label font-medium text-accent">
            {thread.rootless_error_turn_count.toLocaleString("en-US")} rootless
          </span>
        </>
      ) : null}
    </>
  );
}

function Turns({ thread }: { thread: ThreadSummary }) {
  return (
    <>
      <MonoValue>{thread.turn_count.toLocaleString("en-US")}</MonoValue>
      {thread.rootless_turn_count > 0 ? (
        <>
          {" "}
          <span className="block text-label text-muted">
            {thread.rootless_turn_count.toLocaleString("en-US")} rootless
          </span>
        </>
      ) : null}
    </>
  );
}

/** Keeps a name short: scalar values, so a cut never splits a character. */
const NAME_LIMIT = 80;

function cut(text: string): string {
  const scalars = Array.from(text);
  return scalars.length > NAME_LIMIT ? `${scalars.slice(0, NAME_LIMIT).join("")}...` : text;
}

/**
 * A row link's name for assistive technology. It starts as the row reads, and the thread
 * id tells rows with the same first input, or none, apart.
 */
const rowName = (row: ThreadSummary) =>
  `${cut(row.first_inputs_preview ?? "no input preview")}, thread ${cut(row.thread_id)}`;

function columnsFor(workspaceId: string, projectId: string): DataColumn<ThreadSummary>[] {
  return [
    {
      id: "input",
      header: "First input",
      opensRow: true,
      cell: (row) => (
        <Link
          to="/w/$workspaceId/p/$projectId/threads/$threadId"
          params={{ workspaceId, projectId, threadId: row.thread_id }}
          aria-label={rowName(row)}
          className={`${ROW_LINK} font-normal`}
        >
          {/* Above the row's link, so the tooltip shows: the preview is whole only here. */}
          <span
            className="relative z-1 font-mono text-label"
            title={row.first_inputs_preview ?? undefined}
          >
            {row.first_inputs_preview ?? (
              <span className="font-sans text-body text-muted">no input preview</span>
            )}
          </span>
        </Link>
      ),
    },
    {
      id: "turns",
      header: "Turns",
      align: "right",
      cell: (row) => <Turns thread={row} />,
    },
    {
      id: "errors",
      header: "Errors",
      align: "right",
      cell: (row) => <Errors thread={row} />,
    },
    {
      id: "active",
      header: "Last active",
      cell: (row) => <LastActive value={row.last_start_time} />,
    },
    {
      id: "tokens",
      header: "Tokens",
      align: "right",
      cell: (row) => <MonoValue>{formatTokens(row.total_tokens)}</MonoValue>,
    },
    {
      id: "cost",
      header: "Cost",
      align: "right",
      cell: (row) => <MonoValue>{formatCost(row.total_cost)}</MonoValue>,
    },
  ];
}

const getRowId = (row: ThreadSummary) => row.thread_id;

/** Nothing here, and why: docs/ui.md section 7.5. */
function NothingHere({ search, onClear }: { search: ThreadsSearch; onClear: () => void }) {
  if (search.q !== undefined) {
    return (
      <StateView kind="empty" title="Nothing matches this search">
        <Button strong onClick={onClear} className="-ml-2.5">
          Clear search
        </Button>
      </StateView>
    );
  }
  return (
    <StateView kind="empty" title="No threads in this range">
      <p>
        A thread is a set of traces with the same <code>thread_id</code>, <code>session_id</code> or{" "}
        <code>conversation_id</code> metadata key, or an OTLP <code>session.id</code> or{" "}
        <code>gen_ai.conversation.id</code> attribute. Send one, or try a wider range.
      </p>
    </StateView>
  );
}

export function ThreadsPage() {
  const { workspaceId, projectId } = useParams({ from: FROM });
  const search = useSearch({ from: FROM });
  const navigate = useNavigate({ from: FROM });
  const searchInput = useRef<HTMLInputElement>(null);
  const tableElement = useRef<HTMLDivElement>(null);
  const { threads, rows, readAt, refresh, listKey } = useThreads(workspaceId, projectId, search);

  const columns = useMemo(() => columnsFor(workspaceId, projectId), [workspaceId, projectId]);

  const onSearch = useCallback(
    (text: string | undefined) =>
      void navigate({ search: (current) => ({ ...current, q: text }), replace: true }),
    [navigate],
  );

  const applyRange = (value: TimeRangeValue) =>
    void navigate({
      search: (current) => ({
        ...current,
        range: value.range === "24h" ? undefined : value.range,
        from: value.from,
        to: value.to,
      }),
      replace: true,
    });

  // Clear search goes away once pressed, and the keyboard's place must not go with it.
  const clearSearch = () => {
    onSearch(undefined);
    searchInput.current?.focus();
  };

  const refreshList = () => {
    refresh();
    tableElement.current?.focus();
  };

  const hasRows = rows.length > 0;
  const countKnown = hasRows || threads.isSuccess;

  return (
    <>
      <PageHeader title="Threads">
        <SearchBox
          label="Search threads"
          value={search.q}
          onSearch={onSearch}
          inputRef={searchInput}
        />
      </PageHeader>
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1 px-5 pt-3 text-muted">
        {/* Always there: a live region only speaks when text changes inside it. */}
        <output className="empty:-mr-3">
          {countKnown ? (
            <>
              <MonoValue>{rows.length.toLocaleString("en-US")}</MonoValue> loaded
              {threads.hasNextPage ? ", more to load" : ""}
            </>
          ) : null}
        </output>
        <TimeRange
          value={{ range: search.range ?? "24h", from: search.from, to: search.to }}
          showing={threads.data?.pages[0]?.window}
          onChange={applyRange}
        />
        <Button onClick={refreshList}>Refresh</Button>
      </div>
      {threads.isError && hasRows ? (
        <div className="pt-2">
          <StaleNote
            error={threads.error}
            onRetry={() =>
              threads.isFetchNextPageError ? threads.fetchNextPage() : threads.refetch()
            }
            focusAfter={() => tableElement.current}
          />
        </div>
      ) : null}
      {hasRows ? (
        <ReadAt value={readAt}>
          <DataTable
            label="Threads"
            columns={columns}
            data={rows}
            getRowId={getRowId}
            template={GRID}
            minWidth={MIN_WIDTH}
            hasMore={threads.hasNextPage}
            loadingMore={threads.isFetchingNextPage}
            onLoadMore={threads.isFetchNextPageError ? undefined : threads.fetchNextPage}
            listKey={listKey}
            tableRef={tableElement}
          />
        </ReadAt>
      ) : threads.isPending || threads.isPlaceholderData ? (
        <StateView kind="loading" />
      ) : threads.isError ? (
        <StateView kind="error" error={threads.error} onRetry={() => threads.refetch()} />
      ) : (
        <NothingHere search={search} onClear={clearSearch} />
      )}
    </>
  );
}
