import { Link, useNavigate, useParams, useSearch } from "@tanstack/react-router";
import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useId,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";

import { Button } from "../../design/button.tsx";
import { DataTable, type DataColumn, ROW_LINK } from "../../design/data-table.tsx";
import { FIELD } from "../../design/field.tsx";
import { MISSING } from "../../design/format.ts";
import { PageHeader } from "../../design/page-header.tsx";
import { SearchBox } from "../../design/search-box.tsx";
import { StaleNote, StateView } from "../../design/state-view.tsx";
import { MonoValue, TimeAgo } from "../../design/values.tsx";
import { useFeedbackConfigs } from "../trace/use-trace.ts";
import { type Feedback, FeedbackEntry, FeedbackForm, scoreText } from "./feedback-form.tsx";
import { type FeedbackSource, type FeedbackSearch, SOURCES } from "./search.ts";
import {
  allFeedbackKey,
  useFeedbackEntry,
  useFeedbackKeySuggestions,
  useProjectFeedback,
} from "./use-feedback.ts";

const GRID =
  "minmax(120px, 1.4fr) 56px minmax(100px, 1fr) minmax(120px, 2fr) 56px minmax(120px, 1fr) 100px";
const MIN_WIDTH = 760;
const FROM = "/w/$workspaceId/p/$projectId/feedback";
const ID_LENGTH = 8;
const PREVIEW_LIMIT = 60;
const TARGET_LINK = "inline-flex min-h-11 items-center gap-1 text-ink underline";

/** When the rows were read: see the note on ReadAt in the Threads list. */
const ReadAt = createContext(0);

function Time({ value }: { value: string }) {
  return (
    <span className="text-muted">
      <TimeAgo value={value} now={useContext(ReadAt)} />
    </span>
  );
}

/** One line for the table. `value` is any JSON, and the panel shows it, still collapsed. */
function valuePreview(value: unknown): string {
  if (value === undefined || value === null) {
    return MISSING;
  }
  if (Array.isArray(value)) {
    return `[${value.length} item${value.length === 1 ? "" : "s"}]`;
  }
  if (typeof value === "object") {
    const keys = Object.keys(value).length;
    return `{${keys} key${keys === 1 ? "" : "s"}}`;
  }
  const text = String(value);
  return text.length > PREVIEW_LIMIT ? `${text.slice(0, PREVIEW_LIMIT)}...` : text;
}

/** A scalar's full text, for the tooltip of a cut cell. JSON is read in the panel. */
function valueTitle(value: unknown): string | undefined {
  return value === undefined || value === null || typeof value === "object"
    ? undefined
    : String(value);
}

/**
 * Where an entry points, by id: entries carry no names (docs/ui.md L9). It reads nothing,
 * so a target that is not stored yet costs the row nothing and answers 404 only if opened.
 */
function Target({ entry, workspaceId }: { entry: Feedback; workspaceId: string }) {
  if (entry.target === "thread" && entry.thread_id && entry.project_id) {
    return (
      <Link
        to="/w/$workspaceId/p/$projectId/threads/$threadId"
        params={{ workspaceId, projectId: entry.project_id, threadId: entry.thread_id }}
        title={entry.thread_id}
        className={TARGET_LINK}
      >
        thread <MonoValue>{entry.thread_id.slice(0, ID_LENGTH)}</MonoValue>
      </Link>
    );
  }
  if (entry.target === "run" && entry.run_id) {
    const label = (
      <>
        run <MonoValue>{entry.run_id.slice(0, ID_LENGTH)}</MonoValue>
      </>
    );
    return entry.trace_id ? (
      <Link
        to="/w/$workspaceId/traces/$traceId"
        params={{ workspaceId, traceId: entry.trace_id }}
        search={{ step: entry.run_id }}
        title={entry.run_id}
        className={TARGET_LINK}
      >
        {label}
      </Link>
    ) : (
      <span title={entry.run_id}>{label}</span>
    );
  }
  return <span className="text-muted">{entry.target}</span>;
}

/** Opens a row, reaching its cell around the table as `ReadAt` does. */
const OpenEntry = createContext<(entry: Feedback, button: HTMLElement) => void>(() => {});
/** The id of the entry the panel shows. */
const OpenedEntry = createContext<string | undefined>(undefined);

