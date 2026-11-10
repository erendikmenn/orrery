import { Link, useNavigate, useParams, useSearch } from "@tanstack/react-router";
import { type RefObject, useEffect, useMemo, useRef } from "react";

import { ApiError } from "../../api/errors.ts";
import { Button, STANDALONE_LINK } from "../../design/button.tsx";
import { type DataColumn, DataTable, ROW_LINK } from "../../design/data-table.tsx";
import { SelectField } from "../../design/field.tsx";
import { MISSING, formatCost, formatDuration, formatTokens } from "../../design/format.ts";
import { PageHeader } from "../../design/page-header.tsx";
import { StaleNote, StateView } from "../../design/state-view.tsx";
import { MonoValue } from "../../design/values.tsx";
import { LiveNote } from "../datasets/live-note.tsx";
import { useDataset } from "../datasets/queries.ts";
import { useDatasetOptions } from "../rules/queries.ts";
import { useRetryFocus } from "../rules/retry-focus.ts";
import { type Experiment, useExperimentList } from "./queries.ts";
import { experimentState, formatRate, formatScore, topFeedbackKeys } from "./view.ts";

const FROM = "/w/$workspaceId/experiments";
const FEEDBACK_COLUMNS = 3;
// Examples holds "12,000 / 25,000" at 12 px mono; the rest fit by their own numbers.
const BASE_GRID = "minmax(180px, 2fr) minmax(120px, 1fr) 60px 110px 110px 60px 70px 70px 80px";
const BASE_WIDTH = 980;
const FEEDBACK_WIDTH = 90;

/** One read per visible row, shared by the rows of one dataset. It may have been deleted. */
function DatasetName({ workspaceId, id }: { workspaceId: string; id: string }) {
  const dataset = useDataset(workspaceId, id);
  if (dataset.data) {
    const { name } = dataset.data.value;
    return (
      <span title={name} className="text-muted">
        {name}
      </span>
    );
  }
  if (dataset.error instanceof ApiError && dataset.error.status === 404) {
    return (
      <span title={id} className="text-muted">
        deleted
      </span>
    );
  }
  return <MonoValue>{id.slice(0, 8)}</MonoValue>;
}

/** A number in a column that can cut it, with all of it on hover: docs/ui.md section 2.6. */
function Figure({ text }: { text: string }) {
  return (
    <span title={text}>
      <MonoValue>{text}</MonoValue>
    </span>
  );
}

function columnsFor(workspaceId: string, feedbackKeys: string[]): DataColumn<Experiment>[] {
  return [
    {
      id: "name",
      header: "Name",
      opensRow: true,
      cell: (row) => (
        <Link
          to="/w/$workspaceId/experiments/$experimentId"
          params={{ workspaceId, experimentId: row.id }}
          title={row.name}
          className={ROW_LINK}
        >
          {row.name}
        </Link>
      ),
    },
    {
      id: "dataset",
      header: "Dataset",
      cell: (row) => <DatasetName workspaceId={workspaceId} id={row.dataset_id} />,
    },
    {
      id: "runner",
      header: "Runner",
      cell: (row) => <span className="text-muted">{row.runner}</span>,
    },
    {
      id: "status",
      header: "Status",
      cell: (row) => {
        const { word, attention } = experimentState(row);
        return (
          <span title={word} className={attention ? "font-medium text-accent" : "text-muted"}>
            {word}
          </span>
        );
      },
    },
    {
      id: "examples",
      header: "Examples",
      align: "right",
      cell: (row) => (
        <Figure
          text={`${formatTokens(row.example_count)}${
            row.planned_example_count === null || row.planned_example_count === undefined
              ? ""
              : ` / ${formatTokens(row.planned_example_count)}`
          }`}
        />
      ),
    },
    {
      id: "errors",
      header: "Errors",
      align: "right",
      cell: (row) => (
        <span className={row.aggregates.error_count > 0 ? "font-medium text-accent" : ""}>
          <MonoValue>{formatRate(row.aggregates.error_rate)}</MonoValue>
        </span>
      ),
    },
    {
      id: "p50",
      header: "p50",
      align: "right",
      cell: (row) => <MonoValue>{formatDuration(row.aggregates.latency_p50_ms)}</MonoValue>,
    },
    {
      id: "tokens",
      header: "Tokens",
      align: "right",
      cell: (row) => <Figure text={formatTokens(row.aggregates.total_tokens)} />,
    },
    {
      id: "cost",
      header: "Cost",
      align: "right",
      cell: (row) => <Figure text={formatCost(row.aggregates.total_cost)} />,
    },
    ...feedbackKeys.map((key): DataColumn<Experiment> => ({
      id: `feedback:${key}`,
      header: key,
      align: "right",
      cell: (row) => {
        const stats = row.aggregates.feedback_stats[key];
        return <MonoValue>{stats ? formatScore(stats.avg) : MISSING}</MonoValue>;
      },
    })),
  ];
}

const getRowId = (row: Experiment) => row.id;

