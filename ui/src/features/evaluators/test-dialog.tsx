import { useInfiniteQuery, useMutation, useQuery } from "@tanstack/react-query";
import { type RefObject, useEffect, useMemo, useRef, useState } from "react";

import { inWorkspace } from "../../api/client.ts";
import { describeError } from "../../api/errors.ts";
import { workspaceKey } from "../../api/query-client.ts";
import type { components } from "../../api/schema.gen.ts";
import { Button } from "../../design/button.tsx";
import { Dialog } from "../../design/dialog.tsx";
import { FIELD_CONTROL, FormFailure } from "../../design/field.tsx";
import { MISSING, formatTokens } from "../../design/format.ts";
import { StaleNote, StateView } from "../../design/state-view.tsx";
import { StatusText } from "../../design/status-text.tsx";
import {
  DEFAULT_RANGE,
  TimeRange,
  type TimeRangeValue,
  type TimeWindow,
} from "../../design/time-range.tsx";
import { useDebounced } from "../../design/use-debounced.ts";
import { MonoValue, TimeAgo } from "../../design/values.tsx";
import { LiveNote } from "../datasets/live-note.tsx";
import { useCurrentProject } from "../shell/session.ts";
import { timeWindow } from "../traces/search.ts";
import type { EvaluatorWrite, Job } from "./queries.ts";

type TestRequest = components["schemas"]["EvaluatorTest"];
type RunSummary = components["schemas"]["RunSummary"];
type RunPage = components["schemas"]["RunPage"];

/** The contract's default, and what section 7.10 of docs/ui.md asks for. */
const WAIT_SECONDS = 30;
const JOB_POLL_MS = 2000;
const RUNS_PAGE = 50;
const SEARCH_DELAY_MS = 300;

export type TestTarget = { evaluator_id: string } | { evaluator: EvaluatorWrite };

const isWaiting = (job: Job) => job.status === "queued" || job.status === "leased";

function useTestJob(workspaceId: string, started: Job | null) {
  return useQuery({
    queryKey: workspaceKey(workspaceId, "jobs", started?.id),
    queryFn: ({ signal }) =>
      inWorkspace(workspaceId).get("/jobs/{job_id}", {
        path: { job_id: started?.id as string },
        signal,
      }),
    enabled: started !== null,
    initialData: started ?? undefined,
    refetchInterval: (query) =>
      query.state.data && isWaiting(query.state.data) && query.state.status !== "error"
        ? JOB_POLL_MS
        : false,
  });
}

type Feedback = {
  key: string;
  score?: unknown;
  value?: unknown;
  comment?: unknown;
  is_error?: unknown;
};

/** The contract says only that `result.feedback` is the job's output: nothing is assumed. */
function feedbackOf(job: Job): Feedback[] {
  const feedback = (job.result as { feedback?: unknown } | null | undefined)?.feedback;
  if (!Array.isArray(feedback)) {
    return [];
  }
  return feedback.flatMap((entry): Feedback[] => {
    if (entry === null || typeof entry !== "object") {
      return [];
    }
    const { key } = entry as { key?: unknown };
    return typeof key === "string" ? [entry as Feedback] : [];
  });
}

const shown = (value: unknown): string => {
  if (value === null || value === undefined) {
    return MISSING;
  }
  return typeof value === "string" ? value : JSON.stringify(value);
};

function FeedbackEntry({ feedback }: { feedback: Feedback }) {
  const failed = feedback.is_error === true;
  const comment =
    feedback.comment === null || feedback.comment === undefined ? null : shown(feedback.comment);
  return (
    <li className="flex flex-col gap-0.5">
      <span className="flex flex-wrap items-center gap-x-2">
        <MonoValue>{feedback.key}</MonoValue>
        {failed ? (
          <span className="font-medium text-accent">evaluator error</span>
        ) : (
          <>
            <span className="text-muted">score</span>
            <MonoValue>{shown(feedback.score)}</MonoValue>
            {feedback.value !== null && feedback.value !== undefined ? (
              <>
                <span className="text-muted">value</span>
                <MonoValue>{shown(feedback.value)}</MonoValue>
              </>
            ) : null}
          </>
        )}
      </span>
      {comment !== null ? (
        <span className={failed ? "text-accent wrap-anywhere" : "wrap-anywhere"}>{comment}</span>
      ) : null}
    </li>
  );
}

