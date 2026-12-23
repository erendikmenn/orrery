import { useMutation, useQueryClient } from "@tanstack/react-query";
import { Link, useNavigate } from "@tanstack/react-router";
import { useEffect, useId, useMemo, useRef, useState } from "react";

import { inWorkspace } from "../../api/client.ts";
import type { JsonNode } from "../../api/json-lossless.ts";
import { exactJson, prettyJson } from "../../api/json-text.ts";
import { Button, STANDALONE_LINK } from "../../design/button.tsx";
import { FIELD, Field } from "../../design/field.tsx";
import { StateView } from "../../design/state-view.tsx";
import { TimeAgo } from "../../design/values.tsx";
import type { DecodedRun } from "../../workers/decoders.ts";
import { compactJson } from "../trace/readable.ts";
import { useStepValue } from "../trace/use-trace.ts";
import type { Owner } from "../trace/verdict-section.tsx";
import { Refusal } from "../trace/write-state.tsx";
import {
  type EditableText,
  type Side,
  answerRefusal,
  canReplay,
  objectIn,
  textsOf,
  withTexts,
} from "./edit.ts";
import { replaysKey, useReplays } from "./queries.ts";

const AREA = `${FIELD} h-auto resize-y py-2 leading-[1.5]`;
const rowsOf = (text: string) => Math.min(12, Math.max(2, text.split("\n").length + 1));

/** The texts of a payload to change, or its JSON. Its state starts again with the payload. */
function EditFields({
  value,
  side,
  pending,
  error,
  onSend,
  onClose,
}: {
  value: JsonNode;
  side: Side;
  pending: boolean;
  error: unknown;
  onSend: (json: string) => void;
  onClose: () => void;
}) {
  const [texts, setTexts] = useState<EditableText[]>(() => textsOf(value));
  // Null while the texts are what is edited. A value without any starts as JSON.
  const [json, setJson] = useState<string | null>(() =>
    texts.length === 0 ? prettyJson(compactJson(value)) : null,
  );
  const [problem, setProblem] = useState<string | null>(null);
  const problemId = useId();
  // The height each field opens with: one that grows under the typist moves what follows.
  const [heights] = useState(() => texts.map(({ text }) => rowsOf(text)));

  const send = () => {
    if (json === null) {
      onSend(compactJson(withTexts(value, texts)));
      return;
    }
    const typed = objectIn(json);
    if ("problem" in typed) {
      setProblem(typed.problem);
    } else {
      onSend(typed.json);
    }
  };

  return (
    <form
      aria-label="Run the agent from here"
      onSubmit={(event) => {
        event.preventDefault();
        if (!pending) {
          send();
        }
      }}
      className="flex flex-col gap-3"
    >
      {json === null ? (
        texts.map((entry, index) => (
          <Field key={entry.path.join("/")} label={entry.label}>
            <textarea
              rows={heights[index]}
              value={entry.text}
              onChange={(event) =>
                setTexts(
                  texts.map((other) =>
                    other === entry ? { ...entry, text: event.target.value } : other,
                  ),
                )
              }
              className={AREA}
            />
          </Field>
        ))
      ) : (
        <>
          <Field label={side === "inputs" ? "Input as JSON" : "Output as JSON"}>
            <textarea
              rows={rowsOf(json)}
              value={json}
              spellCheck={false}
              aria-invalid={problem ? true : undefined}
              aria-describedby={problem ? problemId : undefined}
              onChange={(event) => {
                setJson(event.target.value);
                setProblem(null);
              }}
              className={`${AREA} font-mono`}
            />
          </Field>
          {problem ? (
            <p id={problemId} role="alert" className="font-medium text-accent">
              {problem}
            </p>
          ) : null}
        </>
      )}
      {json === null ? (
        <div className="-ml-2.5">
          <Button onClick={() => setJson(prettyJson(compactJson(withTexts(value, texts))))}>
            Edit it as JSON
          </Button>
        </div>
      ) : null}
      <p className="text-muted">
        {side === "inputs"
          ? "The step runs with this, and the agent goes on from its answer."
          : "The step does not run. The agent goes on as if this had come out of it."}{" "}
        Next you get the command to run where your agent is. Nothing runs before that, and this
        trace stays as it is.
      </p>
      {error ? <Refusal error={error} /> : null}
      <div className="flex flex-wrap items-center gap-2">
        <Button strong type="submit" waiting={pending}>
          Get the command
        </Button>
        <Button onClick={onClose}>Close</Button>
        <output className="text-muted">{pending ? "Saving ..." : null}</output>
      </div>
    </form>
  );
}

