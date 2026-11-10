import { useMutation, useQueryClient } from "@tanstack/react-query";
import { Link, useNavigate, useParams } from "@tanstack/react-router";
import { type ReactNode, type RefObject, useLayoutEffect, useMemo, useRef, useState } from "react";

import { ApiError } from "../../api/errors.ts";
import { inWorkspace } from "../../api/client.ts";
import { memberOf, sourceOf } from "../../api/json-text.ts";
import { Button, STANDALONE_LINK } from "../../design/button.tsx";
import { type DataColumn, DataTable, ROW_LINK } from "../../design/data-table.tsx";
import { ConfirmDialog } from "../../design/dialog.tsx";
import { MISSING, formatCost, formatDuration, formatTokens } from "../../design/format.ts";
import { JsonBlock } from "../../design/json-block.tsx";
import { PageHeader } from "../../design/page-header.tsx";
import { StaleNote, StateView } from "../../design/state-view.tsx";
import { StatusText } from "../../design/status-text.tsx";
import { MonoValue, TimeAgo } from "../../design/values.tsx";
import { Fact } from "../datasets/fact.tsx";
import { LiveNote } from "../datasets/live-note.tsx";
import { datasetKey, useDataset } from "../datasets/queries.ts";
import { useCredentials } from "../evaluators/queries.ts";
import { firstControl, useRetryFocus } from "../rules/retry-focus.ts";
import {
  type Experiment,
  type ExperimentJobCounts,
  type ResultLine,
  afterExperimentWrite,
  experimentKey,
  useExperiment,
  useExperimentResults,
} from "./queries.ts";
import {
  canCancel,
  canRetry,
  experimentState,
  feedbackText,
  formatRate,
  formatScore,
  shortened,
  topFeedbackKeys,
} from "./view.ts";

const FROM = "/w/$workspaceId/experiments/$experimentId";
const FEEDBACK_COLUMNS = 3;

const count = (value: number) => <MonoValue>{formatTokens(value)}</MonoValue>;

/** The server's 404 for a dataset is how a deletion after the run ended is known. */
const isGone = (error: unknown): boolean => error instanceof ApiError && error.status === 404;

function DatasetFact({ workspaceId, id }: { workspaceId: string; id: string }) {
  const dataset = useDataset(workspaceId, id);
  const box = useRef<HTMLDivElement>(null);
  const retrying = useRetryFocus(!dataset.isFetching, () => firstControl(box.current));
  const gone = isGone(dataset.error);
  return (
    <Fact label="Dataset">
      <div ref={box} tabIndex={-1}>
        {dataset.data && !gone ? (
          <Link
            to="/w/$workspaceId/datasets/$datasetId"
            params={{ workspaceId, datasetId: id }}
            // Keeps its 44 px target without pushing it below the values beside it.
            className={`${STANDALONE_LINK} -my-3.25`}
          >
            {dataset.data.value.name}
          </Link>
        ) : (
          <>
            <MonoValue>{id}</MonoValue>
            {gone ? <span className="ml-1 text-muted">deleted</span> : null}
            {dataset.error && !gone ? (
              <div className="-mx-5">
                <StateView
                  kind="error"
                  error={dataset.error}
                  onRetry={retrying(() => dataset.refetch())}
                />
              </div>
            ) : null}
          </>
        )}
      </div>
    </Fact>
  );
}

function JobCounts({ label, counts }: { label: string; counts: ExperimentJobCounts }) {
  return (
    <div className="flex flex-col gap-1">
      <h3 className="text-label font-medium text-muted">{label}</h3>
      <dl className="flex flex-wrap gap-x-6 gap-y-3">
        <Fact label="Queued">{count(counts.queued)}</Fact>
        <Fact label="Running">{count(counts.leased)}</Fact>
        <Fact label="Succeeded">{count(counts.succeeded)}</Fact>
        <Fact label="Failed">
          <span className={counts.failed > 0 ? "font-medium text-accent" : ""}>
            {count(counts.failed)}
          </span>
        </Fact>
        <Fact label="Cancelled">{count(counts.cancelled)}</Fact>
      </dl>
    </div>
  );
}

