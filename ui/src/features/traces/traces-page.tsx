import { useQuery } from "@tanstack/react-query";
import { Link, useNavigate, useParams, useSearch } from "@tanstack/react-router";
import { createContext, useCallback, useContext, useMemo, useRef, useState } from "react";

import { inWorkspace } from "../../api/client.ts";
import { ApiError, isNotFound } from "../../api/errors.ts";
import { Button } from "../../design/button.tsx";
import { DataTable, type DataColumn, ROW_LINK } from "../../design/data-table.tsx";
import { formatCost, formatDuration, formatTokens } from "../../design/format.ts";
import { PageHeader } from "../../design/page-header.tsx";
import { SearchBox } from "../../design/search-box.tsx";
import { StaleNote, StateView } from "../../design/state-view.tsx";
import { StatusText } from "../../design/status-text.tsx";
import { TimeRange, type TimeRangeValue } from "../../design/time-range.tsx";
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
import { type TraceRow, isRootless, rootStateWord, rowHasAttention } from "./trace-row.ts";
import type { AnswerWord } from "../trace/verdict.ts";
import { useAnswers } from "./use-answers.ts";
import { projectKey, useRuns } from "./use-runs.ts";

const GRID = "minmax(180px, 2fr) 90px 90px 100px 90px 80px 80px";
const MIN_WIDTH = 742;

const FROM = "/w/$workspaceId/p/$projectId/traces";

/**
 * When the rows were read. It reaches the cells around the table and not through the
 * columns: a new column is a new component type, so every poll would remount the row
 * links and drop the keyboard focus.
 */
const ReadAt = createContext(0);

/** What was said of each answer, by head run: it arrives after the rows, and like ReadAt. */
const Answers = createContext<ReadonlyMap<string, AnswerWord>>(new Map());

function Answer({ runId }: { runId: string }) {
  const word = useContext(Answers).get(runId);
  return word ? (
    <span className={word.wanted ? "text-mark" : "font-medium text-accent"}>{word.text}</span>
  ) : (
    <span className="text-muted">-</span>
  );
}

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
        <>
          <span className="block truncate">
            <Link
              to="/w/$workspaceId/traces/$traceId"
              params={{ workspaceId, traceId: row.traceId }}
              search={runsView ? { step: row.runId } : {}}
              className={ROW_LINK}
            >
              {row.name ?? <span className="font-normal text-muted">unnamed</span>}
            </Link>
          </span>
          {rootStateWord(row.rootState) === null ? null : (
            <>
              {" "}
              <span className="relative z-1 block truncate text-label text-muted">
                {rootStateWord(row.rootState)}
              </span>
            </>
          )}
          {row.parentMissing ? (
            <>
              {" "}
              <span
                title="Its parent was never received; listed as a root since its trace went quiet"
                className="relative z-1 block truncate text-label text-muted"
              >
                parent missing
              </span>
            </>
          ) : null}
        </>
      ),
    },
    { id: "status", header: "Status", cell: (row) => <Outcome row={row} /> },
    { id: "answer", header: "Answer", cell: (row) => <Answer runId={row.runId} /> },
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
      // A rootless trace's latency is not 0 and not missing data: nobody knows it.
      cell: (row) =>
        isRootless(row) && row.latencyMs === null ? (
          <span className="text-muted">unknown</span>
        ) : (
          <MonoValue>{formatDuration(row.latencyMs)}</MonoValue>
        ),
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

/** The status of the row, with the failures among its runs in accent. */
function Outcome({ row }: { row: TraceRow }) {
  return (
    <>
      <StatusText status={row.status} />
      {row.failedRuns > 0 ? (
        <>
          {" "}
          <span className="block text-label font-medium text-accent">
            {row.failedRuns.toLocaleString("en-US")} failed
          </span>
        </>
      ) : null}
    </>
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

function useProject(workspaceId: string, projectId: string, enabled: boolean) {
  return useQuery({
    queryKey: projectKey(workspaceId, projectId),
    queryFn: ({ signal }) =>
      inWorkspace(workspaceId).get("/projects/{project_id}", {
        path: { project_id: projectId },
        signal,
      }),
    enabled,
  });
}

function NothingHere({
  search,
  project,
  now,
  onClear,
  onWiden,
}: {
  search: TracesSearch;
  project: ReturnType<typeof useProject>;
  now: number;
  onClear: () => void;
  onWiden: () => void;
}) {
  // Waits even when filtered: a project that does not exist has no filters to clear.
  if (project.isPending) {
    return <StateView kind="loading" />;
  }
  if (isNarrowed(search)) {
    return (
      <StateView kind="empty" title="Nothing matches these filters">
        <Button strong onClick={onClear} className="-ml-2.5">
          Clear filters
        </Button>
      </StateView>
    );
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
  const { runs, rows, readAt, refresh, listKey, matching, source } = useRuns(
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
      unwanted: current.unwanted,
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
  const live = pagesLoaded === 1 && endsAtNow(search) && !selecting;
  const answers = useAnswers(workspaceId, rows, live);
  const hasRows = rows.length > 0;
  // The run query answers an empty page for an unknown project and refuses an id that is
  // not a UUID, where getProject answers 404: only that read tells.
  const projectRefused = refusedField?.startsWith("project_ids") === true;
  const listEmpty =
    !hasRows && !runs.isPending && !runs.isPlaceholderData && (!runs.isError || projectRefused);
  const project = useProject(workspaceId, projectId, listEmpty);
  const projectGone = isNotFound(project.error);
  const countKnown = hasRows || (runs.isSuccess && !project.isPending && !projectGone);
  // queryRuns reads each root alone, so a sort other than time is a narrower list: L4.
  const narrowerSort = source === "runs" && !runsView;

  return (
    <>
      <PageHeader title={runsView ? "Runs" : "Traces"}>
        <SearchBox label="Search traces" value={search.q} onSearch={onSearch} />
      </PageHeader>
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1 px-5 pt-3 text-muted">
        {/* Always there: a live region only speaks when text changes inside it. */}
        <output className="empty:-mr-3">
          {countKnown ? (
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
          aria-pressed={search.unwanted === true}
          onClick={() =>
            change((current) => ({ ...current, unwanted: current.unwanted ? undefined : true }))
          }
          className="aria-pressed:bg-soft aria-pressed:text-accent aria-pressed:underline"
        >
          Not wanted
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
          showing={runs.data?.pages[0]?.window}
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
        source={runsView ? "every run" : narrowerSort ? "root runs" : "traces"}
      />
      {narrowerSort ? (
        <p className="px-5 pt-2 text-muted">
          Traces without a root are not in this sort. Filters, search and Errors only read each root
          run alone here.
        </p>
      ) : null}
      {filtersShown ? (
        <FiltersPanel
          fields={parseFilterFields(search)}
          refusal={refusal}
          note={source === "traces" ? "A trace matches when any of its runs matches." : null}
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
          <Answers value={answers}>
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
          </Answers>
        </ReadAt>
      ) : projectGone ? (
        <StateView kind="error" error={project.error} />
      ) : runs.isPending || runs.isPlaceholderData || (projectRefused && project.isPending) ? (
        <StateView kind="loading" />
      ) : runs.isError ? (
        refusal && filtersShown ? null : (
          <StateView kind="error" error={runs.error} onRetry={() => runs.refetch()} />
        )
      ) : (
        <NothingHere
          search={search}
          project={project}
          now={readAt}
          onClear={clearFilters}
          onWiden={widenRange}
        />
      )}
    </>
  );
}
