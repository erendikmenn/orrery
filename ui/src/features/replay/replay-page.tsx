import { Link, useNavigate, useParams, useSearch } from "@tanstack/react-router";
import { type ReactNode, useState } from "react";

import { prettyLines } from "../../api/json-lossless.ts";
import { Button, STANDALONE_LINK } from "../../design/button.tsx";
import { SelectField, TextField } from "../../design/field.tsx";
import { formatCost, formatDuration, formatTokens } from "../../design/format.ts";
import { JsonView } from "../../design/json-view.tsx";
import { PageHeader } from "../../design/page-header.tsx";
import { StaleNote, StateView } from "../../design/state-view.tsx";
import { MonoValue, TimeAgo } from "../../design/values.tsx";
import { ReadableView } from "../trace/readable-view.tsx";
import { PayloadBlock } from "../trace/step-detail.tsx";
import {
  type LoadedTrace,
  type StepGist,
  useRun,
  useStepGists,
  useTrace,
} from "../trace/use-trace.ts";
import { VerdictSection } from "../trace/verdict-section.tsx";
import { canBeTyped, commandOf, guessAgent, needYes } from "./command.ts";
import { type LoadedReplay, useReplay, useReplayRuns } from "./queries.ts";
import { MARK_WORDS, editedIn, markOf, stepsFrom, stopOf } from "./steps.ts";

const ROUTE = "/w/$workspaceId/traces/$traceId/replays/$replayId";
/** Past this many steps a side only links to its trace, which lists them all. */
const SHOWN_STEPS = 200;

type Gists = ReadonlyMap<string, StepGist> | undefined;

function Section({ title, children }: { title: string; children: ReactNode }) {
  return (
    <section aria-label={title} className="flex min-w-0 flex-col gap-2">
      <h2 className="text-heading font-semibold">{title}</h2>
      {children}
    </section>
  );
}

/** The command to run where the agent is, written from what the reader ticks. */
function Command({
  replay,
  names,
  editedName,
  agent,
  onAgent,
  allowed,
  onAllowed,
  again,
}: {
  replay: LoadedReplay;
  names: string[];
  editedName: string | null;
  agent: string;
  onAgent: (agent: string) => void;
  allowed: ReadonlySet<string>;
  onAllowed: (allowed: ReadonlySet<string>) => void;
  again: boolean;
}) {
  const [copied, setCopied] = useState<boolean | null>(null);
  const command = commandOf(
    replay.id,
    agent.trim(),
    names.filter((name) => allowed.has(name)),
  );
  const ready = canBeTyped(agent.trim());
  const copy = async () => {
    try {
      await navigator.clipboard.writeText(command);
      setCopied(true);
    } catch {
      // No clipboard on a page that is not a secure context.
      setCopied(false);
    }
  };
  if (replay.project_name === null) {
    return (
      <Section title="Run the agent">
        <p>
          The project this replay writes to was deleted, so the agent cannot be run from it. Change
          the step again to get a new one.
        </p>
      </Section>
    );
  }
  return (
    <Section title={again ? "Run the agent again" : "Run the agent"}>
      <p>
        Run this command where your agent runs, with the environment it has there. It needs the
        Python package <MonoValue>orrery-replay</MonoValue>.
      </p>
      <TextField
        label="Where your agent starts"
        mono
        value={agent}
        autoComplete="off"
        spellCheck={false}
        hint="The module and the function that ran in this trace, with a colon between them."
        onChange={(event) => {
          onAgent(event.target.value);
          setCopied(null);
        }}
      />
      {names.length > 0 ? (
        <fieldset className="flex flex-col">
          <legend className="font-medium">What may really run again?</legend>
          <p className="text-muted">
            Without a tick, the replay uses the recorded result when the call is the same, and stops
            before the step when it is not.
          </p>
          {names.map((name) => {
            const typed = canBeTyped(name);
            return (
              <label key={name} className="flex min-h-11 items-center gap-2 wrap-anywhere">
                <input
                  type="checkbox"
                  checked={allowed.has(name)}
                  disabled={!typed}
                  onChange={(event) => {
                    const next = new Set(allowed);
                    if (event.target.checked) {
                      next.add(name);
                    } else {
                      next.delete(name);
                    }
                    onAllowed(next);
                    setCopied(null);
                  }}
                />
                <span>
                  <MonoValue>{name}</MonoValue>
                  {name === editedName && replay.edited === "inputs" ? (
                    <span className="text-muted">, the step you changed</span>
                  ) : null}
                  {typed ? null : (
                    <span className="text-muted">
                      , whose name has characters a command cannot hold. The helper asks in the
                      terminal.
                    </span>
                  )}
                </span>
              </label>
            );
          })}
        </fieldset>
      ) : null}
      <pre
        // oxlint-disable-next-line jsx-a11y/prefer-tag-over-role -- the text itself is the pre
        role="group"
        aria-label="Command"
        // oxlint-disable-next-line jsx-a11y/no-noninteractive-tabindex
        tabIndex={0}
        className="rounded-md bg-side px-3 py-2.5 font-mono text-label wrap-anywhere whitespace-pre-wrap"
      >
        {ready ? command : "Say where your agent starts."}
      </pre>
      <div className="flex flex-wrap items-center gap-2">
        <Button strong className="-ml-2.5" waiting={!ready} onClick={() => void copy()}>
          Copy the command
        </Button>
        <output className="text-muted">
          {copied === null ? null : copied ? "Copied." : "Copying is not available here."}
        </output>
      </div>
      <p className="text-muted">
        Model calls after the changed step are paid for. Code of the agent that is no step of the
        trace runs again too: a write to a database there happens twice.
      </p>
    </Section>
  );
}

