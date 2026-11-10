import { Link, useNavigate, useParams, useSearch } from "@tanstack/react-router";
import { type RefObject, useMemo, useRef, useState } from "react";

import { ApiError } from "../../api/errors.ts";
import { Button, STANDALONE_LINK } from "../../design/button.tsx";
import { type DataColumn, DataTable, type TableSort } from "../../design/data-table.tsx";
import { Dialog } from "../../design/dialog.tsx";
import { SelectField } from "../../design/field.tsx";
import { MISSING, formatCost, formatDuration, formatTokens } from "../../design/format.ts";
import { JsonBlock } from "../../design/json-block.tsx";
import { PageHeader } from "../../design/page-header.tsx";
import { StaleNote, StateView } from "../../design/state-view.tsx";
import { StatusText } from "../../design/status-text.tsx";
import { MonoValue } from "../../design/values.tsx";
import { Fact } from "../datasets/fact.tsx";
import { LiveNote } from "../datasets/live-note.tsx";
import { useExample } from "../datasets/queries.ts";
import { firstControl, useRetryFocus } from "../rules/retry-focus.ts";
import {
  useAllFeedbackKeys,
  useComparison,
  useFullFeedback,
  useGoneExperiments,
  useLowerIsBetter,
} from "./comparison-queries.ts";
import {
  experimentKeys,
  hasTruncated,
  sortField,
  sortedRows,
  worseThanBaseline,
} from "./comparison-view.ts";
import {
  type ComparisonFeedback,
  type ComparisonRow,
  type ComparisonRun,
  type Experiment,
  useExperiment,
  useExperimentList,
} from "./queries.ts";
import { MAX_COMPARED, joinIds, joinKeys, splitIds, splitKeys } from "./search.ts";
import {
  experimentState,
  feedbackText,
  formatRate,
  formatScore,
  shortened,
  topFeedbackKeys,
} from "./view.ts";

const FROM = "/w/$workspaceId/experiments/compare";
const FEEDBACK_COLUMNS = 3;

const INPUT_WIDTH = 180;
const REFERENCE_WIDTH = 140;
const OUTPUT_WIDTH = 180;
const SCORE_WIDTH = 100;
/** The gap between columns and the row's padding: see DataTable. */
const COLUMN_GAP = 12;
const ROW_PADDING = 24;

function ExperimentCard({
  workspaceId,
  experiment,
  baseline,
  shownKeys,
  onRemove,
}: {
  workspaceId: string;
  experiment: Experiment;
  baseline: boolean;
  shownKeys: string[];
  onRemove: () => void;
}) {
  // Docs/ui.md section 7.13: the band follows a running experiment, and its rows wait.
  const running = experiment.status === "running";
  const polled = useExperiment(workspaceId, experiment.id, running, experiment);
  const value = running ? (polled.data?.value ?? experiment) : experiment;
  const { aggregates } = value;
  const state = experimentState(value);
  const card = useRef<HTMLElement>(null);
  const retrying = useRetryFocus(!polled.isFetching, () => firstControl(card.current));
  return (
    <section
      ref={card}
      aria-label={value.name}
      className="flex min-w-0 flex-[1_1_240px] flex-col gap-2 rounded-md bg-panel p-3"
    >
      <div className="flex min-w-0 flex-wrap items-center gap-x-2">
        <Link
          to="/w/$workspaceId/experiments/$experimentId"
          params={{ workspaceId, experimentId: value.id }}
          className={`${STANDALONE_LINK} wrap-anywhere`}
        >
          {value.name}
        </Link>
        {baseline ? <span className="text-muted">baseline</span> : null}
        <Button onClick={onRemove} className="ml-auto">
          Remove
          <span className="sr-only"> {value.name} from the comparison</span>
        </Button>
      </div>
      <dl className="flex flex-wrap gap-x-6 gap-y-2">
        <Fact label="Status">
          <LiveNote>
            <span className={state.attention ? "font-medium text-accent" : "text-muted"}>
              {state.word}
            </span>
          </LiveNote>
        </Fact>
        <Fact label="Runs">
          <MonoValue>{formatTokens(aggregates.run_count)}</MonoValue>
        </Fact>
        <Fact label="Errors">
          <span className={aggregates.error_count > 0 ? "font-medium text-accent" : ""}>
            <MonoValue>{formatRate(aggregates.error_rate)}</MonoValue>
          </span>
        </Fact>
        <Fact label="p50">
          <MonoValue>{formatDuration(aggregates.latency_p50_ms)}</MonoValue>
        </Fact>
        <Fact label="Tokens">
          <MonoValue>{formatTokens(aggregates.total_tokens)}</MonoValue>
        </Fact>
        <Fact label="Cost">
          <MonoValue>{formatCost(aggregates.total_cost)}</MonoValue>
        </Fact>
        {shownKeys.map((key) => (
          <Fact key={key} label={key}>
            <MonoValue>{formatScore(aggregates.feedback_stats[key]?.avg)}</MonoValue>
          </Fact>
        ))}
      </dl>
      <LiveNote className="-mx-5">
        {running && polled.isError ? (
          <StaleNote error={polled.error} onRetry={retrying(() => polled.refetch())} />
        ) : null}
      </LiveNote>
    </section>
  );
}

