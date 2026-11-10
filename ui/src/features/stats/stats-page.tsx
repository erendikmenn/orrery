import { useParams, useNavigate, useSearch } from "@tanstack/react-router";
import { useEffect, useRef, useState } from "react";

import { ApiError } from "../../api/errors.ts";
import { Button } from "../../design/button.tsx";
import { DataTable, type DataColumn } from "../../design/data-table.tsx";
import {
  MISSING,
  formatCost,
  formatDuration,
  formatRate,
  formatTokens,
} from "../../design/format.ts";
import { PageHeader } from "../../design/page-header.tsx";
import { StaleNote, StateView } from "../../design/state-view.tsx";
import { TOOLBAR_FIELD, TimeRange, type TimeRangeValue } from "../../design/time-range.tsx";
import { MonoValue } from "../../design/values.tsx";
import { type StatsInterval, allowedIntervals, chooseInterval, intervalToKeep } from "./search.ts";
import { StatsCharts } from "./stats-charts.tsx";
import {
  type FeedbackKeyStats,
  type FeedbackStats,
  type StatsBucket,
  useStats,
} from "./use-stats.ts";

const FROM = "/w/$workspaceId/p/$projectId/stats";

const INTERVAL_LABELS: Record<StatsInterval, string> = {
  "1m": "1 min",
  "5m": "5 min",
  "15m": "15 min",
  "1h": "1 h",
  "6h": "6 h",
  "1d": "1 d",
};

const QUANTILE_SAMPLE_ABOVE = 8192;
const STILL_WORKING_AFTER_MS = 5000;

/** Mounted while a refresh or a changed filter reads, with data on screen. */
function Reading() {
  const [stillWorking, setStillWorking] = useState(false);
  useEffect(() => {
    const timer = setTimeout(() => setStillWorking(true), STILL_WORKING_AFTER_MS);
    return () => clearTimeout(timer);
  }, []);
  return <>{stillWorking ? "Still working" : "Reading ..."}</>;
}

function Fact({
  label,
  value,
  attention = false,
}: {
  label: string;
  value: string;
  attention?: boolean;
}) {
  return (
    <div className="flex gap-1.5">
      <dt className="text-muted">{label}</dt>
      <dd className={attention ? "font-medium text-accent" : ""}>{value}</dd>
    </div>
  );
}

function Totals({ totals }: { totals: StatsBucket }) {
  const failed = totals.error_count > 0;
  return (
    <dl className="flex flex-wrap gap-x-4 gap-y-1 px-5 pt-3 font-mono text-label">
      <Fact label="Runs" value={totals.run_count.toLocaleString("en-US")} />
      <Fact label="Errors" value={totals.error_count.toLocaleString("en-US")} attention={failed} />
      <Fact label="Error rate" value={formatRate(totals.error_rate)} attention={failed} />
      {/* Beside the run counts and never added to them: a rootless trace has no root run. */}
      <Fact label="Rootless traces" value={totals.rootless_trace_count.toLocaleString("en-US")} />
      <Fact
        label="Rootless with errors"
        value={totals.rootless_error_trace_count.toLocaleString("en-US")}
        attention={totals.rootless_error_trace_count > 0}
      />
      <Fact label="p50" value={formatDuration(totals.latency_p50_ms)} />
      <Fact label="p99" value={formatDuration(totals.latency_p99_ms)} />
      <Fact label="Tokens" value={formatTokens(totals.total_tokens)} />
      <Fact label="Cost" value={formatCost(totals.total_cost)} />
    </dl>
  );
}

type FeedbackRow = FeedbackKeyStats & { key: string };

const orderedFeedback = (stats: FeedbackStats): FeedbackRow[] =>
  Object.entries(stats)
    .map(([key, value]) => ({ ...value, key }))
    .sort((one, other) => other.n - one.n || one.key.localeCompare(other.key));

const FEEDBACK_KEY_LIMIT = 100;
const FEEDBACK_VALUE_LIMIT = 20;

const valuesOf = (row: FeedbackRow): [string, number][] =>
  Object.entries(row.values ?? {}).sort(
    (one, other) => other[1] - one[1] || one[0].localeCompare(other[0]),
  );