/** What a trace gave back in the end, with what it took. */
function Answer({
  title,
  trace,
  traceId,
  workspaceId,
  isNew = false,
  children,
}: {
  title: string;
  trace: LoadedTrace | undefined;
  traceId: string;
  workspaceId: string;
  isNew?: boolean;
  /** What stands in for the answer when there is none. */
  children?: ReactNode;
}) {
  const root = useRun(workspaceId, traceId, traceId, true);
  const run = root.data?.run;
  const owner = { workspaceId, traceId, runId: traceId };
  return (
    <section
      aria-label={title}
      className="flex min-w-0 flex-col gap-2 rounded-lg bg-panel px-4 pt-3 pb-1"
    >
      <h3 className={`font-medium ${isNew ? "text-mark" : "text-muted"}`}>{title}</h3>
      {children ??
        (run ? (
          run.status === "pending" ? (
            <StateView kind="loading" label="The agent is running ..." />
          ) : (
            <>
              {run.status === "error" ? (
                <PayloadBlock
                  field="error"
                  title={`${title}, error`}
                  source={run.payloads.error}
                  empty="It failed, and no error was recorded."
                  {...owner}
                />
              ) : (
                <PayloadBlock
                  field="outputs"
                  title={`${title}, answer`}
                  source={run.payloads.outputs}
                  empty="It gave nothing back."
                  {...owner}
                />
              )}
            </>
          )
        ) : root.isError ? (
          <StateView kind="error" error={root.error} onRetry={() => void root.refetch()} />
        ) : (
          <StateView kind="loading" />
        ))}
      <p className="text-label text-muted">
        {[
          run?.latency_ms == null ? null : formatDuration(run.latency_ms),
          // What came from the trace cost nothing this time.
          trace?.totalTokens == null
            ? null
            : `${formatTokens(trace.totalTokens)} tokens${isNew ? " for what ran again" : ""}`,
          trace?.totalCost == null ? null : formatCost(trace.totalCost),
        ]
          .filter((fact) => fact !== null)
          .join(" · ")}
      </p>
      <Link
        to="/w/$workspaceId/traces/$traceId"
        params={{ workspaceId, traceId }}
        className={STANDALONE_LINK}
      >
        Open {isNew ? "the new trace" : "the original trace"}
      </Link>
    </section>
  );
}

