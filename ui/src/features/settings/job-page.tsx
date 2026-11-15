import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link, useParams, useSearch } from "@tanstack/react-router";
import { type ReactNode, useEffect, useRef, useState } from "react";

import { inWorkspace } from "../../api/client.ts";
import { ApiError } from "../../api/errors.ts";
import { type JsonLine, parseJson, prettyLines } from "../../api/json-lossless.ts";
import { workspaceKey } from "../../api/query-client.ts";
import type { components } from "../../api/schema.gen.ts";
import { Button, STANDALONE_LINK } from "../../design/button.tsx";
import { ConfirmDialog } from "../../design/dialog.tsx";
import { FocusFallback } from "../../design/focus-fallback.tsx";
import { MISSING, formatTokens } from "../../design/format.ts";
import { JsonView } from "../../design/json-view.tsx";
import { StaleNote, StateView } from "../../design/state-view.tsx";
import { MonoValue, TimeAgo, TimeUntil } from "../../design/values.tsx";
import { SettingsFrame } from "./frame.tsx";
import { JOB_POLL_MS, JobStatusText, isLive } from "./job-status.tsx";
import { isUuid } from "./jobs-search.ts";
import { keepFirstPages } from "./use-cursor-list.ts";

type Job = components["schemas"]["Job"];
/** A job read as text: numbers of the payload and result stay as they were sent. */
type JobRead = { job: Job; payload: JsonLine[]; result: JsonLine[] | null };

type Action = "retry" | "cancel";

const offers = (action: Action, status: Job["status"]): boolean =>
  action === "retry" ? status === "failed" || status === "cancelled" : isLive(status);

const FROM = "/w/$workspaceId/settings/jobs/$jobId";

/** Job payloads are small and bounded by what orrery itself enqueues, so this is on the main thread. */
function readJob(text: string): JobRead {
  const root = parseJson(text);
  const value = (name: string) =>
    root.type === "object" ? root.entries.find(([key]) => key === name)?.[1] : undefined;
  const lines = (name: string): JsonLine[] | null => {
    const node = value(name);
    return node === undefined || node.type === "null" ? null : prettyLines(node);
  };
  return {
    job: JSON.parse(text) as Job,
    payload: lines("payload") ?? [],
    result: lines("result"),
  };
}

/** Not found has a reason of its own here: finished jobs are compacted. Section 7.8. */
function notFoundReason(error: unknown): unknown {
  return error instanceof ApiError && error.status === 404
    ? new ApiError(
        404,
        error.code,
        "No job has this id in this workspace. A finished job keeps its detail for 30 days by default, and after that it is compacted and can no longer be read.",
        error.requestId,
      )
    : error;
}

const NOT_A_JOB = new ApiError(
  404,
  "not_found",
  "This address does not hold a job id. A finished job keeps its detail for 30 days by default.",
);

function Fact({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="min-w-0">
      <dt className="text-label text-muted">{label}</dt>
      <dd className="wrap-anywhere">{children}</dd>
    </div>
  );
}

function JobFacts({ job, now, workspaceId }: { job: Job; now: number; workspaceId: string }) {
  const { usage } = job;
  return (
    <dl className="grid grid-cols-[repeat(auto-fill,minmax(150px,1fr))] gap-3 px-5">
      <Fact label="Status">
        <JobStatusText status={job.status} />
      </Fact>
      <Fact label="Kind">
        <MonoValue>{job.kind}</MonoValue>
      </Fact>
      <Fact label="Priority">{job.priority}</Fact>
      <Fact label="Attempts">
        <MonoValue>{`${job.charged_attempts ?? job.attempts} of ${job.max_attempts}`}</MonoValue>
      </Fact>
      <Fact label="Created">
        <TimeAgo value={job.created_at} now={now} />
      </Fact>
      <Fact label="Updated">
        <TimeAgo value={job.updated_at} now={now} />
      </Fact>
      <Fact label="Run after">
        <TimeUntil value={job.run_after} now={now} />
      </Fact>
      <Fact label="First leased">
        <TimeAgo value={job.first_leased_at} now={now} />
      </Fact>
      <Fact label="Lease until">
        <TimeUntil value={job.locked_until} now={now} />
      </Fact>
      <Fact label="Finished">
        <TimeAgo value={job.finished_at} now={now} />
      </Fact>
      <Fact label="Tokens in">
        <MonoValue>{formatTokens(usage.prompt_tokens)}</MonoValue>
      </Fact>
      <Fact label="Tokens out">
        <MonoValue>{formatTokens(usage.completion_tokens)}</MonoValue>
      </Fact>
      <Fact label="LLM calls">
        <MonoValue>{formatTokens(usage.llm_calls)}</MonoValue>
      </Fact>
      <Fact label="Rule">
        {job.rule_id ? (
          <Link
            to="/w/$workspaceId/rules/$ruleId"
            params={{ workspaceId, ruleId: job.rule_id }}
            className={`${STANDALONE_LINK} font-mono text-label`}
          >
            {job.rule_id}
          </Link>
        ) : (
          <span>{MISSING}</span>
        )}
      </Fact>
      <Fact label="Experiment">
        {job.experiment_id ? (
          <Link
            to="/w/$workspaceId/experiments/$experimentId"
            params={{ workspaceId, experimentId: job.experiment_id }}
            className={`${STANDALONE_LINK} font-mono text-label`}
          >
            {job.experiment_id}
          </Link>
        ) : (
          <span>{MISSING}</span>
        )}
      </Fact>
      <Fact label="Idempotency key">
        <MonoValue>{job.idempotency_key}</MonoValue>
      </Fact>
    </dl>
  );
}