function AddExperiment({
  workspaceId,
  datasetId,
  picked,
  onAdd,
}: {
  workspaceId: string;
  datasetId: string;
  picked: string[];
  onAdd: (id: string) => void;
}) {
  const { experiments, rows } = useExperimentList(workspaceId, datasetId);
  const choices = rows.filter((row) => !picked.includes(row.id));
  // A choice takes effect on Add: arrow keys on a closed select change its value, so
  // adding on change would add an experiment with every press.
  const [choice, setChoice] = useState("");
  const select = useRef<HTMLSelectElement>(null);
  const pressedLoadMore = useRetryFocus(!experiments.isFetchingNextPage, () => select.current);
  if (picked.length >= MAX_COMPARED) {
    return <p className="text-muted">At most {MAX_COMPARED} experiments can be compared.</p>;
  }
  const chosen = choices.some((row) => row.id === choice) ? choice : "";
  return (
    <div className="flex flex-wrap items-end gap-2">
      <SelectField
        ref={select}
        label="Add an experiment"
        value={chosen}
        onChange={(event) => setChoice(event.target.value)}
        className="min-w-0 flex-[0_1_320px]"
      >
        <option value="">
          {experiments.isPending ? "Loading ..." : `${choices.length} on this dataset`}
        </option>
        {choices.map((row) => (
          <option key={row.id} value={row.id}>
            {row.name}
          </option>
        ))}
      </SelectField>
      <Button
        strong
        aria-disabled={chosen === ""}
        onClick={() => {
          if (chosen !== "") {
            setChoice("");
            onAdd(chosen);
          }
        }}
      >
        Add
      </Button>
      {experiments.hasNextPage ? (
        <Button
          aria-disabled={experiments.isFetchingNextPage}
          onClick={pressedLoadMore(() => {
            if (!experiments.isFetchingNextPage) {
              void experiments.fetchNextPage();
            }
          })}
        >
          Load more experiments
        </Button>
      ) : null}
      {experiments.isError ? (
        <StateView
          kind="error"
          error={experiments.error}
          onRetry={() => void experiments.refetch()}
        />
      ) : null}
    </div>
  );
}

/** One key's entry on a run. An entry the comparison cut is read whole on request. */
function FeedbackEntry({
  workspaceId,
  feedbackKey,
  entry,
}: {
  workspaceId: string;
  feedbackKey: string;
  entry: ComparisonFeedback;
}) {
  const [asked, setAsked] = useState(false);
  const full = useFullFeedback(workspaceId, entry.feedback_id, asked);
  const comment = full.data?.feedback.comment ?? entry.comment;
  const box = useRef<HTMLDivElement>(null);
  // Load all of it goes away once it has answered, and focus goes to what it loaded.
  const pressed = useRetryFocus(asked && !full.isFetching, () => box.current);
  return (
    <div ref={box} tabIndex={-1} className="flex flex-col gap-0.5">
      <p>
        <span className="wrap-anywhere text-muted">{feedbackKey}</span>{" "}
        <MonoValue>{feedbackText([entry])}</MonoValue>
      </p>
      {comment ? <p className="wrap-anywhere whitespace-pre-wrap">{comment}</p> : null}
      {full.data?.valueText ? (
        <JsonBlock label="Value" text={full.data.valueText} level={3} />
      ) : null}
      {entry.truncated && !full.data ? (
        full.isError ? (
          <StateView kind="error" error={full.error} onRetry={pressed(() => full.refetch())} />
        ) : (
          <div>
            <Button
              aria-disabled={asked}
              onClick={pressed(() => setAsked(true))}
              className="-ml-2.5"
            >
              {asked ? "Loading ..." : "Load all of it"}
            </Button>
          </div>
        )
      ) : null}
    </div>
  );
}

