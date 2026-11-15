import { Link, useNavigate, useParams, useSearch } from "@tanstack/react-router";
import { type FormEvent, type ReactNode, useCallback, useEffect, useMemo, useRef } from "react";

import { inWorkspace } from "../../api/client.ts";
import { workspaceKey } from "../../api/query-client.ts";
import type { components } from "../../api/schema.gen.ts";
import { Button } from "../../design/button.tsx";
import { DataTable, type DataColumn, ROW_LINK } from "../../design/data-table.tsx";
import { FocusFallback } from "../../design/focus-fallback.tsx";
import { FormFailure, SelectField, TextField, fieldError } from "../../design/field.tsx";
import { MISSING } from "../../design/format.ts";
import { StaleNote, StateView } from "../../design/state-view.tsx";
import { MonoValue, TimeAgo } from "../../design/values.tsx";
import { SettingsFrame } from "./frame.tsx";
import { JOB_POLL_MS, JobStatusText, isLive } from "./job-status.tsx";
import { JOB_KINDS, JOB_STATUSES, type JobsSearch, parseJobsSearch } from "./jobs-search.ts";
import { loadedCount, useCursorList } from "./use-cursor-list.ts";

type Job = components["schemas"]["Job"];

const FROM = "/w/$workspaceId/settings/jobs";

// A table's minimum width is its tracks, the 12 px gaps and 24 px of row padding.
const GRID = "270px 160px 90px 80px minmax(140px, 2fr) 90px 90px";
const MIN_WIDTH = 1016;

const FILTER_FIELDS = ["status", "kind", "rule_id", "experiment_id"];

/** A row's last error: accent when it failed, otherwise a fact about the last attempt. */
function lastErrorCell(job: Job) {
  if (job.last_error === null || job.last_error === undefined) {
    return <span>{MISSING}</span>;
  }
  return (
    <span title={job.last_error} className={job.status === "failed" ? "text-accent" : "text-muted"}>
      <MonoValue>{job.last_error}</MonoValue>
    </span>
  );
}

function jobColumns(rowLink: (job: Job) => ReactNode, now: number): DataColumn<Job>[] {
  return [
    {
      id: "job",
      header: "Job",
      opensRow: true,
      cell: rowLink,
    },
    {
      id: "kind",
      header: "Kind",
      cell: (job) => (
        <span title={job.kind}>
          <MonoValue>{job.kind}</MonoValue>
        </span>
      ),
    },
    { id: "status", header: "Status", cell: (job) => <JobStatusText status={job.status} /> },
    {
      id: "attempts",
      header: "Attempts",
      // Only the attempts the job consumed count (ADR 0039); an older server sends none.
      cell: (job) => (
        <MonoValue>{`${job.charged_attempts ?? job.attempts} of ${job.max_attempts}`}</MonoValue>
      ),
    },
    { id: "error", header: "Last error", cell: lastErrorCell },
    {
      id: "created",
      header: "Created",
      cell: (job) => <TimeAgo value={job.created_at} now={now} />,
    },
    {
      id: "finished",
      header: "Finished",
      cell: (job) => <TimeAgo value={job.finished_at} now={now} />,
    },
  ];
}

const getRowId = (job: Job) => job.id;
const anyQueued = (rows: Job[]) => rows.some((job) => job.status === "queued");

function fillFields(form: HTMLFormElement | null, values: Record<string, string | undefined>) {
  for (const control of form?.elements ?? []) {
    if (control instanceof HTMLInputElement || control instanceof HTMLSelectElement) {
      control.value = values[control.name] ?? "";
    }
  }
}

/**
 * The fields are read from the form when it is applied, so typing starts no query. The URL
 * can change from elsewhere, and values change in place so the keyboard's place survives.
 */
function JobFilters({
  search,
  error,
  onApply,
  onClear,
}: {
  search: JobsSearch;
  error: unknown;
  onApply: (next: JobsSearch) => void;
  onClear: () => void;
}) {
  const form = useRef<HTMLFormElement>(null);
  const applied = JSON.stringify(search);

  useEffect(() => {
    fillFields(form.current, JSON.parse(applied) as Record<string, string | undefined>);
  }, [applied]);

  const apply = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    onApply(parseJobsSearch(Object.fromEntries(new FormData(event.currentTarget))));
  };

  // A kind in the URL that the page does not know still has to show as selected.
  const kinds =
    search.kind !== undefined && !JOB_KINDS.includes(search.kind)
      ? [...JOB_KINDS, search.kind]
      : JOB_KINDS;

  return (
    <form
      ref={form}
      aria-label="Filters"
      onSubmit={apply}
      className="mx-5 flex flex-col gap-3 rounded-md bg-panel p-3"
    >
      <div className="grid grid-cols-[repeat(auto-fill,minmax(150px,1fr))] gap-3">
        <SelectField
          label="Status"
          name="status"
          defaultValue={search.status ?? ""}
          error={fieldError(error, "status")}
        >
          <option value="">Any</option>
          {JOB_STATUSES.map((status) => (
            <option key={status} value={status}>
              {status}
            </option>
          ))}
        </SelectField>
        <SelectField
          label="Kind"
          name="kind"
          defaultValue={search.kind ?? ""}
          error={fieldError(error, "kind")}
        >
          <option value="">Any</option>
          {kinds.map((kind) => (
            <option key={kind} value={kind}>
              {kind}
            </option>
          ))}
        </SelectField>
        <TextField
          label="Rule id"
          name="rule_id"
          mono
          autoComplete="off"
          spellCheck={false}
          defaultValue={search.rule_id}
          error={fieldError(error, "rule_id")}
        />
        <TextField
          label="Experiment id"
          name="experiment_id"
          mono
          autoComplete="off"
          spellCheck={false}
          defaultValue={search.experiment_id}
          error={fieldError(error, "experiment_id")}
        />
      </div>
      <div className="flex flex-wrap gap-2">
        <Button strong type="submit">
          Apply filters
        </Button>
        {/* What is typed but not applied goes too, since no change of the URL would clear it. */}
        <Button
          onClick={() => {
            fillFields(form.current, {});
            onClear();
          }}
        >
          Clear filters
        </Button>
      </div>
    </form>
  );
}