function Values({ row }: { row: FeedbackRow }) {
  const entries = valuesOf(row);
  if (entries.length === 0) {
    return <MonoValue>{MISSING}</MonoValue>;
  }
  const text = entries.map(([label, count]) => `${label} ${count}`).join(", ");
  return (
    <span className="font-mono text-label" title={text}>
      {text}
    </span>
  );
}

function FeedbackCount({
  count,
  attention = false,
}: {
  count: number | undefined;
  attention?: boolean;
}) {
  return (
    <span className={attention && (count ?? 0) > 0 ? "font-medium text-accent" : undefined}>
      <MonoValue>{count === undefined ? MISSING : count.toLocaleString("en-US")}</MonoValue>
    </span>
  );
}

const FEEDBACK_COLUMNS: DataColumn<FeedbackRow>[] = [
  {
    id: "key",
    header: "Key",
    cell: (row) => (
      <span className="font-mono text-label" title={row.key}>
        {row.key}
      </span>
    ),
  },
  {
    id: "entries",
    header: "Entries",
    align: "right",
    cell: (row) => <MonoValue>{row.n.toLocaleString("en-US")}</MonoValue>,
  },
  {
    id: "avg",
    header: "Average",
    align: "right",
    cell: (row) => <MonoValue>{row.avg == null ? MISSING : row.avg.toFixed(2)}</MonoValue>,
  },
  { id: "values", header: "Values", cell: (row) => <Values row={row} /> },
  {
    id: "errors",
    header: "Errors",
    align: "right",
    cell: (row) => <FeedbackCount count={row.errors} attention />,
  },
  {
    id: "comments",
    header: "Comments",
    align: "right",
    cell: (row) => <FeedbackCount count={row.comments} />,
  },
];

const FEEDBACK_GRID = "minmax(120px, 1.5fr) 64px 72px minmax(160px, 3fr) 56px 80px";
const FEEDBACK_MIN_WIDTH = 640;

const feedbackRowId = (row: FeedbackRow) => row.key;

function FeedbackTable({ title, stats }: { title: string; stats: FeedbackStats }) {
  const rows = orderedFeedback(stats);
  if (rows.length === 0) {
    return null;
  }
  const atLimit =
    rows.length >= FEEDBACK_KEY_LIMIT ||
    rows.some((row) => valuesOf(row).length >= FEEDBACK_VALUE_LIMIT);
  return (
    <section className="flex flex-col">
      <h2 className="px-5 pt-4 text-label font-medium text-muted">{title}</h2>
      {atLimit ? (
        <p className="px-5 pt-1 text-muted">
          At most 100 keys and 20 value labels are kept, the ones with the most entries.
        </p>
      ) : null}
      <DataTable
        label={title}
        columns={FEEDBACK_COLUMNS}
        data={rows}
        getRowId={feedbackRowId}
        template={FEEDBACK_GRID}
        minWidth={FEEDBACK_MIN_WIDTH}
        scrollable
      />
    </section>
  );
}

function FeedbackTables({ runs, project }: { runs: FeedbackStats; project: FeedbackStats }) {
  const hasAny = Object.keys(runs).length > 0 || Object.keys(project).length > 0;
  if (!hasAny) {
    return <p className="px-5 pt-4 pb-5 text-muted">No feedback in this range.</p>;
  }
  return (
    <>
      <FeedbackTable title="Feedback on runs in this range" stats={runs} />
      <FeedbackTable title="Feedback on the project, over its whole history" stats={project} />
    </>
  );
}

/** A read that used up its Retry-After may be past its deadline, and a shorter one is not. */
const mayBeTooHeavy = (error: unknown): boolean =>
  error instanceof ApiError && error.status === 503 && error.retryAfterSeconds !== null;