function RunDetails({
  workspaceId,
  run,
  position,
}: {
  workspaceId: string;
  run: ComparisonRun;
  position: string;
}) {
  const entries = Object.entries(run.feedback);
  return (
    <section aria-label={position} className="flex flex-col gap-1">
      <h3 className="text-label font-medium text-muted">{position}</h3>
      <div className="flex flex-wrap items-center gap-x-3">
        <StatusText status={run.status} />
        <MonoValue>{formatDuration(run.latency_ms)}</MonoValue>
        <Link
          to="/w/$workspaceId/traces/$traceId"
          params={{ workspaceId, traceId: run.trace_id }}
          search={{}}
          className={STANDALONE_LINK}
        >
          Open trace
        </Link>
      </div>
      {run.error_preview ? (
        <pre className="rounded-md bg-soft p-3 font-mono text-label wrap-anywhere whitespace-pre-wrap text-accent">
          {run.error_preview}
        </pre>
      ) : null}
      {run.outputs_preview ? (
        <pre className="rounded-md bg-bg p-3 font-mono text-label wrap-anywhere whitespace-pre-wrap">
          {run.outputs_preview}
        </pre>
      ) : null}
      {entries.flatMap(([key, list]) =>
        list.map((entry) => (
          <FeedbackEntry
            key={entry.feedback_id}
            workspaceId={workspaceId}
            feedbackKey={key}
            entry={entry}
          />
        )),
      )}
    </section>
  );
}

type OpenResult = { experiment: Experiment; runs: ComparisonRun[] };

function ResultDialog({
  workspaceId,
  open,
  onClose,
}: {
  workspaceId: string;
  open: OpenResult;
  onClose: () => void;
}) {
  const { experiment, runs } = open;
  return (
    <Dialog
      title={`${experiment.name}, ${runs.length} ${runs.length === 1 ? "run" : "runs"}`}
      onClose={onClose}
    >
      <div className="flex flex-col gap-4">
        {runs.map((run, index) => (
          <RunDetails
            key={run.run_id}
            workspaceId={workspaceId}
            run={run}
            position={`Run ${index + 1} of ${runs.length}`}
          />
        ))}
      </div>
      <div className="mt-4 flex justify-end">
        <Button onClick={onClose}>Close</Button>
      </div>
    </Dialog>
  );
}

function ExampleDialog({
  workspaceId,
  datasetId,
  exampleId,
  version,
  onClose,
}: {
  workspaceId: string;
  datasetId: string;
  exampleId: string;
  version: number | null;
  onClose: () => void;
}) {
  const example = useExample(
    workspaceId,
    datasetId,
    exampleId,
    version === null ? {} : { version },
  );
  const gone = example.error instanceof ApiError && example.error.status === 404;
  return (
    <Dialog title="Example" onClose={onClose}>
      {example.data ? (
        <div className="flex flex-col gap-3">
          <JsonBlock label="Input" text={example.data.inputs} level={3} />
          {example.data.outputs === null ? null : (
            <JsonBlock label="Reference output" text={example.data.outputs} level={3} />
          )}
        </div>
      ) : example.isPending ? (
        <StateView kind="loading" />
      ) : gone ? (
        <p className="text-muted">This example is not in the dataset at this version.</p>
      ) : (
        <StateView kind="error" error={example.error} onRetry={() => void example.refetch()} />
      )}
      <div className="mt-4 flex justify-end">
        <Button onClick={onClose}>Close</Button>
      </div>
    </Dialog>
  );
}