const isNarrowed = (search: JobsSearch): boolean => Object.values(search).some(Boolean);

function JobsScreen({ workspaceId }: { workspaceId: string }) {
  const search = useSearch({ from: FROM });
  const navigate = useNavigate({ from: FROM });
  const { status, kind, rule_id, experiment_id } = search;
  // Stays on the page when a Try again or a row goes away: section 2.6.
  const refreshButton = useRef<HTMLButtonElement>(null);

  const { list, rows, readAt, refresh, listKey } = useCursorList<Job>({
    queryKey: workspaceKey(workspaceId, "jobs", "list", { status, kind, rule_id, experiment_id }),
    fetchPage: (cursor, signal, limit) =>
      inWorkspace(workspaceId).get("/jobs", {
        query: {
          status: status === undefined ? undefined : [status],
          kind: kind === undefined ? undefined : [kind as components["schemas"]["JobKind"]],
          rule_id,
          experiment_id,
          cursor,
          limit,
        },
        signal,
      }),
    pollMs: (loaded) => (loaded.some((job) => isLive(job.status)) ? JOB_POLL_MS : false),
  });

  const rowLink = useCallback(
    (job: Job) => (
      // A filtered list drops a row under a poll, and with it the link in focus.
      <FocusFallback to={refreshButton}>
        <Link
          to="/w/$workspaceId/settings/jobs/$jobId"
          params={{ workspaceId, jobId: job.id }}
          search={search}
          className={`${ROW_LINK} font-mono text-label`}
        >
          {job.id}
        </Link>
      </FocusFallback>
    ),
    [workspaceId, search],
  );

  const columns = useMemo(() => jobColumns(rowLink, readAt), [rowLink, readAt]);

  const hasRows = rows.length > 0;
  const count = list.data ? loadedCount(rows.length, "job", list.hasNextPage) : null;

  const applyFilters = (next: JobsSearch) => {
    void navigate({ search: next, replace: true });
  };

  return (
    <SettingsFrame title="Jobs">
      <div className="flex min-h-0 flex-1 flex-col gap-4 pt-4">
        <JobFilters
          search={search}
          error={list.error}
          onApply={applyFilters}
          onClear={() => applyFilters({})}
        />
        <div className="flex flex-wrap items-center gap-3 px-5">
          <Button ref={refreshButton} onClick={refresh}>
            Refresh
          </Button>
          <output className="min-w-0 text-muted">{count}</output>
        </div>
        {anyQueued(rows) ? (
          <p className="px-5 text-muted">Queued jobs wait for a worker: one must be running.</p>
        ) : null}
        {list.isError && hasRows ? (
          <StaleNote
            error={list.error}
            focusOnRetry={refreshButton}
            onRetry={() => (list.isFetchNextPageError ? list.fetchNextPage() : list.refetch())}
          />
        ) : null}
        {hasRows ? (
          <DataTable
            label="Jobs"
            columns={columns}
            data={rows}
            getRowId={getRowId}
            template={GRID}
            minWidth={MIN_WIDTH}
            hasMore={list.hasNextPage}
            loadingMore={list.isFetchingNextPage}
            onLoadMore={list.isFetchNextPageError ? undefined : list.fetchNextPage}
            listKey={listKey}
          />
        ) : list.isPending || list.isPlaceholderData ? (
          <StateView kind="loading" />
        ) : list.isError ? (
          <div className="px-5">
            <FormFailure
              error={list.error}
              fields={FILTER_FIELDS}
              focusOnRetry={refreshButton}
              onRetry={() => void list.refetch()}
            />
          </div>
        ) : isNarrowed(search) ? (
          <StateView kind="empty" title="No jobs match these filters">
            Clear filters above to see every job.
          </StateView>
        ) : (
          <StateView kind="empty" title="No jobs yet">
            Online rules, experiments and credential tests run through a worker create jobs here.
          </StateView>
        )}
      </div>
    </SettingsFrame>
  );
}

/** The workspace's jobs. docs/ui.md section 7.8. */
export function JobsPage() {
  const { workspaceId } = useParams({ from: FROM });
  return <JobsScreen key={workspaceId} workspaceId={workspaceId} />;
}