function Steps({
  title,
  trace,
  gists,
  editedId,
  workspaceId,
  isNew = false,
}: {
  title: string;
  trace: LoadedTrace;
  gists: Gists;
  editedId: string | null;
  workspaceId: string;
  isNew?: boolean;
}) {
  const steps = stepsFrom(trace.rows, editedId);
  return (
    <section aria-label={title} className="flex min-w-0 flex-col gap-2">
      <h3 className={`font-medium ${isNew ? "text-mark" : "text-muted"}`}>{title}</h3>
      {steps.length === 0 ? <p className="text-muted">No steps here.</p> : null}
      <ol className="flex flex-col gap-1.5">
        {steps.slice(0, SHOWN_STEPS).map((row) => {
          const gist = gists?.get(row.id);
          const mark = isNew ? markOf(gists, row.id) : null;
          const failed = row.status === "error";
          const changed = row.id === editedId;
          return (
            <li key={row.id}>
              <Link
                to="/w/$workspaceId/traces/$traceId"
                params={{ workspaceId, traceId: trace.traceId }}
                search={{ step: row.id }}
                className={`flex min-h-11 min-w-0 flex-col justify-center gap-0.5 rounded-md px-3 py-2 hover:bg-hover ${changed ? "bg-wash" : "bg-side"}`}
              >
                <span className="flex flex-wrap items-baseline gap-x-2">
                  <span className="font-medium wrap-anywhere">{row.name ?? "unnamed"}</span>
                  <span className="text-label text-muted">
                    {row.runType ?? "run"} · {formatDuration(row.latencyMs)}
                  </span>
                  {mark !== null ? (
                    <span
                      className={`ml-auto text-label font-medium ${mark === "stopped" ? "text-accent" : mark === "recorded" ? "text-muted" : "text-mark"}`}
                    >
                      {MARK_WORDS[mark]}
                    </span>
                  ) : null}
                </span>
                {row.runType !== "llm" && gist?.input ? (
                  <span className="line-clamp-2 text-muted wrap-anywhere">{gist.input}</span>
                ) : null}
                {failed ? (
                  <span className="line-clamp-3 text-accent wrap-anywhere">
                    {gist?.error ?? "failed"}
                  </span>
                ) : gist?.output && mark !== "stopped" ? (
                  <span className="line-clamp-3 wrap-anywhere">{gist.output}</span>
                ) : null}
              </Link>
            </li>
          );
        })}
      </ol>
      {steps.length > SHOWN_STEPS ? (
        <p className="text-muted">
          The first {SHOWN_STEPS} of {steps.length.toLocaleString("en-US")}. The trace has the rest.
        </p>
      ) : null}
    </section>
  );
}

/** The original on the left and the replay on the right; one under the other when narrow. */
const SIDES = "grid grid-cols-1 items-start gap-5 @min-[860px]:grid-cols-2";

function Comparison({
  original,
  originalGists,
  editedId,
  newTrace,
  newGists,
  newTraceId,
  workspaceId,
}: {
  original: LoadedTrace;
  originalGists: Gists;
  editedId: string;
  newTrace: LoadedTrace | undefined;
  newGists: Gists;
  newTraceId: string;
  workspaceId: string;
}) {
  const stop = newTrace ? stopOf(newTrace.rows, newGists) : null;
  const root = newTrace?.rows.find((row) => row.id === newTraceId);
  const answered = root !== undefined && root.status !== "pending" && stop === null;
  return (
    <>
      <Section title="Final answers">
        <div className={SIDES}>
          <Answer
            title="Original"
            trace={original}
            traceId={original.traceId}
            workspaceId={workspaceId}
          />
          <div className="flex min-w-0 flex-col gap-3">
            <Answer
              isNew
              title="Replay"
              trace={newTrace}
              traceId={newTraceId}
              workspaceId={workspaceId}
            >
              {stop ? (
                <p role="alert" className="rounded-md bg-soft px-3 py-2.5 wrap-anywhere">
                  <span className="font-medium text-accent">It stopped at {stop.name}</span>
                  {stop.reason ? `: ${stop.reason}` : null}.
                  {stop.reason?.includes("--allow")
                    ? " To let it run, tick it below and run the command again."
                    : null}
                </p>
              ) : undefined}
            </Answer>
            {answered ? (
              <VerdictSection
                key={newTraceId}
                isAnswer
                workspaceId={workspaceId}
                traceId={newTraceId}
                runId={newTraceId}
              />
            ) : null}
          </div>
        </div>
      </Section>
      <Section title="From the changed step on">
        <div className={SIDES}>
          <Steps
            title="Original steps"
            trace={original}
            gists={originalGists}
            editedId={editedId}
            workspaceId={workspaceId}
          />
          {newTrace ? (
            <Steps
              isNew
              title="Steps of the replay"
              trace={newTrace}
              gists={newGists}
              editedId={editedIn(newTrace.rows, newGists)}
              workspaceId={workspaceId}
            />
          ) : (
            <StateView kind="loading" />
          )}
        </div>
      </Section>
    </>
  );
}