/** Read out when the job's state changes under a poll, so every state has its words. */
function liveNote(job: Job): string {
  switch (job.status) {
    case "queued":
      return "Queued. A worker must be running to take this job.";
    case "leased":
      return "A worker has this job.";
    case "cancelled":
      return "This job was cancelled.";
    case "failed":
      return "This job failed.";
    case "succeeded":
      return "This job succeeded.";
  }
}

function LastError({ job }: { job: Job }) {
  if (job.last_error === null || job.last_error === undefined) {
    return null;
  }
  const failed = job.status === "failed";
  return (
    <section aria-label="Last error" className="flex flex-col gap-1 px-5">
      <h2 className="text-label font-medium text-muted">Last error</h2>
      <p
        role={failed ? "alert" : undefined}
        className={`rounded-md px-3 py-2.5 font-mono text-label wrap-anywhere whitespace-pre-wrap ${failed ? "bg-soft text-accent" : "bg-panel"}`}
      >
        {job.last_error}
      </p>
    </section>
  );
}

function ValueSection({
  title,
  lines,
  waiting = false,
}: {
  title: string;
  lines: JsonLine[] | null;
  /** The job is not finished, so a value can still come. */
  waiting?: boolean;
}) {
  return (
    <section aria-label={title} className="flex flex-col gap-1 px-5">
      <h2 className="text-label font-medium text-muted">{title}</h2>
      {lines === null ? (
        <p className="text-muted">
          No {title.toLowerCase()}
          {waiting ? " yet" : ""}.
        </p>
      ) : (
        <div className="rounded-md bg-panel p-3">
          <JsonView lines={lines} label={title} />
        </div>
      )}
    </section>
  );
}

const ACTIONS = {
  retry: {
    title: "Retry this job?",
    confirm: "Retry job",
    busy: "Retrying ...",
    done: "The job is queued again.",
    body: "It runs again now, with three more attempts. An evaluator that uses a model or a credential test calls the provider again, and the provider charges for that. A job that an experiment owns is retried through the experiment, and orrery refuses it here.",
  },
  cancel: {
    title: "Cancel this job?",
    confirm: "Cancel job",
    busy: "Cancelling ...",
    done: "The job is cancelled.",
    body: "A queued job does not run. A leased job's lease ends at once, and its worker stops at its next report. It can be retried afterwards, unless an experiment owns it.",
  },
} as const;

