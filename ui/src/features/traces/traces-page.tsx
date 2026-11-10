import { useQuery } from "@tanstack/react-query";
import { Link, useNavigate, useParams, useSearch } from "@tanstack/react-router";
import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
} from "react";

import { inWorkspace } from "../../api/client.ts";
import { ApiError } from "../../api/errors.ts";
import { workspaceKey } from "../../api/query-client.ts";
import { Button } from "../../design/button.tsx";
import { DataTable, type DataColumn, ROW_LINK } from "../../design/data-table.tsx";
import { formatCost, formatDuration, formatTokens } from "../../design/format.ts";
import { PageHeader } from "../../design/page-header.tsx";
import { StaleNote, StateView } from "../../design/state-view.tsx";
import { StatusText } from "../../design/status-text.tsx";
import { TimeRange, type TimeRangeValue } from "../../design/time-range.tsx";
import { useDebounced } from "../../design/use-debounced.ts";
import { MonoValue, TimeAgo } from "../../design/values.tsx";
import {
  BulkActions,
  SELECT_COLUMN,
  SELECT_TEMPLATE,
  SELECT_WIDTH,
  TicksProvider,
  useBulkSelection,
} from "./bulk-actions.tsx";
import { FiltersPanel } from "./filters-panel.tsx";
import {
  type FilterFields,
  type SortField,
  type TracesSearch,
  endsAtNow,
  isNarrowed,
  panelFilterCount,
  parseFilterFields,
  withoutFilters,
} from "./search.ts";
import { type TraceRow, rowHasAttention } from "./trace-row.ts";
import { useRuns } from "./use-runs.ts";

const GRID = "minmax(180px, 2fr) 90px 100px 90px 80px 80px";
const MIN_WIDTH = 640;
const SEARCH_DELAY_MS = 300;

const FROM = "/w/$workspaceId/p/$projectId/traces";

/**
 * When the rows were read. It reaches the cells around the table and not through the
 * columns: a new column is a new component type, so every poll would remount the row
 * links and drop the keyboard focus.
 */
const ReadAt = createContext(0);

function Started({ value }: { value: string }) {
  return (
    <span className="text-muted">
      <TimeAgo value={value} now={useContext(ReadAt)} />
    </span>
  );
}

function columnsFor(
  workspaceId: string,
  runsView: boolean,
  selecting: boolean,
): DataColumn<TraceRow>[] {
  return [
    ...(selecting ? [SELECT_COLUMN] : []),
    {
      id: "name",
      header: runsView ? "Run" : "Trace",
      sortField: "name",
      opensRow: true,
      cell: (row) => (
        <Link
          to="/w/$workspaceId/traces/$traceId"
          params={{ workspaceId, traceId: row.traceId }}
          search={runsView ? { step: row.id } : {}}
          className={ROW_LINK}
        >
          {row.name ?? <span className="font-normal text-muted">unnamed</span>}
        </Link>
      ),
    },
    { id: "status", header: "Status", cell: (row) => <StatusText status={row.status} /> },
    {
      id: "started",
      header: "Started",
      sortField: "start_time",
      cell: (row) => <Started value={row.startedAt} />,
    },
    {
      id: "latency",
      header: "Latency",
      align: "right",
      sortField: "latency_ms",
      cell: (row) => <MonoValue>{formatDuration(row.latencyMs)}</MonoValue>,
    },
    {
      id: "tokens",
      header: "Tokens",
      align: "right",
      sortField: "total_tokens",
      cell: (row) => <MonoValue>{formatTokens(row.tokens)}</MonoValue>,
    },
    {
      id: "cost",
      header: "Cost",
      align: "right",
      sortField: "total_cost",
      cell: (row) => <MonoValue>{formatCost(row.costUsd)}</MonoValue>,
    },
  ];
}

const getRowId = (row: TraceRow) => row.id;

function SearchBox({
  value,
  onSearch,
}: {
  value: string | undefined;
  onSearch: (text: string | undefined) => void;
}) {
  const [text, setText] = useState(value ?? "");
  const settled = useDebounced(text.trim(), SEARCH_DELAY_MS);
  const sent = useRef(value ?? "");

  useEffect(() => {
    if (settled !== sent.current) {
      sent.current = settled;
      onSearch(settled || undefined);
    }
  }, [settled, onSearch]);

  // The URL can change from elsewhere: Clear filters, or the back button.
  useEffect(() => {
    if ((value ?? "") !== sent.current) {
      sent.current = value ?? "";
      setText(value ?? "");
    }
  }, [value]);

  return (
    <label className="ml-auto flex min-w-45 flex-[0_1_280px] items-center">
      <span className="sr-only">Search traces</span>
      <input
        type="search"
        placeholder="Search traces"
        value={text}
        onChange={(event) => setText(event.target.value)}
        className="h-11 w-full rounded-md border border-muted bg-panel px-3 text-ink"
      />
    </label>
  );
}