function ProgressPanel({ experiment, now }: { experiment: Experiment; now: number }) {
  const { progress } = experiment;
  if (!progress) {
    return null;
  }
  // Section 9.1, gap S1: no operation says whether a worker is alive.
  const waitingForWorker =
    progress.state === "running" &&
    (progress.targets.queued > 0 || progress.evaluations.queued > 0);
  return (
    <section aria-label="Progress" className="flex flex-col gap-3">
      <h2 className="text-label font-medium text-muted">Progress</h2>
      <dl className="flex flex-wrap gap-x-6 gap-y-3">
        <Fact label="State">
          <LiveNote>
            <span className="text-muted">{progress.state}</span>
          </LiveNote>
        </Fact>
        <Fact label="Planned runs">{count(progress.planned_runs)}</Fact>
        <Fact label="Not queued yet">{count(progress.pending_runs)}</Fact>
        <Fact label="Finished">
          <TimeAgo value={progress.finished_at} now={now} />
        </Fact>
      </dl>
      <JobCounts label="Targets" counts={progress.targets} />
      <JobCounts label="Evaluations" counts={progress.evaluations} />
      {waitingForWorker ? (
        <p className="text-muted">A queued job waits until a worker takes it.</p>
      ) : null}
    </section>
  );
}

function FeedbackFacts({
  label,
  stats,
}: {
  label: string;
  stats: Experiment["aggregates"]["feedback_stats"];
}) {
  const entries = Object.entries(stats).sort((left, right) => right[1].n - left[1].n);
  if (entries.length === 0) {
    return null;
  }
  return (
    <section aria-label={label} className="flex flex-col gap-2">
      <h2 className="text-label font-medium text-muted">{label}</h2>
      <dl className="flex flex-wrap gap-x-6 gap-y-3">
        {entries.map(([key, value]) => (
          <Fact key={key} label={key}>
            <MonoValue>{formatScore(value.avg)}</MonoValue>
            <span className="ml-1 text-muted">of {formatTokens(value.n)}</span>
          </Fact>
        ))}
      </dl>
    </section>
  );
}

function TargetPanel({
  workspaceId,
  experiment,
  targetText,
}: {
  workspaceId: string;
  experiment: Experiment;
  targetText: string | null;
}) {
  const config = experiment.runner_config;
  const credentials = useCredentials(workspaceId, { enabled: Boolean(config) });
  if (!config) {
    return null;
  }
  const credentialId = config.target.provider_credential_id;
  const credential = credentials.data?.items.find((item) => item.id === credentialId);
  return (
    <section aria-label="What it runs" className="flex flex-col gap-3">
      <h2 className="text-label font-medium text-muted">What it runs</h2>
      <dl className="flex flex-wrap gap-x-6 gap-y-3">
        <Fact label="Model">
          <MonoValue>{config.target.model}</MonoValue>
        </Fact>
        <Fact label="Credential">
          {credential ? credential.name : <MonoValue>{credentialId}</MonoValue>}
        </Fact>
        <Fact label="Splits">
          {config.splits && config.splits.length > 0 ? (
            <MonoValue>{config.splits.join(", ")}</MonoValue>
          ) : (
            <span className="text-muted">all</span>
          )}
        </Fact>
        <Fact label="Repetitions">{count(config.repetitions)}</Fact>
        <Fact label="Concurrency">{count(config.max_concurrency)}</Fact>
      </dl>
      {config.evaluators.length > 0 ? (
        <div className="flex flex-col gap-1">
          <h3 className="text-label font-medium text-muted">Evaluators, pinned</h3>
          <ul className="flex flex-col">
            {config.evaluators.map((item) => (
              <li key={item.evaluator_id}>
                <Link
                  to="/w/$workspaceId/evaluators/$evaluatorId"
                  params={{ workspaceId, evaluatorId: item.evaluator_id }}
                  search={{ revision: item.revision }}
                  className={`${STANDALONE_LINK} wrap-anywhere`}
                >
                  {item.name}, revision {item.revision}
                </Link>
              </li>
            ))}
          </ul>
        </div>
      ) : null}
      {targetText === null ? null : <JsonBlock label="Target" text={targetText} level={3} />}
    </section>
  );
}

function preview(text: string | null | undefined, ifMissing: string): ReactNode {
  return text === null || text === undefined ? (
    <span className="text-muted">{ifMissing}</span>
  ) : (
    <span title={shortened(text)} className="font-mono text-label">
      {shortened(text)}
    </span>
  );
}