function JobDetail({
  workspaceId,
  jobId,
  backLink,
}: {
  workspaceId: string;
  jobId: string;
  backLink: React.RefObject<HTMLAnchorElement | null>;
}) {
  const queryClient = useQueryClient();
  const [asking, setAsking] = useState<Action | null>(null);
  // What an action said, for as long as the job stays in the state that action left it in.
  const [note, setNote] = useState<{ text: string; status: Job["status"] } | null>(null);
  // Where focus goes after the action: the button that was pressed goes away with it.
  const afterAction = useRef<HTMLElement | null>(null);

  const read = useQuery({
    queryKey: workspaceKey(workspaceId, "jobs", jobId, "read"),
    queryFn: async ({ signal }) =>
      readJob(
        await inWorkspace(workspaceId).getText("/jobs/{job_id}", {
          path: { job_id: jobId },
          signal,
        }),
      ),
    enabled: isUuid(jobId),
    // Hidden tabs do not poll, and a read that gave up stops until Try again: section 4.6.
    refetchInterval: (query) =>
      query.state.data && isLive(query.state.data.job.status) && query.state.status !== "error"
        ? JOB_POLL_MS
        : false,
  });

  /** What an action changed shows on this page now, and in the list on the way back. */
  const readJobsAgain = () => {
    keepFirstPages(queryClient, workspaceKey(workspaceId, "jobs", "list"));
    return queryClient.invalidateQueries({ queryKey: workspaceKey(workspaceId, "jobs") });
  };

  const act = useMutation({
    mutationFn: (action: Action) =>
      inWorkspace(workspaceId).post(
        action === "retry" ? "/jobs/{job_id}/retry" : "/jobs/{job_id}/cancel",
        { path: { job_id: jobId } },
      ),
    onSuccess: async (updated, action) => {
      // Waited for, so the dialog closes on the state it caused.
      await readJobsAgain();
      afterAction.current = backLink.current;
      setNote({ text: ACTIONS[action].done, status: updated.status });
      setAsking(null);
    },
    onError: () => {
      void readJobsAgain();
    },
  });

  const status = read.data?.job.status;
  const askedGone = asking !== null && status !== undefined && !offers(asking, status);

  // A poll found the job past what the dialog asks. A 409 stays: it is the action's own answer.
  useEffect(() => {
    if (askedGone && !act.isPending && !act.isError) {
      afterAction.current = backLink.current;
      // oxlint-disable-next-line react/set-state-in-effect -- server state ends the question
      setAsking(null);
    }
  }, [askedGone, act.isPending, act.isError, backLink]);

  const ask = (action: Action) => {
    act.reset();
    setNote(null);
    afterAction.current = null;
    setAsking(action);
  };

  if (!isUuid(jobId)) {
    return <StateView kind="error" error={NOT_A_JOB} />;
  }
  if (read.isPending) {
    return <StateView kind="loading" />;
  }
  if (read.data === undefined) {
    return (
      <StateView
        kind="error"
        error={notFoundReason(read.error)}
        focusOnRetry={backLink}
        onRetry={() => void read.refetch()}
      />
    );
  }

  const { job, payload, result } = read.data;
  const now = read.dataUpdatedAt;
  const retryable = offers("retry", job.status);
  const cancellable = offers("cancel", job.status);
  const action = asking ? ACTIONS[asking] : null;

  return (
    <div className="flex flex-col gap-4 pb-5">
      <div className="flex flex-col gap-1 px-5">
        <p className="font-mono text-label wrap-anywhere">{job.id}</p>
        <output className="text-muted">{liveNote(job)}</output>
      </div>
      {read.isError ? (
        <StaleNote error={read.error} focusOnRetry={backLink} onRetry={() => void read.refetch()} />
      ) : null}
      <JobFacts job={job} now={now} workspaceId={workspaceId} />
      <LastError job={job} />
      <div className="flex flex-wrap items-center gap-3 px-5">
        {retryable ? (
          <FocusFallback to={backLink}>
            <Button strong onClick={() => ask("retry")}>
              Retry job
            </Button>
          </FocusFallback>
        ) : null}
        {cancellable ? (
          <FocusFallback to={backLink}>
            <Button strong onClick={() => ask("cancel")}>
              Cancel job
            </Button>
          </FocusFallback>
        ) : null}
        <output className="min-w-0 text-muted">
          {note?.status === job.status ? note.text : null}
        </output>
      </div>
      <ValueSection title="Payload" lines={payload} />
      <ValueSection title="Result" lines={result} waiting={isLive(job.status)} />
      {asking !== null && action !== null ? (
        <ConfirmDialog
          title={action.title}
          confirmLabel={action.confirm}
          busyLabel={action.busy}
          busy={act.isPending}
          error={act.error}
          onConfirm={() => act.mutate(asking)}
          onClose={() => {
            // The button that opened the dialog went with the state it acted on.
            if (askedGone) {
              afterAction.current = backLink.current;
            }
            setAsking(null);
          }}
          focusAfterClose={afterAction}
        >
          <p>{action.body}</p>
        </ConfirmDialog>
      ) : null}
    </div>
  );
}

/** One job, with what can be done to it. docs/ui.md section 7.8. */
export function JobPage() {
  const { workspaceId, jobId } = useParams({ from: FROM });
  const search = useSearch({ from: FROM });
  const backLink = useRef<HTMLAnchorElement>(null);
  return (
    <SettingsFrame title="Job">
      <div className="flex flex-1 flex-col gap-3 pt-3">
        <div className="px-5">
          <Link
            ref={backLink}
            to="/w/$workspaceId/settings/jobs"
            params={{ workspaceId }}
            search={search}
            className={STANDALONE_LINK}
          >
            All jobs
          </Link>
        </div>
        {/* Keyed, so a state written for one job never shows on another. */}
        <JobDetail
          key={`${workspaceId}:${jobId}`}
          workspaceId={workspaceId}
          jobId={jobId}
          backLink={backLink}
        />
      </div>
    </SettingsFrame>
  );
}