function SendTraces({ projectName }: { projectName: string }) {
  const { origin } = window.location;
  return (
    <>
      <p>Point an SDK at this server, and traces appear here.</p>
      <pre className="mt-2 rounded-md bg-panel p-3 font-mono text-label leading-[1.55] wrap-anywhere whitespace-pre-wrap text-ink">
        {[
          "LANGSMITH_TRACING=true",
          `LANGSMITH_ENDPOINT=${origin}/langsmith`,
          `LANGSMITH_PROJECT=${projectName}`,
          "",
          `OTEL_EXPORTER_OTLP_ENDPOINT=${origin}`,
          `OTEL_EXPORTER_OTLP_HEADERS=Langsmith-Project=${encodeURIComponent(projectName)}`,
        ].join("\n")}
      </pre>
      <p className="mt-2">
        Outside local mode, also set LANGSMITH_API_KEY, or add x-api-key to the OTLP headers.
      </p>
    </>
  );
}

function NothingHere({
  search,
  workspaceId,
  projectId,
  now,
  onClear,
  onWiden,
}: {
  search: TracesSearch;
  workspaceId: string;
  projectId: string;
  now: number;
  onClear: () => void;
  onWiden: () => void;
}) {
  const project = useQuery({
    queryKey: workspaceKey(workspaceId, "project", projectId),
    queryFn: ({ signal }) =>
      inWorkspace(workspaceId).get("/projects/{project_id}", {
        path: { project_id: projectId },
        signal,
      }),
  });

  if (isNarrowed(search)) {
    return (
      <StateView kind="empty" title="Nothing matches these filters">
        <Button strong onClick={onClear} className="-ml-2.5">
          Clear filters
        </Button>
      </StateView>
    );
  }
  if (project.isPending) {
    return <StateView kind="loading" />;
  }
  if (project.isError) {
    return <StateView kind="error" error={project.error} onRetry={() => project.refetch()} />;
  }
  const lastRun = project.data.last_run_start_time;
  if (lastRun === null || lastRun === undefined) {
    return (
      <StateView kind="empty" title="No traces yet">
        <SendTraces projectName={project.data.name} />
      </StateView>
    );
  }
  return (
    <StateView kind="empty" title="No traces in this range">
      <p>
        The latest run started <TimeAgo value={lastRun} now={now} />.
      </p>
      {search.range === "30d" ? null : (
        <Button strong onClick={onWiden} className="-ml-2.5">
          Show 30 days
        </Button>
      )}
    </StateView>
  );
}