function OutputCell({
  workspaceId,
  experiment,
  runs,
  onExpand,
}: {
  workspaceId: string;
  experiment: Experiment;
  runs: ComparisonRun[];
  onExpand: () => void;
}) {
  const [run] = runs;
  if (!run) {
    return <span className="text-muted">no run</span>;
  }
  const failed = run.error_preview !== null && run.error_preview !== undefined;
  const text = failed ? run.error_preview : run.outputs_preview;
  // With no text to show the status is the link's words: a failed run reads as one, and a
  // finished one with no output preview still has a name and a target to reach its trace.
  const noText = text === null || text === undefined;
  const statusOnly = run.status === "pending" || noText;
  const expandable = runs.length > 1 || hasTruncated(runs);
  return (
    <span className="flex min-w-0 items-center gap-1">
      <Link
        to="/w/$workspaceId/traces/$traceId"
        params={{ workspaceId, traceId: run.trace_id }}
        search={{}}
        title={noText ? undefined : shortened(text)}
        className={`flex min-h-11 min-w-11 items-center gap-1 font-mono text-label ${failed ? "text-accent" : ""}`}
      >
        {/* Status is always a word, never colour alone: section 2.6. */}
        {failed && !statusOnly ? <StatusText status="error" /> : null}
        <span className="truncate">
          {statusOnly ? <StatusText status={run.status} /> : shortened(text)}
        </span>
      </Link>
      {expandable ? (
        <Button onClick={onExpand} className="shrink-0 font-normal">
          {runs.length > 1 ? `${runs.length} runs` : "Details"}
          <span className="sr-only"> of {experiment.name}</span>
        </Button>
      ) : null}
    </span>
  );
}

type ColumnsInput = {
  workspaceId: string;
  experiments: Experiment[];
  shownKeys: string[];
  /** Undefined until the keys' directions are read: nothing then reads as worse. */
  lowerIsBetter: Set<string> | undefined;
  onExpand: (open: OpenResult) => void;
  onLoadExample: (exampleId: string) => void;
};

function comparisonColumns({
  workspaceId,
  experiments,
  shownKeys,
  lowerIsBetter,
  onExpand,
  onLoadExample,
}: ColumnsInput): DataColumn<ComparisonRow>[] {
  const baselineId = experiments[0]?.id;
  return [
    {
      id: "input",
      header: "Input",
      cell: (row) =>
        row.inputs_preview === null || row.inputs_preview === undefined ? (
          <span className="flex min-w-0 items-center gap-1">
            <span className="truncate text-muted">not in the preview</span>
            <Button onClick={() => onLoadExample(row.example_id)} className="shrink-0 font-normal">
              Load
              <span className="sr-only"> the input of this example</span>
            </Button>
          </span>
        ) : (
          <span title={shortened(row.inputs_preview)} className="font-mono text-label">
            {shortened(row.inputs_preview)}
          </span>
        ),
    },
    {
      id: "reference",
      header: "Reference",
      cell: (row) =>
        row.reference_outputs_preview === null || row.reference_outputs_preview === undefined ? (
          <span className="text-muted">{MISSING}</span>
        ) : (
          <span title={shortened(row.reference_outputs_preview)} className="font-mono text-label">
            {shortened(row.reference_outputs_preview)}
          </span>
        ),
    },
    ...experiments.flatMap((experiment): DataColumn<ComparisonRow>[] => [
      {
        id: `output:${experiment.id}`,
        header: experiment.id === baselineId ? `${experiment.name} (baseline)` : experiment.name,
        cell: (row) => {
          const runs = row.results[experiment.id] ?? [];
          return (
            <OutputCell
              workspaceId={workspaceId}
              experiment={experiment}
              runs={runs}
              onExpand={() => onExpand({ experiment, runs })}
            />
          );
        },
      },
      ...shownKeys.map((key): DataColumn<ComparisonRow> => ({
        id: `score:${experiment.id}:${key}`,
        header: `${key}, ${experiment.name}`,
        align: "right",
        sortField: sortField(experiment.id, key),
        cell: (row) => {
          const runs = row.results[experiment.id] ?? [];
          const entries = runs[0]?.feedback[key];
          const text = feedbackText(entries);
          if (text === MISSING && entries?.[0]?.truncated) {
            return (
              <Button onClick={() => onExpand({ experiment, runs })} className="font-normal">
                Load
                <span className="sr-only">
                  {" "}
                  {key} of {experiment.name}
                </span>
              </Button>
            );
          }
          const worse =
            baselineId !== undefined &&
            lowerIsBetter !== undefined &&
            worseThanBaseline(row, baselineId, experiment.id, key, lowerIsBetter.has(key));
          return worse ? (
            // The number gives way, never the word: section 7.13 of docs/ui.md.
            <span title={text} className="flex min-w-0 justify-end gap-1 font-medium text-accent">
              <MonoValue className="truncate">{text}</MonoValue>
              <span className="shrink-0">worse</span>
            </span>
          ) : (
            <span title={text}>
              <MonoValue>{text}</MonoValue>
            </span>
          );
        },
      })),
    ]),
  ];
}