function JobOutcome({ job, usesModel }: { job: Job; usesModel: boolean }) {
  switch (job.status) {
    case "queued":
      return <p>Queued. A worker must be running to take this job.</p>;
    case "leased":
      return <p>Running.</p>;
    case "failed":
      return (
        <div role="alert" className="flex flex-col gap-1">
          <p className="font-medium text-accent">The test failed.</p>
          <p className="wrap-anywhere">{job.last_error ?? "The job recorded no reason."}</p>
        </div>
      );
    case "cancelled":
      return <p>The job was cancelled.</p>;
    case "succeeded": {
      const feedback = feedbackOf(job);
      return (
        <div className="flex flex-col gap-2">
          {feedback.length > 0 ? (
            <ul className="flex flex-col gap-2">
              {feedback.map((entry, index) => (
                <FeedbackEntry key={`${entry.key}-${index}`} feedback={entry} />
              ))}
            </ul>
          ) : (
            <p>The evaluator returned no feedback.</p>
          )}
          <p className="text-muted">
            Nothing was stored as feedback.
            {usesModel && job.usage.llm_calls > 0 ? (
              <>
                {" "}
                Tokens: <MonoValue>{formatTokens(job.usage.prompt_tokens)}</MonoValue> in,{" "}
                <MonoValue>{formatTokens(job.usage.completion_tokens)}</MonoValue> out.
              </>
            ) : null}
          </p>
        </div>
      );
    }
    default:
      return <p>Status {job.status}.</p>;
  }
}

/** The runs a test can pick: section 7.10 of docs/ui.md. */
function useRunChoices(
  workspaceId: string,
  projectId: string | undefined,
  range: TimeRangeValue,
  q: string,
  everyRun: boolean,
) {
  const query = useInfiniteQuery({
    queryKey: workspaceKey(workspaceId, "test-runs", projectId, { range, q, everyRun }),
    queryFn: async ({ pageParam, signal }) => {
      const window = pageParam.window ?? timeWindow(range, Date.now());
      const page = await inWorkspace(workspaceId).post("/runs/query", {
        body: {
          project_ids: [projectId as string],
          time_range: window,
          search: q === "" ? null : q,
          root_only: !everyRun,
          sort: { field: "start_time", direction: "desc" },
          include_feedback_stats: false,
          cursor: pageParam.cursor,
          limit: RUNS_PAGE,
        },
        signal,
      });
      return { ...page, window } satisfies RunPage & { window: TimeWindow };
    },
    initialPageParam: { cursor: null, window: null } as {
      cursor: string | null;
      window: TimeWindow | null;
    },
    getNextPageParam: (last) =>
      last.next_cursor === null ? undefined : { cursor: last.next_cursor, window: last.window },
    enabled: projectId !== undefined,
    // The rows stay while a filter changes. Another project's rows are not this project's.
    placeholderData: (previous, previousQuery) =>
      previousQuery?.queryKey[0] === workspaceId && previousQuery.queryKey[2] === projectId
        ? previous
        : undefined,
  });
  const rows = useMemo(() => {
    const seen = new Set<string>();
    return (query.data?.pages ?? [])
      .flatMap((page) => page.items)
      .filter((row) => {
        const fresh = !seen.has(row.id);
        seen.add(row.id);
        return fresh;
      });
  }, [query.data]);
  return { query, rows };
}