function resultColumns(
  workspaceId: string,
  feedbackKeys: string[],
  repeated: boolean,
): DataColumn<ResultLine>[] {
  return [
    {
      id: "input",
      header: "Input",
      opensRow: true,
      cell: ({ row, run }) => {
        const text =
          row.inputs_preview === null ? "not available" : shortened(row.inputs_preview ?? "");
        return run ? (
          <Link
            to="/w/$workspaceId/traces/$traceId"
            params={{ workspaceId, traceId: run.trace_id }}
            search={{}}
            title={text}
            className={`${ROW_LINK} font-mono text-label`}
          >
            {text}
          </Link>
        ) : (
          <span className="font-mono text-label">{text}</span>
        );
      },
    },
    ...(repeated
      ? [
          {
            id: "repetition",
            header: "Run",
            cell: (line: ResultLine) => (
              <MonoValue>
                {line.run ? `${line.repetition} of ${line.repetitions}` : MISSING}
              </MonoValue>
            ),
          },
        ]
      : []),
    {
      id: "reference",
      header: "Reference",
      cell: ({ row }) => preview(row.reference_outputs_preview, MISSING),
    },
    {
      id: "output",
      header: "Output",
      cell: ({ run }) =>
        run?.error_preview ? (
          <span title={shortened(run.error_preview)} className="font-mono text-label text-accent">
            {shortened(run.error_preview)}
          </span>
        ) : (
          preview(run?.outputs_preview, MISSING)
        ),
    },
    {
      id: "status",
      header: "Status",
      cell: ({ run }) =>
        run ? <StatusText status={run.status} /> : <span className="text-muted">no run</span>,
    },
    {
      id: "latency",
      header: "Latency",
      align: "right",
      cell: ({ run }) => <MonoValue>{formatDuration(run?.latency_ms)}</MonoValue>,
    },
    {
      id: "tokens",
      header: "Tokens",
      align: "right",
      cell: ({ run }) => <MonoValue>{formatTokens(run?.total_tokens)}</MonoValue>,
    },
    {
      id: "cost",
      header: "Cost",
      align: "right",
      cell: ({ run }) => <MonoValue>{formatCost(run?.total_cost)}</MonoValue>,
    },
    ...feedbackKeys.map((key): DataColumn<ResultLine> => ({
      id: `feedback:${key}`,
      header: key,
      align: "right",
      cell: ({ run }) => <MonoValue>{feedbackText(run?.feedback[key])}</MonoValue>,
    })),
  ];
}

const lineId = (line: ResultLine) => line.id;

function ResultsPanel({
  workspaceId,
  experiment,
}: {
  workspaceId: string;
  experiment: Experiment;
}) {
  const running = experiment.status === "running";
  const { results, lines, feedbackTruncated } = useExperimentResults(
    workspaceId,
    experiment.id,
    running,
  );
  const section = useRef<HTMLElement>(null);
  const retrying = useRetryFocus(!results.isFetching, () => firstControl(section.current));
  const feedbackKeys = useMemo(() => topFeedbackKeys([experiment], FEEDBACK_COLUMNS), [experiment]);
  const repeated = experiment.repetitions > 1;
  const columns = useMemo(
    () => resultColumns(workspaceId, feedbackKeys, repeated),
    [workspaceId, feedbackKeys, repeated],
  );
  const template = [
    "minmax(180px, 2fr)",
    ...(repeated ? ["70px"] : []),
    "minmax(140px, 1fr)",
    "minmax(180px, 2fr)",
    "60px",
    "70px",
    "70px",
    "80px",
    ...feedbackKeys.map(() => "80px"),
  ].join(" ");
  const minWidth = 880 + (repeated ? 82 : 0) + 92 * feedbackKeys.length;
  const hasLines = lines.length > 0;

  return (
    <section ref={section} tabIndex={-1} aria-label="Results" className="flex flex-col gap-2 pb-4">
      <div className="flex flex-wrap items-center gap-x-3 px-5">
        <h2 className="text-label font-medium text-muted">Results</h2>
        <output className="text-muted">
          {results.isSuccess || hasLines ? (
            <>
              <MonoValue>{lines.length.toLocaleString("en-US")}</MonoValue> loaded
              {results.hasNextPage ? ", more to load" : ""}
            </>
          ) : null}
        </output>
        <Button
          aria-disabled={results.isFetching}
          onClick={() => {
            if (!results.isFetching) {
              void results.refetch();
            }
          }}
        >
          Refresh
        </Button>
      </div>
      {feedbackTruncated ? (
        <p className="px-5 text-muted">
          Some feedback was left out of this table: it had too much.
        </p>
      ) : null}
      <LiveNote>
        {results.isError && hasLines ? (
          <StaleNote
            error={results.error}
            onRetry={retrying(() =>
              results.isFetchNextPageError ? results.fetchNextPage() : results.refetch(),
            )}
          />
        ) : null}
      </LiveNote>
      {hasLines ? (
        <div className="flex h-96 flex-col">
          <DataTable
            label="Results"
            columns={columns}
            data={lines}
            getRowId={lineId}
            template={template}
            minWidth={minWidth}
            hasMore={results.hasNextPage}
            loadingMore={results.isFetchingNextPage}
            onLoadMore={results.isFetchNextPageError ? undefined : results.fetchNextPage}
          />
        </div>
      ) : results.isPending ? (
        <StateView kind="loading" />
      ) : results.isError ? (
        <StateView kind="error" error={results.error} onRetry={retrying(() => results.refetch())} />
      ) : (
        <StateView kind="empty" title="No results yet">
          {running ? (
            <p>Results appear here as its runs finish.</p>
          ) : (
            <p>It has no runs of an example.</p>
          )}
        </StateView>
      )}
    </section>
  );
}