/** The whole row opens the entry, in a button: the selection stays out of the URL. */
function KeyButton({ row }: { row: Feedback }) {
  const open = useContext(OpenEntry);
  const opened = useContext(OpenedEntry);
  const failed = row.is_error === true;
  return (
    <button
      type="button"
      onClick={(event) => open(row, event.currentTarget)}
      aria-label={`Open ${row.key}, ${row.source_type}${failed ? ", error" : ""}`}
      aria-current={row.id === opened ? "true" : undefined}
      title={row.key}
      className={`${ROW_LINK} flex min-h-11 w-full min-w-0 items-center gap-2 rounded-md text-left ${failed ? "text-accent" : ""}`}
    >
      <span className="min-w-0 truncate">{row.key}</span>
      {/* Status is always a word, never colour alone: section 2.6. */}
      {failed ? <span className="shrink-0">error</span> : null}
    </button>
  );
}

function columnsFor(workspaceId: string): DataColumn<Feedback>[] {
  return [
    {
      id: "key",
      header: "Key",
      opensRow: true,
      cell: (row) => <KeyButton row={row} />,
    },
    {
      id: "score",
      header: "Score",
      align: "right",
      cell: (row) => (
        <span title={scoreText(row.score)}>
          <MonoValue>{scoreText(row.score)}</MonoValue>
        </span>
      ),
    },
    {
      id: "value",
      header: "Value",
      cell: (row) => (
        <span title={valueTitle(row.value)}>
          <MonoValue>{valuePreview(row.value)}</MonoValue>
        </span>
      ),
    },
    {
      id: "comment",
      header: "Comment",
      cell: (row) =>
        row.comment ? (
          <span title={row.comment}>{row.comment}</span>
        ) : (
          <span className="text-muted">{MISSING}</span>
        ),
    },
    {
      id: "source",
      header: "Source",
      cell: (row) => <span className="text-muted">{row.source_type}</span>,
    },
    {
      id: "target",
      header: "Target",
      cell: (row) => <Target entry={row} workspaceId={workspaceId} />,
    },
    {
      id: "time",
      header: "Time",
      cell: (row) => <Time value={row.created_at} />,
    },
  ];
}

const getRowId = (row: Feedback) => row.id;

function NothingHere({ search, onClear }: { search: FeedbackSearch; onClear: () => void }) {
  if (search.key !== undefined || search.source !== undefined) {
    return (
      <StateView kind="empty" title="Nothing matches these filters">
        <Button strong onClick={onClear} className="-ml-2.5">
          Clear filters
        </Button>
      </StateView>
    );
  }
  return (
    <StateView kind="empty" title="No feedback yet">
      <p>
        Feedback arrives from the step panel of a trace and a thread&apos;s page, from evaluators,
        from review queues and from SDKs.
      </p>
    </StateView>
  );
}

/** One entry in full, read again so `value` keeps its exact numbers. */
function EntryPanel({
  workspaceId,
  entry,
  readAt,
  onClose,
  onRemoved,
  onFocusLost,
}: {
  workspaceId: string;
  entry: Feedback;
  readAt: number;
  onClose: () => void;
  onRemoved: () => void;
  /** The panel went away with the keyboard still inside it. */
  onFocusLost: () => void;
}) {
  const read = useFeedbackEntry(workspaceId, entry.id);
  const heading = useRef<HTMLHeadingElement>(null);
  useEffect(() => {
    heading.current?.focus();
  }, []);
  const panel = useRef<HTMLElement>(null);
  useLayoutEffect(() => {
    const element = panel.current;
    return () => {
      if (element?.contains(document.activeElement)) {
        onFocusLost();
      }
    };
  }, [onFocusLost]);
  const shown = read.data?.entry ?? entry;
  return (
    <aside
      ref={panel}
      aria-label="Feedback entry"
      className="flex min-w-0 flex-col gap-3 bg-panel p-5 @min-[860px]:flex-[1_1_340px] @min-[860px]:overflow-y-auto"
    >
      <div className="flex items-center justify-between gap-2">
        <h2 ref={heading} tabIndex={-1} className="text-heading font-semibold">
          Entry
        </h2>
        <Button onClick={onClose}>Close</Button>
      </div>
      <p className="text-muted">
        On <Target entry={shown} workspaceId={workspaceId} />
      </p>
      {read.isError ? (
        <div className="-mx-5">
          <StaleNote error={read.error} onRetry={() => void read.refetch()} />
        </div>
      ) : null}
      <FeedbackEntry
        workspaceId={workspaceId}
        entry={shown}
        listKey={allFeedbackKey(workspaceId)}
        readAt={read.dataUpdatedAt || readAt}
        valueLines={read.data?.valueLines}
        correctionLines={read.data?.correctionLines}
        onRemoved={onRemoved}
      />
    </aside>
  );
}