function RunPicker({
  workspaceId,
  picked,
  onPick,
}: {
  workspaceId: string;
  picked: RunSummary | null;
  onPick: (run: RunSummary) => void;
}) {
  const current = useCurrentProject(workspaceId);
  const projects = useQuery({
    queryKey: workspaceKey(workspaceId, "projects", "test"),
    queryFn: ({ signal }) =>
      inWorkspace(workspaceId).get("/projects", {
        query: { kind: "tracing", limit: 200 },
        signal,
      }),
  });
  const projectList = projects.data?.items ?? [];
  const [chosenProject, setChosenProject] = useState<string | null>(null);
  const projectId = chosenProject ?? current.data?.id ?? undefined;
  const [range, setRange] = useState<TimeRangeValue>({ range: DEFAULT_RANGE });
  const [text, setText] = useState("");
  const [everyRun, setEveryRun] = useState(false);
  const settled = useDebounced(text.trim(), SEARCH_DELAY_MS);
  // Emptied or cleared, the search has nothing to wait for.
  const q = text.trim() === "" ? "" : settled;
  const { query, rows } = useRunChoices(workspaceId, projectId, range, q, everyRun);
  const [now] = useState(() => Date.now());
  const searchField = useRef<HTMLInputElement>(null);
  const filtered = text.trim() !== "" || everyRun || range.range !== DEFAULT_RANGE;
  const clearFilters = () => {
    setText("");
    setRange({ range: DEFAULT_RANGE });
    setEveryRun(false);
    // The button goes away with the empty state: section 2.6 of docs/ui.md.
    searchField.current?.focus();
  };
  const waitingForAnswer = query.isPending || query.isPlaceholderData;
  const noMatch = rows.length === 0 && !query.isError && !waitingForAnswer;
  const listElement = useRef<HTMLDivElement>(null);
  const loadingFrom = useRef<number | null>(null);

  // Load more goes away with the last page: the first run it brought takes focus.
  useEffect(() => {
    const from = loadingFrom.current;
    if (from === null || query.isFetchingNextPage) {
      return;
    }
    loadingFrom.current = null;
    const target = rows[Math.min(from, rows.length - 1)];
    if (!query.hasNextPage && !query.isPlaceholderData && target !== undefined) {
      listElement.current?.querySelector<HTMLElement>(`input[value="${target.id}"]`)?.focus();
    }
  }, [rows, query.hasNextPage, query.isFetchingNextPage, query.isPlaceholderData]);

  // Without a current project there is nothing to list; a failed list only costs the choice.
  const projectFailure =
    projectId === undefined && current.isError
      ? current.error
      : projects.isError
        ? projects.error
        : null;

  return (
    <fieldset className="flex min-w-0 flex-col gap-2">
      <legend className="pb-1 text-label font-medium text-muted">Run to test on</legend>
      <div className="flex flex-wrap items-end gap-2">
        <label className="flex min-w-40 flex-[1_1_160px] flex-col gap-1 text-label text-muted">
          Project
          <select
            value={projectId ?? ""}
            onChange={(event) => setChosenProject(event.target.value)}
            className={FIELD_CONTROL}
          >
            {projectId === undefined ? <option value="">No project</option> : null}
            {projectId !== undefined && !projectList.some((item) => item.id === projectId) ? (
              <option value={projectId}>{current.data?.name ?? projectId}</option>
            ) : null}
            {projectList.map((item) => (
              <option key={item.id} value={item.id}>
                {item.name}
              </option>
            ))}
          </select>
        </label>
        <TimeRange value={range} onChange={setRange} />
      </div>
      <div className="flex flex-wrap items-center gap-2">
        <label className="flex min-w-40 flex-[1_1_200px] items-center">
          <span className="sr-only">Search the runs</span>
          <input
            ref={searchField}
            type="search"
            placeholder="Search the runs"
            value={text}
            onChange={(event) => setText(event.target.value)}
            className={FIELD_CONTROL}
          />
        </label>
        <button
          type="button"
          aria-pressed={everyRun}
          onClick={() => setEveryRun((value) => !value)}
          className="min-h-11 rounded-md px-2.5 font-medium text-muted hover:bg-hover aria-pressed:bg-sel aria-pressed:text-ink aria-pressed:underline"
        >
          Every run
        </button>
      </div>
      <LiveNote className="text-muted">
        {rows.length > 0 || noMatch ? (
          <>
            <MonoValue>{rows.length.toLocaleString("en-US")}</MonoValue> loaded
            {query.hasNextPage && !query.isPlaceholderData ? ", more to load" : ""}
          </>
        ) : null}
      </LiveNote>
      {projectFailure !== null ? (
        <StateView
          kind="error"
          error={projectFailure}
          onRetry={() => {
            void current.refetch();
            void projects.refetch();
          }}
        />
      ) : null}
      {rows.length > 0 ? (
        <>
          {query.isError ? (
            <StaleNote error={query.error} onRetry={() => void query.refetch()} />
          ) : null}
          <div ref={listElement} className="max-h-64 overflow-y-auto">
            {rows.map((run) => (
              <label
                key={run.id}
                className="flex min-h-11 cursor-pointer items-center gap-2 rounded-md px-2 hover:bg-hover"
              >
                <input
                  type="radio"
                  name="test-run"
                  value={run.id}
                  className="accent-ink"
                  checked={picked?.id === run.id}
                  onChange={() => onPick(run)}
                />
                <span className="min-w-0 flex-1 truncate">
                  {run.name ?? <MonoValue>{run.id}</MonoValue>}
                </span>
                <StatusText status={run.status} />
                <span className="text-muted">
                  <TimeAgo value={run.start_time} now={now} />
                </span>
              </label>
            ))}
          </div>
          {query.hasNextPage && !query.isPlaceholderData ? (
            <div>
              <Button
                aria-disabled={query.isFetchingNextPage}
                onClick={() => {
                  if (!query.isFetchingNextPage) {
                    loadingFrom.current = rows.length;
                    void query.fetchNextPage();
                  }
                }}
                className="-ml-2.5"
              >
                {query.isFetchingNextPage ? "Loading ..." : "Load more"}
              </Button>
            </div>
          ) : null}
        </>
      ) : query.isError ? (
        <StateView kind="error" error={query.error} onRetry={() => void query.refetch()} />
      ) : waitingForAnswer ? (
        projectId === undefined && !current.isPending ? (
          current.isError ? null : (
            <StateView kind="empty" title="This workspace has no project to pick a run from" />
          )
        ) : (
          <StateView kind="loading" />
        )
      ) : null}
      <LiveNote>
        {noMatch ? (
          <StateView kind="empty" title="No run matches">
            Try a longer range, or Every run for runs inside a trace.
            {filtered ? (
              <div>
                <Button className="-ml-2.5" onClick={clearFilters}>
                  Clear filters
                </Button>
              </div>
            ) : null}
          </StateView>
        ) : null}
      </LiveNote>
    </fieldset>
  );
}