function ReplayForm({
  run,
  owner,
  onClose,
}: {
  run: DecodedRun;
  owner: Owner;
  onClose: () => void;
}) {
  const isModel = run.run_type === "llm";
  const [side, setSide] = useState<Side>(isModel ? "inputs" : "outputs");
  const inputs = useStepValue(run, owner, "inputs", true);
  const outputs = useStepValue(run, owner, "outputs", true);
  const refusal = useMemo(
    () => answerRefusal(run, inputs.value, outputs.value),
    [run, inputs.value, outputs.value],
  );
  const { value, stored } = side === "inputs" ? inputs : outputs;
  const refused = side === "outputs" ? refusal : null;
  const navigate = useNavigate();
  const queryClient = useQueryClient();
  const box = useRef<HTMLDivElement>(null);
  // This opened by replacing a button, so the keyboard goes to what came in its place.
  useEffect(() => box.current?.querySelector<HTMLElement>("input:checked")?.focus(), []);

  const make = useMutation({
    mutationFn: (json: string) =>
      inWorkspace(owner.workspaceId).post("/replays", {
        body: {
          trace_id: owner.traceId,
          run_id: owner.runId,
          [side]: exactJson<Record<string, unknown>>(json),
        },
      }),
    onSuccess: (replay) => {
      void queryClient.invalidateQueries({
        queryKey: replaysKey(owner.workspaceId, owner.traceId),
      });
      void navigate({
        to: "/w/$workspaceId/traces/$traceId/replays/$replayId",
        params: {
          workspaceId: owner.workspaceId,
          traceId: owner.traceId,
          replayId: replay.id,
        },
      });
    },
  });

  return (
    <div ref={box} className="flex flex-col gap-3 rounded-lg bg-side p-3">
      <h3 className="font-medium">Run the agent from here</h3>
      <fieldset className="flex flex-wrap gap-x-4">
        <legend className="text-label text-muted">What do you want to change?</legend>
        {(["inputs", "outputs"] as const).map((option) => (
          <label key={option} className="flex min-h-11 items-center gap-2">
            <input
              type="radio"
              name="replay-side"
              checked={side === option}
              onChange={() => {
                setSide(option);
                make.reset();
              }}
            />
            {option === "inputs" ? "What it was given" : "What came out of it"}
          </label>
        ))}
      </fieldset>
      {refused === null && value !== undefined ? (
        <EditFields
          key={side}
          value={value}
          side={side}
          pending={make.isPending}
          error={make.error}
          onSend={(json) => make.mutate(json)}
          onClose={onClose}
        />
      ) : (
        <>
          {refused !== null ? (
            <p>{refused} Change what the step was given instead.</p>
          ) : stored.isError ? (
            <StateView kind="error" error={stored.error} onRetry={() => void stored.refetch()} />
          ) : stored.isFetching ? (
            <StateView kind="loading" />
          ) : (
            <p className="text-muted">Nothing is recorded there, so there is nothing to change.</p>
          )}
          <div className="-ml-2.5">
            <Button onClick={onClose}>Close</Button>
          </div>
        </>
      )}
    </div>
  );
}

/**
 * Runs the agent again from this step, with something about it changed, and leads to the
 * replays made before: a step lists its own, and the root all of the trace.
 * docs/ui.md section 7.4.
 */
export function ReplaySection({
  run,
  readAt,
  ...owner
}: Owner & { run: DecodedRun; readAt: number }) {
  const { workspaceId, traceId, runId } = owner;
  const [open, setOpen] = useState(false);
  const opener = useRef<HTMLButtonElement>(null);
  const closed = useRef(false);
  useEffect(() => {
    if (!open && closed.current) {
      opener.current?.focus();
    }
  }, [open]);
  const replays = useReplays(workspaceId, traceId);
  const made = (replays.data?.items ?? []).filter(
    (replay) => runId === traceId || replay.run_id === runId,
  );
  const offered = canReplay(run);
  if (!offered && made.length === 0) {
    return null;
  }
  return (
    <section aria-label="Replays" className="flex flex-col gap-1">
      {!offered ? null : open ? (
        <ReplayForm
          run={run}
          owner={owner}
          onClose={() => {
            closed.current = true;
            setOpen(false);
          }}
        />
      ) : (
        <div className="-ml-2.5">
          <Button ref={opener} strong onClick={() => setOpen(true)}>
            Run the agent from here
          </Button>
        </div>
      )}
      {made.length > 0 ? (
        <>
          <h3 className="text-label font-medium text-muted">
            {runId === traceId
              ? "The agent was run again from a step"
              : "The agent was run from here"}
          </h3>
          <ul>
            {made.map((replay) => (
              <li key={replay.id}>
                <Link
                  to="/w/$workspaceId/traces/$traceId/replays/$replayId"
                  params={{ workspaceId, traceId, replayId: replay.id }}
                  className={STANDALONE_LINK}
                >
                  <span>
                    With another {replay.edited === "inputs" ? "input" : "output"},{" "}
                    <TimeAgo value={replay.created_at} now={readAt} />
                  </span>
                </Link>
              </li>
            ))}
          </ul>
        </>
      ) : null}
    </section>
  );
}