/**
 * A button polling can remove while it has focus, as when a run ends: focus then moves to
 * `handsTo` before the button goes, instead of falling to the body. Section 2.6.
 */
function LeavingButton({
  handsTo,
  onClick,
  children,
}: {
  handsTo: RefObject<HTMLElement | null>;
  onClick: () => void;
  children: ReactNode;
}) {
  const focused = useRef(false);
  useLayoutEffect(
    () => () => {
      if (focused.current) {
        handsTo.current?.focus();
      }
    },
    [handsTo],
  );
  return (
    <Button
      onFocus={() => {
        focused.current = true;
      }}
      onBlur={() => {
        focused.current = false;
      }}
      onClick={onClick}
    >
      {children}
    </Button>
  );
}

type Pending = "cancel" | "retry" | "delete" | null;

export function ExperimentPage() {
  const { workspaceId, experimentId } = useParams({ from: FROM });
  const navigate = useNavigate();
  const queryClient = useQueryClient();
  const experiment = useExperiment(workspaceId, experimentId);
  const datasetId = experiment.data?.value.dataset_id;
  const dataset = useDataset(workspaceId, datasetId ?? "", datasetId !== undefined);
  const datasetGone = isGone(dataset.error);
  const [asking, setAsking] = useState<Pending>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const allLink = useRef<HTMLAnchorElement>(null);
  const deleteButton = useRef<HTMLButtonElement>(null);
  // Where a dialog's focus goes when the button that opened it is gone: section 2.6.
  const afterDialog = useRef<HTMLElement | null>(null);
  const retrying = useRetryFocus(!experiment.isFetching, () => allLink.current);

  const refresh = () => {
    void queryClient.invalidateQueries({ queryKey: experimentKey(workspaceId, experimentId) });
    afterExperimentWrite(queryClient, workspaceId);
  };
  // A 409 means this page is out of date: docs/ui.md section 4.6. Its rows did not change.
  const refreshAfterConflict = (error: unknown) => {
    if (error instanceof ApiError && error.status === 409) {
      void queryClient.invalidateQueries({
        queryKey: experimentKey(workspaceId, experimentId),
        exact: true,
      });
      // Retry's 409 can mean the dataset went: only its read says so for a run that had ended.
      if (datasetId !== undefined) {
        void queryClient.invalidateQueries({
          queryKey: datasetKey(workspaceId, datasetId),
          exact: true,
        });
      }
    }
  };

  const cancel = useMutation({
    mutationFn: () =>
      inWorkspace(workspaceId).post("/experiments/{experiment_id}/cancel", {
        path: { experiment_id: experimentId },
      }),
    onSuccess: () => {
      afterDialog.current = deleteButton.current;
      refresh();
      setAsking(null);
      setNotice("Cancelled. Runs already written stay.");
    },
    onError: refreshAfterConflict,
  });
  const retry = useMutation({
    mutationFn: () =>
      inWorkspace(workspaceId).post("/experiments/{experiment_id}/retry", {
        path: { experiment_id: experimentId },
      }),
    onSuccess: () => {
      refresh();
      setAsking(null);
      setNotice("Failed items are queued again.");
    },
    onError: refreshAfterConflict,
  });
  const remove = useMutation({
    mutationFn: () =>
      inWorkspace(workspaceId).delete("/projects/{project_id}", {
        path: { project_id: experimentId },
      }),
    onSuccess: () => {
      afterExperimentWrite(queryClient, workspaceId);
      queryClient.removeQueries({ queryKey: experimentKey(workspaceId, experimentId) });
      void navigate({ to: "/w/$workspaceId/experiments", params: { workspaceId }, search: {} });
    },
  });

  const open = (action: Exclude<Pending, null>) => {
    cancel.reset();
    retry.reset();
    remove.reset();
    setNotice(null);
    afterDialog.current = null;
    setAsking(action);
  };

  const exact = experiment.data;
  const value = exact?.value;
  const state = value ? experimentState(value) : null;
  const targetText = useMemo(() => {
    const config = exact && memberOf(exact.root, "runner_config");
    const target = config && memberOf(config, "target");
    return exact && target ? sourceOf(exact.text, target) : null;
  }, [exact]);
  const [opened] = useState(() => Date.now());
  // Polling moves this on, so a time shown keeps ageing.
  const now = Math.max(opened, experiment.dataUpdatedAt);
  const { aggregates } = value ?? {};
  // A poll can end the run while its dialog is open, which removes the button behind it.
  const openerGone =
    value !== undefined &&
    ((asking === "cancel" && !canCancel(value)) ||
      (asking === "retry" && !canRetry(value, datasetGone)));
  useLayoutEffect(() => {
    if (openerGone) {
      afterDialog.current = deleteButton.current;
    }
  }, [openerGone]);

  return (
    <>
      <PageHeader
        title={value?.name ?? "Experiment"}
        attention={state?.attention ? state.word : undefined}
      >
        <Link
          ref={allLink}
          to="/w/$workspaceId/experiments"
          params={{ workspaceId }}
          search={{}}
          className={`${STANDALONE_LINK} ml-auto`}
        >
          All experiments
        </Link>
      </PageHeader>
      <LiveNote className="px-5 pt-2 text-ink">{notice}</LiveNote>
      <LiveNote className="pt-2">
        {experiment.isError && exact ? (
          <StaleNote error={experiment.error} onRetry={retrying(() => experiment.refetch())} />
        ) : null}
      </LiveNote>
      {value === undefined || aggregates === undefined ? (
        experiment.isError ? (
          <StateView
            kind="error"
            error={experiment.error}
            onRetry={retrying(() => experiment.refetch())}
          />
        ) : (
          <StateView kind="loading" />
        )
      ) : (
        <>
          <div className="flex max-w-3xl flex-col gap-5 px-5 py-4">
            <div className="-ml-2.5 flex flex-wrap items-center gap-2">
              {canRetry(value, datasetGone) ? (
                <LeavingButton handsTo={deleteButton} onClick={() => open("retry")}>
                  Retry failed
                </LeavingButton>
              ) : null}
              {canCancel(value) ? (
                <LeavingButton handsTo={deleteButton} onClick={() => open("cancel")}>
                  Cancel run
                </LeavingButton>
              ) : null}
              <Button ref={deleteButton} onClick={() => open("delete")}>
                Delete
              </Button>
              <Link
                to="/w/$workspaceId/experiments/compare"
                params={{ workspaceId }}
                search={{ ids: experimentId }}
                className={STANDALONE_LINK}
              >
                Compare
              </Link>
            </div>
            {value.progress?.stop_reason === "dataset_deleted" ? (
              <p className="font-medium text-accent">
                Its dataset was deleted, so the items that had not run count as failed targets.
              </p>
            ) : null}
            <dl className="flex flex-wrap gap-x-6 gap-y-3">
              <DatasetFact workspaceId={workspaceId} id={value.dataset_id} />
              <Fact label="Version">
                <MonoValue>{value.dataset_version ?? MISSING}</MonoValue>
              </Fact>
              <Fact label="Runner">
                <span className="text-muted">{value.runner}</span>
              </Fact>
              <Fact label="Status">
                <LiveNote>
                  <span className={state?.attention ? "font-medium text-accent" : "text-muted"}>
                    {state?.word}
                  </span>
                </LiveNote>
              </Fact>
              <Fact label="Examples">
                {count(value.example_count)}
                {value.planned_example_count === null ||
                value.planned_example_count === undefined ? null : (
                  <span className="text-muted">
                    {" "}
                    of {formatTokens(value.planned_example_count)}
                  </span>
                )}
              </Fact>
              <Fact label="Repetitions">{count(value.repetitions)}</Fact>
              <Fact label="Started">
                <TimeAgo value={value.start_time} now={now} />
              </Fact>
              <Fact label="Ended">
                <TimeAgo value={value.end_time} now={now} />
              </Fact>
            </dl>
            {value.runner === "sdk" && value.status === "running" ? (
              <p className="text-muted">
                The SDK does not say when it has ended, so this status is worked out from its runs.
              </p>
            ) : null}
            <dl className="flex flex-wrap gap-x-6 gap-y-3">
              <Fact label="Runs">{count(aggregates.run_count)}</Fact>
              <Fact label="Errors">
                <span className={aggregates.error_count > 0 ? "font-medium text-accent" : ""}>
                  <MonoValue>
                    {formatTokens(aggregates.error_count)} ({formatRate(aggregates.error_rate)})
                  </MonoValue>
                </span>
              </Fact>
              <Fact label="p50">
                <MonoValue>{formatDuration(aggregates.latency_p50_ms)}</MonoValue>
              </Fact>
              <Fact label="p99">
                <MonoValue>{formatDuration(aggregates.latency_p99_ms)}</MonoValue>
              </Fact>
              <Fact label="Tokens">{count(aggregates.total_tokens)}</Fact>
              <Fact label="Cost">
                <MonoValue>{formatCost(aggregates.total_cost)}</MonoValue>
              </Fact>
            </dl>
            <FeedbackFacts label="Feedback" stats={aggregates.feedback_stats} />
            <FeedbackFacts label="Summary feedback" stats={aggregates.summary_feedback_stats} />
            <ProgressPanel experiment={value} now={now} />
            <TargetPanel workspaceId={workspaceId} experiment={value} targetText={targetText} />
            {value.runner === "orrery" ? (
              <div>
                <Link
                  to="/w/$workspaceId/settings/jobs"
                  params={{ workspaceId }}
                  // The Jobs screen reads this param; its route is typed once ui-admin's lands.
                  search={{ experiment_id: experimentId } as never}
                  className={STANDALONE_LINK}
                >
                  See this experiment's jobs
                </Link>
              </div>
            ) : null}
          </div>
          <ResultsPanel workspaceId={workspaceId} experiment={value} />
        </>
      )}
      {asking === "cancel" ? (
        <ConfirmDialog
          title="Cancel run"
          confirmLabel="Cancel run"
          busyLabel="Cancelling ..."
          dismissLabel="Keep running"
          busy={cancel.isPending}
          error={cancel.error}
          focusAfterClose={afterDialog}
          onConfirm={() => cancel.mutate()}
          onClose={() => setAsking(null)}
        >
          <p>
            Stops its queued and running jobs and starts nothing more. Runs already written stay.
          </p>
        </ConfirmDialog>
      ) : null}
      {asking === "retry" ? (
        <ConfirmDialog
          title="Retry failed"
          confirmLabel="Retry failed items"
          busyLabel="Retrying ..."
          busy={retry.isPending}
          error={retry.error}
          focusAfterClose={afterDialog}
          onConfirm={() => retry.mutate()}
          onClose={() => setAsking(null)}
        >
          <p>
            Queues its failed target and evaluator jobs again. Each model call spends money through
            the credential. A target that answered with an error is a result, and is not retried.
          </p>
        </ConfirmDialog>
      ) : null}
      {asking === "delete" ? (
        <ConfirmDialog
          title="Delete experiment"
          confirmLabel="Delete experiment"
          busyLabel="Deleting ..."
          busy={remove.isPending}
          error={remove.error}
          onConfirm={() => remove.mutate()}
          onClose={() => setAsking(null)}
        >
          <p>
            Delete <span className="font-medium">{value?.name}</span>? It leaves every list and its
            name is free again. If it is running, its work stops. Its runs stay readable by run and
            trace id.
          </p>
        </ConfirmDialog>
      ) : null}
    </>
  );
}