const exampleIdOf = (row: ComparisonRow) => row.example_id;

function Recovery({
  workspaceId,
  ids,
  error,
  nextPage,
  onRemove,
}: {
  workspaceId: string;
  ids: string[];
  error: unknown;
  /** The failure was of a further page, whose 400 is about its cursor and not the ids. */
  nextPage: boolean;
  onRemove: (id: string) => void;
}) {
  const notFound = error instanceof ApiError && error.status === 404;
  const refused = error instanceof ApiError && error.status === 400 && !nextPage;
  const { known, gone } = useGoneExperiments(workspaceId, ids, notFound);
  const removable = notFound ? gone : refused ? ids : [];
  if (notFound && !known) {
    return <p className="px-5 text-muted">Looking for which experiment is gone ...</p>;
  }
  if (removable.length === 0) {
    return null;
  }
  return (
    <ul className="flex flex-col px-5">
      {removable.map((id) => (
        <li key={id} className="flex flex-wrap items-center gap-2">
          {/* A hand-edited link can hold anything: section 2.5, no sideways scroll at 360 px. */}
          <MonoValue className="min-w-0 wrap-anywhere">{id}</MonoValue>
          {notFound ? <span className="text-muted">is gone</span> : null}
          <Button onClick={() => onRemove(id)}>
            Remove
            <span className="sr-only"> {id} from the comparison</span>
          </Button>
        </li>
      ))}
    </ul>
  );
}

function KeyToggles({
  known,
  shown,
  onToggle,
}: {
  known: string[];
  shown: string[];
  onToggle: (key: string) => void;
}) {
  if (known.length === 0) {
    return null;
  }
  return (
    <fieldset aria-label="Scores" className="flex min-w-0 flex-wrap items-center gap-1 px-5">
      <span className="text-label text-muted">Scores</span>
      {known.map((key) => (
        <Button
          key={key}
          aria-pressed={shown.includes(key)}
          onClick={() => onToggle(key)}
          className="wrap-anywhere font-normal aria-pressed:bg-sel aria-pressed:text-ink aria-pressed:underline"
        >
          {key}
        </Button>
      ))}
    </fieldset>
  );
}