type Panel = { kind: "add" } | { kind: "entry"; id: string } | null;

export function FeedbackPage() {
  const { workspaceId, projectId } = useParams({ from: FROM });
  const search = useSearch({ from: FROM });
  const navigate = useNavigate({ from: FROM });
  const keyInput = useRef<HTMLInputElement>(null);
  const tableElement = useRef<HTMLDivElement>(null);
  const addButton = useRef<HTMLButtonElement>(null);
  const opener = useRef<HTMLElement | null>(null);
  const keysId = useId();
  const { feedback, rows, readAt, refresh, listKey } = useProjectFeedback(
    workspaceId,
    projectId,
    search,
  );
  const configs = useFeedbackConfigs(workspaceId);
  const suggestions = useFeedbackKeySuggestions(workspaceId, projectId);
  const [panel, setPanel] = useState<Panel>(null);
  const handBack = useRef(false);
  useEffect(() => {
    if (panel === null && handBack.current) {
      addButton.current?.focus();
      handBack.current = false;
    }
  }, [panel]);

  const onOpen = useCallback((entry: Feedback, button: HTMLElement) => {
    opener.current = button;
    setPanel({ kind: "entry", id: entry.id });
  }, []);
  const columns = useMemo(() => columnsFor(workspaceId), [workspaceId]);

  const applyFilters = (next: Partial<FeedbackSearch>) =>
    void navigate({ search: (current) => ({ ...current, ...next }), replace: true });
  const onSearch = useCallback(
    (text: string | undefined) =>
      void navigate({ search: (current) => ({ ...current, key: text }), replace: true }),
    [navigate],
  );

  // Clear filters goes away once pressed, and the keyboard's place must not go with it.
  const clearFilters = () => {
    applyFilters({ key: undefined, source: undefined });
    keyInput.current?.focus();
  };

  const refreshList = () => {
    refresh();
    tableElement.current?.focus();
  };

  const closeEntry = () => {
    const button = opener.current;
    setPanel(null);
    if (button?.isConnected) {
      button.focus();
    } else {
      tableElement.current?.focus();
    }
  };

  const toTable = useCallback(
    () => (tableElement.current ?? document.querySelector<HTMLElement>("main h1"))?.focus(),
    [],
  );

  const removed = () => {
    setPanel(null);
    toTable();
  };

  // After the commit that drops the panel, so the table is what is on the page by then.
  const panelTookFocus = useCallback(() => queueMicrotask(toTable), [toTable]);

  const hasRows = rows.length > 0;
  const openEntry = panel?.kind === "entry" ? rows.find((row) => row.id === panel.id) : undefined;
  // A filter or a refresh that drops the row closes its panel for good, or the panel would
  // come back when the row did and take the keyboard from wherever it has gone.
  if (panel?.kind === "entry" && openEntry === undefined) {
    setPanel(null);
  }
  const panelOpen = panel?.kind === "add" || openEntry !== undefined;
  const suggestedKeys = [
    ...new Set([...(configs.data?.items ?? []).map((item) => item.feedback_key), ...suggestions]),
  ].sort();

  return (
    <>
      <PageHeader title="Feedback">
        <SearchBox
          label="Filter by key"
          value={search.key}
          onSearch={onSearch}
          inputRef={keyInput}
          list={keysId}
        />
        <datalist id={keysId}>
          {suggestedKeys.map((name) => (
            <option key={name} value={name}>
              {name}
            </option>
          ))}
        </datalist>
      </PageHeader>
      <div className="flex flex-wrap items-center gap-x-3 gap-y-2 px-5 pt-3 text-muted">
        <label className="flex items-center gap-2 text-label">
          Source
          <select
            value={search.source ?? ""}
            onChange={(event) => {
              const source = event.target.value;
              applyFilters({
                source: source === "" ? undefined : (source as FeedbackSource),
              });
            }}
            className={`${FIELD} w-auto`}
          >
            <option value="">All sources</option>
            {SOURCES.map((source) => (
              <option key={source} value={source}>
                {source}
              </option>
            ))}
          </select>
        </label>
        <output className="empty:-mr-3">
          {hasRows || feedback.isSuccess ? (
            <>
              <MonoValue>{rows.length.toLocaleString("en-US")}</MonoValue> loaded
              {feedback.hasNextPage ? ", more to load" : ""}
            </>
          ) : null}
        </output>
        <Button onClick={refreshList}>Refresh</Button>
        <Button
          ref={addButton}
          strong
          onClick={() => {
            setPanel({ kind: "add" });
          }}
        >
          Add feedback
        </Button>
      </div>
      {feedback.isError && hasRows ? (
        <div className="pt-2">
          <StaleNote
            error={feedback.error}
            onRetry={() =>
              void (feedback.isFetchNextPageError ? feedback.fetchNextPage() : feedback.refetch())
            }
            focusAfter={() => tableElement.current}
          />
        </div>
      ) : null}
      <div className="@container flex min-h-64 flex-1 flex-col">
        <div className="flex min-h-0 flex-1 flex-col @min-[860px]:flex-row">
          <section
            aria-label="Entries"
            className={`flex min-h-64 min-w-0 flex-col @min-[860px]:h-auto @min-[860px]:flex-[999_1_520px] ${panelOpen ? "h-[55dvh]" : "flex-1"}`}
          >
            {hasRows ? (
              <OpenEntry value={onOpen}>
                <ReadAt value={readAt}>
                  <OpenedEntry value={panel?.kind === "entry" ? panel.id : undefined}>
                    <DataTable
                      label="Feedback"
                      columns={columns}
                      data={rows}
                      getRowId={getRowId}
                      template={GRID}
                      minWidth={MIN_WIDTH}
                      selectedRowId={panel?.kind === "entry" ? panel.id : undefined}
                      rowHasAttention={(row) => row.is_error === true}
                      hasMore={feedback.hasNextPage}
                      loadingMore={feedback.isFetchingNextPage}
                      onLoadMore={
                        feedback.isFetchNextPageError ? undefined : feedback.fetchNextPage
                      }
                      listKey={listKey}
                      tableRef={tableElement}
                    />
                  </OpenedEntry>
                </ReadAt>
              </OpenEntry>
            ) : feedback.isPending || feedback.isPlaceholderData ? (
              <StateView kind="loading" />
            ) : feedback.isError ? (
              <StateView
                kind="error"
                error={feedback.error}
                onRetry={() => void feedback.refetch()}
              />
            ) : (
              <NothingHere search={search} onClear={clearFilters} />
            )}
          </section>
          {openEntry ? (
            <EntryPanel
              key={openEntry.id}
              workspaceId={workspaceId}
              entry={openEntry}
              readAt={readAt}
              onClose={closeEntry}
              onRemoved={removed}
              onFocusLost={panelTookFocus}
            />
          ) : null}
          {panel?.kind === "add" ? (
            <aside
              aria-label="Add feedback"
              className="flex min-w-0 flex-col gap-3 bg-panel p-5 @min-[860px]:flex-[1_1_340px] @min-[860px]:overflow-y-auto"
            >
              <h2 className="text-heading font-semibold">Add feedback on this project</h2>
              <FeedbackForm
                workspaceId={workspaceId}
                target={{ project_id: projectId }}
                listKey={allFeedbackKey(workspaceId)}
                suggestions={suggestions}
                onDone={() => {
                  handBack.current = true;
                  setPanel(null);
                }}
              />
            </aside>
          ) : null}
        </div>
      </div>
    </>
  );
}