/** What pressing the button will do, said on the button: section 7.10 of docs/ui.md. */
function runLabel(kind: string): string {
  if (kind === "code") {
    return "Run test";
  }
  return kind === "llm_judge" ? "Run test (spends money)" : "Run test (may spend money)";
}

function CostNote({ kind }: { kind: string }) {
  if (kind === "code") {
    return <p>Runs the code once, through a worker, on the run you pick.</p>;
  }
  return (
    <p>
      This is one real model call through the credential, on the run you pick. The provider charges
      for it.
    </p>
  );
}

type TestDialogProps = {
  workspaceId: string;
  target: TestTarget;
  kind: string;
  onClose: () => void;
  focusAfterClose?: RefObject<HTMLElement | null>;
};

/** Runs an evaluator once on a run and shows what it would have written. */
export function TestDialog({
  workspaceId,
  target,
  kind,
  onClose,
  focusAfterClose,
}: TestDialogProps) {
  const [picked, setPicked] = useState<RunSummary | null>(null);
  const [started, setStarted] = useState<Job | null>(null);

  const send = useMutation({
    mutationFn: (request: TestRequest) =>
      inWorkspace(workspaceId).post("/evaluators/test", { body: request }),
    onMutate: () => setStarted(null),
    onSuccess: setStarted,
  });

  const job = useTestJob(workspaceId, started);
  const polled = job.data;
  // A job that can no longer be read stays on screen as it was last seen, but is no longer
  // being waited for: reading it again would not help, and only a new test can go on.
  const lost = job.isError && !describeError(job.error).canRetry;
  const waiting = polled !== undefined && started !== null && isWaiting(polled) && !lost;
  const running = send.isPending || waiting;
  const usesModel = kind !== "code";

  const runTest = () => {
    if (running || picked === null) {
      return;
    }
    send.mutate({
      ...target,
      run_id: picked.id,
      trace_id: picked.trace_id,
      wait_seconds: WAIT_SECONDS,
    });
  };

  return (
    <Dialog
      title="Test evaluator"
      onClose={onClose}
      busy={send.isPending}
      focusAfterClose={focusAfterClose}
    >
      <div className="flex flex-col gap-3">
        <CostNote kind={kind} />
        <p className="text-muted">
          Nothing is stored as feedback. It shows in the evaluators project.
        </p>
        <RunPicker workspaceId={workspaceId} picked={picked} onPick={setPicked} />
        {picked === null ? (
          <p className="text-muted">Pick a run to test on.</p>
        ) : (
          <p>
            Testing on{" "}
            <span className="font-medium wrap-anywhere">
              {picked.name ?? <MonoValue>{picked.id}</MonoValue>}
            </span>
            .
          </p>
        )}
        <output className="block">
          {send.isPending ? <p>Waiting up to {WAIT_SECONDS} s for the result ...</p> : null}
          {polled !== undefined && started !== null ? (
            <JobOutcome job={polled} usesModel={usesModel} />
          ) : null}
        </output>
        {job.isError && polled !== undefined ? (
          <div className="-mx-5">
            <StaleNote error={job.error} onRetry={() => void job.refetch()} />
          </div>
        ) : null}
        {/* A retry that spends money says so on its button: only the Run test button offers it. */}
        <FormFailure error={send.error} onRetry={kind === "code" ? runTest : undefined} />
        <div className="flex flex-wrap justify-end gap-2">
          <Button aria-disabled={send.isPending} onClick={() => !send.isPending && onClose()}>
            Close
          </Button>
          <Button strong aria-disabled={running || picked === null} onClick={runTest}>
            {running ? "Testing ..." : runLabel(kind)}
          </Button>
        </div>
      </div>
    </Dialog>
  );
}