function ComparisonView({
  workspaceId,
  ids,
  keys,
  refreshButton,
  onChangeIds,
  onChangeKeys,
}: {
  workspaceId: string;
  ids: string[];
  keys: string[];
  refreshButton: RefObject<HTMLButtonElement | null>;
  onChangeIds: (ids: string[]) => void;
  onChangeKeys: (keys: string[]) => void;
}) {
  const { comparison, rows, experiments, datasetId, datasetVersion, feedbackTruncated } =
    useComparison(workspaceId, ids, keys);
  const { lowerIsBetter, configs } = useLowerIsBetter(workspaceId);
  const [sort, setSort] = useState<TableSort | undefined>(undefined);
  const [worseOnly, setWorseOnly] = useState(false);
  const [openResult, setOpenResult] = useState<OpenResult | null>(null);
  const [openExample, setOpenExample] = useState<string | null>(null);
  const results = useRef<HTMLElement>(null);
  const retrying = useRetryFocus(!comparison.isFetching, () => firstControl(results.current));
  const allKeys = useAllFeedbackKeys(workspaceId, ids, keys.length > 0);
  const retryingKeys = useRetryFocus(!allKeys.isFetching, () => firstControl(results.current));
  const worseToggle = useRef<HTMLButtonElement>(null);
  const retryingConfigs = useRetryFocus(!configs.isFetching, () => worseToggle.current);
  const pressedLoadMore = useRetryFocus(
    !comparison.isFetchingNextPage,
    () => refreshButton.current,
  );
  // What was on offer when a key was last turned off, until the read above has answered.
  const [keptKeys, setKeptKeys] = useState<{ ids: string[]; keys: string[] }>({ ids, keys: [] });

  const shownKeys = useMemo(
    () => (keys.length > 0 ? keys : topFeedbackKeys(experiments, FEEDBACK_COLUMNS)),
    [keys, experiments],
  );
  const knownKeys = useMemo(
    () =>
      [
        ...new Set([
          ...shownKeys,
          ...experimentKeys(experiments),
          ...(allKeys.data ?? []),
          ...(keptKeys.ids === ids ? keptKeys.keys : []),
        ]),
      ].sort(),
    [experiments, shownKeys, allKeys.data, keptKeys, ids],
  );
  const columns = useMemo(
    () =>
      comparisonColumns({
        workspaceId,
        experiments,
        shownKeys,
        lowerIsBetter,
        onExpand: setOpenResult,
        onLoadExample: setOpenExample,
      }),
    [workspaceId, experiments, shownKeys, lowerIsBetter],
  );
  const baselineId = experiments[0]?.id;
  const shownRows = useMemo(() => {
    const kept =
      worseOnly && baselineId !== undefined && lowerIsBetter !== undefined
        ? rows.filter((row) =>
            experiments.some((experiment) =>
              shownKeys.some((key) =>
                worseThanBaseline(row, baselineId, experiment.id, key, lowerIsBetter.has(key)),
              ),
            ),
          )
        : rows;
    return sort ? sortedRows(kept, sort.field, sort.direction) : kept;
  }, [rows, worseOnly, sort, baselineId, experiments, shownKeys, lowerIsBetter]);

  const toggleSort = (field: string) => {
    setSort((current) =>
      current?.field === field
        ? { field, direction: current.direction === "asc" ? "desc" : "asc" }
        : { field, direction: "asc" },
    );
  };
  const toggleKey = (key: string) => {
    const current = keys.length > 0 ? keys : shownKeys;
    const next = current.includes(key) ? current.filter((item) => item !== key) : [...current, key];
    // No key left means no scores asked for, which the URL cannot say: keep this one.
    if (next.length > 0) {
      setKeptKeys({ ids, keys: knownKeys });
      onChangeKeys(next);
    }
  };
  const remove = (id: string) => {
    onChangeIds(ids.filter((item) => item !== id));
  };

  const template = [
    `minmax(${INPUT_WIDTH}px, 2fr)`,
    `minmax(${REFERENCE_WIDTH}px, 1fr)`,
    ...experiments.flatMap(() => [
      `minmax(${OUTPUT_WIDTH}px, 2fr)`,
      ...shownKeys.map(() => `${SCORE_WIDTH}px`),
    ]),
  ].join(" ");
  const columnCount = 2 + experiments.length * (1 + shownKeys.length);
  const minWidth =
    INPUT_WIDTH +
    REFERENCE_WIDTH +
    experiments.length * (OUTPUT_WIDTH + shownKeys.length * SCORE_WIDTH) +
    COLUMN_GAP * (columnCount - 1) +
    ROW_PADDING;
  const hasRows = rows.length > 0;
  const filtering = worseOnly || sort !== undefined;

  return (
    <>
      <LiveNote className="pt-2">
        {comparison.isError && hasRows ? (
          <StaleNote
            error={comparison.error}
            onRetry={retrying(() =>
              comparison.isFetchNextPageError ? comparison.fetchNextPage() : comparison.refetch(),
            )}
          />
        ) : null}
      </LiveNote>
      {comparison.isError && hasRows ? (
        <Recovery
          workspaceId={workspaceId}
          ids={ids}
          error={comparison.error}
          nextPage={comparison.isFetchNextPageError}
          onRemove={remove}
        />
      ) : null}
      {experiments.length > 0 ? (
        <section aria-label="Experiments" className="flex flex-col gap-3 px-5 py-4">
          <div className="flex flex-wrap gap-3">
            {experiments.map((experiment) => (
              <ExperimentCard
                key={experiment.id}
                workspaceId={workspaceId}
                experiment={experiment}
                baseline={experiment.id === baselineId}
                shownKeys={shownKeys}
                onRemove={() => remove(experiment.id)}
              />
            ))}
          </div>
          {datasetId ? (
            <AddExperiment
              workspaceId={workspaceId}
              datasetId={datasetId}
              picked={ids}
              onAdd={(id) => onChangeIds([...ids, id])}
            />
          ) : null}
        </section>
      ) : null}
      <section
        ref={results}
        tabIndex={-1}
        aria-label="Results"
        className="flex flex-col gap-2 pb-4"
      >
        <div className="flex flex-wrap items-center gap-x-3 px-5">
          <h2 className="text-label font-medium text-muted">Results</h2>
          <output className="text-muted">
            {hasRows ? (
              <>
                <MonoValue>{shownRows.length.toLocaleString("en-US")}</MonoValue> of{" "}
                <MonoValue>{rows.length.toLocaleString("en-US")}</MonoValue> loaded rows
                {comparison.hasNextPage ? ", more to load" : ""}
              </>
            ) : null}
          </output>
          <Button
            ref={refreshButton}
            aria-disabled={comparison.isFetching}
            onClick={() => {
              if (!comparison.isFetching) {
                void comparison.refetch();
              }
            }}
          >
            Refresh
          </Button>
          <Button
            ref={worseToggle}
            aria-pressed={worseOnly}
            // Until the directions are known no score is worse, so the filter cannot apply.
            aria-disabled={lowerIsBetter === undefined}
            onClick={() => {
              if (lowerIsBetter !== undefined) {
                setWorseOnly((value) => !value);
              }
            }}
            className="aria-pressed:bg-sel aria-pressed:text-ink aria-pressed:underline"
          >
            Only worse than baseline
          </Button>
        </div>
        <KeyToggles known={knownKeys} shown={shownKeys} onToggle={toggleKey} />
        <LiveNote>
          {allKeys.isError ? (
            <>
              <span className="block px-5 text-muted">
                Scores that are not shown may be missing from this list.
              </span>
              <StaleNote error={allKeys.error} onRetry={retryingKeys(() => allKeys.refetch())} />
            </>
          ) : null}
        </LiveNote>
        {filtering ? (
          <p className="px-5 text-muted">
            Sorting and this filter cover loaded rows only: the API has no order by score.
          </p>
        ) : null}
        {configs.isPending ? (
          <p className="px-5 text-muted">Reading which scores are better when lower ...</p>
        ) : null}
        {configs.isError && lowerIsBetter === undefined ? (
          <div>
            <p className="px-5 text-muted">
              Which scores are better when lower could not be read, so none reads as worse.
            </p>
            <StateView
              kind="error"
              error={configs.error}
              onRetry={retryingConfigs(() => configs.refetch())}
            />
          </div>
        ) : null}
        {feedbackTruncated ? (
          <p className="px-5 text-muted">
            Some feedback was left out of these rows: an example had too much.
          </p>
        ) : null}
        {hasRows ? (
          shownRows.length > 0 ? (
            <div className="flex h-96 flex-col">
              <DataTable
                label="Comparison"
                columns={columns}
                data={shownRows}
                getRowId={exampleIdOf}
                template={template}
                minWidth={minWidth}
                sort={sort}
                onSort={toggleSort}
                // The filter's rows do not grow as pages arrive, so a table loading on its
                // own would walk every page: the filter has Load more rows instead.
                hasMore={!worseOnly && comparison.hasNextPage}
                loadingMore={comparison.isFetchingNextPage}
                onLoadMore={comparison.isFetchNextPageError ? undefined : comparison.fetchNextPage}
                listKey={[worseOnly, sort?.field, sort?.direction].join(",")}
              />
            </div>
          ) : (
            <StateView kind="empty" title="No loaded row is worse than the baseline">
              <div className="-ml-2.5">
                <Button
                  onClick={() => {
                    // Clear filters goes away once pressed: section 2.6 of docs/ui.md.
                    worseToggle.current?.focus();
                    setWorseOnly(false);
                  }}
                >
                  Clear filters
                </Button>
              </div>
            </StateView>
          )
        ) : comparison.isPending ? (
          <StateView kind="loading" />
        ) : comparison.isError ? (
          <>
            <StateView
              kind="error"
              error={comparison.error}
              onRetry={retrying(() => comparison.refetch())}
            />
            <Recovery
              workspaceId={workspaceId}
              ids={ids}
              error={comparison.error}
              nextPage={false}
              onRemove={remove}
            />
          </>
        ) : (
          <StateView kind="empty" title="No results yet">
            <p>No example has a run in these experiments so far.</p>
          </StateView>
        )}
        {hasRows && worseOnly && comparison.hasNextPage ? (
          <div className="px-5">
            <Button
              aria-disabled={comparison.isFetchingNextPage}
              onClick={pressedLoadMore(() => {
                if (!comparison.isFetchingNextPage) {
                  void comparison.fetchNextPage();
                }
              })}
              className="-ml-2.5"
            >
              {comparison.isFetchingNextPage ? "Loading more ..." : "Load more rows"}
            </Button>
          </div>
        ) : null}
      </section>
      {openResult ? (
        <ResultDialog
          workspaceId={workspaceId}
          open={openResult}
          onClose={() => setOpenResult(null)}
        />
      ) : null}
      {openExample && datasetId ? (
        <ExampleDialog
          workspaceId={workspaceId}
          datasetId={datasetId}
          exampleId={openExample}
          version={datasetVersion}
          onClose={() => setOpenExample(null)}
        />
      ) : null}
    </>
  );
}