function DatasetFilter({
  workspaceId,
  value,
  selectRef,
  onChange,
}: {
  workspaceId: string;
  value: string | undefined;
  selectRef: RefObject<HTMLSelectElement | null>;
  onChange: (dataset: string | undefined) => void;
}) {
  const { query, options } = useDatasetOptions(workspaceId, true);
  const missing = value !== undefined && !options.some((item) => item.id === value);
  const pressed = useRef(false);
  const last = !query.hasNextPage;
  const retrying = useRetryFocus(!query.isFetching, () => selectRef.current);

  // Load more goes away with the last page: section 2.6 of docs/ui.md.
  useEffect(() => {
    if (pressed.current && last) {
      pressed.current = false;
      selectRef.current?.focus();
    }
  }, [last, selectRef]);

  return (
    <div className="flex flex-wrap items-end gap-2">
      <SelectField
        ref={selectRef}
        label="Dataset"
        className="min-w-48"
        value={value ?? ""}
        onChange={(event) => onChange(event.target.value || undefined)}
      >
        <option value="">All datasets</option>
        {missing ? <option value={value}>{value}</option> : null}
        {options.map((item) => (
          <option key={item.id} value={item.id}>
            {item.name}
          </option>
        ))}
      </SelectField>
      {query.isPending ? (
        <span className="min-h-11 content-center">Loading datasets ...</span>
      ) : null}
      {query.hasNextPage ? (
        <Button
          aria-disabled={query.isFetchingNextPage}
          onClick={() => {
            if (!query.isFetchingNextPage) {
              pressed.current = true;
              void query.fetchNextPage();
            }
          }}
        >
          {query.isFetchingNextPage ? "Loading ..." : "Load more datasets"}
        </Button>
      ) : null}
      {query.isError ? (
        <div className="-mx-5 basis-full">
          {query.data === undefined ? (
            <StateView kind="error" error={query.error} onRetry={retrying(() => query.refetch())} />
          ) : (
            // Load more stays and retries the next page itself.
            <StaleNote
              error={query.error}
              onRetry={query.isFetchNextPageError ? undefined : retrying(() => query.refetch())}
            />
          )}
        </div>
      ) : null}
    </div>
  );
}

export function ExperimentsPage() {
  const { workspaceId } = useParams({ from: FROM });
  const search = useSearch({ from: FROM });
  const navigate = useNavigate({ from: FROM });
  const { experiments, rows } = useExperimentList(workspaceId, search.dataset);
  const feedbackKeys = useMemo(() => topFeedbackKeys(rows, FEEDBACK_COLUMNS), [rows]);
  const columns = useMemo(() => columnsFor(workspaceId, feedbackKeys), [workspaceId, feedbackKeys]);
  const hasRows = rows.length > 0;
  const filter = useRef<HTMLSelectElement>(null);
  const newLink = useRef<HTMLAnchorElement>(null);
  const clearing = useRef(false);
  const retrying = useRetryFocus(!experiments.isFetching, () => newLink.current);

  const choose = (dataset: string | undefined) => {
    void navigate({ to: FROM, params: { workspaceId }, search: dataset ? { dataset } : {} });
  };

  // Clear filter goes away once pressed: section 2.6 of docs/ui.md.
  useEffect(() => {
    if (clearing.current && search.dataset === undefined) {
      clearing.current = false;
      filter.current?.focus();
    }
  }, [search.dataset]);

  const template = `${BASE_GRID}${" 80px".repeat(feedbackKeys.length)}`;
  const minWidth = BASE_WIDTH + FEEDBACK_WIDTH * feedbackKeys.length;

  return (
    <>
      <PageHeader title="Experiments">
        <Link
          ref={newLink}
          to="/w/$workspaceId/experiments/new"
          params={{ workspaceId }}
          search={search.dataset ? { dataset: search.dataset } : {}}
          className={`${STANDALONE_LINK} ml-auto`}
        >
          New experiment
        </Link>
      </PageHeader>
      <div className="flex flex-wrap items-end gap-x-3 gap-y-1 px-5 pt-3 text-muted">
        <DatasetFilter
          workspaceId={workspaceId}
          value={search.dataset}
          selectRef={filter}
          onChange={choose}
        />
        <output className="min-h-11 content-center">
          {(experiments.isSuccess && !experiments.isPlaceholderData) || hasRows ? (
            <>
              <MonoValue>{rows.length.toLocaleString("en-US")}</MonoValue> loaded
              {experiments.hasNextPage ? ", more to load" : ""}
            </>
          ) : null}
        </output>
      </div>
      <LiveNote className="pt-2">
        {experiments.isError && hasRows ? (
          <StaleNote
            error={experiments.error}
            onRetry={retrying(() =>
              experiments.isFetchNextPageError
                ? experiments.fetchNextPage()
                : experiments.refetch(),
            )}
          />
        ) : null}
      </LiveNote>
      {hasRows ? (
        <DataTable
          label="Experiments"
          columns={columns}
          data={rows}
          getRowId={getRowId}
          template={template}
          minWidth={minWidth}
          hasMore={experiments.hasNextPage}
          loadingMore={experiments.isFetchingNextPage}
          onLoadMore={experiments.isFetchNextPageError ? undefined : experiments.fetchNextPage}
          listKey={search.dataset ?? ""}
        />
      ) : experiments.isPending || experiments.isPlaceholderData ? (
        <StateView kind="loading" />
      ) : experiments.isError ? (
        <StateView
          kind="error"
          error={experiments.error}
          onRetry={retrying(() => experiments.refetch())}
        />
      ) : search.dataset ? (
        <StateView kind="empty" title="No experiments on this dataset">
          <Button
            className="-ml-2.5"
            onClick={() => {
              clearing.current = true;
              choose(undefined);
            }}
          >
            Clear filter
          </Button>
        </StateView>
      ) : (
        <StateView kind="empty" title="No experiments yet">
          <p>
            Run one here with New experiment, or from code with the SDK's{" "}
            <span className="font-mono text-label">evaluate()</span>.
          </p>
        </StateView>
      )}
    </>
  );
}