export function StatsPage() {
  const { workspaceId, projectId } = useParams({ from: FROM });
  const search = useSearch({ from: FROM });
  const navigate = useNavigate({ from: FROM });
  const refreshButton = useRef<HTMLButtonElement>(null);
  const interval = chooseInterval(search);
  const stats = useStats(workspaceId, projectId, search, interval);

  const update = (next: (current: typeof search) => typeof search) =>
    void navigate({ search: next, replace: true });

  const applyRange = (value: TimeRangeValue) =>
    update((current) => ({
      ...current,
      range: value.range === "24h" ? undefined : value.range,
      from: value.from,
      to: value.to,
    }));

  const pickInterval = (picked: StatsInterval) =>
    update((current) => ({ ...current, interval: intervalToKeep(current, picked) }));

  const toggleRootOnly = () =>
    update((current) => ({
      ...current,
      root_only: current.root_only === false ? undefined : false,
    }));

  const shown = stats.data;
  // A range of nothing but rootless traces has runs to show under "root runs only".
  const nothingHere = shown?.totals.run_count === 0 && shown.totals.rootless_trace_count === 0;
  // An empty state waits for the answer: the previous range's nothing says nothing yet.
  const holding = shown !== undefined && !(nothingHere && stats.isPlaceholderData);

  return (
    <>
      <PageHeader title="Stats" />
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1 px-5 pt-3 text-muted">
        <TimeRange
          value={{ range: search.range ?? "24h", from: search.from, to: search.to }}
          showing={shown?.window}
          onChange={applyRange}
        />
        {interval !== null ? (
          <label className="flex items-center gap-2 text-muted">
            Interval
            <select
              value={interval}
              onChange={(event) => pickInterval(event.target.value as StatsInterval)}
              className={TOOLBAR_FIELD}
            >
              {allowedIntervals(search).map((choice) => (
                <option key={choice} value={choice}>
                  {INTERVAL_LABELS[choice]}
                </option>
              ))}
            </select>
          </label>
        ) : null}
        <Button
          aria-pressed={search.root_only !== false}
          onClick={toggleRootOnly}
          className="aria-pressed:bg-sel aria-pressed:text-ink aria-pressed:underline"
        >
          Root runs only
        </Button>
        {interval !== null ? (
          <Button ref={refreshButton} onClick={() => void stats.refetch()}>
            Refresh
          </Button>
        ) : null}
        {/* Always there: a live region only speaks when text changes inside it. */}
        <output className="empty:-mr-3">{stats.isFetching && holding ? <Reading /> : null}</output>
      </div>
      {interval === null ? (
        <StateView kind="empty" title="This range is too long to chart">
          <p>
            The server reads at most 2,000 intervals, and even 1 d would need more. Try a shorter
            range.
          </p>
        </StateView>
      ) : holding ? (
        <>
          {stats.isError ? (
            <div className="pt-2">
              <StaleNote
                error={stats.error}
                onRetry={() => void stats.refetch()}
                focusAfter={() => refreshButton.current}
              />
              {mayBeTooHeavy(stats.error) ? (
                <p className="px-5 text-muted">
                  A shorter range reads less and may finish in time.
                </p>
              ) : null}
            </div>
          ) : null}
          {nothingHere ? (
            <StateView kind="empty" title="No runs in this range">
              <p>Send a run to this project, or try a wider range.</p>
            </StateView>
          ) : (
            <>
              <Totals totals={shown.totals} />
              <StatsCharts buckets={shown.buckets} interval={shown.interval} />
              <p className="px-5 text-muted">
                Open runs count in volume and not in latency.
                {search.root_only === false ? "" : " Traces without a root are counted apart."}
                {shown.totals.run_count > QUANTILE_SAMPLE_ABOVE
                  ? " Above 8,192 observations in a bucket or in the range, quantiles are estimates."
                  : ""}
              </p>
            </>
          )}
          <FeedbackTables runs={shown.feedback_stats} project={shown.project_feedback_stats} />
        </>
      ) : stats.isPending || stats.isPlaceholderData ? (
        <StateView kind="loading" />
      ) : (
        <div>
          <StateView
            kind="error"
            error={stats.error}
            onRetry={() => void stats.refetch()}
            focusAfter={() => refreshButton.current}
          />
          {mayBeTooHeavy(stats.error) ? (
            <p className="px-5 text-muted">
              This read may have passed its deadline. A shorter range reads less.
            </p>
          ) : null}
        </div>
      )}
    </>
  );
}