export function ComparisonPage() {
  const { workspaceId } = useParams({ from: FROM });
  const search = useSearch({ from: FROM });
  const navigate = useNavigate();
  const ids = useMemo(() => splitIds(search.ids), [search.ids]);
  const keys = useMemo(() => splitKeys(search.keys), [search.keys]);
  const allLink = useRef<HTMLAnchorElement>(null);
  const refreshButton = useRef<HTMLButtonElement>(null);

  const go = (next: { ids?: string; keys?: string }) => {
    void navigate({ to: FROM, params: { workspaceId }, search: next });
  };
  const changeIds = (next: string[]) => {
    // Remove goes away once pressed, and focus goes to a control that stays: section 2.6.
    // So does the picker when the tenth experiment fills the comparison. Otherwise it
    // stays, so its focus is left alone.
    if (next.length < ids.length || next.length >= MAX_COMPARED) {
      (next.length === 0 ? allLink.current : (refreshButton.current ?? allLink.current))?.focus();
    }
    go({ ...search, ids: joinIds(next) });
  };
  const changeKeys = (next: string[]) => {
    go({ ...search, keys: joinKeys(next) });
  };

  return (
    <>
      <PageHeader title="Comparison">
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
      {ids.length === 0 ? (
        <StateView kind="empty" title={`Pick one to ${MAX_COMPARED} experiments`}>
          <p>Open an experiment and choose Compare, then add others on the same dataset here.</p>
        </StateView>
      ) : ids.length > MAX_COMPARED ? (
        <StateView kind="empty" title={`At most ${MAX_COMPARED} experiments can be compared`}>
          <p>This link names {ids.length}.</p>
          <div className="-ml-2.5">
            <Button
              onClick={() => {
                // This whole notice goes away, so focus goes where it can stay.
                allLink.current?.focus();
                go({ ...search, ids: joinIds(ids.slice(0, MAX_COMPARED)) });
              }}
            >
              Keep the first {MAX_COMPARED}
            </Button>
          </div>
        </StateView>
      ) : (
        <ComparisonView
          workspaceId={workspaceId}
          ids={ids}
          keys={keys}
          refreshButton={refreshButton}
          onChangeIds={changeIds}
          onChangeKeys={changeKeys}
        />
      )}
    </>
  );
}