export function TracesPage() {
  const { workspaceId, projectId } = useParams({ from: FROM });
  const search = useSearch({ from: FROM });
  const navigate = useNavigate({ from: FROM });
  const [panelOpen, setPanelOpen] = useState(false);
  const [dismissedRefusal, setDismissedRefusal] = useState<string | null>(null);
  const filtersButton = useRef<HTMLButtonElement>(null);
  const tableElement = useRef<HTMLDivElement>(null);
  const bulkScope = `${workspaceId}/${projectId}`;
  const bulk = useBulkSelection(bulkScope);
  const { selecting, ticked, toggleRow } = bulk;
  const { runs, rows, readAt, refresh, listKey, matching } = useRuns(
    workspaceId,
    projectId,
    search,
    selecting,
  );
  const ticks = useMemo(() => ({ ticked, toggleRow }), [ticked, toggleRow]);

  const change = (next: (current: TracesSearch) => TracesSearch) =>
    void navigate({ search: next, replace: true });
  const onSearch = useCallback(
    (text: string | undefined) =>
      void navigate({ search: (current) => ({ ...current, q: text }), replace: true }),
    [navigate],
  );

  const runsView = search.view === "runs";
  const columns = useMemo(
    () => columnsFor(workspaceId, runsView, selecting),
    [workspaceId, runsView, selecting],
  );

  const field = (search.sort ?? "start_time") as string;
  const sort = { field, direction: search.dir ?? ("desc" as const) };
  const onSort = (next: string) =>
    change((current) => {
      const nextSort = next as SortField;
      const flips = next === field && current.dir !== "asc";
      return {
        ...current,
        sort: nextSort === "start_time" ? undefined : nextSort,
        dir: flips ? "asc" : undefined,
      };
    });

  const applyRange = (value: TimeRangeValue) =>
    change((current) => ({
      ...current,
      range: value.range === "24h" ? undefined : value.range,
      from: value.from,
      to: value.to,
    }));

  // These controls go away once pressed, and the keyboard's place must not go with them.
  const clearFilters = () => {
    setPanelOpen(false);
    change(withoutFilters);
    filtersButton.current?.focus();
  };

  const widenRange = () => {
    applyRange({ range: "30d" });
    filtersButton.current?.focus();
  };

  const refreshList = () => {
    refresh();
    tableElement.current?.focus();
  };

  const applyFilters = (fields: FilterFields) =>
    change((current) => ({
      ...withoutFilters(current),
      q: current.q,
      errors: current.errors,
      ...fields,
    }));

  const refusedField = runs.error instanceof ApiError ? runs.error.field : null;
  const refusal =
    runs.error instanceof ApiError && refusedField?.startsWith("filter")
      ? runs.error.message
      : null;
  // A refusal opens the panel once. Closed again, the refusal stands where the rows would be.
  const filtersShown = panelOpen || (refusal !== null && refusal !== dismissedRefusal);
  const toggleFilters = () => {
    setPanelOpen(!filtersShown);
    setDismissedRefusal(filtersShown ? refusal : null);
  };
  const activeFilters = panelFilterCount(search);
  const pagesLoaded = runs.data?.pages.length ?? 0;
  const hasRows = rows.length > 0;

  return (
    <>
      <PageHeader title={runsView ? "Runs" : "Traces"}>
        <SearchBox value={search.q} onSearch={onSearch} />
      </PageHeader>
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1 px-5 pt-3 text-muted">
        {/* Always there: a live region only speaks when text changes inside it. */}
        <output>
          {runs.isSuccess || hasRows ? (
            <>
              <MonoValue>{rows.length.toLocaleString("en-US")}</MonoValue> loaded
              {runs.hasNextPage ? ", more to load" : ""}
            </>
          ) : null}
        </output>
        <Button
          aria-pressed={search.errors === true}
          onClick={() =>
            change((current) => ({ ...current, errors: current.errors ? undefined : true }))
          }
          className="aria-pressed:bg-soft aria-pressed:text-accent aria-pressed:underline"
        >
          Errors only
        </Button>
        <Button
          aria-pressed={runsView}
          onClick={() =>
            change((current) => ({ ...current, view: current.view ? undefined : "runs" }))
          }
          className="aria-pressed:bg-sel aria-pressed:text-ink aria-pressed:underline"
        >
          Every run
        </Button>
        {hasRows ? (
          <Button
            aria-pressed={selecting}
            onClick={bulk.toggleSelecting}
            className="aria-pressed:bg-sel aria-pressed:text-ink aria-pressed:underline"
          >
            Select
          </Button>
        ) : null}
        <Button
          ref={filtersButton}
          aria-expanded={filtersShown}
          onClick={toggleFilters}
          className="aria-expanded:text-ink"
        >
          {activeFilters > 0 ? `Filters (${activeFilters})` : "Filters"}
        </Button>
        <TimeRange
          value={{ range: search.range ?? "24h", from: search.from, to: search.to }}
          onChange={applyRange}
        />
        {pagesLoaded > 1 || runs.isFetchNextPageError || (selecting && endsAtNow(search)) ? (
          <Button onClick={refreshList}>Refresh</Button>
        ) : null}
      </div>
      <BulkActions
        key={bulkScope}
        workspaceId={workspaceId}
        bulk={bulk}
        rows={rows}
        shown={selecting && hasRows}
        matching={matching}
      />
      {filtersShown ? (
        <FiltersPanel
          fields={parseFilterFields(search)}
          refusal={refusal}
          onApply={applyFilters}
          onClear={clearFilters}
        />
      ) : null}
      {runs.isError && hasRows ? (
        <div className="pt-2">
          <StaleNote
            error={runs.error}
            onRetry={() => (runs.isFetchNextPageError ? runs.fetchNextPage() : runs.refetch())}
          />
        </div>
      ) : null}
      {hasRows ? (
        <ReadAt value={readAt}>
          <TicksProvider value={ticks}>
            <DataTable
              label={runsView ? "Runs" : "Traces"}
              columns={columns}
              data={rows}
              getRowId={getRowId}
              template={selecting ? `${SELECT_TEMPLATE} ${GRID}` : GRID}
              minWidth={selecting ? MIN_WIDTH + SELECT_WIDTH : MIN_WIDTH}
              sort={sort}
              onSort={onSort}
              rowHasAttention={rowHasAttention}
              hasMore={runs.hasNextPage}
              loadingMore={runs.isFetchingNextPage}
              onLoadMore={runs.isFetchNextPageError ? undefined : runs.fetchNextPage}
              listKey={listKey}
              tableRef={tableElement}
            />
          </TicksProvider>
        </ReadAt>
      ) : runs.isPending || runs.isPlaceholderData ? (
        <StateView kind="loading" />
      ) : runs.isError ? (
        refusal && filtersShown ? null : (
          <StateView kind="error" error={runs.error} onRetry={() => runs.refetch()} />
        )
      ) : (
        <NothingHere
          search={search}
          workspaceId={workspaceId}
          projectId={projectId}
          now={readAt}
          onClear={clearFilters}
          onWiden={widenRange}
        />
      )}
    </>
  );
}