function ReplayBody({
  replay,
  original,
  workspaceId,
}: {
  replay: LoadedReplay;
  original: LoadedTrace;
  workspaceId: string;
}) {
  const navigate = useNavigate({ from: ROUTE });
  const search = useSearch({ from: ROUTE });
  const runs = useReplayRuns(workspaceId, replay);
  const traces = runs.data?.items ?? [];
  const newTraceId =
    (traces.find((run) => run.trace_id === search.run) ?? traces[0])?.trace_id ?? null;
  const newTrace = useTrace(workspaceId, newTraceId ?? "", newTraceId !== null);
  const originalGists = useStepGists(workspaceId, original);
  const newGists = useStepGists(workspaceId, newTrace.data);
  const editedName = original.rows.find((row) => row.id === replay.run_id)?.name ?? null;
  const [agent, setAgent] = useState(() => guessAgent(original.headName));
  const [allowed, setAllowed] = useState<ReadonlySet<string>>(new Set());

  // A tool the agent never called before is known only from where the replay stopped at it.
  const stop = newTrace.data ? stopOf(newTrace.data.rows, newGists.data) : null;
  const names = needYes(original.rows, replay.run_id);
  if (stop?.reason?.includes("--allow") && !names.includes(stop.name)) {
    names.push(stop.name);
  }

  const command = (
    <Command
      replay={replay}
      names={names}
      editedName={editedName}
      agent={agent}
      onAgent={setAgent}
      allowed={allowed}
      onAllowed={setAllowed}
      again={newTraceId !== null}
    />
  );
  if (newTraceId === null) {
    return (
      <>
        {command}
        {replay.project_name === null ? null : runs.isError ? (
          <StateView kind="error" error={runs.error} onRetry={() => void runs.refetch()} />
        ) : (
          <output className="text-muted">
            {runs.isPending
              ? "Looking for its traces ..."
              : "Waiting for the agent. Its trace appears here as soon as it starts."}
          </output>
        )}
        <Section title="What was changed">
          {replay.edit ? (
            <ReadableView
              value={replay.edit}
              label="The change"
              json={<JsonView lines={prettyLines(replay.edit)} label="The change" />}
            />
          ) : null}
        </Section>
      </>
    );
  }
  return (
    <>
      {runs.isError ? <StaleNote error={runs.error} onRetry={() => void runs.refetch()} /> : null}
      {traces.length > 1 ? (
        <SelectField
          label="Which run of the agent"
          className="max-w-80"
          value={newTraceId}
          onChange={(event) =>
            void navigate({ search: { run: event.target.value }, replace: true })
          }
        >
          {traces.map((run, index) => (
            <option key={run.trace_id} value={run.trace_id}>
              {new Date(run.start_time).toLocaleString()}
              {index === 0 ? ", the newest" : ""}
            </option>
          ))}
        </SelectField>
      ) : null}
      {newTrace.isError && !newTrace.data ? (
        <StateView kind="error" error={newTrace.error} onRetry={() => void newTrace.refetch()} />
      ) : (
        <Comparison
          original={original}
          originalGists={originalGists.data}
          editedId={replay.run_id}
          newTrace={newTrace.data}
          newGists={newGists.data}
          newTraceId={newTraceId}
          workspaceId={workspaceId}
        />
      )}
      {command}
    </>
  );
}

/** A trace beside what the agent did when one of its steps was changed. docs/ui.md 7.4. */
export function ReplayPage() {
  const { workspaceId, traceId, replayId } = useParams({ from: ROUTE });
  const replay = useReplay(workspaceId, replayId);
  const original = useTrace(workspaceId, traceId);
  const failed = [replay, original].find((read) => read.isError && !read.data);
  const edited = original.data?.rows.find((row) => row.id === replay.data?.run_id);
  return (
    <>
      <PageHeader
        title={edited ? `Replay from ${edited.name ?? "unnamed"}` : "Replay"}
        before={
          <>
            <Link
              to="/w/$workspaceId/traces/$traceId"
              params={{ workspaceId, traceId }}
              search={replay.data ? { step: replay.data.run_id } : {}}
              className="flex min-h-11 min-w-11 items-center rounded-md px-2.5 font-medium text-muted hover:bg-hover hover:text-ink"
            >
              The trace
            </Link>
            <span aria-hidden="true" className="text-muted">
              /
            </span>
          </>
        }
      >
        {replay.data ? (
          <span className="ml-auto text-muted">
            made <TimeAgo value={replay.data.created_at} now={replay.data.readAt} />
          </span>
        ) : null}
      </PageHeader>
      <div className="@container flex flex-col">
        {failed ? (
          <StateView kind="error" error={failed.error} onRetry={() => void failed.refetch()} />
        ) : replay.data && original.data ? (
          <div className="flex flex-col gap-6 p-5">
            <ReplayBody replay={replay.data} original={original.data} workspaceId={workspaceId} />
          </div>
        ) : (
          <StateView kind="loading" />
        )}
      </div>
    </>
  );
}
